// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Virtual files dropped from other programs (#206).
//!
//! Some programs don't list files on disk when something is dragged out of them. They describe
//! each item (`FileGroupDescriptorW`, or the ANSI `FileGroupDescriptor`) and hand over its bytes
//! through `FileContents` when asked: Outlook attachments and messages, images dragged out of a
//! browser, files inside a zip folder in File Explorer, a phone's files. The platform layer drops
//! those as a marker path and keeps the data object for the drop handler to take
//! ([`dropped_data`]).
//!
//! The data object belongs to the thread that received the drop, so the drop is read there:
//! the descriptor, and (unless the source can finish later) each item's contents. Bytes in
//! memory are copied out; streams and storages are handed to the worker thread through agile
//! references. A source that supports `IDataObjectAsyncCapability` (File Explorer's zip
//! folders, browsers) is told the drop finishes later, and the worker asks it for the contents
//! itself.
//!
//! The worker writes the items into a folder of Arke's own in the temp folder (folders, the
//! relative names inside them, sizes and times from the descriptor), a chunk at a time with
//! progress and Cancel, then moves them into the target like any other drop. Name conflicts in
//! the target therefore get the same question as a copy. It never calls the source itself: a
//! thread of the drop's own does ([`reader`]), so Cancel works even when the source stops
//! answering (#456). The exception is a paste of a source that only answers the thread that
//! read the clipboard (#1324): that thread calls it, and the items are written on another.
//!
//! A browser hands over a file a web page drags out (a mail's attachment) differently: it lists
//! the file on disk (`CF_HDROP`), first, but only once the drop has returned, downloading it
//! then; beside it, a link's shortcut comes as a virtual file. Such a drop takes the file, as
//! File Explorer does ([`makes_files_later`]): the source's thread asks for it, which lasts as
//! long as the download, and the worker copies it into the folder of Arke's own.

use std::cell::Cell;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime};

use windows::Win32::Foundation::{E_ABORT, E_FAIL, FILETIME, HGLOBAL, S_FALSE, S_OK};
use windows::Win32::Globalization::{CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
use windows::Win32::Storage::FileSystem::{
    FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS,
};
use windows::Win32::System::Com::StructuredStorage::{
    IStorage, STGFMT_STORAGE, StgCreateStorageEx,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoDisableCallCancellation, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IDataObject, IStream, STGC_DEFAULT, STGM_CREATE,
    STGM_READWRITE, STGM_SHARE_EXCLUSIVE, STGMEDIUM, STGMEDIUM_0, TYMED, TYMED_HGLOBAL,
    TYMED_ISTORAGE, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::{
    GetClipboardFormatNameW, IsClipboardFormatAvailable, RegisterClipboardFormatW,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT_COPY, DROPEFFECT_NONE, OleGetClipboard, OleInitialize, OleUninitialize,
    ReleaseStgMedium,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::{
    BHID_DataObject, FD_ACCESSTIME, FD_ATTRIBUTES, FD_CREATETIME, FD_FILESIZE, FD_WRITESTIME,
    FILEDESCRIPTORA, FILEDESCRIPTORW, HDROP, IDataObjectAsyncCapability, IShellItemArray,
    SHCreateShellItemArrayFromDataObject,
};
use windows::core::{AgileReference, BOOL, HRESULT, Interface as _, PCWSTR, w};

use crate::types::OpProgress;
use crate::windows::fast_copy::{Chunks, Refused, copy_one};
use crate::windows::fileops::clipboard::Global;
use crate::windows::shell_notify;

use crate::error::PlatformError;

/// The most read from a stream at a time (reads start smaller, see [`reader::ChunkSize`]), and
/// the pieces contents in memory are written in.
pub const CHUNK: usize = 1 << 20;

mod reader;

use reader::{Answer, Ask, Link, Opened};

/// Whether the clipboard offers virtual files (a Remote Desktop copy, an Outlook attachment,
/// a file inside a zip folder): described by a descriptor, with no `CF_HDROP` list on disk.
/// Only checks the format, so it is cheap and never opens the clipboard.
pub fn clipboard_has_virtual_files() -> bool {
    let available = |name: PCWSTR| {
        // SAFETY: only checks format availability; the clipboard isn't opened.
        unsafe { IsClipboardFormatAvailable(u32::from(registered(name))) }.is_ok()
    };
    available(w!("FileGroupDescriptorW")) || available(w!("FileGroupDescriptor"))
}

/// Reads the virtual files on the clipboard, `None` if it has none (#221). Pasting reads them
/// like a drop, but from the clipboard's data object. Background thread with OLE
/// ([`ComThread::ole`]), which must stay alive until the files are written: the data object may
/// be a proxy to the program that copied them (Remote Desktop's clipboard).
pub fn clipboard_virtual_files() -> Result<Option<VirtualDrop>, PlatformError> {
    if !clipboard_has_virtual_files() {
        return Ok(None);
    }
    let started = Instant::now();
    // SAFETY: plain call; OLE is initialized on this thread by the caller.
    let data = unsafe { OleGetClipboard() }.map_err(PlatformError::from)?;
    let data = from_shell_items(&data).unwrap_or(data);
    let taken = VirtualDrop::take(&data);
    // What the program that copied them offers, and how it answered, for reports of a paste that
    // did nothing the user could see (#1705). Counts and format names only, never a file's name.
    log::info!(
        "paste: virtual files read in {:?}: {}; formats {}",
        started.elapsed(),
        taken
            .as_ref()
            .map_or_else(ToString::to_string, VirtualDrop::summary),
        formats_offered(&data)
    );
    taken.map(Some)
}

/// A clipboard format's name, for log lines: its registered name, or its number.
pub fn format_name(format: u16) -> String {
    let mut name = [0u16; 128];
    // SAFETY: the buffer is valid for its whole length.
    let len = unsafe { GetClipboardFormatNameW(u32::from(format), &mut name) };
    usize::try_from(len)
        .ok()
        .filter(|&n| n > 0 && n <= name.len())
        .map_or_else(
            || format!("format {format}"),
            |n| String::from_utf16_lossy(&name[..n]),
        )
}

/// The formats `data` lists, in its order, for log lines; at most a few dozen.
fn formats_offered(data: &IDataObject) -> String {
    // SAFETY: plain call on a live data object.
    let Ok(list) = (unsafe { data.EnumFormatEtc(DATADIR_GET.0.cast_unsigned()) }) else {
        return "not listed".to_owned();
    };
    let mut names = Vec::new();
    while names.len() < 32 {
        let mut one = [FORMATETC::default()];
        let mut got = 0u32;
        // SAFETY: room for one format and its count.
        if unsafe { list.Next(&mut one, Some(&raw mut got)) } != S_OK || got == 0 {
            break;
        }
        let [format] = one;
        if !format.ptd.is_null() {
            // SAFETY: the enumerator's copy of a target device is the caller's to free.
            unsafe { CoTaskMemFree(Some(format.ptd.cast_const().cast())) };
        }
        names.push(format!(
            "{} ({})",
            format_name(format.cfFormat),
            format.tymed
        ));
    }
    format!("[{}]", names.join(", "))
}

/// The clipboard's data object while its files are copied, from [`ask_for_files`]. Told that the
/// copy is over when dropped.
pub struct AskedFiles {
    _data: IDataObject,
    operation: Option<AsyncOperation>,
}

impl Drop for AskedFiles {
    fn drop(&mut self) {
        if let Some(operation) = self.operation.take() {
            operation.end(S_OK, true);
        }
    }
}

/// Asks the program that put files on the clipboard for them (`CF_HDROP`) through its data
/// object, as File Explorer does, telling it that the copy finishes later where it can take that.
/// Reading the clipboard's memory alone doesn't tell it that they are wanted (#678). Keep the
/// result until they are copied. Background thread with OLE ([`ComThread::ole`]).
pub fn ask_for_files() -> Option<AskedFiles> {
    // SAFETY: plain call; OLE is initialized on this thread by the caller.
    let data = unsafe { OleGetClipboard() }.ok()?;
    let operation = AsyncOperation::start(&data);
    let ask = query(CF_HDROP.0, -1, TYMED_HGLOBAL);
    // SAFETY: `ask` lives for the call; the medium is released below.
    let got = unsafe { data.GetData(&raw const ask) };
    log::info!(
        "paste: files not there yet; asked their program for them ({}, {})",
        if operation.is_some() {
            "finishes later"
        } else {
            "at once"
        },
        if got.is_ok() { "listed" } else { "refused" }
    );
    if let Ok(mut medium) = got {
        // SAFETY: releases the medium GetData returned, once.
        unsafe { ReleaseStgMedium(&raw mut medium) };
    }
    Some(AskedFiles {
        _data: data,
        operation,
    })
}

/// The data object of the shell items `data` lists (`Shell IDList Array`), made in this process,
/// when it describes virtual files too; `None` otherwise.
///
/// Items copied in a zip folder in File Explorer are on the clipboard as their shell items and
/// as virtual files, but the clipboard's copy of that data object refuses `FileContents` for an
/// item (`DV_E_FORMATETC`): only the descriptor comes through, so pasting them wrote nothing.
/// The data object the items themselves give (`BHID_DataObject`, what a drag out of the zip
/// hands over) answers like a drop, finishing later included.
pub fn from_shell_items(data: &IDataObject) -> Option<IDataObject> {
    // SAFETY: plain call on a live data object; fails when it lists no shell items.
    let items: IShellItemArray = unsafe { SHCreateShellItemArrayFromDataObject(data) }.ok()?;
    // SAFETY: plain call on a live item array.
    let rebuilt: IDataObject = unsafe { items.BindToHandler(None, &BHID_DataObject) }
        .inspect_err(|e| log::debug!("clipboard: shell items give no data object: {e}"))
        .ok()?;
    read_descriptor(&rebuilt)
        .is_some_and(|described| !described.is_empty())
        .then_some(rebuilt)
}

/// One item of the descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Item {
    /// Index in `FileContents` (`lindex`).
    index: i32,
    /// The relative name, one safe name per folder level.
    parts: Vec<String>,
    is_dir: bool,
    size: Option<u64>,
    created: Option<SystemTime>,
    accessed: Option<SystemTime>,
    written: Option<SystemTime>,
}

/// An item's contents, ready for the worker.
enum Fetched {
    Bytes(Vec<u8>),
    Stream(AgileReference<IStream>),
    Storage(AgileReference<IStorage>),
    Failed(windows::core::Error),
}

/// An item's contents on the thread reading them.
enum Contents {
    Bytes(Vec<u8>),
    Stream(IStream),
    Storage(IStorage),
}

enum Source {
    /// Read during the drop, one per item (`None` for folders).
    Fetched(Vec<Option<Fetched>>),
    /// The source finishes later (`IDataObjectAsyncCapability`): read by the worker.
    Later {
        data: AgileReference<IDataObject>,
        operation: AsyncOperation,
    },
}

/// A drop of virtual files, read from its data object.
pub struct VirtualDrop {
    items: Vec<Item>,
    format: u16,
    source: Source,
    /// The thread that took it: the window's for a drop, the paste's own for a paste, which
    /// writes the files too.
    owner: u32,
    /// The source makes files on disk once the drop has returned, taken instead of `items`
    /// ([`makes_files_later`]).
    made_later: bool,
    /// The data object, to tell its source once the items landed ([`VirtualDrop::feedback`]).
    reply: Option<AgileReference<IDataObject>>,
}

/// What [`VirtualDrop::extract`] wrote.
#[derive(Debug, Default)]
pub struct Extraction {
    /// The top-level items written, in the order the source listed them.
    pub top: Vec<PathBuf>,
    /// Cancelled before every item was written.
    pub cancelled: bool,
    /// The first item that couldn't be written, if any.
    pub failed: Option<PlatformError>,
}

impl VirtualDrop {
    /// Reads the drop. Call on the thread that received it, while it is handled.
    pub fn take(data: &IDataObject) -> Result<Self, PlatformError> {
        let described = read_descriptor(data);
        let format = registered(w!("FileContents"));
        let owner = current_thread();
        let has_items = described.as_ref().is_some_and(|items| !items.is_empty());
        // Without it the source just isn't told how the drop went, as before.
        let reply = AgileReference::new(data)
            .inspect_err(|e| log::debug!("dropped data can't be told how the drop went: {e}"))
            .ok();
        if makes_files_later(data, has_items)
            && let Some(operation) = AsyncOperation::start(data)
        {
            log::info!("taking the files the source makes once asked (CF_HDROP)");
            return match AgileReference::new(data) {
                Ok(data) => Ok(Self {
                    items: Vec::new(),
                    format,
                    source: Source::Later { data, operation },
                    owner,
                    made_later: true,
                    reply,
                }),
                Err(e) => {
                    log::warn!("can't hand a dropped data object to a worker: {e}");
                    operation.end(E_FAIL, false);
                    Err(e.into())
                }
            };
        }
        let items = described.ok_or_else(nothing_offered)?;
        if items.is_empty() {
            return Err(nothing_offered());
        }
        if let Some(operation) = AsyncOperation::start(data) {
            match AgileReference::new(data) {
                Ok(data) => {
                    return Ok(Self {
                        items,
                        format,
                        source: Source::Later { data, operation },
                        owner,
                        made_later: false,
                        reply,
                    });
                }
                Err(e) => {
                    log::warn!("can't hand a dropped data object to a worker: {e}");
                    operation.end(E_FAIL, false);
                }
            }
        }
        let fetched = items
            .iter()
            .map(|item| {
                (!item.is_dir).then(|| match contents(data, format, item) {
                    Ok(Contents::Bytes(bytes)) => Fetched::Bytes(bytes),
                    Ok(Contents::Stream(s)) => {
                        AgileReference::new(&s).map_or_else(Fetched::Failed, Fetched::Stream)
                    }
                    Ok(Contents::Storage(s)) => {
                        AgileReference::new(&s).map_or_else(Fetched::Failed, Fetched::Storage)
                    }
                    Err(e) => Fetched::Failed(e),
                })
            })
            .collect();
        Ok(Self {
            items,
            format,
            source: Source::Fetched(fetched),
            owner,
            made_later: false,
            reply,
        })
    }

    /// What was read, for the log: how many items (folders among them), the bytes their
    /// descriptor gives, and how their contents come. Never a name.
    pub fn summary(&self) -> String {
        let folders = self.items.iter().filter(|item| item.is_dir).count();
        let known: u64 = self.items.iter().filter_map(|item| item.size).sum();
        let no_size = self
            .items
            .iter()
            .filter(|item| !item.is_dir && item.size.is_none())
            .count();
        let contents = match (&self.source, self.made_later) {
            (_, true) => "files the source makes once asked",
            (Source::Later { .. }, false) => "contents asked for later",
            (Source::Fetched(fetched), false) => {
                if fetched
                    .iter()
                    .flatten()
                    .any(|f| matches!(f, Fetched::Failed(_)))
                {
                    "contents asked for now, some refused"
                } else {
                    "contents asked for now"
                }
            }
        };
        format!(
            "{} items ({folders} folders, {known} bytes described, {no_size} files without a \
             size), {contents}",
            self.items.len()
        )
    }

    /// Takes what tells the source how the drop or paste went ([`Feedback`]); `None` once taken,
    /// or when the data object can't be reached from another thread.
    pub fn feedback(&mut self) -> Option<Feedback> {
        self.reply.take().map(Feedback)
    }

    /// The first top-level name and how many top-level items there are.
    pub fn subject(&self) -> Option<(String, usize)> {
        let mut tops: Vec<&str> = Vec::new();
        for item in &self.items {
            if let Some(top) = item.parts.first()
                && !tops.contains(&top.as_str())
            {
                tops.push(top);
            }
        }
        Some(((*tops.first()?).to_owned(), tops.len()))
    }

    /// Whether the items are written into `dest` itself, as File Explorer writes any, rather than
    /// to a folder of Arke's own first: when no file's size is described, `dest` takes new items
    /// and none of the names is taken there.
    ///
    /// The programs of copy cables and of keyboards shared by two computers describe a folder and
    /// a file only to see where a paste makes them, and bring the real files there themselves
    /// (#1705). Made in Arke's folder first, they brought the files there, and those went with it.
    pub fn goes_straight_in(&self, dest: &Path) -> bool {
        let mut files = self.items.iter().filter(|item| !item.is_dir).peekable();
        !self.made_later
            && files.peek().is_some()
            && files.all(|item| item.size.is_none())
            && self
                .items
                .iter()
                .filter_map(|item| item.parts.first())
                .all(|top| std::fs::symlink_metadata(dest.join(top)).is_err())
            && takes_new_items(dest)
    }

    /// [`Self::extract`] straight into the folder `dest`, for [`Self::goes_straight_in`]; File
    /// Explorer's windows are told of what was made.
    pub fn extract_into(self, dest: &Path, progress: &OpProgress) -> Extraction {
        let out = self.extract(dest, progress);
        let made: Vec<shell_notify::Change> = out
            .top
            .iter()
            .map(|path| shell_notify::Change::Created {
                path: path.clone(),
                is_dir: path.is_dir(),
            })
            .collect();
        shell_notify::tell(&made);
        out
    }

    /// Whether the worker asks the source for the contents (it said the drop may finish later).
    #[cfg(any(test, feature = "test-support"))]
    pub const fn reads_later(&self) -> bool {
        matches!(self.source, Source::Later { .. })
    }

    /// Writes the items into `stage`, an empty folder. Background thread, which must not have
    /// COM initialized as single-threaded ([`ComThread`] sets it up), unless it keeps the
    /// objects of a paste that lives there ([`ComThread::ole`]).
    pub fn extract(self, stage: &Path, progress: &OpProgress) -> Extraction {
        let Self {
            items,
            format,
            source,
            owner,
            made_later,
            reply: _,
        } = self;
        let known: u64 = items.iter().filter_map(|i| i.size).sum();
        let files = items.iter().filter(|i| !i.is_dir).count() as u64;
        progress.bytes_total.store(known, Ordering::Relaxed);
        progress.set_work_total(if known > 0 { known } else { files }, known > 0);
        let later = matches!(source, Source::Later { .. });
        let mut writer = Writer::new(stage, progress, known > 0);
        // A paste: the thread that read the clipboard writes its files too, and can call the
        // source itself where no other thread can (#1324). A drop's is the window's thread.
        let pasted = owner == current_thread();
        let link = match Link::start(items.clone(), format, source, pasted) {
            Ok(link) => link,
            Err(e) => {
                if let Some(item) = items.first() {
                    writer.fail(item, e.into());
                }
                return writer.out;
            }
        };
        match link.reached(&progress.cancel) {
            Ok(None) => writer.write_all(&link, &items, later, made_later),
            Ok(Some(source)) => {
                link.close(&progress.cancel);
                return extract_here(items, format, source, writer, later, made_later);
            }
            Err(Stop::Cancelled) => writer.out.cancelled = true,
            Err(Stop::Failed(e)) => {
                if let Some(item) = items.first() {
                    writer.fail(item, e);
                }
            }
        }
        link.close(&progress.cancel);
        writer.out
    }
}

/// [`VirtualDrop::extract`] of a pasted source that only answers this thread, the one that read
/// the clipboard (#1324): this thread calls the source, and the items are written on a thread of
/// their own, which Cancel ends while a call here waits on the source.
fn extract_here(
    items: Vec<Item>,
    format: u16,
    source: Source,
    mut writer: Writer<'_>,
    later: bool,
    made_later: bool,
) -> Extraction {
    let progress = writer.progress;
    let (link, serving) = match Link::here() {
        Ok(pair) => pair,
        Err(e) => {
            if let Some(item) = items.first() {
                writer.fail(item, e.into());
            }
            return writer.out;
        }
    };
    std::thread::scope(|scope| {
        let writing = std::thread::Builder::new()
            .name("virtual drop writer".into())
            .spawn_scoped(scope, {
                let items = &items;
                move || {
                    let _com = ComThread::init();
                    writer.write_all(&link, items, later, made_later);
                    link.close(&progress.cancel);
                    writer.out
                }
            });
        match writing {
            Ok(writing) => {
                serving.run(items.clone(), format, source);
                match writing.join() {
                    Ok(out) => out,
                    // Logged by the panic hook; the job's own catch reports it.
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
            Err(e) => Extraction {
                failed: items.first().map(|item| failure(item, e.into())),
                ..Extraction::default()
            },
        }
    })
}

/// Whether files and folders may be made in `folder`, found out without making any.
fn takes_new_items(folder: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .access_mode(FILE_ADD_FILE.0 | FILE_ADD_SUBDIRECTORY.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(folder)
        .is_ok()
}

/// The calling thread's id.
fn current_thread() -> u32 {
    // SAFETY: plain call.
    unsafe { GetCurrentThreadId() }
}

fn nothing_offered() -> PlatformError {
    PlatformError::VirtualNone
}

fn registered(name: PCWSTR) -> u16 {
    // SAFETY: registering a format name has no preconditions.
    unsafe { RegisterClipboardFormatW(name) as u16 }
}

const fn query(format: u16, index: i32, tymed: TYMED) -> FORMATETC {
    FORMATETC {
        cfFormat: format,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: index,
        tymed: tymed.0 as u32,
    }
}

/// The items `data` describes, wide names first; `None` without a descriptor.
fn read_descriptor(data: &IDataObject) -> Option<Vec<Item>> {
    for (name, wide) in [
        (w!("FileGroupDescriptorW"), true),
        (w!("FileGroupDescriptor"), false),
    ] {
        let format = registered(name);
        let ask = query(format, -1, TYMED_HGLOBAL);
        // SAFETY: `ask` lives for the call; the medium is released below.
        let Ok(mut medium) = (unsafe { data.GetData(&raw const ask) }) else {
            continue;
        };
        let bytes = if medium.tymed == TYMED_HGLOBAL.0 as u32 {
            // SAFETY: the medium holds an HGLOBAL, as its tymed says.
            let global = unsafe { medium.u.hGlobal };
            // SAFETY: a valid HGLOBAL, alive until the medium is released below.
            unsafe { global_bytes(global, None) }
        } else {
            None
        };
        // SAFETY: releases the medium GetData returned, once.
        unsafe { ReleaseStgMedium(&raw mut medium) };
        if let Some(bytes) = bytes {
            return Some(parse_descriptor(&bytes, wide));
        }
    }
    None
}

/// Copies an HGLOBAL's bytes (at most `limit`).
///
/// # Safety
/// `global` must be a valid HGLOBAL.
unsafe fn global_bytes(global: HGLOBAL, limit: Option<u64>) -> Option<Vec<u8>> {
    // SAFETY: the caller passes a valid HGLOBAL.
    let size = unsafe { GlobalSize(global) };
    // SAFETY: the caller passes a valid HGLOBAL; unlocked below.
    let ptr = unsafe { GlobalLock(global) };
    if ptr.is_null() {
        return (size == 0).then(Vec::new);
    }
    let len = limit.map_or(size, |l| size.min(usize::try_from(l).unwrap_or(usize::MAX)));
    // SAFETY: the block is locked and `size` bytes long, and `len` is at most `size`.
    let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) }.to_vec();
    // The last unlock reports itself as a failure (zero with NO_ERROR), and the bytes are copied
    // already: nothing to do either way.
    // SAFETY: pairs with the GlobalLock above.
    let _ = unsafe { GlobalUnlock(global) };
    Some(bytes)
}

/// The items of a `FILEGROUPDESCRIPTOR(W)`: a count, then that many descriptors.
fn parse_descriptor(bytes: &[u8], wide: bool) -> Vec<Item> {
    let Some(count) = bytes
        .get(..4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    else {
        return Vec::new();
    };
    let size = if wide {
        size_of::<FILEDESCRIPTORW>()
    } else {
        size_of::<FILEDESCRIPTORA>()
    };
    let mut items = Vec::new();
    for index in 0..count as usize {
        let Some(raw) = bytes.get(4 + index * size..4 + (index + 1) * size) else {
            break;
        };
        let item = if wide {
            // SAFETY: `raw` holds exactly one (unaligned) FILEDESCRIPTORW.
            let d = unsafe { raw.as_ptr().cast::<FILEDESCRIPTORW>().read_unaligned() };
            let name = d.cFileName;
            let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            let name = String::from_utf16_lossy(&name[..end]);
            describe(
                index,
                &name,
                d.dwFlags,
                d.dwFileAttributes,
                [d.ftCreationTime, d.ftLastAccessTime, d.ftLastWriteTime],
                d.nFileSizeHigh,
                d.nFileSizeLow,
            )
        } else {
            // SAFETY: `raw` holds exactly one (unaligned) FILEDESCRIPTORA.
            let d = unsafe { raw.as_ptr().cast::<FILEDESCRIPTORA>().read_unaligned() };
            let name: Vec<u8> = d
                .cFileName
                .iter()
                .map(|&c| c as u8)
                .take_while(|&c| c != 0)
                .collect();
            describe(
                index,
                &ansi(&name),
                d.dwFlags,
                d.dwFileAttributes,
                [d.ftCreationTime, d.ftLastAccessTime, d.ftLastWriteTime],
                d.nFileSizeHigh,
                d.nFileSizeLow,
            )
        };
        items.extend(item);
    }
    items
}

/// An item from the fields both descriptor layouts share; `times` are creation, last access and
/// last write.
fn describe(
    index: usize,
    name: &str,
    flags: u32,
    attributes: u32,
    times: [FILETIME; 3],
    size_high: u32,
    size_low: u32,
) -> Option<Item> {
    let [created, accessed, written] = times;
    let (created, accessed, written) = (&created, &accessed, &written);
    let has = |flag: windows::Win32::UI::Shell::FD_FLAGS| flags & flag.0 as u32 != 0;
    let parts = safe_parts(name);
    if parts.is_empty() {
        log::warn!("dropped item {index} has no usable name: {name:?}");
        return None;
    }
    let time = |set: bool, t: &FILETIME| set.then(|| system_time(t)).flatten();
    Some(Item {
        index: i32::try_from(index).ok()?,
        parts,
        is_dir: has(FD_ATTRIBUTES) && attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0,
        size: has(FD_FILESIZE).then(|| (u64::from(size_high) << 32) | u64::from(size_low)),
        created: time(has(FD_CREATETIME), created),
        accessed: time(has(FD_ACCESSTIME), accessed),
        written: time(has(FD_WRITESTIME), written),
    })
}

/// ANSI (the system code page) to a string.
fn ansi(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
    // SAFETY: `bytes` is a valid slice; without an output buffer the call only measures.
    let len = unsafe { MultiByteToWideChar(CP_ACP, flags, bytes, None) };
    let mut wide = vec![0u16; usize::try_from(len).unwrap_or(0)];
    // SAFETY: both buffers are valid slices; the call writes at most `wide.len()` units.
    let len = unsafe { MultiByteToWideChar(CP_ACP, flags, bytes, Some(&mut wide)) };
    wide.truncate(usize::try_from(len).unwrap_or(0));
    String::from_utf16_lossy(&wide)
}

fn system_time(t: &FILETIME) -> Option<SystemTime> {
    let ticks = (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    if ticks == 0 {
        return None;
    }
    arke_core::time::system_time_from_filetime(ticks)
}

/// A source's relative name as names that stay inside the target folder: split at `\` and `/`,
/// with `.` and `..` levels dropped, characters Windows doesn't allow in names replaced, trailing
/// dots and spaces trimmed, and device names (`con`, `nul.txt`) prefixed.
fn safe_parts(name: &str) -> Vec<String> {
    name.split(['\\', '/'])
        .filter(|part| !matches!(part.trim(), "" | "." | ".."))
        .map(|part| {
            let cleaned: String = part
                .chars()
                .map(|c| {
                    if c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                        '_'
                    } else {
                        c
                    }
                })
                .collect();
            let cleaned = cleaned.trim_end_matches(['.', ' ']).trim_start();
            if cleaned.is_empty() {
                return "_".to_owned();
            }
            let stem = cleaned
                .split('.')
                .next()
                .unwrap_or(cleaned)
                .to_ascii_uppercase();
            let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                || ((stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.len() == 4
                    && stem.as_bytes()[3].is_ascii_digit());
            if device {
                format!("_{cleaned}")
            } else {
                cleaned.to_owned()
            }
        })
        .collect()
}

/// Asks `data` for an item's contents, in any medium it offers.
fn contents(data: &IDataObject, format: u16, item: &Item) -> windows::core::Result<Contents> {
    let any = TYMED(TYMED_ISTREAM.0 | TYMED_HGLOBAL.0 | TYMED_ISTORAGE.0);
    let mut last = windows::core::Error::from(E_FAIL);
    // Some sources only answer a request for exactly the medium they have.
    for tymed in [any, TYMED_ISTREAM, TYMED_HGLOBAL, TYMED_ISTORAGE] {
        let ask = query(format, item.index, tymed);
        // SAFETY: `ask` lives for the call; the medium is released below.
        let mut medium = match unsafe { data.GetData(&raw const ask) } {
            Ok(medium) => medium,
            Err(e) => {
                last = e;
                continue;
            }
        };
        // Each union field is read only for the tymed the medium says it holds; the interfaces
        // are AddRef'd (cloned) before the medium is released.
        let got = match TYMED(medium.tymed.cast_signed()) {
            TYMED_HGLOBAL => {
                // SAFETY: the medium holds an HGLOBAL, as its tymed says.
                let global = unsafe { medium.u.hGlobal };
                // SAFETY: a valid HGLOBAL, alive until the medium is released below.
                unsafe { global_bytes(global, item.size) }.map(Contents::Bytes)
            }
            // SAFETY: the medium holds a stream, as its tymed says.
            TYMED_ISTREAM => unsafe { medium.u.pstm.as_ref() }
                .cloned()
                .map(Contents::Stream),
            // SAFETY: the medium holds a storage, as its tymed says.
            TYMED_ISTORAGE => unsafe { medium.u.pstg.as_ref() }
                .cloned()
                .map(Contents::Storage),
            _ => None,
        };
        // SAFETY: releases the medium GetData returned, once; nothing borrowed from it is left.
        unsafe { ReleaseStgMedium(&raw mut medium) };
        if let Some(got) = got {
            return Ok(got);
        }
    }
    Err(last)
}

/// Writes items into the stage folder and keeps the score.
struct Writer<'a> {
    stage: &'a Path,
    progress: &'a OpProgress,
    /// Progress counts bytes (the sizes are known), else files.
    by_bytes: bool,
    /// Folders made so far: the source's relative path and where it went.
    dirs: Vec<(Vec<String>, PathBuf)>,
    /// How much to read at a time, learned across the drop's items.
    chunk: std::cell::Cell<reader::ChunkSize>,
    /// Copy flags the volumes don't take.
    refused: Refused,
    out: Extraction,
}

/// Why writing stopped short.
enum Stop {
    Cancelled,
    Failed(PlatformError),
}

impl From<std::io::Error> for Stop {
    fn from(e: std::io::Error) -> Self {
        Self::Failed(e.into())
    }
}

impl From<windows::core::Error> for Stop {
    fn from(e: windows::core::Error) -> Self {
        Self::Failed(e.into())
    }
}

impl<'a> Writer<'a> {
    fn new(stage: &'a Path, progress: &'a OpProgress, by_bytes: bool) -> Self {
        Self {
            stage,
            progress,
            by_bytes,
            dirs: Vec::new(),
            chunk: std::cell::Cell::new(reader::ChunkSize::new()),
            refused: Refused::default(),
            out: Extraction::default(),
        }
    }

    /// Writes every item, with their contents from the source's thread, or copies the files the
    /// source makes once the drop has returned (`made_later`), then tells a source that finishes
    /// later how the drop went.
    fn write_all(&mut self, link: &Link, items: &[Item], later: bool, made_later: bool) {
        if made_later {
            self.copy_made(link);
        } else {
            for (n, item) in items.iter().enumerate() {
                if !self.write(link, n, item) {
                    break;
                }
            }
        }
        if later {
            let hr = if self.out.cancelled {
                E_ABORT
            } else if self.out.failed.is_none() {
                S_OK
            } else {
                E_FAIL
            };
            link.ask(Ask::End(hr, hr == S_OK));
        }
    }

    /// Writes item `n`, with its contents from the source's thread; `false` once cancelled. A
    /// failure is noted and the next item tried.
    fn write(&mut self, link: &Link, n: usize, item: &Item) -> bool {
        self.progress.wait_if_paused();
        if self.progress.cancel.load(Ordering::Relaxed) {
            self.out.cancelled = true;
            return false;
        }
        let result = if item.is_dir {
            self.dir(&item.parts).map(|_| ()).map_err(Stop::from)
        } else {
            self.file(link, n, item)
        };
        match result {
            Ok(()) => {
                self.progress.done.fetch_add(1, Ordering::Relaxed);
                if !self.by_bytes && !item.is_dir {
                    self.progress.add_work_done(1);
                }
                true
            }
            Err(Stop::Cancelled) => {
                self.out.cancelled = true;
                false
            }
            Err(Stop::Failed(e)) => {
                self.fail(item, e);
                true
            }
        }
    }

    fn fail(&mut self, item: &Item, error: PlatformError) {
        let failed = failure(item, error);
        if self.out.failed.is_none() {
            self.out.failed = Some(failed);
        }
    }

    /// Copies the files the source makes once the drop has returned ([`makes_files_later`]):
    /// asks the source's thread for them, which lasts as long as the making (a browser's
    /// download, whose size isn't known before), then copies each into the stage, counting
    /// bytes. A source that makes none, or fails to, handed nothing over; a file it made that
    /// can't be copied is named.
    fn copy_made(&mut self, link: &Link) {
        let listed = if link.ask(Ask::List) {
            link.answer(&self.progress.cancel)
        } else {
            Err(reader::gone())
        };
        let paths = match listed {
            Ok(Answer::Listed(Ok(paths))) if !paths.is_empty() => paths,
            Err(Stop::Cancelled) => {
                self.out.cancelled = true;
                return;
            }
            other => {
                let why = match other {
                    Ok(Answer::Listed(Err(e))) => e.to_string(),
                    Err(Stop::Failed(e)) => e.to_string(),
                    _ => "it listed none".to_owned(),
                };
                log::warn!("the source of dropped files didn't make them: {why}");
                self.out.failed = Some(PlatformError::VirtualNone);
                return;
            }
        };
        let known: u64 = paths.iter().map(PathBuf::as_path).map(bytes_in).sum();
        self.by_bytes = true;
        self.progress.bytes_total.store(known, Ordering::Relaxed);
        self.progress.set_work_total(known, true);
        for path in &paths {
            let Some(name) = path.file_name() else {
                continue;
            };
            let to = free_name(&self.stage.join(name));
            match self.copy_tree(path, &to) {
                Ok(()) => {
                    self.progress.done.fetch_add(1, Ordering::Relaxed);
                    self.out.top.push(to);
                }
                Err(stop) => {
                    remove_partial(&to);
                    match stop {
                        Stop::Cancelled => {
                            self.out.cancelled = true;
                            return;
                        }
                        Stop::Failed(error) => {
                            let name = name.to_string_lossy().into_owned();
                            log::warn!("can't take dropped {name}: {error}");
                            if self.out.failed.is_none() {
                                self.out.failed = Some(PlatformError::VirtualFailed {
                                    name,
                                    error: Box::new(error),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    /// Copies the file or folder `from` to `to`, a new name in the stage. Links inside a folder
    /// are left out: they could lead back up the tree.
    fn copy_tree(&self, from: &Path, to: &Path) -> Result<(), Stop> {
        self.check_cancel()?;
        if !from.is_dir() {
            return copy_file(from, to, self.progress, &self.refused);
        }
        std::fs::create_dir(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            if !entry.file_type()?.is_symlink() {
                self.copy_tree(&entry.path(), &to.join(entry.file_name()))?;
            }
        }
        Ok(())
    }

    /// The folder for a relative path, made (with its parents) if needed.
    fn dir(&mut self, parts: &[String]) -> std::io::Result<PathBuf> {
        let Some((last, parent)) = parts.split_last() else {
            return Ok(self.stage.to_path_buf());
        };
        if let Some((_, made)) = self.dirs.iter().find(|(p, _)| p.as_slice() == parts) {
            return Ok(made.clone());
        }
        let parent = self.dir(parent)?;
        // A file of the same name came first: the folder gets a numbered name.
        let path = free_name(&parent.join(last));
        std::fs::create_dir(&path)?;
        self.arrived(&parent, &path);
        self.dirs.push((parts.to_vec(), path.clone()));
        Ok(path)
    }

    fn arrived(&mut self, parent: &Path, path: &Path) {
        if parent == self.stage {
            self.out.top.push(path.to_path_buf());
        }
    }

    fn file(&mut self, link: &Link, n: usize, item: &Item) -> Result<(), Stop> {
        let opened = self.open(link, n)?;
        let (name, parent) = item.parts.split_last().ok_or_else(|| {
            Stop::Failed(std::io::Error::from(std::io::ErrorKind::InvalidInput).into())
        })?;
        let parent = self.dir(parent)?;
        // Two items of the same name (two attachments both called image001.png): numbered.
        let path = free_name(&parent.join(name));
        let written = match opened {
            Opened::Bytes(bytes) => self
                .write_bytes(&path, &bytes)
                .and_then(|()| all_there(bytes.len() as u64, item.size)),
            Opened::Stream => self.copy_stream(link, &path, item.size),
            Opened::Storage => self.save(link, &path),
        };
        if let Err(stop) = written {
            let _ = std::fs::remove_file(&path);
            return Err(stop);
        }
        set_times(&path, item);
        self.arrived(&parent, &path);
        Ok(())
    }

    /// Asks the source's thread for item `n`'s contents. Answers to reads of the item before
    /// that were still on their way are passed over.
    fn open(&self, link: &Link, n: usize) -> Result<Opened, Stop> {
        if !link.ask(Ask::Open(n)) {
            return Err(reader::gone());
        }
        loop {
            match link.answer(&self.progress.cancel)? {
                Answer::Opened(opened) => return opened.map_err(Stop::from),
                Answer::Read(_) | Answer::Saved(_) | Answer::Listed(_) => {}
            }
        }
    }

    fn write_bytes(&self, path: &Path, bytes: &[u8]) -> Result<(), Stop> {
        let mut file = std::fs::File::create_new(path)?;
        for chunk in bytes.chunks(CHUNK) {
            self.check_cancel()?;
            file.write_all(chunk)?;
            self.count(chunk.len());
        }
        file.flush()?;
        Ok(())
    }

    /// Copies the open stream into a new file, one read ahead of the writing ([`reader::AHEAD`]),
    /// in pieces sized by how fast the source answers ([`reader::ChunkSize`]).
    ///
    /// A read that gives nothing is the end. `S_FALSE` alone isn't: a remote control program's
    /// stream says it with every read, however much is left, and its files came out as long as
    /// the first one.
    fn copy_stream(&self, link: &Link, path: &Path, size: Option<u64>) -> Result<(), Stop> {
        let mut file = std::fs::File::create_new(path)?;
        let mut chunk = self.chunk.get().next_item();
        let mut spare: Vec<Vec<u8>> = Vec::with_capacity(reader::AHEAD);
        let (mut asked, mut on_the_way) = (0u64, 0usize);
        let mut written = 0u64;
        // The last read gave less than asked and said that was the end.
        let mut said_end = false;
        loop {
            self.check_cancel()?;
            // Past the size the descriptor gave, a read is only asked to see the end, as the
            // stream may be longer.
            while on_the_way < reader::AHEAD
                && (on_the_way == 0 || size.is_none_or(|size| asked < size))
            {
                let len = chunk.get();
                if !link.ask(Ask::Read(spare.pop().unwrap_or_default(), len)) {
                    return Err(reader::gone());
                }
                asked += len as u64;
                on_the_way += 1;
            }
            let Answer::Read(done) = link.answer(&self.progress.cancel)? else {
                return Err(reader::gone());
            };
            on_the_way -= 1;
            chunk.learn(done.asked, done.got, done.took);
            if done.pinned {
                chunk.pin();
            }
            self.chunk.set(chunk);
            if let Err(e) = done.hr.ok() {
                self.check_cancel()?;
                // Some streams fail a read past their end instead of giving nothing.
                let whole = size.map_or(said_end, |size| written > 0 && written >= size);
                if whole {
                    log::debug!("a dropped file's stream failed a read past its end: {e}");
                    break;
                }
                return Err(e.into());
            }
            let bytes = done.buffer.get(..done.got).unwrap_or_default();
            if bytes.is_empty() {
                break;
            }
            file.write_all(bytes)?;
            self.count(bytes.len());
            written += bytes.len() as u64;
            said_end = done.hr == S_FALSE && done.short();
            // The stream and the descriptor agree: no read more just to see the end.
            if said_end && size == Some(written) {
                break;
            }
            spare.push(done.buffer);
        }
        file.flush()?;
        all_there(written, size)
    }

    /// Has the source's thread save the open storage (an Outlook message) at `path`.
    fn save(&self, link: &Link, path: &Path) -> Result<(), Stop> {
        if !link.ask(Ask::Save(path.to_path_buf())) {
            return Err(reader::gone());
        }
        match link.answer(&self.progress.cancel)? {
            Answer::Saved(saved) => saved.map_err(Stop::from),
            Answer::Opened(_) | Answer::Read(_) | Answer::Listed(_) => Err(reader::gone()),
        }
    }

    /// Between two pieces of a file: waits while paused, then stops if cancelled.
    fn check_cancel(&self) -> Result<(), Stop> {
        self.progress.wait_if_paused();
        if self.progress.cancel.load(Ordering::Relaxed) {
            Err(Stop::Cancelled)
        } else {
            Ok(())
        }
    }

    fn count(&self, bytes: usize) {
        let bytes = bytes as u64;
        self.progress.bytes.fetch_add(bytes, Ordering::Relaxed);
        if self.by_bytes {
            self.progress.add_work_done(bytes);
        }
    }
}

/// Whether all of a file arrived: `written` bytes, of the `size` its descriptor gave. A longer
/// one is whole too, as not every source knows the size beforehand.
fn all_there(written: u64, size: Option<u64>) -> Result<(), Stop> {
    match size {
        Some(size) if written < size => Err(Stop::Failed(PlatformError::VirtualShort {
            got: written,
            size,
        })),
        _ => Ok(()),
    }
}

/// Logs why `item` couldn't be written, and gives the error that says so.
fn failure(item: &Item, error: PlatformError) -> PlatformError {
    let name = item.parts.join("\\");
    log::warn!("can't take dropped {name}: {error}");
    PlatformError::VirtualFailed {
        name,
        error: Box::new(error),
    }
}

/// Whether `data` lists files on disk (`CF_HDROP`) that it only makes once the drop has returned,
/// and puts them before the virtual files it describes (`described`): then the drop takes them,
/// as File Explorer does. Sources list their formats best first, and a drop takes the first it
/// can use (Microsoft's "Handling Shell Data Transfer Scenarios").
///
/// A browser offers a file a web page drags out (a mail's attachment) that way: it says it has the
/// file but hands it over only to a drop that told it it finishes later
/// (`IDataObjectAsyncCapability`), downloading it then; beside it, a link's shortcut comes as a
/// virtual file. A source that hands its files over now isn't asked here: those are dropped as
/// files.
fn makes_files_later(data: &IDataObject, described: bool) -> bool {
    let Ok(capability) = data.cast::<IDataObjectAsyncCapability>() else {
        return false;
    };
    // SAFETY: plain call on a live interface.
    let finishes_later = unsafe { capability.GetAsyncMode() };
    if !finishes_later.is_ok_and(BOOL::as_bool) {
        return false;
    }
    let ask = query(CF_HDROP.0, -1, TYMED_HGLOBAL);
    // SAFETY: `ask` lives for the call.
    if unsafe { data.QueryGetData(&raw const ask) } != S_OK {
        return false;
    }
    // SAFETY: `ask` lives for the call; the medium is released below.
    if let Ok(mut medium) = unsafe { data.GetData(&raw const ask) } {
        // SAFETY: releases the medium GetData returned, once.
        unsafe { ReleaseStgMedium(&raw mut medium) };
        return false;
    }
    !described || files_listed_first(data)
}

/// Whether `data` lists `CF_HDROP` before its descriptor of virtual files; `false` when it
/// doesn't list its formats.
fn files_listed_first(data: &IDataObject) -> bool {
    let descriptors = [
        registered(w!("FileGroupDescriptorW")),
        registered(w!("FileGroupDescriptor")),
    ];
    // SAFETY: plain call on a live data object.
    let Ok(list) = (unsafe { data.EnumFormatEtc(DATADIR_GET.0.cast_unsigned()) }) else {
        return false;
    };
    loop {
        let mut one = [FORMATETC::default()];
        let mut got = 0u32;
        // SAFETY: room for one format and its count.
        if unsafe { list.Next(&mut one, Some(&raw mut got)) } != S_OK || got == 0 {
            return false;
        }
        let [format] = one;
        if !format.ptd.is_null() {
            // SAFETY: the enumerator's copy of a target device is the caller's to free.
            unsafe { CoTaskMemFree(Some(format.ptd.cast_const().cast())) };
        }
        if format.cfFormat == CF_HDROP.0 {
            return true;
        }
        if descriptors.contains(&format.cfFormat) {
            return false;
        }
    }
}

/// The files `data` lists on disk (`CF_HDROP`), from a source that makes them once asked: the call
/// lasts as long as the making (a download after the drop, [`makes_files_later`]; an archive
/// manager extracting them during it).
pub fn listed_files(data: &IDataObject) -> windows::core::Result<Vec<PathBuf>> {
    let ask = query(CF_HDROP.0, -1, TYMED_HGLOBAL);
    // SAFETY: `ask` lives for the call; the medium is released below.
    let mut medium = unsafe { data.GetData(&raw const ask) }?;
    let paths = if medium.tymed == TYMED_HGLOBAL.0 as u32 {
        // SAFETY: the medium holds an HGLOBAL, as its tymed says.
        let global = unsafe { medium.u.hGlobal };
        crate::windows::fileops::clipboard::parse_hdrop(HDROP(global.0))
    } else {
        Vec::new()
    };
    // SAFETY: releases the medium GetData returned, once.
    unsafe { ReleaseStgMedium(&raw mut medium) };
    Ok(paths)
}

/// The bytes of a file, or of the files in a folder (links inside left out, as they are copied).
fn bytes_in(path: &Path) -> u64 {
    if !path.is_dir() {
        return std::fs::metadata(path).map_or(0, |meta| meta.len());
    }
    std::fs::read_dir(path).map_or(0, |entries| {
        entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| !kind.is_symlink()))
            .map(|entry| bytes_in(&entry.path()))
            .sum()
    })
}

/// Copies the file `from` to `to`, a new name, with `CopyFile2` as any copy: its alternate
/// streams go with it (the mark of the web a download carries), its bytes count as they go, and
/// Cancel stops it, `CopyFile2` removing what it wrote.
fn copy_file(from: &Path, to: &Path, progress: &OpProgress, refused: &Refused) -> Result<(), Stop> {
    let size = std::fs::metadata(from)?.len();
    let chunks = Chunks {
        progress,
        size,
        sent: Cell::new(0),
    };
    let copied = copy_one(
        &arke_core::path::verbatim(from),
        &arke_core::path::verbatim(to),
        size,
        false,
        &chunks,
        refused,
    );
    if copied.is_err() && progress.cancel.load(Ordering::Relaxed) {
        return Err(Stop::Cancelled);
    }
    copied?;
    // Small files report nothing as they go.
    let left = size.saturating_sub(chunks.sent.get());
    progress.bytes.fetch_add(left, Ordering::Relaxed);
    progress.add_work_done(left);
    Ok(())
}

/// Removes what a copy that stopped short left at `path`, a new name in the stage.
fn remove_partial(path: &Path) {
    // Ignored: gone already (`CopyFile2` removes its half-written copy), or else removed with the
    // stage.
    let _ = if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
}

/// `path`, or `name (2).ext`, `name (3).ext`… if it is taken.
fn free_name(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path.extension().map(|e| e.to_string_lossy());
    let parent = path.parent().unwrap_or(path);
    (2..=u32::MAX)
        .map(|n| match &ext {
            Some(ext) => parent.join(format!("{stem} ({n}).{ext}")),
            None => parent.join(format!("{stem} ({n})")),
        })
        .find(|p| !p.exists())
        .unwrap_or_else(|| path.to_path_buf())
}

/// An Outlook message (`.msg`) and the like: a compound file copied from the source's storage.
fn write_storage(path: &Path, source: &IStorage) -> windows::core::Result<()> {
    let wide = arke_core::wide(path);
    let mut created: *mut std::ffi::c_void = std::ptr::null_mut();
    // SAFETY: `wide` is a null-terminated path; `created` receives an IStorage, owned below.
    unsafe {
        StgCreateStorageEx(
            PCWSTR(wide.as_ptr()),
            STGM_CREATE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE,
            STGFMT_STORAGE,
            0,
            None,
            None,
            &IStorage::IID,
            &raw mut created,
        )
    }?;
    // SAFETY: the call succeeded, so `created` is an IStorage reference this now owns.
    let target = unsafe { IStorage::from_raw(created) };
    // SAFETY: both storages are live.
    unsafe { source.CopyTo(None, None, &target) }?;
    // SAFETY: the target is live; the copy is committed before it is released.
    unsafe { target.Commit(STGC_DEFAULT.0 as u32) }
}

/// The times the descriptor gave, where it gave them.
fn set_times(path: &Path, item: &Item) {
    use std::os::windows::fs::FileTimesExt as _;
    if item.created.is_none() && item.accessed.is_none() && item.written.is_none() {
        return;
    }
    let mut times = std::fs::FileTimes::new();
    if let Some(t) = item.created {
        times = times.set_created(t);
    }
    if let Some(t) = item.accessed {
        times = times.set_accessed(t);
    }
    if let Some(t) = item.written {
        times = times.set_modified(t);
    }
    let set = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|f| f.set_times(times));
    if let Err(e) = set {
        log::debug!("can't set the times of {}: {e}", path.display());
    }
}

/// A source's promise that the drop may finish after it returns, and the call that ends it.
struct AsyncOperation(Option<AgileReference<IDataObjectAsyncCapability>>);

impl AsyncOperation {
    /// Starts it when `data` supports finishing later.
    fn start(data: &IDataObject) -> Option<Self> {
        let capability = data.cast::<IDataObjectAsyncCapability>().ok()?;
        // SAFETY: plain call on a live interface.
        let async_mode = unsafe { capability.GetAsyncMode() };
        let async_mode = async_mode.is_ok_and(windows::core::BOOL::as_bool);
        // SAFETY: plain call on a live interface; the operation is ended below or in `finish`.
        let started = async_mode && unsafe { capability.StartOperation(None) }.is_ok();
        if !started {
            return None;
        }
        match AgileReference::new(&capability) {
            Ok(agile) => Some(Self(Some(agile))),
            Err(e) => {
                log::warn!("can't hand a drop operation to a worker: {e}");
                // SAFETY: ends the operation started above.
                let ended = unsafe { capability.EndOperation(E_FAIL, None, DROPEFFECT_NONE.0) };
                // The drop failed already; a source that doesn't take its end is worth a note.
                if let Err(e) = ended {
                    log::debug!("dropped data's source didn't take the end of the drop: {e}");
                }
                None
            }
        }
    }

    /// Tells the source the drop is over: copied (`ok`) or not.
    fn end(mut self, hr: HRESULT, ok: bool) {
        self.finish(hr, ok);
    }

    fn finish(&mut self, hr: HRESULT, ok: bool) {
        let Some(agile) = self.0.take() else {
            return;
        };
        let effect = if ok { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
        match agile.resolve() {
            Ok(capability) => {
                // SAFETY: ends the operation this started, once.
                let ended = unsafe { capability.EndOperation(hr, None, effect.0) };
                if let Err(e) = ended {
                    log::debug!("dropped data's source didn't take the end of the drop: {e}");
                }
            }
            Err(e) => log::warn!("can't end a drop operation: {e}"),
        }
    }
}

impl Drop for AsyncOperation {
    /// Never left open: a drop dropped unfinished ends as aborted.
    fn drop(&mut self) {
        self.finish(E_ABORT, false);
    }
}

/// What tells the source of dropped or pasted virtual files how it went, from
/// [`VirtualDrop::feedback`].
///
/// File Explorer tells the data object what its paste or drop did once the items are in the
/// folder (`Performed DropEffect`, `Logical Performed DropEffect`). A program that can only learn
/// that way that its files were taken may wait for it before it sends the rest over: a tool that
/// shares the clipboard between two computers put a stand-in folder on it, and a paste in Arke
/// left only that stand-in, while File Explorer's got the files (#1705).
pub struct Feedback(AgileReference<IDataObject>);

impl std::fmt::Debug for Feedback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Feedback")
    }
}

impl Feedback {
    /// Tells the source that its items were copied where they were going, as File Explorer does
    /// after a paste or drop of them. Never a move: Arke writes copies of virtual files, and a
    /// source told of a move could delete its originals. On the thread that took the drop or
    /// paste, or any thread for a source any thread can call; a source that takes no word is
    /// only noted.
    pub fn copied(self) {
        let data = match self.0.resolve() {
            Ok(data) => data,
            Err(e) => {
                log::info!("the source of the files can't be told they were copied: {e}");
                return;
            }
        };
        let told: Vec<&str> = [
            (w!("Performed DropEffect"), "performed"),
            (w!("Logical Performed DropEffect"), "logical"),
        ]
        .into_iter()
        .filter_map(
            |(name, short)| match tell_effect(&data, name, DROPEFFECT_COPY.0) {
                Ok(()) => Some(short),
                Err(e) => {
                    log::debug!("the source of the files didn't take {short}: {e}");
                    None
                }
            },
        )
        .collect();
        log::info!(
            "told the source of the files they were copied: {}",
            if told.is_empty() {
                "it takes no word".to_owned()
            } else {
                told.join(", ")
            }
        );
    }
}

/// Sets the drop effect `effect` on `data` as the format `name`, in global memory the data object
/// owns once it takes it.
fn tell_effect(data: &IDataObject, name: PCWSTR, effect: u32) -> Result<(), PlatformError> {
    let mut memory = Global::new(&effect.to_le_bytes())?;
    let Some(handle) = memory.handle() else {
        return Err(PlatformError::GlobalMemory);
    };
    let format = query(registered(name), -1, TYMED_HGLOBAL);
    let medium = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 {
            hGlobal: HGLOBAL(handle.0),
        },
        pUnkForRelease: std::mem::ManuallyDrop::new(None),
    };
    // SAFETY: both live for the call; with `fRelease` the data object frees the memory once it
    // took it, and `memory` frees it otherwise.
    unsafe { data.SetData(&raw const format, &raw const medium, true) }?;
    memory.release();
    Ok(())
}

/// How long the program files come from may keep a paste waiting before the log says so.
pub(crate) const SLOW_SOURCE: Duration = Duration::from_secs(5);

/// While held, Cancel interrupts the call this thread is making into the program that copied the
/// files (`CoCancelCall`), and the log says when that program keeps it waiting ([`SLOW_SOURCE`]).
///
/// For a paste's calls on its own thread before any file is written: reading the description of
/// the files and, for most sources, getting each file's contents ([`VirtualDrop::take`]). A source
/// that fetches them from another computer then may take as long as the transfer, and nothing
/// watched Cancel meanwhile (#1705). A call into the thread's own apartment can't be interrupted;
/// one into another process can. Dropped on the thread that made it.
pub struct CancelsCalls {
    stop: Option<flume::Sender<()>>,
    watcher: Option<std::thread::JoinHandle<()>>,
    /// Call cancellation was turned on here, and is turned off on drop.
    enabled: bool,
    /// Stays on the thread whose calls it cancels.
    _here: std::marker::PhantomData<*const ()>,
}

impl CancelsCalls {
    /// Watches `progress.cancel` for the calls this thread makes until dropped.
    pub fn on(progress: &Arc<OpProgress>) -> Self {
        let id = current_thread();
        let enabled = reader::enable_cancellation();
        let (stop, stopped) = flume::bounded::<()>(1);
        let progress = Arc::clone(progress);
        let watcher = std::thread::Builder::new()
            .name("source call watch".into())
            .spawn(move || watch_calls(id, &progress, &stopped))
            .inspect_err(|e| log::warn!("can't watch the calls to the files' program: {e}"))
            .ok();
        Self {
            stop: Some(stop),
            watcher,
            enabled,
            _here: std::marker::PhantomData,
        }
    }
}

/// Until `stopped` hangs up: cancels thread `id`'s call once `progress` is cancelled (again every
/// moment, as the next call may start), and says once when the wait grows long.
fn watch_calls(id: u32, progress: &OpProgress, stopped: &flume::Receiver<()>) {
    let started = Instant::now();
    let mut said = false;
    while let Err(flume::RecvTimeoutError::Timeout) =
        stopped.recv_timeout(Duration::from_millis(50))
    {
        if progress.cancel.load(Ordering::Relaxed) {
            reader::cancel_call(id);
        } else if !said && started.elapsed() >= SLOW_SOURCE {
            said = true;
            log::info!(
                "paste: the program the files come from hasn't answered in {SLOW_SOURCE:?}; \
                 waiting for it (Cancel stops it)"
            );
        }
    }
}

impl Drop for CancelsCalls {
    fn drop(&mut self) {
        // Hung up: the watcher ends at once.
        drop(self.stop.take());
        if let Some(watcher) = self.watcher.take() {
            // A panic was logged by the panic hook.
            let _ = watcher.join();
        }
        if self.enabled {
            // Ignored: the thread only makes calls that can't be cancelled again.
            // SAFETY: pairs with `enable_cancellation` in `on`, on this same thread (not Send).
            let _ = unsafe { CoDisableCallCancellation(None) };
        }
    }
}

/// COM for a worker thread, undone when dropped.
pub struct ComThread {
    initialized: bool,
    /// Set up with OLE (single-threaded), as the clipboard needs.
    ole: bool,
}

impl ComThread {
    /// Multithreaded.
    pub fn init() -> Self {
        // SAFETY: initializes COM on this thread; paired with CoUninitialize on drop.
        let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        Self {
            initialized,
            ole: false,
        }
    }

    /// With OLE, for reading the clipboard's data object. Single-threaded, so everything made
    /// from that object has to be used on this thread until this is dropped.
    pub fn ole() -> Self {
        // SAFETY: initializes OLE on this thread; paired with OleUninitialize on drop.
        let initialized = unsafe { OleInitialize(None) }.is_ok();
        Self {
            initialized,
            ole: true,
        }
    }
}

impl Drop for ComThread {
    fn drop(&mut self) {
        if self.initialized {
            if self.ole {
                // SAFETY: pairs with the successful OleInitialize in `ole`.
                unsafe { OleUninitialize() };
            } else {
                // SAFETY: pairs with the successful CoInitializeEx in `init`.
                unsafe { CoUninitialize() };
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[expect(
    clippy::unwrap_used,
    reason = "tests only: a fake source that can't be built stops the test"
)]
pub mod tests;
