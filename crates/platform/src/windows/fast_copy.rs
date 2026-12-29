// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Fast copy (on by default, can be turned off in settings).
//!
//! The Windows engine (`IFileOperation`) copies one file after another, and each one goes
//! through the shell, its change notifications and real-time antivirus: 10,000 small files in
//! 100 folders take it about 25 s. Here several files are copied at once, each with `CopyFile2`,
//! which keeps attributes, alternate data streams, timestamps and encryption (and clones blocks
//! instead of copying them on a Dev Drive or ReFS where Windows supports that). Threads that add
//! names to the same folder wait on each other, so the work is spread across folders: big files
//! first, each a job of its own, then the small ones taken from each folder in turn.
//!
//! Only what is plainly safe is copied here; every other top-level item goes to the Windows
//! engine afterwards, exactly as before (`perform_tracked` in `windows/fileops.rs` splits the copy and
//! merges failures and undo). An item is copied here when:
//!
//! - Source and destination are on local drive letters (fixed or removable; not subst, shell
//!   namespace or server paths), on solid-state drives, or on Windows (SMB) shares, by UNC path or
//!   mapped drive. Parallel writes to a disk with a seek penalty would be slower than the engine,
//!   so that is read from the drive (`IOCTL_STORAGE_QUERY_PROPERTY`, cached per volume) and an
//!   answer that can't be read counts as a hard disk; a share isn't asked (its disks are the
//!   server's). WSL has its own rules (below); WebDAV stays with the engine.
//! - The destination keeps alternate data streams (NTFS, ReFS), and encryption when the item holds
//!   encrypted files or folders. Where those would be lost Windows asks first, so that stays with it.
//! - Nothing in the destination has the item's name, and no earlier item of the same copy takes it.
//!   The whole copy is then new, and no conflict can come up anywhere inside it; Windows' conflict
//!   dialog stays as it is for everything else.
//! - The destination is neither the item nor inside it (compared with links resolved).
//! - The tree, listed first (which also gives the totals for progress), holds no links: no
//!   symlinks, junctions or any reparse point other than a cloud placeholder (OneDrive). A tree
//!   that can't be listed in full goes to the engine too.
//! - Everything taken fits in the free space of the destination drive, counting a cluster for
//!   every file and folder; otherwise the engine asks, as it does today.
//!
//! What the engine fails on for a path past `MAX_PATH` is the exception to the drive rules (#1905):
//! it can't copy or move those at all, so after it ran, `long_retry.rs` hands each such failure to
//! [`copy_too_long`], which copies it here to any drive, one file at a time as the engine would, by
//! the same steps below, so attributes, times and the rest come out as in any other copy made here.
//! Nothing is looked at beforehand, so a copy with no long path costs nothing more.
//!
//! How it copies, with `min(8, cores)` threads:
//!
//! 1. Folders are made level by level with `CreateDirectoryExW`, with the source folder as the
//!    template so its attributes and streams come along (`desktop.ini` customisations keep the
//!    folder's read-only or system attribute). A cloud folder is not used as a template, so that
//!    nothing of its placeholder can come along: it gets a plain folder with its attributes. So does
//!    a folder with extended attributes on a destination that keeps none (#2228): the template
//!    brings them, the ones Windows puts there itself for its app control too, and the server
//!    refuses the whole folder for them. One with alternate data streams of its own goes to the
//!    engine instead, so that those aren't lost ([`create_folder`]).
//! 2. Files are copied with `CopyFile2`, which fails rather than replaces
//!    (`COPY_FILE_FAIL_IF_EXISTS`) and goes past the cache for very large files
//!    (`COPY_FILE_NO_BUFFERING`). Where a drive refuses that, the file is copied again without it
//!    ([`copy_one`]).
//! 3. Each folder gets its source's modified time back: adding its contents changed it.
//!
//! Items in a WSL distro (`\\wsl$\...`, `\\wsl.localhost\...`) going to a local drive are copied
//! here whether fast copy is on or not (#594), to a solid-state drive or not: the engine can't
//! copy them. A Linux symlink, socket or FIFO leaves it a 0-byte file it then retries under a new
//! name ("a - Copy (2)", and so on) without end, and a name with a trailing dot or space reads as
//! missing to it, so that file is left out without a word. Here the names are kept (`\\?\`
//! paths), and the Linux special files, which Windows can't read, are reported as failed while
//! everything else is copied.
//!
//! A copy with an end on a share runs at most [`NETWORK_THREADS`] files at once, and asks for SMB
//! compression (`COPY_FILE_REQUEST_COMPRESSED_TRAFFIC`, Windows 11 22H2 and later only) for each
//! file not already compressed (by its extension). The engine never asks for it, so to a share
//! that doesn't compress on its own, 1 GB of text took it about 40 s where this takes under 1;
//! files that don't compress took the same time either way (measured to the ARM test machine,
//! 12-11). A server that doesn't do SMB compression (Samba may not) ignores the request.
//! A network error fails the file and is reported with the others at the end, where the engine
//! would have asked to retry; "access denied" still goes to the engine, as for local copies.
//!
//! Progress counts files and folders done (`done`, as the engine counts items) and work done out
//! of a total: the bytes plus a fixed share per item, so a copy of many small files still moves
//! steadily. Big files report their bytes as they go. Cancel stops before the next file and in the
//! middle of a big one, whose half-written copy `CopyFile2` removes; what is copied stays, as with
//! Windows. Pause holds at the same places: no file starts, and a big one under way waits between
//! two chunks with its files open, until resumed. A file that fails is reported with the others at
//! the end while the rest go on. One that
//! is refused with "access denied" ([`Denied`]) is tried once more by the engine before that is
//! reported (`perform.rs`): security software on managed PCs can refuse `CopyFile2` and let the
//! engine through (#993). So is one refused for extended attributes the destination doesn't keep,
//! which the engine leaves behind (#2228). Undo removes the top-level copies, like the engine's undo.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use parking_lot::Mutex;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Storage::FileSystem::{
    COPY_FILE_FAIL_IF_EXISTS, COPY_FILE_NO_BUFFERING, COPY_FILE_REQUEST_COMPRESSED_TRAFFIC,
    COPYFILE_FLAGS, COPYFILE2_CALLBACK_CHUNK_FINISHED, COPYFILE2_EXTENDED_PARAMETERS,
    COPYFILE2_MESSAGE, COPYFILE2_MESSAGE_ACTION, COPYFILE2_PROGRESS_CANCEL,
    COPYFILE2_PROGRESS_CONTINUE, CopyFile2, CreateDirectoryExW, CreateDirectoryW, CreateFileW,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic,
    FindExSearchNameMatch, FindFirstFileExW, FindFirstStreamW, FindNextFileW, FindNextStreamW,
    FindStreamInfoStandard, GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationW,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, OPEN_EXISTING, SetFileAttributesW,
    SetFileTime, WIN32_FIND_DATAW, WIN32_FIND_STREAM_DATA,
};
use windows::core::{HSTRING, Owned};

use crate::types::{ItemFailure, OpProgress, Undo};
use crate::windows::stuck_io::IoThreads;

/// The setting, mirrored for the file operation threads.
static ENABLED: AtomicBool = AtomicBool::new(false);

/// Follows the "fast copy" setting: whether copies and moves take Arke's own fast path.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Most threads copying at once. Past this they mostly wait on the drive and on antivirus.
const MAX_THREADS: usize = 8;
/// Most threads copying at once when an end is on the network: four took 2,000 small files to a
/// share in 14 s against the engine's 72 to 76 (one at a time: 55), and a server that may be a
/// small NAS isn't asked for more (measured to the ARM test machine, 12-11).
const NETWORK_THREADS: usize = 4;
/// Extensions of files already compressed, which SMB compression would only spend time on.
const PACKED_EXTENSIONS: [&str; 47] = [
    "7z", "aac", "apk", "avi", "avif", "br", "bz2", "cab", "docx", "epub", "flac", "gif", "gz",
    "heic", "heif", "jar", "jpeg", "jpg", "jxl", "lz4", "lzma", "m4a", "m4v", "mkv", "mov", "mp3",
    "mp4", "msi", "odp", "ods", "odt", "ogg", "opus", "pdf", "png", "pptx", "rar", "tgz", "webm",
    "webp", "whl", "wma", "wmv", "xlsx", "xz", "zip", "zst",
];
/// Files from this size on are jobs of their own, started first, and report progress as they go.
const BIG_FILE: u64 = 1 << 20;
/// Files from this size on are copied past the cache (`COPY_FILE_NO_BUFFERING`), so one huge file
/// doesn't push everything else out of memory.
const UNBUFFERED_FILE: u64 = 256 << 20;
/// Work a file or folder counts for besides its bytes, about what creating one costs, so progress
/// through many small files is steady.
const ITEM_WORK: u64 = 64 << 10;
/// Space a file or folder takes at least (a cluster), for the free space check.
const ITEM_SPACE: u64 = 4 << 10;

const ATTR_DIRECTORY: u32 = 0x10;
const ATTR_REPARSE_POINT: u32 = 0x400;
const ATTR_ENCRYPTED: u32 = 0x4000;
/// What a plain folder made for a cloud folder keeps: read-only, hidden, system, archive and not
/// content indexed.
const ATTR_KEPT: u32 = 0x1 | 0x2 | 0x4 | 0x20 | 0x2000;
/// `IO_REPARSE_TAG_CLOUD`; `IO_REPARSE_TAG_CLOUD_1` to `_F` differ in the bits of the mask.
const TAG_CLOUD: u32 = 0x9000_001A;
const TAG_CLOUD_MASK: u32 = 0x0000_F000;
/// What WSL shows a Linux symlink, socket, FIFO, character and block device as
/// (`IO_REPARSE_TAG_LX_SYMLINK`, `_AF_UNIX`, `_LX_FIFO`, `_LX_CHR`, `_LX_BLK`).
const TAGS_LINUX: [u32; 5] = [
    0xA000_001D,
    0x8000_0023,
    0x8000_0024,
    0x8000_0025,
    0x8000_0026,
];
/// `GetVolumeInformationW` file system flags (WinNT.h).
const FILE_SUPPORTS_ENCRYPTION: u32 = 0x0002_0000;
const FILE_NAMED_STREAMS: u32 = 0x0004_0000;
/// `GetDriveTypeW` results (WinBase.h).
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
/// First Windows build whose `CopyFile2` takes [`COPY_FILE_REQUEST_COMPRESSED_TRAFFIC`]
/// (Windows 11 22H2).
const COMPRESSION_MIN_BUILD: u32 = 22621;

/// What [`copy`] did.
#[derive(Debug, Default)]
pub(crate) struct Copied {
    /// Top-level copies made, with the index of their source, in the order of the sources.
    pub(crate) made: Vec<(usize, PathBuf)>,
    /// Sources left to the Windows engine, with their index, in order.
    pub(crate) rest: Vec<(usize, PathBuf)>,
    /// Files and folders that could not be copied.
    pub(crate) failed: Vec<ItemFailure>,
    /// Files and folders refused in a way the engine may get past, for it to try.
    pub(crate) denied: Vec<Denied>,
    /// Cancel was pressed: nothing is left to the engine.
    pub(crate) cancelled: bool,
}

/// A file or folder Windows refused to copy here with "access denied", or for extended attributes
/// its destination doesn't keep. Nothing is at its target, and for a folder nothing in it was
/// tried, so the engine can copy it whole.
#[derive(Debug)]
pub(crate) struct Denied {
    /// Its index among the sources when it is one of them, `None` when it is inside one.
    pub(crate) index: Option<usize>,
    /// It and the folder it goes into, as the caller names them.
    pub(crate) source: PathBuf,
    pub(crate) folder: PathBuf,
    /// What to report if the engine isn't asked.
    pub(crate) failure: ItemFailure,
    /// The copied folder it goes into (`\\?\`) and the modified time that folder keeps, when it is
    /// inside a source.
    dated: Option<(PathBuf, u64)>,
}

/// Copies what it can of `sources` into the folder `dest` (see the module docs); the rest is
/// returned for the engine. Background thread.
pub(crate) fn copy(sources: &[PathBuf], dest: &Path, progress: &OpProgress) -> Copied {
    copy_with(sources, dest, progress, true, enabled())
}

/// Whether this copy is Arke's to try, with fast copy `on` or off: any copy with it on, and with
/// it off one with items from WSL, which the engine can't copy (see the module docs).
pub(crate) fn takes(sources: &[PathBuf], on: bool) -> bool {
    on || sources.iter().any(|source| from_wsl(source))
}

/// Whether `path` is in a WSL distro: `\\wsl$\...` or `\\wsl.localhost\...`, `\\?\UNC\` or not.
/// Path text only.
pub(crate) fn from_wsl(path: &Path) -> bool {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    match prefix.kind() {
        Prefix::UNC(server, _) | Prefix::VerbatimUNC(server, _) => {
            server.eq_ignore_ascii_case("wsl$") || server.eq_ignore_ascii_case("wsl.localhost")
        }
        _ => false,
    }
}

/// [`copy`]; `ssd_only: false` takes drives with a seek penalty too (tests, which may run on any
/// disk). `local`: items on local drives are taken too (fast copy is on); items from WSL always
/// are.
pub(crate) fn copy_with(
    sources: &[PathBuf],
    dest: &Path,
    progress: &OpProgress,
    ssd_only: bool,
    local: bool,
) -> Copied {
    // A cancel cuts short the I/O a thread is stuck in (`stuck_io.rs`): listing the tree on this
    // one, copying on the workers.
    let io = IoThreads::default();
    crate::windows::stuck_io::watch(&progress.cancel, &io, || {
        let _entered = io.enter();
        copy_watched(sources, dest, progress, ssd_only, local, &io)
    })
}

/// [`copy_with`], with the threads doing its I/O counted in `io`.
fn copy_watched(
    sources: &[PathBuf],
    dest: &Path,
    progress: &OpProgress,
    ssd_only: bool,
    local: bool,
    io: &IoThreads,
) -> Copied {
    let mut out = Copied::default();
    let everything = || sources.iter().cloned().enumerate().collect::<Vec<_>>();
    if progress.cancel.load(Ordering::Relaxed) {
        out.cancelled = true;
        return out;
    }
    let wsl = sources.iter().any(|source| from_wsl(source));
    if !local && !wsl {
        out.rest = everything();
        return out;
    }
    let mut volumes = Volumes::new(ssd_only);
    // From WSL the destination may be any local drive: the engine can't copy those items at
    // all, so a hard disk is no reason to leave them to it.
    let target = if wsl && ssd_only {
        Target::find(dest, &mut Volumes::new(false))
    } else {
        Target::find(dest, &mut volumes)
    };
    let Some(target) = target else {
        log::info!(
            "fast copy: the destination isn't an SSD or a share that keeps streams; left to Windows"
        );
        out.rest = everything();
        return out;
    };
    copy_to(sources, dest, progress, (target, volumes), local, false, io)
}

/// Copies `sources`, items the Windows engine failed on because their path is past `MAX_PATH`
/// (#1905), into the folder `dest`, here: to any local drive or share, a hard disk or a file system
/// without streams too, one file at a time like the engine. What it can't take (a link in the
/// tree, a name that is taken) is left in [`Copied::rest`]. Nothing is listed or looked at unless
/// the engine failed first. Background thread.
pub(crate) fn copy_too_long(sources: &[PathBuf], dest: &Path, progress: &OpProgress) -> Copied {
    let io = IoThreads::default();
    crate::windows::stuck_io::watch(&progress.cancel, &io, || {
        let _entered = io.enter();
        match Target::find_long(dest) {
            Some(target) => copy_to(
                sources,
                dest,
                progress,
                (target, Volumes::new(false)),
                true,
                true,
                &io,
            ),
            None => Copied {
                rest: sources.iter().cloned().enumerate().collect(),
                ..Copied::default()
            },
        }
    })
}

/// Whether files keep their alternate data streams in the folder `dest`; `false` when that can't be
/// told.
pub(crate) fn keeps_streams(dest: &Path) -> bool {
    Target::find_with(dest, &mut Volumes::new(false), true).is_some()
}

/// Whether the file at `path` (a `\\?\` path), or anything in the folder there, has alternate data
/// streams that would be missed: the mark of the web isn't, which File Explorer drops without a
/// word too. `true` when that can't be read. Looks at every item.
pub(crate) fn holds_streams(path: &Path, cancel: &AtomicBool) -> bool {
    let missed = |path: &Path| {
        !named_streams(path).is_ok_and(|names| {
            names
                .iter()
                .all(|name| name.eq_ignore_ascii_case("Zone.Identifier"))
        })
    };
    let Some(entry) = find_one(path) else {
        return true;
    };
    if missed(path) {
        return true;
    }
    let mut folders = Vec::new();
    if entry.is_dir() && !entry.is_link() {
        folders.push(path.to_path_buf());
    }
    while let Some(folder) = folders.pop() {
        if cancel.load(Ordering::Relaxed) {
            return true;
        }
        let Ok(entries) = list(&folder) else {
            return true;
        };
        for entry in entries.iter().filter(|entry| !entry.is_link()) {
            let path = folder.join(&entry.name);
            if missed(&path) {
                return true;
            }
            if entry.is_dir() {
                folders.push(path);
            }
        }
    }
    false
}

/// [`copy_watched`] once the destination `target` is known (with the `volumes` looked up so far).
/// `one_at_a_time`: a single thread, for a drive that doesn't take parallel writes.
fn copy_to(
    sources: &[PathBuf],
    dest: &Path,
    progress: &OpProgress,
    (target, volumes): (Target, Volumes),
    local: bool,
    one_at_a_time: bool,
    io: &IoThreads,
) -> Copied {
    let mut out = Copied::default();
    let everything = || sources.iter().cloned().enumerate().collect::<Vec<_>>();
    let mut admit = Admit {
        volumes,
        local,
        parents: HashMap::new(),
        names: HashSet::new(),
    };
    let mut plan = Plan {
        compress: wants_compression(dest, sources),
        ..Plan::default()
    };
    for (index, source) in sources.iter().enumerate() {
        if progress.cancel.load(Ordering::Relaxed) {
            out.cancelled = true;
            return out;
        }
        let walked = match admit.item(source, &target) {
            Some((real, entry)) => {
                let wsl = from_wsl(source);
                plan.add(index, real, dest, &target, entry, wsl, &progress.cancel)
            }
            None => Walk::Engine,
        };
        match walked {
            Walk::Taken => {}
            Walk::Engine => out.rest.push((index, source.clone())),
            Walk::Cancelled => {
                out.cancelled = true;
                return out;
            }
        }
    }
    if plan.items.is_empty() && plan.linux.is_empty() {
        log::info!(
            "fast copy: none of {} items taken; left to Windows",
            out.rest.len()
        );
        return out;
    }
    if plan.space() > target.free && one_at_a_time {
        // The engine has failed on these already: nobody else asks, so this is the answer.
        out.failed.extend(plan.items.iter().map(|item| {
            ItemFailure::new(
                sources[item.index].clone(),
                arke_core::failure::FailReason::DiskFull,
                String::new(),
            )
        }));
        return out;
    }
    if plan.space() > target.free {
        log::info!("fast copy: not enough free space; left to Windows, which asks");
        out.rest = everything();
        return out;
    }
    // The same total the engine path gets from its own count (`file_op_tracked` in platform/windows.rs), only
    // sooner; with items left to the engine that count covers them too, so it stays.
    if out.rest.is_empty() {
        progress.bytes_total.store(plan.bytes, Ordering::Relaxed);
    }
    let started = std::time::Instant::now();
    let network = on_share(dest) || sources.iter().any(|source| on_share(source));
    let count = if one_at_a_time {
        1
    } else {
        threads_for(network, threads())
    };
    let (mut failed, denied) = plan.run(progress, count, sources, io);
    failed.extend(plan.linux.iter().map(|path| linux_special_failure(path)));
    progress.log.ran("fast copy");
    log::info!(
        "fast copy: {} items, {} files, {} folders in {:?}; {} failed, {} refused, {} to Windows",
        plan.items.len(),
        plan.files.len(),
        plan.folders.len(),
        started.elapsed(),
        failed.len(),
        denied.len(),
        out.rest.len()
    );
    crate::windows::fileops::explain(&mut failed);
    let made: Vec<&Item> = plan
        .items
        .iter()
        .filter(|item| item.made.load(Ordering::Relaxed))
        .collect();
    notify(&made);
    out.made = made
        .iter()
        .map(|item| (item.index, item.shown.clone()))
        .collect();
    out.failed = failed;
    out.denied = denied;
    out.cancelled = progress.cancel.load(Ordering::Relaxed);
    out
}

/// Undo for a copy split between this engine and Windows': the top-level copies in the order of
/// their sources (verify after copy pairs copies with sources by that order), then whatever else
/// Windows reported creating. A copy only creates, so Windows' undo of it is a list to remove.
pub(crate) fn merged_undo(fast: &Copied, dest: &Path, engine: Option<Undo>) -> Option<Undo> {
    let folder = arke_core::path::key;
    let dest = folder(&long(dest));
    let engine = match engine {
        Some(Undo::Remove(paths)) => paths,
        Some(other @ Undo::PutBack(_)) if fast.made.is_empty() => return Some(other),
        _ => Vec::new(),
    };
    let (top, inside): (Vec<PathBuf>, Vec<PathBuf>) = engine.into_iter().partition(|p| {
        p.parent()
            .is_some_and(|parent| folder(&long(parent)) == dest)
    });
    let mut order: Vec<(usize, Option<&PathBuf>)> = fast
        .made
        .iter()
        .map(|(index, copy)| (*index, Some(copy)))
        .chain(fast.rest.iter().map(|(index, _)| (*index, None)))
        .collect();
    order.sort_by_key(|(index, _)| *index);
    let mut top = top.into_iter();
    let mut out = Vec::new();
    for (_, copy) in order {
        match copy {
            Some(copy) => out.push(copy.clone()),
            None => out.extend(top.next()),
        }
    }
    out.extend(top);
    out.extend(inside);
    (!out.is_empty()).then_some(Undo::Remove(out))
}

impl Copied {
    /// Gives the copied folders the engine added items to their modified times back.
    pub(crate) fn date_again(&self) {
        let folders: HashSet<&(PathBuf, u64)> = self
            .denied
            .iter()
            .filter_map(|d| d.dated.as_ref())
            .collect();
        for (folder, written) in folders {
            if let Err(err) = stamp(folder, *written) {
                log::debug!("fast copy: {} keeps its new time: {err}", folder.display());
            }
        }
    }

    /// Takes over the copies the engine made of [`Self::denied`] (`created`, as it recorded them):
    /// those of sources count as made here, in their place among the others, and what is inside a
    /// copy goes with it. Anything else it made is returned.
    pub(crate) fn adopt(&mut self, created: Vec<PathBuf>) -> Vec<PathBuf> {
        let key = arke_core::path::key;
        let keys: HashSet<String> = created.iter().map(|path| key(&long(path))).collect();
        for item in &self.denied {
            if let (Some(index), Some(name)) = (item.index, item.source.file_name()) {
                let copy = item.folder.join(name);
                if keys.contains(&key(&long(&copy))) {
                    self.made.push((index, copy));
                }
            }
        }
        self.made.sort_by_key(|(index, _)| *index);
        let made: HashSet<String> = self.made.iter().map(|(_, copy)| key(&long(copy))).collect();
        created
            .into_iter()
            .filter(|path| !long(path).ancestors().any(|up| made.contains(&key(up))))
            .collect()
    }
}

/// `path` with 8.3 names (`RUNNER~1`) written out: Windows' engine reports what it made that way,
/// whatever the destination was given as. Only a path that may hold one is looked up.
pub(crate) fn long(path: &Path) -> std::borrow::Cow<'_, Path> {
    if path.to_string_lossy().contains('~') {
        crate::windows::fileops::long_form(path).into()
    } else {
        path.into()
    }
}

// ───────────────────────── Checks ─────────────────────────

/// A volume files may be copied to or from in parallel.
#[derive(Clone)]
struct Volume {
    /// Where it is mounted, `X:\` (or a folder it is mounted in).
    root: PathBuf,
    /// File system flags (`FILE_NAMED_STREAMS`, ...).
    flags: u32,
}

/// Volumes looked up during one copy, by where they are mounted.
struct Volumes {
    ssd_only: bool,
    known: HashMap<PathBuf, Option<Volume>>,
}

impl Volumes {
    /// None known yet; `ssd_only`: drives with a seek penalty are left out.
    fn new(ssd_only: bool) -> Self {
        Self {
            ssd_only,
            known: HashMap::new(),
        }
    }

    /// The volume holding `real` (a path with links resolved), if it is local and fast to write to
    /// in parallel.
    fn usable(&mut self, real: &Path) -> Option<Volume> {
        let root = volume_root(real)?;
        let ssd_only = self.ssd_only;
        self.known
            .entry(root)
            .or_insert_with_key(|root| read_volume(root, ssd_only))
            .clone()
    }
}

/// The destination folder, when copies may go there.
struct Target {
    /// `\\?\` and with links resolved: what sources are checked against.
    real: PathBuf,
    /// The file system keeps encrypted (EFS) files encrypted.
    encrypts: bool,
    /// Free bytes for this user.
    free: u64,
}

impl Target {
    fn find(dest: &Path, volumes: &mut Volumes) -> Option<Self> {
        Self::find_with(dest, volumes, true)
    }

    /// The destination for what the engine can't copy at all, paths past `MAX_PATH` (#1905): any
    /// local drive or share, a hard disk, and a file system that keeps no alternate data streams
    /// too (a file's streams are left behind there, as the engine leaves them once it was told to
    /// go on).
    fn find_long(dest: &Path) -> Option<Self> {
        Self::find_with(dest, &mut Volumes::new(false), false)
    }

    /// `streams`: the destination must keep alternate data streams.
    fn find_with(dest: &Path, volumes: &mut Volumes, streams: bool) -> Option<Self> {
        let real = if local_letter(dest) {
            real_path(dest)?
        } else if on_share(dest) {
            real_share_path(dest)?
        } else {
            return None;
        };
        if !std::fs::metadata(&real).is_ok_and(|m| m.is_dir()) {
            return None;
        }
        let volume = volumes.usable(&real)?;
        if streams && volume.flags & FILE_NAMED_STREAMS == 0 {
            return None;
        }
        let root = HSTRING::from(volume.root.as_os_str());
        let mut free = 0u64;
        // SAFETY: root is NUL-terminated; the out pointer is valid for the call.
        unsafe { GetDiskFreeSpaceExW(&root, Some(&raw mut free), None, None) }.ok()?;
        Some(Self {
            real,
            encrypts: volume.flags & FILE_SUPPORTS_ENCRYPTION != 0,
            free,
        })
    }
}

/// Decides, item by item, which sources are copied here.
struct Admit {
    volumes: Volumes,
    /// Items on local drives may be copied here (fast copy is on); items from WSL always may.
    local: bool,
    /// Source folders seen, with their real path when items in them may be copied here. Most
    /// copies take many items from one folder.
    parents: HashMap<PathBuf, Option<PathBuf>>,
    /// Names already taken in the destination by this copy, lowercased.
    names: HashSet<String>,
}

impl Admit {
    /// `source` with links in its path resolved, and its entry, when it may be copied here.
    fn item(&mut self, source: &Path, target: &Target) -> Option<(PathBuf, Entry)> {
        let wsl = from_wsl(source);
        if !wsl && !self.local {
            return None;
        }
        let name = source.file_name()?;
        // A second item of the same name would land on the first one's copy: Windows asks.
        if !self.names.insert(name.to_string_lossy().to_lowercase()) {
            return None;
        }
        if !absent(&target.real.join(name)) {
            return None;
        }
        let real = self.real_folder(source.parent()?)?.join(name);
        if arke_core::path::is_within(&target.real, &real) {
            return None;
        }
        let entry = find_one(&real)?;
        // Given by its short (8.3) name: the copy takes the real one, which must be free too.
        if !entry.name.eq_ignore_ascii_case(name)
            && (!self
                .names
                .insert(entry.name.to_string_lossy().to_lowercase())
                || !absent(&target.real.join(&entry.name)))
        {
            return None;
        }
        let encryption_kept = target.encrypts || !entry.encrypted();
        // A Linux special file is taken to be reported (see `Plan::add`): the engine never
        // finishes one.
        let kind_kept = !entry.is_link() || (wsl && entry.is_linux_special());
        (kind_kept && encryption_kept).then_some((real, entry))
    }

    fn real_folder(&mut self, folder: &Path) -> Option<PathBuf> {
        if let Some(known) = self.parents.get(folder) {
            return known.clone();
        }
        // A WSL folder as given, `\\?\UNC\`: Windows can't follow a Linux symlink, so a path it
        // can list has none to resolve.
        let real = if from_wsl(folder) {
            Some(arke_core::path::verbatim(folder))
        } else if local_letter(folder) {
            real_path(folder).filter(|real| self.volumes.usable(real).is_some())
        } else if on_share(folder) {
            real_share_path(folder).filter(|real| self.volumes.usable(real).is_some())
        } else {
            None
        };
        self.parents.insert(folder.to_path_buf(), real.clone());
        real
    }
}

/// Nothing is at `path`, not even a dangling link.
pub(crate) fn absent(path: &Path) -> bool {
    matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// `path` with every link resolved, `\\?\X:\...`; `None` when it isn't on a drive letter then.
pub(crate) fn real_path(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(arke_core::path::verbatim(path))
        .ok()
        .filter(|real| {
            matches!(real.components().next(), Some(Component::Prefix(p))
                if matches!(p.kind(), Prefix::VerbatimDisk(_)))
        })
}

/// `path` (on a share, see [`on_share`]) with every link resolved, `\\?\UNC\server\share\...`;
/// a mapped drive comes out as the share it maps. `None` when it can't be reached.
fn real_share_path(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(arke_core::path::verbatim(path))
        .ok()
        .filter(|real| {
            matches!(real.components().next(), Some(Component::Prefix(p))
                if matches!(p.kind(), Prefix::VerbatimUNC(..)))
        })
}

/// A path on a Windows (SMB) share: a UNC path or a mapped drive. Not WSL, which isn't SMB and has
/// its own handling, nor WebDAV (`\\server@SSL\...`, `DavWWWRoot`), which keeps no named streams
/// and is left to the engine; a mapped WebDAV drive is told apart by that later
/// ([`Target::find`]). Path text and the drive type only.
fn on_share(path: &Path) -> bool {
    if !is_network_path(path, drive_type_of) || from_wsl(path) {
        return false;
    }
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return true;
    };
    match prefix.kind() {
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            !server.to_string_lossy().contains('@') && !share.eq_ignore_ascii_case("DavWWWRoot")
        }
        _ => true,
    }
}

/// A path on a fixed or removable drive letter that isn't a subst drive. Local mount information
/// only, never the network.
pub(crate) fn local_letter(path: &Path) -> bool {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return false;
    };
    let letter = char::from(letter);
    let root = HSTRING::from(format!(r"{letter}:\"));
    // SAFETY: root is NUL-terminated.
    let kind = unsafe { GetDriveTypeW(&root) };
    // A subst drive reports the type of the drive under it; its device is `\??\` plus its folder.
    matches!(kind, DRIVE_FIXED | DRIVE_REMOVABLE)
        && !crate::windows::dos_device(letter).is_some_and(|device| device.starts_with(r"\??\"))
}

/// Where the volume holding `path` is mounted, `X:\` or a folder, with a trailing backslash.
pub(crate) fn volume_root(path: &Path) -> Option<PathBuf> {
    fn ask(path: &Path, buf: &mut [u16]) -> bool {
        let wide = HSTRING::from(path.as_os_str());
        // SAFETY: wide is NUL-terminated; the buffer and its length are passed together.
        unsafe { GetVolumePathNameW(&wide, buf) }.is_ok()
    }
    // Windows works the root out in this buffer, so it has to hold the whole path first.
    let mut buf = vec![0u16; path.as_os_str().len().max(arke_core::path::MAX_PATH) + 2];
    if !ask(path, &mut buf) && !ask(&arke_core::path::unverbatim(path), &mut buf) {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0)?;
    let root = arke_core::path::unverbatim(Path::new(&OsString::from_wide(&buf[..len])));
    let mut root = root.into_os_string();
    if !root.to_string_lossy().ends_with('\\') {
        root.push(r"\");
    }
    Some(PathBuf::from(root))
}

/// The volume mounted at `root` when it is a fixed or removable drive (and solid state, with
/// `ssd_only`), or a share. A share isn't asked about seeks: what is behind it is the server's,
/// and its writes wait on the network more than on its disks.
fn read_volume(root: &Path, ssd_only: bool) -> Option<Volume> {
    let wide = HSTRING::from(root.as_os_str());
    // SAFETY: wide is NUL-terminated.
    let kind = unsafe { GetDriveTypeW(&wide) };
    if !matches!(kind, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_REMOTE) {
        return None;
    }
    let mut flags = 0u32;
    // SAFETY: wide is NUL-terminated; the flags pointer is valid for the call.
    unsafe { GetVolumeInformationW(&wide, None, None, None, Some(&raw mut flags), None) }.ok()?;
    if ssd_only && kind != DRIVE_REMOTE {
        let mut name = [0u16; 64];
        // SAFETY: wide is NUL-terminated; the buffer and its length are passed together.
        unsafe { GetVolumeNameForVolumeMountPointW(&wide, &mut name) }.ok()?;
        let len = name.iter().position(|&c| c == 0)?;
        if !solid_state(&String::from_utf16_lossy(&name[..len])) {
            return None;
        }
    }
    Some(Volume {
        root: root.to_path_buf(),
        flags,
    })
}

/// Per volume (`\\?\Volume{GUID}\`), whether it is known to have no seek penalty. Asked once per
/// volume while Arke runs: it is a property of the hardware.
static SOLID_STATE: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());

/// The volume is on a drive without a seek penalty (an SSD). `false` when that can't be read.
fn solid_state(volume: &str) -> bool {
    let known = SOLID_STATE
        .lock()
        .iter()
        .find(|(v, _)| v == volume)
        .map(|(_, ssd)| *ssd);
    if let Some(ssd) = known {
        return ssd;
    }
    let ssd = crate::windows::disk_seeks::seek_penalty(volume) == Some(false);
    log::info!("fast copy: {volume} solid state: {ssd}");
    SOLID_STATE.lock().push((volume.to_owned(), ssd));
    ssd
}

/// The local drive holding `path` is solid state (see [`solid_state`]); `false` for a network
/// path or when that can't be read. Background thread.
pub fn solid_state_at(path: &Path) -> bool {
    let Some(root) = volume_root(path) else {
        return false;
    };
    let wide = HSTRING::from(root.as_os_str());
    let mut name = [0u16; 64];
    // SAFETY: wide is NUL-terminated; the buffer and its length are passed together.
    if unsafe { GetVolumeNameForVolumeMountPointW(&wide, &mut name) }.is_err() {
        return false;
    }
    name.iter()
        .position(|&c| c == 0)
        .is_some_and(|len| solid_state(&String::from_utf16_lossy(&name[..len])))
}

// ───────────────────────── Listing ─────────────────────────

/// A file or folder as a folder listing gives it.
struct Entry {
    name: OsString,
    attributes: u32,
    /// The reparse tag of a reparse point, else 0.
    tag: u32,
    size: u64,
    /// Last write time, FILETIME.
    written: u64,
}

impl Entry {
    fn new(data: &WIN32_FIND_DATAW) -> Self {
        let len = data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.cFileName.len());
        let attributes = data.dwFileAttributes;
        Self {
            name: OsString::from_wide(&data.cFileName[..len]),
            attributes,
            tag: if attributes & ATTR_REPARSE_POINT == 0 {
                0
            } else {
                data.dwReserved0
            },
            size: (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow),
            written: (u64::from(data.ftLastWriteTime.dwHighDateTime) << 32)
                | u64::from(data.ftLastWriteTime.dwLowDateTime),
        }
    }

    const fn is_dir(&self) -> bool {
        self.attributes & ATTR_DIRECTORY != 0
    }

    const fn encrypted(&self) -> bool {
        self.attributes & ATTR_ENCRYPTED != 0
    }

    /// A reparse point that isn't a cloud placeholder: a symlink, a junction or anything else the
    /// engine knows how to treat.
    const fn is_link(&self) -> bool {
        self.attributes & ATTR_REPARSE_POINT != 0 && self.tag & !TAG_CLOUD_MASK != TAG_CLOUD
    }

    /// A Linux symlink, socket, FIFO or device as WSL shows it: nothing Windows can read.
    fn is_linux_special(&self) -> bool {
        self.attributes & ATTR_REPARSE_POINT != 0 && TAGS_LINUX.contains(&self.tag)
    }
}

/// Gives each entry `FindFirstFileExW` finds for `pattern` to `each`.
fn find(pattern: &Path, mut each: impl FnMut(Entry)) -> windows::core::Result<()> {
    use windows::Win32::Foundation::ERROR_NO_MORE_FILES;
    let wide = HSTRING::from(pattern.as_os_str());
    let mut data = WIN32_FIND_DATAW::default();
    // SAFETY: wide is NUL-terminated and the find data buffer outlives the call; the handle is
    // closed below.
    let handle = unsafe {
        FindFirstFileExW(
            &wide,
            FindExInfoBasic,
            (&raw mut data).cast(),
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    }?;
    let result = loop {
        each(Entry::new(&data));
        // SAFETY: the search handle opened above; the buffer outlives the call.
        match unsafe { FindNextFileW(handle, &raw mut data) } {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_NO_MORE_FILES.to_hresult() => break Ok(()),
            Err(e) => break Err(e),
        }
    };
    // FindClose only fails for a handle that isn't a search handle, and the listing is done:
    // nothing to do. (Not an `Owned` handle: that would close it with CloseHandle.)
    // SAFETY: the search handle opened above, closed once.
    let _ = unsafe { FindClose(handle) };
    result
}

/// What is in the folder `dir` (a `\\?\` path).
fn list(dir: &Path) -> windows::core::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    find(&dir.join("*"), |entry| {
        if entry.name != "." && entry.name != ".." {
            entries.push(entry);
        }
    })?;
    Ok(entries)
}

/// The name as stored and the attributes of the item at `path` (a `\\?\` path); for fast move.
pub(crate) fn entry_of(path: &Path) -> Option<(OsString, u32)> {
    find_one(path).map(|entry| (entry.name, entry.attributes))
}

/// The entry of the item at `path` itself (a `\\?\` path).
fn find_one(path: &Path) -> Option<Entry> {
    let mut found = None;
    find(path, |entry| {
        if found.is_none() {
            found = Some(entry);
        }
    })
    .ok()?;
    found
}

// ───────────────────────── Plan ─────────────────────────

/// A top-level item copied here.
struct Item {
    /// Its index among the sources.
    index: usize,
    /// Source and copy, `\\?\` with links resolved.
    src: PathBuf,
    dst: PathBuf,
    /// The copy as the caller names it (the destination as given plus the name): for undo and
    /// Explorer.
    shown: PathBuf,
    is_dir: bool,
    /// The copy exists: the file is copied, or the folder made (whatever happens inside it).
    made: AtomicBool,
}

/// A folder to make.
struct Folder {
    src: PathBuf,
    dst: PathBuf,
    /// The folder it is made in; `None` for a top-level folder, made in the destination.
    parent: Option<usize>,
    depth: usize,
    attributes: u32,
    /// The source's last write time, FILETIME, given to the copy at the end.
    written: u64,
    /// The top-level item it belongs to.
    item: usize,
}

/// A file to copy.
struct File {
    /// The folder it is copied into; `None` for a top-level file (its paths are its item's).
    folder: Option<usize>,
    item: usize,
    name: OsString,
    size: u64,
}

/// Everything one copy takes, listed before anything is copied.
#[derive(Default)]
struct Plan {
    items: Vec<Item>,
    folders: Vec<Folder>,
    files: Vec<File>,
    /// Bytes of all the files.
    bytes: u64,
    /// Ask for SMB compression on each file (see [`wants_compression`]).
    compress: bool,
    /// Linux special files of items from WSL (`\\?\`), reported as failed instead of copied
    /// ([`Entry::is_linux_special`]).
    linux: Vec<PathBuf>,
}

/// How much a [`Plan`] held at some point.
struct Mark {
    items: usize,
    folders: usize,
    files: usize,
    bytes: u64,
    linux: usize,
}

/// How listing an item ended.
enum Walk {
    Taken,
    /// The item goes to the engine; nothing of it stays in the plan.
    Engine,
    Cancelled,
}

impl Plan {
    /// Adds the item at `real` (links resolved) with everything in it, unless something in it
    /// leaves it to the engine. `wsl`: the item is in a WSL distro, where Linux special files are
    /// noted to be reported instead.
    fn add(
        &mut self,
        index: usize,
        real: PathBuf,
        dest: &Path,
        target: &Target,
        entry: Entry,
        wsl: bool,
        cancel: &AtomicBool,
    ) -> Walk {
        if wsl && entry.is_linux_special() {
            self.linux.push(real);
            return Walk::Taken;
        }
        let mark = self.mark();
        let items = mark.items;
        let folders = mark.folders;
        let copy = target.real.join(&entry.name);
        self.items.push(Item {
            index,
            src: real.clone(),
            dst: copy.clone(),
            shown: dest.join(&entry.name),
            is_dir: entry.is_dir(),
            made: AtomicBool::new(false),
        });
        let walked = if entry.is_dir() {
            self.folders.push(Folder {
                src: real,
                dst: copy,
                parent: None,
                depth: 0,
                attributes: entry.attributes,
                written: entry.written,
                item: items,
            });
            self.walk(folders, target.encrypts, wsl, cancel)
        } else {
            self.files.push(File {
                folder: None,
                item: items,
                name: OsString::new(),
                size: entry.size,
            });
            self.bytes = self.bytes.saturating_add(entry.size);
            Walk::Taken
        };
        if !matches!(walked, Walk::Taken) {
            self.rewind(&mark);
        }
        walked
    }

    /// How much is in the plan now, to go back to ([`Self::rewind`]).
    fn mark(&self) -> Mark {
        Mark {
            items: self.items.len(),
            folders: self.folders.len(),
            files: self.files.len(),
            bytes: self.bytes,
            linux: self.linux.len(),
        }
    }

    /// Takes out what was added since `mark`.
    fn rewind(&mut self, mark: &Mark) {
        self.items.truncate(mark.items);
        self.folders.truncate(mark.folders);
        self.files.truncate(mark.files);
        self.bytes = mark.bytes;
        self.linux.truncate(mark.linux);
    }

    /// Lists the tree under the folder `root`, adding its folders and files (and, `wsl`, its
    /// Linux special files to [`Self::linux`]).
    fn walk(&mut self, root: usize, encrypts: bool, wsl: bool, cancel: &AtomicBool) -> Walk {
        let mut pending = vec![root];
        while let Some(at) = pending.pop() {
            if cancel.load(Ordering::Relaxed) {
                return Walk::Cancelled;
            }
            let (src, dst, depth, item) = {
                let folder = &self.folders[at];
                (
                    folder.src.clone(),
                    folder.dst.clone(),
                    folder.depth,
                    folder.item,
                )
            };
            let Ok(entries) = list(&src) else {
                return Walk::Engine;
            };
            for entry in entries {
                if wsl && entry.is_linux_special() {
                    self.linux.push(src.join(&entry.name));
                    continue;
                }
                if entry.is_link() || (entry.encrypted() && !encrypts) {
                    return Walk::Engine;
                }
                if entry.is_dir() {
                    pending.push(self.folders.len());
                    self.folders.push(Folder {
                        src: src.join(&entry.name),
                        dst: dst.join(&entry.name),
                        parent: Some(at),
                        depth: depth + 1,
                        attributes: entry.attributes,
                        written: entry.written,
                        item,
                    });
                } else {
                    self.bytes = self.bytes.saturating_add(entry.size);
                    self.files.push(File {
                        folder: Some(at),
                        item,
                        name: entry.name,
                        size: entry.size,
                    });
                }
            }
        }
        Walk::Taken
    }

    /// Bytes the copies take at least on the destination.
    const fn space(&self) -> u64 {
        let items = (self.files.len() + self.folders.len()) as u64;
        self.bytes.saturating_add(items.saturating_mul(ITEM_SPACE))
    }

    /// Work in all: the bytes plus [`ITEM_WORK`] per file and folder.
    const fn work(&self) -> u64 {
        let items = (self.files.len() + self.folders.len()) as u64;
        self.bytes.saturating_add(items.saturating_mul(ITEM_WORK))
    }

    /// Source and copy of a file.
    fn paths(&self, file: &File) -> (PathBuf, PathBuf) {
        if let Some(folder) = file.folder {
            let folder = &self.folders[folder];
            (folder.src.join(&file.name), folder.dst.join(&file.name))
        } else {
            let item = &self.items[file.item];
            (item.src.clone(), item.dst.clone())
        }
    }

    /// Folders by depth: each level is made after the one above it.
    fn levels(&self) -> Vec<Vec<usize>> {
        let mut levels: Vec<Vec<usize>> = Vec::new();
        for (at, folder) in self.folders.iter().enumerate() {
            if levels.len() <= folder.depth {
                levels.resize_with(folder.depth + 1, Vec::new);
            }
            levels[folder.depth].push(at);
        }
        levels
    }

    /// The order files are taken in: big files first, largest first, each a job of its own; then
    /// the small ones one from each folder in turn, so threads seldom add names to the same
    /// folder at once.
    fn job_order(&self) -> Vec<usize> {
        let mut big: Vec<usize> = (0..self.files.len())
            .filter(|&at| self.files[at].size >= BIG_FILE)
            .collect();
        big.sort_by_key(|&at| std::cmp::Reverse(self.files[at].size));
        let mut groups: Vec<Vec<usize>> = Vec::new();
        let mut group_of: HashMap<Option<usize>, usize> = HashMap::new();
        for (at, file) in self.files.iter().enumerate() {
            if file.size >= BIG_FILE {
                continue;
            }
            let group = *group_of.entry(file.folder).or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
            groups[group].push(at);
        }
        let mut order = big;
        order.reserve(self.files.len() - order.len());
        let mut live = Vec::with_capacity(groups.len());
        for group in &groups {
            live.push(group.iter());
        }
        while !live.is_empty() {
            live.retain_mut(|files| match files.next() {
                Some(&at) => {
                    order.push(at);
                    true
                }
                None => false,
            });
        }
        order
    }

    /// Makes the folders, copies the files, then dates the folders; returns what failed, and
    /// apart from that what the engine should try ([`Denied`]). `sources`: what the items were
    /// given as. The threads doing it are counted in `io` while they work.
    fn run(
        &self,
        progress: &OpProgress,
        threads: usize,
        sources: &[PathBuf],
        io: &IoThreads,
    ) -> (Vec<ItemFailure>, Vec<Denied>) {
        let state = State {
            progress,
            ready: (0..self.folders.len())
                .map(|_| AtomicBool::new(false))
                .collect(),
            failed: Mutex::new(Vec::new()),
            full: AtomicBool::new(false),
            refused: Refused::default(),
            plain: AtomicUsize::new(0),
        };
        progress.set_work(crate::types::Work {
            done: 0,
            total: self.work(),
            in_bytes: true,
        });
        for level in self.levels() {
            parallel(&level, threads, io, |&at| self.make_folder(at, &state));
        }
        parallel(&self.job_order(), threads, io, |&at| {
            self.copy_file(at, &state);
        });
        if !state.cancelled() {
            let made: Vec<usize> = (0..self.folders.len())
                .filter(|&at| state.ready[at].load(Ordering::Relaxed))
                .collect();
            parallel(&made, threads, io, |&at| {
                let folder = &self.folders[at];
                if let Err(err) = stamp(&folder.dst, folder.written) {
                    log::debug!(
                        "fast copy: {} keeps the time it was made: {err}",
                        folder.dst.display()
                    );
                }
            });
        }
        let plain = state.plain.load(Ordering::Relaxed);
        if plain > 0 {
            log::info!(
                "fast copy: {plain} folders made without their extended attributes, which one of \
                 the drives doesn't handle"
            );
        }
        // On a full drive the engine would only fail again.
        let full = state.full.load(Ordering::Relaxed);
        let (mut failed, mut denied) = (Vec::new(), Vec::new());
        for fail in state.failed.into_inner() {
            match self.denied(&fail, sources).filter(|_| !full) {
                Some(refused) => denied.push(refused),
                None => failed.push(fail.failure),
            }
        }
        (failed, denied)
    }

    /// What failed, for the engine to try when it was refused with "access denied", or for what
    /// comes along with it ([`refuses_extras`]). Not from WSL: the engine can't copy that.
    fn denied(&self, fail: &Fail, sources: &[PathBuf]) -> Option<Denied> {
        use arke_core::failure::FailReason;
        let item = &self.items[fail.item];
        let given = sources.get(item.index)?;
        let refused = fail.failure.reason == FailReason::AccessDenied || fail.extras;
        if !refused || from_wsl(given) {
            return None;
        }
        let inside = fail.src.strip_prefix(&item.src).ok()?;
        let top = inside.as_os_str().is_empty();
        let (source, folder) = if top {
            (given.clone(), item.shown.parent()?.to_path_buf())
        } else {
            let folder = item.shown.join(inside).parent()?.to_path_buf();
            (given.join(inside), folder)
        };
        Some(Denied {
            index: top.then_some(item.index),
            source,
            folder,
            failure: fail.failure.clone(),
            dated: fail.parent.map(|parent| {
                let folder = &self.folders[parent];
                (folder.dst.clone(), folder.written)
            }),
        })
    }

    fn make_folder(&self, at: usize, state: &State<'_>) {
        state.progress.wait_if_paused();
        if state.stopped() {
            return;
        }
        let folder = &self.folders[at];
        // Inside a folder that couldn't be made: that failure is reported, not each item in it.
        if folder
            .parent
            .is_some_and(|parent| !state.ready[parent].load(Ordering::Relaxed))
        {
            return;
        }
        match create_folder(folder) {
            Ok(made) => {
                if made == Made::WithoutExtras {
                    state.plain.fetch_add(1, Ordering::Relaxed);
                }
                state.ready[at].store(true, Ordering::Relaxed);
                state.finished(ITEM_WORK);
                if folder.parent.is_none() {
                    self.items[folder.item].made.store(true, Ordering::Relaxed);
                }
            }
            Err(error) => state.fail(folder.item, folder.parent, &folder.src, &error),
        }
    }

    fn copy_file(&self, at: usize, state: &State<'_>) {
        // Paused: no new file starts (the files under way stop at their next chunk).
        state.progress.wait_if_paused();
        if state.stopped() {
            return;
        }
        let file = &self.files[at];
        if file
            .folder
            .is_some_and(|folder| !state.ready[folder].load(Ordering::Relaxed))
        {
            return;
        }
        let (src, dst) = self.paths(file);
        let chunks = Chunks {
            progress: state.progress,
            size: file.size,
            sent: Cell::new(0),
        };
        let compress = self.compress && worth_compressing(&src);
        let began = std::time::Instant::now();
        let copied = copy_one(&src, &dst, file.size, compress, &chunks, &state.refused);
        // Counted, not logged: the operation's summary line reads the spread when it ends.
        if copied.is_ok() {
            state.progress.log.files.record(began.elapsed());
        }
        let left = file.size.saturating_sub(chunks.sent.get());
        match copied {
            Ok(()) => {
                state.progress.bytes.fetch_add(left, Ordering::Relaxed);
                state.finished(ITEM_WORK + left);
                if file.folder.is_none() {
                    self.items[file.item].made.store(true, Ordering::Relaxed);
                }
            }
            // `CopyFile2` has removed the half-written copy.
            Err(_) if state.cancelled() => {}
            Err(error) => {
                state.fail(file.item, file.folder, &src, &error);
                state.progress.add_work_done(ITEM_WORK + left);
            }
        }
    }
}

/// A file or folder that failed.
struct Fail {
    /// The top-level item it belongs to, and the folder in the plan it is in (`None`: it is that
    /// item).
    item: usize,
    parent: Option<usize>,
    /// Its source, `\\?\`.
    src: PathBuf,
    /// It was refused for what comes along with it ([`refuses_extras`]).
    extras: bool,
    failure: ItemFailure,
}

/// What the copying threads share.
struct State<'a> {
    progress: &'a OpProgress,
    /// Per folder: it has been made.
    ready: Vec<AtomicBool>,
    failed: Mutex<Vec<Fail>>,
    /// The destination drive is full: nothing more is started.
    full: AtomicBool,
    /// Flags the volumes copied between don't take.
    refused: Refused,
    /// Folders made [without extras](Made::WithoutExtras), for the log.
    plain: AtomicUsize,
}

impl State<'_> {
    fn cancelled(&self) -> bool {
        self.progress.cancel.load(Ordering::Relaxed)
    }

    fn stopped(&self) -> bool {
        self.cancelled() || self.full.load(Ordering::Relaxed)
    }

    /// A file or folder is done, worth `work`.
    fn finished(&self, work: u64) {
        self.progress.done.fetch_add(1, Ordering::Relaxed);
        self.progress.add_work_done(work);
    }

    /// `path` (a source, `\\?\`, see [`Fail`]) failed. A full drive stops the rest.
    fn fail(&self, item: usize, parent: Option<usize>, path: &Path, error: &windows::core::Error) {
        use windows::Win32::Foundation::{ERROR_DISK_FULL, ERROR_HANDLE_DISK_FULL};
        if error.code() == ERROR_DISK_FULL.to_hresult()
            || error.code() == ERROR_HANDLE_DISK_FULL.to_hresult()
        {
            self.full.store(true, Ordering::Relaxed);
        }
        let failure = ItemFailure::new(
            arke_core::path::unverbatim(path),
            reason_of(path, error),
            crate::windows::fileops::message(error),
        )
        .with_code(error.code().0.cast_unsigned());
        self.failed.lock().push(Fail {
            item,
            parent,
            src: path.to_path_buf(),
            extras: refuses_extras(error),
            failure,
        });
    }
}

/// Why copying the item at `path` (`\\?\`) failed with `error`. No path is too long here, only a
/// single name can be: a folder holds names of up to [`NAME_MAX`](arke_core::path::NAME_MAX) UTF-16
/// units, and many servers only as many bytes, which a name in Chinese passes at 86 characters.
fn reason_of(path: &Path, error: &windows::core::Error) -> arke_core::failure::FailReason {
    use arke_core::failure::{FailReason, from_hresult};
    use windows::Win32::Foundation::ERROR_INVALID_NAME;
    let reason = from_hresult(error.code().0);
    let about_length =
        reason == FailReason::PathTooLong || error.code() == ERROR_INVALID_NAME.to_hresult();
    let long_name = path
        .file_name()
        .is_some_and(|name| name.to_string_lossy().len() > arke_core::path::NAME_MAX);
    if about_length && long_name {
        FailReason::NameTooLong
    } else {
        reason
    }
}

/// The failure of a Linux symlink, socket, FIFO or device in WSL at `path` (`\\?\`): Windows can't
/// read one ([`Entry::is_linux_special`]).
fn linux_special_failure(path: &Path) -> ItemFailure {
    use windows::Win32::Foundation::ERROR_NOT_SUPPORTED;
    let error = windows::core::Error::from(ERROR_NOT_SUPPORTED.to_hresult());
    ItemFailure::new(
        arke_core::path::unverbatim(path),
        arke_core::failure::FailReason::Other,
        crate::windows::fileops::message(&error),
    )
    .with_code(error.code().0.cast_unsigned())
}

/// Runs `work` on each of `items`, on up to `threads` threads (this one included), each taking
/// the next item when it is done with one. The threads it starts are counted in `io` while they
/// work (this one is already).
fn parallel<T: Sync>(items: &[T], threads: usize, io: &IoThreads, work: impl Fn(&T) + Sync) {
    let counter = AtomicUsize::new(0);
    let (next, work) = (&counter, &work);
    let run = move || {
        while let Some(item) = items.get(next.fetch_add(1, Ordering::Relaxed)) {
            work(item);
        }
    };
    let helpers = threads.min(items.len()).saturating_sub(1);
    if helpers == 0 {
        run();
        return;
    }
    std::thread::scope(|scope| {
        for _ in 0..helpers {
            let spawned = std::thread::Builder::new()
                .name("fast-copy".to_owned())
                .spawn_scoped(scope, move || {
                    let _entered = io.enter();
                    run();
                });
            if let Err(err) = spawned {
                log::warn!("fast copy: no more threads: {err}");
                break;
            }
        }
        run();
    });
}

fn threads() -> usize {
    std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(MAX_THREADS)
}

/// The threads of a copy that may copy `local` at once: fewer when an end is on the `network`.
const fn threads_for(network: bool, local: usize) -> usize {
    if network && local > NETWORK_THREADS {
        NETWORK_THREADS
    } else {
        local
    }
}

/// Whether SMB compression is worth asking for `path`: not for a file already compressed (by its
/// extension), which it would only spend the server's time on.
fn worth_compressing(path: &Path) -> bool {
    !path.extension().is_some_and(|ext| {
        PACKED_EXTENSIONS
            .iter()
            .any(|packed| ext.eq_ignore_ascii_case(packed))
    })
}

// ───────────────────────── Copying ─────────────────────────

/// Part of a name that makes this engine, and only this one, refuse the item in tests, as security
/// software does (#993).
#[cfg(test)]
pub(crate) const REFUSED: &str = "arke-refused";

#[cfg(test)]
fn refuse_for_test(src: &Path) -> windows::core::Result<()> {
    let refused = src
        .file_name()
        .is_some_and(|name| name.to_string_lossy().contains(REFUSED));
    if refused {
        return Err(windows::Win32::Foundation::ERROR_ACCESS_DENIED
            .to_hresult()
            .into());
    }
    Ok(())
}

/// Part of a target's path that makes it a drive that refuses flags in tests, as one redirected
/// over Remote Desktop does (#1804).
#[cfg(test)]
const PLAIN_ONLY: &str = "arke-plain-only";

/// Fails a copy to a [`PLAIN_ONLY`] place that asks for more than not to replace, and leaves
/// `<copy>.refused` beside it, so that a test can count how often that was asked.
#[cfg(test)]
fn refuse_flags_for_test(dst: &Path, flags: COPYFILE_FLAGS) -> windows::core::Result<()> {
    if flags == COPY_FILE_FAIL_IF_EXISTS || !dst.to_string_lossy().contains(PLAIN_ONLY) {
        return Ok(());
    }
    let mut note = dst.as_os_str().to_owned();
    note.push(".refused");
    // Ignored: the test that counts these files fails without it.
    let _ = std::fs::write(PathBuf::from(note), b"");
    Err(windows::Win32::Foundation::ERROR_INVALID_PARAMETER
        .to_hresult()
        .into())
}

/// Part of a name that makes the item one with extended attributes going where none are kept, in
/// tests (#2228).
#[cfg(test)]
pub(crate) const WITH_EAS: &str = "arke-with-eas";

/// Part of a name that makes the folder one no other can be made like, in tests: as on a drive a
/// cloud program provides.
#[cfg(test)]
const NO_TEMPLATE: &str = "arke-no-template";

#[cfg(test)]
fn refuse_extras_for_test(src: &Path) -> windows::core::Result<()> {
    use windows::Win32::Foundation::{ERROR_EAS_NOT_SUPPORTED, ERROR_INVALID_PARAMETER};
    let name = src.file_name().unwrap_or_default().to_string_lossy();
    for (part, error) in [
        (WITH_EAS, ERROR_EAS_NOT_SUPPORTED),
        (NO_TEMPLATE, ERROR_INVALID_PARAMETER),
    ] {
        if name.contains(part) {
            return Err(error.to_hresult().into());
        }
    }
    Ok(())
}

/// Whether `error` is about what comes along with an item rather than the item: the destination
/// keeps no extended attributes and it has some, or one of the two file systems doesn't know what
/// is asked of it (a drive a cloud program provides answers so when a folder is to be made like
/// one of its own).
fn refuses_extras(error: &windows::core::Error) -> bool {
    use windows::Win32::Foundation::{ERROR_EAS_NOT_SUPPORTED, ERROR_INVALID_PARAMETER};
    [ERROR_EAS_NOT_SUPPORTED, ERROR_INVALID_PARAMETER]
        .iter()
        .any(|about| error.code() == about.to_hresult())
}

/// The names of the alternate data streams of the file or folder at `path` (`\\?\`); none where
/// the file system has no such thing.
fn named_streams(path: &Path) -> windows::core::Result<Vec<String>> {
    use windows::Win32::Foundation::{ERROR_HANDLE_EOF, ERROR_INVALID_PARAMETER};
    let wide = HSTRING::from(path.as_os_str());
    let mut data = WIN32_FIND_STREAM_DATA::default();
    // SAFETY: wide is NUL-terminated and the find data buffer outlives the call; the handle is
    // closed below.
    let first =
        unsafe { FindFirstStreamW(&wide, FindStreamInfoStandard, (&raw mut data).cast(), None) };
    let handle = match first {
        Ok(handle) => handle,
        // A folder without any, or a file system without them.
        Err(e)
            if [ERROR_HANDLE_EOF, ERROR_INVALID_PARAMETER]
                .iter()
                .any(|none| e.code() == none.to_hresult()) =>
        {
            return Ok(Vec::new());
        }
        Err(e) => return Err(e),
    };
    let mut names = Vec::new();
    let result = loop {
        let len = data
            .cStreamName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.cStreamName.len());
        // `:name:$DATA`; a file's own data has no name (`::$DATA`).
        let full = String::from_utf16_lossy(&data.cStreamName[..len]);
        if let Some(name) = full.split(':').nth(1).filter(|name| !name.is_empty()) {
            names.push(name.to_owned());
        }
        // SAFETY: the search handle opened above; the buffer outlives the call.
        match unsafe { FindNextStreamW(handle, (&raw mut data).cast()) } {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_HANDLE_EOF.to_hresult() => break Ok(names),
            Err(e) => break Err(e),
        }
    };
    // As in `find`: only fails for what isn't a search handle.
    // SAFETY: the search handle opened above, closed once.
    let _ = unsafe { FindClose(handle) };
    result
}

/// How [`create_folder`] made a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Made {
    Whole,
    /// Without its extended attributes, which one of the drives doesn't handle.
    WithoutExtras,
}

/// Makes the copy of `folder`, empty.
fn create_folder(folder: &Folder) -> windows::core::Result<Made> {
    #[cfg(test)]
    refuse_for_test(&folder.src)?;
    let mut made = Made::Whole;
    if folder.attributes & ATTR_REPARSE_POINT == 0 {
        match create_like(folder) {
            Ok(()) => return Ok(Made::Whole),
            // The folder's extended attributes, which nobody sees, came along with the template:
            // it is made without them, as File Explorer does. Only when that is all it loses: with
            // streams of its own, or encrypted, it goes to the engine ([`Plan::denied`]).
            Err(error)
                if refuses_extras(&error)
                    && folder.attributes & ATTR_ENCRYPTED == 0
                    && named_streams(&folder.src).is_ok_and(|names| names.is_empty()) =>
            {
                made = Made::WithoutExtras;
            }
            Err(error) => return Err(error),
        }
    }
    let dst = HSTRING::from(folder.dst.as_os_str());
    // A cloud folder, or one whose extended attributes stay behind: a plain folder with its
    // attributes.
    // SAFETY: dst is NUL-terminated and outlives the call.
    unsafe { CreateDirectoryW(&dst, None) }?;
    let kept = folder.attributes & ATTR_KEPT;
    if kept != 0 {
        // SAFETY: dst is NUL-terminated and outlives the call.
        if let Err(err) = unsafe { SetFileAttributesW(&dst, FILE_FLAGS_AND_ATTRIBUTES(kept)) } {
            log::debug!(
                "fast copy: {} keeps plain attributes: {err}",
                folder.dst.display()
            );
        }
    }
    Ok(made)
}

/// Makes the copy of `folder` with the folder itself as the template: its attributes, streams and
/// extended attributes come along.
fn create_like(folder: &Folder) -> windows::core::Result<()> {
    #[cfg(test)]
    refuse_extras_for_test(&folder.src)?;
    let src = HSTRING::from(folder.src.as_os_str());
    let dst = HSTRING::from(folder.dst.as_os_str());
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe { CreateDirectoryExW(&src, &dst, None) }
}

/// Progress of one big file, for [`on_chunk`].
pub(crate) struct Chunks<'a> {
    pub(crate) progress: &'a OpProgress,
    pub(crate) size: u64,
    /// Bytes of the file already added to the progress.
    pub(crate) sent: Cell<u64>,
}

/// Whether a copy of `size` bytes goes past the cache. Not on one ReFS volume: there Windows can
/// clone the blocks instead of copying them, and an unbuffered copy may keep it from doing so.
const fn no_buffering(size: u64, same_refs_volume: bool) -> bool {
    size >= UNBUFFERED_FILE && !same_refs_volume
}

/// Per volume root, whether it is ReFS (which includes a Dev Drive). The file system of a mounted
/// volume doesn't change while Arke runs, so each root is asked once.
static REFS_ROOTS: Mutex<Vec<(PathBuf, bool)>> = Mutex::new(Vec::new());

/// Whether the volume mounted at `root` is ReFS. `false` when that can't be read.
fn is_refs(root: &Path) -> bool {
    let known = REFS_ROOTS
        .lock()
        .iter()
        .find(|(r, _)| r == root)
        .map(|(_, refs)| *refs);
    if let Some(refs) = known {
        return refs;
    }
    let wide = HSTRING::from(root.as_os_str());
    let mut name = [0u16; 32];
    // SAFETY: wide is NUL-terminated; the buffer and its length are passed together.
    let read = unsafe { GetVolumeInformationW(&wide, None, None, None, None, Some(&mut name)) };
    let refs = read.is_ok()
        && name
            .iter()
            .position(|&c| c == 0)
            .is_some_and(|len| String::from_utf16_lossy(&name[..len]).eq_ignore_ascii_case("ReFS"));
    REFS_ROOTS.lock().push((root.to_path_buf(), refs));
    refs
}

/// `src` and `dst` are on the same ReFS volume (same mount root).
fn same_refs_volume(src: &Path, dst: &Path) -> bool {
    match (volume_root(src), volume_root(dst)) {
        (Some(a), Some(b)) => a == b && is_refs(&a),
        _ => false,
    }
}

/// Whether `path` is on the network: a UNC path, or a drive letter that `drive_type` (the
/// `GetDriveTypeW` answer for a letter) says is remote. Path text only, apart from `drive_type`.
fn is_network_path(path: &Path, drive_type: impl FnOnce(char) -> u32) -> bool {
    arke_core::path::is_network_with(path, |letter| drive_type(letter) == DRIVE_REMOTE)
}

/// The drive type of `letter:\`, local mount information only.
fn drive_type_of(letter: char) -> u32 {
    let root = HSTRING::from(format!(r"{letter}:\"));
    // SAFETY: root is NUL-terminated.
    unsafe { GetDriveTypeW(&root) }
}

/// Whether this Windows build takes the compression flag; the build is read once.
fn os_takes_compression() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        crate::windows::windows_version()
            .is_some_and(|(major, _, build)| build_takes_compression(major, build))
    })
}

/// The build gate of [`os_takes_compression`].
const fn build_takes_compression(major: u32, build: u32) -> bool {
    major >= 10 && build >= COMPRESSION_MIN_BUILD
}

/// A copy between `dest` and `sources` asks for SMB compression when the Windows build takes the
/// flag and any end is on a share (WSL is not: it isn't SMB); each file then asks only when it is
/// worth it ([`worth_compressing`]). The build is checked first, so older Windows does no more than
/// read a cached flag.
fn wants_compression(dest: &Path, sources: &[PathBuf]) -> bool {
    os_takes_compression()
        && std::iter::once(dest)
            .chain(sources.iter().map(PathBuf::as_path))
            .any(on_share)
}

/// The flags for one file: `base`, plus the compression request when asked for and the build
/// takes it (`build_ok`; never on an older Windows, which would fail the call).
const fn with_compression(base: COPYFILE_FLAGS, compress: bool, build_ok: bool) -> COPYFILE_FLAGS {
    if compress && build_ok {
        COPYFILE_FLAGS(base.0 | COPY_FILE_REQUEST_COMPRESSED_TRAFFIC.0)
    } else {
        base
    }
}

/// The volumes a file is copied between, by where they are mounted.
type Ends = (Option<PathBuf>, Option<PathBuf>);

/// Flags that can be done without and that the volumes of one operation refused, so its next
/// files there don't ask for them again (#1804). Nothing is looked up until one was.
#[derive(Default)]
pub(crate) struct Refused {
    any: AtomicBool,
    flags: Mutex<Vec<(Ends, COPYFILE_FLAGS)>>,
}

impl Refused {
    fn ends(src: &Path, dst: &Path) -> Ends {
        (volume_root(src), volume_root(dst))
    }

    /// `flags` without those refused between the volumes of `src` and `dst`.
    fn allowed(&self, flags: COPYFILE_FLAGS, src: &Path, dst: &Path) -> COPYFILE_FLAGS {
        if !self.any.load(Ordering::Relaxed) {
            return flags;
        }
        let ends = Self::ends(src, dst);
        self.flags
            .lock()
            .iter()
            .filter(|(refused_by, _)| *refused_by == ends)
            .fold(flags, |left, (_, refused)| left & !*refused)
    }

    fn note(&self, flags: COPYFILE_FLAGS, src: &Path, dst: &Path) {
        self.flags.lock().push((Self::ends(src, dst), flags));
        self.any.store(true, Ordering::Relaxed);
    }
}

/// Whether a copy that failed with `error` may have failed for a flag an end doesn't take: the
/// errors a driver's "invalid parameter", "not supported" and "invalid device request" or "not
/// implemented" arrive as.
fn refuses_flags(error: &windows::core::Error) -> bool {
    use windows::Win32::Foundation::{
        ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED,
    };
    [
        ERROR_INVALID_PARAMETER,
        ERROR_NOT_SUPPORTED,
        ERROR_INVALID_FUNCTION,
    ]
    .iter()
    .any(|refusal| error.code() == refusal.to_hresult())
}

/// Copies the file `src` to `dst` (both `\\?\`), which must not exist. Big files report their
/// bytes to `chunks` as they go. `compress` asks for SMB compression (see [`wants_compression`]).
///
/// That request and going past the cache only make the copy better, and a drive redirected over
/// Remote Desktop refuses the second (#1804): where one is refused the file is copied again
/// without, and `refused` keeps the operation from asking there again.
pub(crate) fn copy_one(
    src: &Path,
    dst: &Path,
    size: u64,
    compress: bool,
    chunks: &Chunks<'_>,
    refused: &Refused,
) -> windows::core::Result<()> {
    #[cfg(test)]
    refuse_for_test(src).and_then(|()| refuse_extras_for_test(src))?;
    let mut extra = with_compression(
        COPYFILE_FLAGS(0),
        compress,
        compress && os_takes_compression(),
    );
    // Only the rare huge file asks about the volume (cached), so small files pay nothing.
    if size >= UNBUFFERED_FILE && no_buffering(size, same_refs_volume(src, dst)) {
        extra |= COPY_FILE_NO_BUFFERING;
    }
    let extra = refused.allowed(extra, src, dst);
    let copied = copy_asking(src, dst, size, extra, chunks);
    match copied {
        // `CopyFile2` removes what it wrote before it fails; where something is at `dst` all the
        // same, it stays and the failure is reported. What was counted isn't counted again:
        // `on_chunk` adds only what goes beyond it.
        Err(error)
            if extra != COPYFILE_FLAGS(0)
                && refuses_flags(&error)
                && !chunks.progress.cancel.load(Ordering::Relaxed)
                && absent(dst) =>
        {
            copy_asking(src, dst, size, COPYFILE_FLAGS(0), chunks)?;
            // Only now is it known that the flags were the reason.
            log::info!(
                "fast copy: flags {:#x} refused ({:#010x}), copied without: {}",
                extra.0,
                error.code().0,
                dst.display()
            );
            refused.note(extra, src, dst);
            Ok(())
        }
        copied => copied,
    }
}

/// One try of [`copy_one`], asking for `extra` besides not replacing anything.
fn copy_asking(
    src: &Path,
    dst: &Path,
    size: u64,
    extra: COPYFILE_FLAGS,
    chunks: &Chunks<'_>,
) -> windows::core::Result<()> {
    let flags = COPY_FILE_FAIL_IF_EXISTS | extra;
    #[cfg(test)]
    refuse_flags_for_test(dst, flags)?;
    let params = COPYFILE2_EXTENDED_PARAMETERS {
        dwSize: size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
        dwCopyFlags: flags,
        pfCancel: std::ptr::null_mut(),
        pProgressRoutine: if size >= BIG_FILE {
            Some(on_chunk)
        } else {
            None
        },
        pvCallbackContext: std::ptr::from_ref(chunks).cast_mut().cast(),
    };
    let src = HSTRING::from(src.as_os_str());
    let dst = HSTRING::from(dst.as_os_str());
    // SAFETY: both strings are NUL-terminated; the parameters and the `Chunks` they point to
    // outlive the call, which calls `on_chunk` only on this thread and before it returns.
    unsafe { CopyFile2(&src, &dst, Some(&raw const params)) }
}

/// `CopyFile2`'s progress callback for big files: adds the bytes of each finished chunk, waits
/// here while the operation is paused (the copy holds its files open and goes on from the same
/// place), and cancels the copy when asked to (`CopyFile2` then removes what it wrote).
///
/// # Safety
/// `message` points to a valid message and `context` to the [`Chunks`] given with the call;
/// `CopyFile2` calls this on the thread that called it, before it returns.
unsafe extern "system" fn on_chunk(
    message: *const COPYFILE2_MESSAGE,
    context: *const c_void,
) -> COPYFILE2_MESSAGE_ACTION {
    // SAFETY: as the function's contract says, `message` points to a valid message.
    let message = unsafe { &*message };
    // SAFETY: as the function's contract says, `context` points to the call's `Chunks`.
    let chunks = unsafe { &*context.cast::<Chunks<'_>>() };
    chunks.progress.wait_if_paused();
    if chunks.progress.cancel.load(Ordering::Relaxed) {
        return COPYFILE2_PROGRESS_CANCEL;
    }
    if message.Type == COPYFILE2_CALLBACK_CHUNK_FINISHED {
        // SAFETY: a chunk-finished message carries `ChunkFinished`.
        let total = unsafe { message.Info.ChunkFinished.uliTotalBytesTransferred };
        // Alternate streams come after the file's data and count in the total; only the data is
        // in the progress total.
        let now = total.min(chunks.size).max(chunks.sent.get());
        let added = now - chunks.sent.replace(now);
        chunks.progress.bytes.fetch_add(added, Ordering::Relaxed);
        chunks.progress.add_work_done(added);
    }
    COPYFILE2_PROGRESS_CONTINUE
}

/// Gives the folder at `path` (`\\?\`) the last write time `written` (FILETIME).
fn stamp(path: &Path, written: u64) -> windows::core::Result<()> {
    let wide = HSTRING::from(path.as_os_str());
    // SAFETY: wide is NUL-terminated.
    let handle = unsafe {
        CreateFileW(
            &wide,
            FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }?;
    // SAFETY: CreateFileW opened the handle for this function alone; it is closed once, on drop.
    let handle = unsafe { Owned::new(handle) };
    let time = FILETIME {
        dwLowDateTime: written as u32,
        dwHighDateTime: (written >> 32) as u32,
    };
    // SAFETY: a handle opened with FILE_WRITE_ATTRIBUTES; the time outlives the call.
    unsafe { SetFileTime(*handle, None, None, Some(&raw const time)) }
}

/// Tells Explorer windows and the desktop about the new top-level items
/// ([`shell_notify`](crate::windows::shell_notify): each one up to its limit, else the destination
/// folder once).
fn notify(made: &[&Item]) {
    use crate::windows::shell_notify::{Change, tell};
    let changes: Vec<Change> = made
        .iter()
        .map(|item| Change::Created {
            path: item.shown.clone(),
            is_dir: item.is_dir,
        })
        .collect();
    tell(&changes);
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::types::{FileOp, OpOutcome};

    /// A folder under %TEMP% named for this test and process, with `src` and `dst` in it; only it
    /// is ever touched.
    struct Scratch(
        PathBuf,
        #[expect(dead_code, reason = "held for its Drop, which deletes the folder")]
        tempfile::TempDir,
    );

    impl Scratch {
        fn new(tag: &str) -> Self {
            let guard = tempfile::Builder::new()
                .prefix(&format!("arke-test-fastcopy-{tag}-"))
                .tempdir()
                .unwrap();
            let dir = guard.path().to_path_buf();
            fs::create_dir_all(dir.join("src")).unwrap();
            fs::create_dir_all(dir.join("dst")).unwrap();
            Self(dir, guard)
        }

        fn src(&self, rel: &str) -> PathBuf {
            self.0.join("src").join(rel)
        }

        fn dst(&self, rel: &str) -> PathBuf {
            self.0.join("dst").join(rel)
        }

        fn file(&self, rel: &str, body: &[u8]) -> PathBuf {
            let path = self.src(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, body).unwrap();
            path
        }
    }

    /// Copies with the fast path, on whatever disk %TEMP% is on.
    fn fast(sources: &[PathBuf], dest: &Path) -> (Copied, OpProgress) {
        let progress = OpProgress::default();
        let copied = copy_with(sources, dest, &progress, false, true);
        (copied, progress)
    }

    #[test]
    fn network_paths_are_unc_or_remote_drives() {
        let remote = |letter: char| {
            if letter == 'Z' {
                DRIVE_REMOTE
            } else {
                DRIVE_FIXED
            }
        };
        assert!(is_network_path(Path::new(r"\\server\share\a.txt"), remote));
        assert!(is_network_path(
            Path::new(r"\\?\UNC\server\share\a.txt"),
            remote
        ));
        assert!(is_network_path(Path::new(r"Z:\a.txt"), remote));
        assert!(is_network_path(Path::new(r"\\?\Z:\a.txt"), remote));
        assert!(!is_network_path(Path::new(r"C:\a.txt"), remote));
        assert!(!is_network_path(Path::new(r"\\?\C:\a.txt"), remote));
        assert!(!is_network_path(Path::new(r"\\.\PIPE\x"), remote));
        assert!(!is_network_path(Path::new("relative.txt"), remote));
    }

    /// The three places that ask whether a path is on the network (this one, the platform layer's
    /// and the core's) say the same for the same path. These need no drive letter, which would
    /// be asked of the machine the test runs on.
    #[test]
    fn every_network_check_gives_the_same_answer() {
        let table = [
            (r"\\server\share\a.txt", true),
            (r"\\?\UNC\server\share\a.txt", true),
            ("//server/share/a.txt", true),
            (r"\\.\PIPE\x", false),
            (
                r"\\?\Volume{0f1e2d3c-0000-0000-0000-000000000000}\a.txt",
                false,
            ),
            ("relative.txt", false),
            ("", false),
        ];
        for (text, network) in table {
            let path = Path::new(text);
            assert_eq!(
                is_network_path(path, |_| DRIVE_FIXED),
                network,
                "fast copy: {text}"
            );
            assert_eq!(
                crate::windows::is_network_path(path),
                network,
                "platform layer: {text}"
            );
            assert_eq!(
                arke_core::fs::is_network_path(path),
                network,
                "core: {text}"
            );
        }
    }

    /// Windows shares are taken; WSL (not SMB) and WebDAV (no named streams) are not, nor local
    /// paths.
    #[test]
    fn shares_are_smb_unc_paths_not_wsl_or_webdav() {
        assert!(on_share(Path::new(r"\\nas\photos\a.txt")));
        assert!(on_share(Path::new(r"\\?\UNC\nas\photos\a.txt")));
        assert!(on_share(Path::new(r"\\192.168.1.5\share")));
        assert!(!on_share(Path::new(r"\\wsl$\Ubuntu\home\me")));
        assert!(!on_share(Path::new(r"\\wsl.localhost\Ubuntu\home")));
        assert!(!on_share(Path::new(r"\\example.com@SSL\DavWWWRoot\a.txt")));
        assert!(!on_share(Path::new(r"\\example.com@8080\files\a.txt")));
        assert!(!on_share(Path::new(r"\\example.com\DavWWWRoot\a.txt")));
        assert!(!on_share(Path::new(r"C:\Windows")), "a fixed drive");
        assert!(!on_share(Path::new("relative.txt")));
    }

    /// A copy with an end on a share runs at most four files at once; a local one keeps its count.
    #[test]
    fn network_copies_run_at_most_four_at_once() {
        assert_eq!(threads_for(true, 8), NETWORK_THREADS);
        assert_eq!(threads_for(true, 2), 2, "fewer cores than that");
        assert_eq!(threads_for(false, 8), 8);
        assert_eq!(threads_for(false, 1), 1);
    }

    /// Files already compressed don't ask for SMB compression; the rest, without an extension
    /// too, do.
    #[test]
    fn only_files_not_already_compressed_ask_for_compression() {
        for packed in [
            "a.JPG",
            "b.mp4",
            "c.zip.7z",
            "d.docx",
            r"\\nas\x\e.png",
            "f.gz",
        ] {
            assert!(!worth_compressing(Path::new(packed)), "{packed}");
        }
        for plain in [
            "a.txt",
            "b.rs",
            "c.vhdx",
            "d.iso",
            "Makefile",
            "e.bmp",
            "f.zip.txt",
        ] {
            assert!(worth_compressing(Path::new(plain)), "{plain}");
        }
    }

    #[test]
    fn compression_needs_windows_11_22h2() {
        assert!(!build_takes_compression(10, 19045), "Windows 10");
        assert!(!build_takes_compression(10, 22000), "Windows 11 21H2");
        assert!(!build_takes_compression(10, 22620));
        assert!(build_takes_compression(10, 22621), "Windows 11 22H2");
        assert!(build_takes_compression(10, 26200));
        assert!(!build_takes_compression(6, 30000), "an old major never");
    }

    #[test]
    fn the_compression_flag_is_added_only_when_asked_and_supported() {
        let base = COPY_FILE_FAIL_IF_EXISTS;
        assert_eq!(with_compression(base, false, true), base);
        assert_eq!(with_compression(base, true, false), base, "older Windows");
        assert_eq!(with_compression(base, false, false), base);
        assert_eq!(with_compression(base, true, true).0, base.0 | 0x1000_0000);
        assert_eq!(
            with_compression(COPY_FILE_NO_BUFFERING, true, true).0,
            COPY_FILE_NO_BUFFERING.0 | 0x1000_0000,
            "other flags stay"
        );
    }

    #[test]
    fn wsl_paths_are_told_by_their_server() {
        for wsl in [
            r"\\wsl$\Ubuntu\home\me\a.txt",
            r"\\wsl.localhost\Ubuntu-24.04\home",
            r"\\WSL.LOCALHOST\Ubuntu\a",
            r"\\?\UNC\wsl.localhost\Ubuntu\home\me",
            r"\\?\UNC\wsl$\Ubuntu\a",
        ] {
            assert!(from_wsl(Path::new(wsl)), "{wsl}");
        }
        for other in [
            r"\\server\share\a.txt",
            r"\\?\UNC\nas\wsl.localhost\a",
            r"C:\wsl.localhost\a",
            r"\\?\C:\a",
            "wsl.localhost",
        ] {
            assert!(!from_wsl(Path::new(other)), "{other}");
        }
        let wsl = [
            PathBuf::from(r"C:\a.txt"),
            PathBuf::from(r"\\wsl$\Ubuntu\b"),
        ];
        let local = [PathBuf::from(r"C:\a.txt")];
        assert!(
            takes(&wsl, false),
            "WSL is copied here with fast copy off too"
        );
        assert!(!takes(&local, false));
        assert!(takes(&local, true));
    }

    fn entry(name: &str, attributes: u32, tag: u32) -> Entry {
        Entry {
            name: name.into(),
            attributes,
            tag,
            size: 1,
            written: 0,
        }
    }

    #[test]
    fn linux_special_files_are_told_by_their_tag() {
        for tag in TAGS_LINUX {
            let special = entry("x", ATTR_REPARSE_POINT, tag);
            assert!(special.is_linux_special(), "{tag:#x}");
            assert!(
                special.is_link(),
                "{tag:#x} is left to the engine outside WSL"
            );
        }
        let symlink = entry("x", ATTR_REPARSE_POINT, 0xA000_000C);
        assert!(!symlink.is_linux_special(), "a Windows symlink");
        assert!(!entry("x", 0x80, 0).is_linux_special(), "a plain file");
        assert!(
            !entry("x", 0x80, 0xA000_001D).is_linux_special(),
            "a tag means nothing without the reparse point attribute"
        );
    }

    #[test]
    fn a_linux_special_file_from_wsl_is_reported_not_copied() {
        let target = Target {
            real: PathBuf::from(r"\\?\C:\dest"),
            encrypts: true,
            free: u64::MAX,
        };
        let never = AtomicBool::new(false);
        let mut plan = Plan::default();
        let link = PathBuf::from(r"\\?\UNC\wsl.localhost\Ubuntu\home\me\link");
        let walked = plan.add(
            0,
            link.clone(),
            Path::new(r"C:\dest"),
            &target,
            entry("link", ATTR_REPARSE_POINT, 0xA000_001D),
            true,
            &never,
        );
        assert!(matches!(walked, Walk::Taken));
        assert!(
            plan.items.is_empty() && plan.files.is_empty(),
            "nothing to copy"
        );
        assert_eq!(plan.linux, std::slice::from_ref(&link));
        let failure = linux_special_failure(&link);
        assert_eq!(
            failure.path,
            PathBuf::from(r"\\wsl.localhost\Ubuntu\home\me\link"),
            "reported as the user sees it"
        );
        assert_eq!(failure.reason, arke_core::failure::FailReason::Other);
        let file = plan.add(
            1,
            PathBuf::from(r"\\?\UNC\wsl.localhost\Ubuntu\home\me\a.txt"),
            Path::new(r"C:\dest"),
            &target,
            entry("a.txt", 0x80, 0),
            true,
            &never,
        );
        assert!(matches!(file, Walk::Taken));
        assert_eq!(plan.files.len(), 1, "a plain file from WSL is copied");
    }

    /// #1905: an item the engine failed on for a path past `MAX_PATH` is copied here to any
    /// drive: its files and folders with their contents and times. One whose name is taken is
    /// left alone.
    #[test]
    fn items_the_engine_failed_on_for_a_long_path_are_copied_here() {
        let sb = Scratch::new("long");
        let top_name = "a".repeat(arke_core::path::NAME_MAX);
        let inner = "b".repeat(100);
        let top = sb.src(&top_name);
        let deep = top.join(&inner);
        fs::create_dir_all(arke_core::path::verbatim(&deep)).unwrap();
        let file = deep.join("x.txt");
        fs::write(arke_core::path::verbatim(&file), b"deep").unwrap();
        assert!(arke_core::path::over_max_path(&file));
        let old = SystemTime::UNIX_EPOCH + Duration::from_hours(416_666);
        set_written(&arke_core::path::verbatim(&file), old);
        let taken = sb.file("taken.txt", b"mine");
        fs::write(sb.dst("taken.txt"), b"there already").unwrap();
        let sources = [top, taken.clone()];
        let dest = sb.dst("");

        let progress = OpProgress::default();
        let copied = copy_too_long(&sources, &dest, &progress);
        assert_eq!(copied.rest, [(1, taken)], "a taken name is left alone");
        assert!(
            copied.failed.is_empty() && copied.denied.is_empty(),
            "{:?}",
            copied.failed
        );
        assert_eq!(copied.made.len(), 1);
        assert_eq!(copied.made[0].0, 0);
        let copy = sb.dst(&top_name).join(&inner).join("x.txt");
        let copy = arke_core::path::verbatim(&copy);
        assert_eq!(fs::read(&copy).unwrap(), b"deep");
        assert_eq!(fs::metadata(&copy).unwrap().modified().unwrap(), old);
        assert_eq!(fs::read(sb.dst("taken.txt")).unwrap(), b"there already");
        assert_eq!(
            progress.done.load(Ordering::Relaxed),
            3,
            "two folders and a file"
        );
    }

    #[test]
    fn with_fast_copy_off_local_items_go_to_the_engine() {
        let sb = Scratch::new("off");
        let file = sb.file("a.txt", b"a");
        let progress = OpProgress::default();
        let copied = copy_with(
            std::slice::from_ref(&file),
            &sb.dst(""),
            &progress,
            false,
            false,
        );
        assert_eq!(copied.rest, [(0, file)]);
        assert!(copied.made.is_empty() && copied.failed.is_empty());
        assert!(!sb.dst("a.txt").exists());
    }

    #[test]
    fn a_local_copy_does_not_ask_for_compression() {
        let sb = Scratch::new("nocompress");
        let file = sb.file("a.txt", b"a");
        assert!(!wants_compression(&sb.dst(""), &[file]));
    }

    #[test]
    fn refs_same_volume_skips_no_buffering() {
        assert!(no_buffering(UNBUFFERED_FILE, false));
        assert!(!no_buffering(UNBUFFERED_FILE, true));
        assert!(!no_buffering(UNBUFFERED_FILE - 1, false));
    }

    /// Only an error that can mean "not supported here" has a file copied again without the flags.
    #[test]
    fn only_a_refusal_is_tried_again_without_flags() {
        use windows::Win32::Foundation::WIN32_ERROR;
        let refusal = |code: u32| refuses_flags(&WIN32_ERROR(code).to_hresult().into());
        for code in [1, 50, 87] {
            assert!(refusal(code), "{code}");
        }
        // Access denied, in use, network gone, file exists, disk full, cancelled.
        for code in [5, 32, 59, 64, 80, 112, 995, 1235] {
            assert!(!refusal(code), "{code}");
        }
    }

    /// #1804: a drive redirected over Remote Desktop refuses what a huge file is asked to be
    /// copied with ("the parameter is incorrect"). The file is copied without it, counted once,
    /// and the next file of the operation doesn't ask again.
    #[test]
    fn a_drive_that_refuses_a_flag_gets_its_files_without_it() {
        let sb = Scratch::new("plain");
        let sources = [sb.file("a.txt", b"first"), sb.file("b.txt", b"second")];
        fs::write(sb.src("a.txt:extra"), b"hidden").unwrap();
        let old = SystemTime::UNIX_EPOCH + Duration::from_hours(416_666);
        set_written(&sources[0], old);
        let dest = sb.dst(PLAIN_ONLY);
        fs::create_dir_all(&dest).unwrap();
        let target = Target {
            real: real_path(&dest).unwrap(),
            encrypts: true,
            free: u64::MAX,
        };
        // Asks for both flags, where this Windows and this disk take them: small files that say
        // they are huge, with an end said to be on a share.
        let mut plan = Plan {
            compress: true,
            ..Plan::default()
        };
        let never = AtomicBool::new(false);
        for (index, source) in sources.iter().enumerate() {
            let real = real_path(source).unwrap();
            let entry = find_one(&real).unwrap();
            let walked = plan.add(index, real, &dest, &target, entry, false, &never);
            assert!(matches!(walked, Walk::Taken));
        }
        for file in &mut plan.files {
            file.size = UNBUFFERED_FILE;
        }
        plan.bytes = 2 * UNBUFFERED_FILE;

        let progress = OpProgress::default();
        let (failed, denied) = plan.run(&progress, 1, &sources, &IoThreads::default());
        assert!(failed.is_empty() && denied.is_empty(), "{failed:?}");
        assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"first");
        assert_eq!(fs::read(dest.join("b.txt")).unwrap(), b"second");
        assert_eq!(fs::read(dest.join("a.txt:extra")).unwrap(), b"hidden");
        let written = fs::metadata(dest.join("a.txt")).unwrap().modified();
        assert_eq!(written.unwrap(), old, "the file keeps its time");
        assert_eq!(
            progress.bytes.load(Ordering::Relaxed),
            2 * UNBUFFERED_FILE,
            "counted once"
        );
        assert!(progress.work().is_complete());
        assert!(dest.join("a.txt.refused").exists(), "a flag was asked for");
        assert!(
            !dest.join("b.txt.refused").exists(),
            "and not again for the next file"
        );
    }

    /// Sets the last write time of a file or folder.
    fn set_written(path: &Path, when: SystemTime) {
        fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(path)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }

    /// Every file and folder under `root`, relative, with its bytes (folders: none) and
    /// modified time.
    fn snapshot(root: &Path) -> Vec<(PathBuf, Option<Vec<u8>>, SystemTime)> {
        let mut out = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                let meta = fs::metadata(&path).unwrap();
                let rel = path.strip_prefix(root).unwrap().to_path_buf();
                let body = if meta.is_dir() {
                    pending.push(path);
                    None
                } else {
                    Some(fs::read(&path).unwrap())
                };
                out.push((rel, body, meta.modified().unwrap()));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    #[test]
    fn a_tree_is_copied_with_its_bytes_names_and_times() {
        let sb = Scratch::new("tree");
        let old = SystemTime::UNIX_EPOCH + Duration::from_hours(416_666);
        let mut bytes = 0u64;
        for d in 0..20u64 {
            for f in 0..10u64 {
                let body = format!("folder {d} file {f}");
                bytes += body.len() as u64;
                let file = sb.file(&format!(r"tree\d{d:02}\f{f:02}.txt"), body.as_bytes());
                set_written(&file, old + Duration::from_secs(d * 100 + f));
            }
        }
        let big: Vec<u8> = (0..3 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
        bytes += big.len() as u64;
        sb.file(r"tree\big.bin", &big);
        // Folders last: adding their contents changed their times.
        for d in 0..20 {
            set_written(
                &sb.src(&format!(r"tree\d{d:02}")),
                old + Duration::from_secs(d),
            );
        }
        set_written(&sb.src("tree"), old);

        let (copied, progress) = fast(&[sb.src("tree")], &sb.dst(""));
        assert!(copied.failed.is_empty(), "{:?}", copied.failed);
        assert!(copied.rest.is_empty());
        assert!(!copied.cancelled);
        assert_eq!(copied.made, [(0, sb.0.join("dst").join("tree"))]);
        let (src, dst) = (snapshot(&sb.src("tree")), snapshot(&sb.dst("tree")));
        assert_eq!(src.len(), 221, "200 small files, a big one and 20 folders");
        assert_eq!(dst.len(), src.len());
        for (s, d) in src.iter().zip(&dst) {
            assert!(s == d, "{} differs from its copy", s.0.display());
        }
        assert_eq!(
            fs::metadata(sb.dst("tree")).unwrap().modified().unwrap(),
            old,
            "the top folder's time too"
        );
        assert_eq!(progress.bytes.load(Ordering::Relaxed), bytes);
        assert_eq!(
            progress.done.load(Ordering::Relaxed),
            222,
            "files and folders"
        );
        assert!(progress.work().is_complete());
        assert_eq!(progress.bytes_total.load(Ordering::Relaxed), bytes);
    }

    #[test]
    fn a_name_already_in_the_destination_is_left_to_windows() {
        let sb = Scratch::new("exists");
        let taken = sb.file("a.txt", b"new");
        let free = sb.file("b.txt", b"b");
        fs::write(sb.dst("A.TXT"), b"old").unwrap();
        let (copied, _) = fast(&[taken.clone(), free], &sb.dst(""));
        assert_eq!(copied.rest, [(0, taken)]);
        assert_eq!(copied.made, [(1, sb.0.join("dst").join("b.txt"))]);
        assert_eq!(fs::read(sb.dst("a.txt")).unwrap(), b"old", "untouched");
    }

    #[test]
    fn two_items_of_one_name_leave_the_second_to_windows() {
        let sb = Scratch::new("twice");
        let first = sb.file(r"one\x.txt", b"1");
        let second = sb.file(r"two\X.txt", b"2");
        let (copied, _) = fast(&[first, second.clone()], &sb.dst(""));
        assert_eq!(copied.made.len(), 1);
        assert_eq!(copied.rest, [(1, second)]);
    }

    #[test]
    fn cancel_before_the_start_copies_nothing() {
        let sb = Scratch::new("cancel");
        let source = sb.file(r"tree\a.txt", b"a");
        let progress = OpProgress::default();
        progress.cancel.store(true, Ordering::Relaxed);
        let copied = copy_with(
            &[sb.src("tree"), source],
            &sb.dst(""),
            &progress,
            false,
            true,
        );
        assert!(copied.cancelled);
        assert!(copied.made.is_empty() && copied.rest.is_empty());
        assert_eq!(fs::read_dir(sb.dst("")).unwrap().count(), 0);
    }

    #[test]
    fn read_only_files_stay_read_only() {
        let sb = Scratch::new("readonly");
        let file = sb.file("ro.txt", b"keep");
        let set_readonly = |path: &Path, on: bool| {
            let mut perms = fs::metadata(path).unwrap().permissions();
            perms.set_readonly(on);
            fs::set_permissions(path, perms).unwrap();
        };
        set_readonly(&file, true);
        let (copied, _) = fast(std::slice::from_ref(&file), &sb.dst(""));
        let copy = sb.dst("ro.txt");
        let kept = fs::metadata(&copy).map(|m| m.permissions().readonly());
        set_readonly(&file, false);
        if copy.exists() {
            set_readonly(&copy, false);
        }
        assert!(copied.failed.is_empty(), "{:?}", copied.failed);
        assert!(kept.unwrap(), "the copy is read-only too");
    }

    #[test]
    fn alternate_data_streams_come_along() {
        let sb = Scratch::new("streams");
        let file = sb.file(r"folder\file.txt", b"main");
        fs::write(sb.src(r"folder\file.txt:extra"), b"hidden").unwrap();
        let (copied, _) = fast(&[sb.src("folder")], &sb.dst(""));
        assert!(copied.failed.is_empty(), "{:?}", copied.failed);
        assert_eq!(fs::read(sb.dst(r"folder\file.txt")).unwrap(), b"main");
        assert_eq!(
            fs::read(sb.dst(r"folder\file.txt:extra")).unwrap(),
            b"hidden"
        );
        assert!(file.exists());
    }

    /// #2234: with `\\?\` paths only a name can be too long, and the failure says so; an ordinary
    /// name Windows refuses keeps its own reason.
    #[test]
    fn a_name_too_long_for_the_destination_is_said() {
        use arke_core::failure::FailReason;
        use windows::Win32::Foundation::WIN32_ERROR;
        let reason = |name: &str, code: u32| {
            let path = Path::new(r"\\?\C:\src").join(name);
            reason_of(&path, &WIN32_ERROR(code).to_hresult().into())
        };
        let chinese = "報".repeat(86);
        assert_eq!(reason(&chinese, 123), FailReason::NameTooLong);
        assert_eq!(reason(&chinese, 206), FailReason::NameTooLong);
        assert_eq!(reason(&chinese, 5), FailReason::AccessDenied);
        assert_eq!(reason("a.txt", 123), FailReason::Other);
        assert_eq!(reason("a.txt", 206), FailReason::PathTooLong);
    }

    /// Which streams would be missed where none are kept: a file's own, however deep, but not the
    /// mark of the web.
    #[test]
    fn streams_that_would_be_missed_are_found() {
        let sb = Scratch::new("missed");
        let never = AtomicBool::new(false);
        let holds = |rel: &str| holds_streams(&arke_core::path::verbatim(&sb.src(rel)), &never);
        let file = sb.file(r"tree\in\a.txt", b"a");
        assert!(!holds("tree"));
        let stream = |name: &str| {
            let mut path = file.clone().into_os_string();
            path.push(name);
            PathBuf::from(path)
        };
        fs::write(stream(":Zone.Identifier"), b"[ZoneTransfer]").unwrap();
        assert!(!holds("tree"), "the mark of the web");
        fs::write(stream(":note"), b"mine").unwrap();
        assert!(holds("tree") && holds(r"tree\in\a.txt"));
        assert!(holds("missing"), "what can't be read may hold some");
    }

    /// #2228: a folder whose extended attributes the destination doesn't keep is made without them,
    /// with its attributes, its time and everything in it. One with a stream of its own, and a
    /// file, go to the engine: nothing of them is there, and nothing is lost without a word.
    #[test]
    fn a_folder_goes_without_the_extended_attributes_its_destination_refuses() {
        const HIDDEN: u32 = 0x2;
        let sb = Scratch::new("eas");
        let plain = format!("{WITH_EAS}-plain");
        let streams = format!("{WITH_EAS}-streams");
        let file = sb.file(&format!(r"tree\{WITH_EAS}.txt"), b"file");
        sb.file(&format!(r"tree\{plain}\in\a.txt"), b"a");
        sb.file(&format!(r"tree\{streams}\b.txt"), b"b");
        let (plain, streams) = (
            Path::new("tree").join(plain),
            Path::new("tree").join(streams),
        );
        let src = |rel: &Path| sb.0.join("src").join(rel);
        let dst = |rel: &Path| sb.0.join("dst").join(rel);
        let mut stream = src(&streams).into_os_string();
        stream.push(":note");
        fs::write(PathBuf::from(stream), b"mine").unwrap();
        // SAFETY: a NUL-terminated path that lives for the call.
        unsafe {
            SetFileAttributesW(
                &HSTRING::from(src(&plain).as_os_str()),
                FILE_FLAGS_AND_ATTRIBUTES(HIDDEN),
            )
        }
        .unwrap();
        let old = SystemTime::UNIX_EPOCH + Duration::from_hours(416_666);
        set_written(&src(&plain), old);

        let (copied, _) = fast(&[sb.src("tree")], &sb.dst(""));
        assert!(copied.failed.is_empty(), "{:?}", copied.failed);
        assert_eq!(copied.made.len(), 1);
        assert_eq!(fs::read(dst(&plain).join(r"in\a.txt")).unwrap(), b"a");
        let meta = fs::metadata(dst(&plain)).unwrap();
        assert_ne!(
            std::os::windows::fs::MetadataExt::file_attributes(&meta) & HIDDEN,
            0
        );
        assert_eq!(meta.modified().unwrap(), old);
        let mut left: Vec<&PathBuf> = copied.denied.iter().map(|d| &d.source).collect();
        left.sort();
        assert_eq!(left, [&src(&streams), &file]);
        assert!(
            copied
                .denied
                .iter()
                .all(|d| absent(&dst(d.source.strip_prefix(sb.0.join("src")).unwrap())))
        );
    }

    /// A folder on a drive that refuses to have another made like it is copied all the same, with
    /// everything in it.
    #[test]
    fn a_folder_that_cant_be_a_template_is_copied() {
        let sb = Scratch::new("template");
        sb.file(&format!(r"{NO_TEMPLATE}\{NO_TEMPLATE}-in\a.txt"), b"a");
        let (copied, _) = fast(&[sb.src(NO_TEMPLATE)], &sb.dst(""));
        assert!(copied.failed.is_empty(), "{:?}", copied.failed);
        assert!(copied.denied.is_empty());
        let inner = sb.dst(NO_TEMPLATE).join(format!(r"{NO_TEMPLATE}-in\a.txt"));
        assert_eq!(fs::read(inner).unwrap(), b"a");
    }

    #[test]
    fn a_tree_with_a_link_is_left_to_windows() {
        let sb = Scratch::new("link");
        let target = sb.file(r"linked\target.txt", b"t");
        // Symlinks need Developer Mode or elevation; without them there is nothing to test.
        if std::os::windows::fs::symlink_file(&target, sb.src(r"linked\link.txt")).is_err() {
            return;
        }
        let (copied, _) = fast(&[sb.src("linked")], &sb.dst(""));
        assert_eq!(copied.rest, [(0, sb.src("linked"))]);
        assert!(copied.made.is_empty());
        assert!(!sb.dst("linked").exists());
    }

    #[test]
    fn a_destination_inside_the_source_is_left_to_windows() {
        let sb = Scratch::new("inside");
        sb.file(r"outer\inner\a.txt", b"a");
        let (copied, _) = fast(&[sb.src("outer")], &sb.src(r"outer\inner"));
        assert_eq!(copied.rest, [(0, sb.src("outer"))]);
        assert!(!sb.src(r"outer\inner\outer").exists());
    }

    #[test]
    fn small_files_are_taken_from_each_folder_in_turn_after_the_big_ones() {
        let file = |folder: Option<usize>, size: u64| File {
            folder,
            item: 0,
            name: OsString::new(),
            size,
        };
        let plan = Plan {
            files: vec![
                file(Some(0), 1),
                file(Some(0), 1),
                file(Some(0), 1),
                file(Some(1), 1),
                file(Some(1), BIG_FILE),
                file(Some(2), 1),
                file(None, BIG_FILE * 2),
            ],
            ..Plan::default()
        };
        assert_eq!(plan.job_order(), [6, 4, 0, 3, 5, 1, 2]);
    }

    #[test]
    fn undo_lists_top_level_copies_in_the_order_of_their_sources() {
        let dest = Path::new(r"C:\d");
        let fast = Copied {
            made: vec![(0, dest.join("a")), (2, dest.join("c"))],
            rest: vec![(1, PathBuf::from(r"C:\s\b")), (3, PathBuf::from(r"C:\s\e"))],
            ..Copied::default()
        };
        let engine = Undo::Remove(vec![
            dest.join("b - Copy"),
            dest.join(r"b - Copy\inner.txt"),
            dest.join("e"),
        ]);
        assert_eq!(
            merged_undo(&fast, dest, Some(engine)),
            Some(Undo::Remove(vec![
                dest.join("a"),
                dest.join("b - Copy"),
                dest.join("c"),
                dest.join("e"),
                dest.join(r"b - Copy\inner.txt"),
            ]))
        );
        assert_eq!(
            merged_undo(&Copied::default(), dest, None),
            None,
            "nothing made"
        );
    }

    /// Timing for 10,000 small files in 100 folders, this engine against Windows'. Run with
    /// `cargo test -p arke-app --bin arke fast_copy_timing -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark: writes 20,000 files to %TEMP%"]
    #[expect(
        clippy::print_stderr,
        reason = "a benchmark run by hand prints its timings"
    )]
    fn fast_copy_timing() {
        let sb = Scratch::new("bench");
        for d in 0..100 {
            let dir = sb.src(&format!(r"bench\d{d:03}"));
            fs::create_dir_all(&dir).unwrap();
            for f in 0..100 {
                fs::write(dir.join(format!("f{f:03}.txt")), [b'x'; 200]).unwrap();
            }
        }
        let progress = OpProgress::default();
        let started = std::time::Instant::now();
        let copied = copy(&[sb.src("bench")], &sb.dst(""), &progress);
        let took = started.elapsed();
        eprintln!(
            "fast copy of 10,000 files: {took:?} ({} made, {} left to Windows, {} failed)",
            copied.made.len(),
            copied.rest.len(),
            copied.failed.len()
        );
        let engine_dest = sb.0.join("engine");
        fs::create_dir_all(&engine_dest).unwrap();
        let started = std::time::Instant::now();
        let result = crate::windows::fileops::perform(
            &FileOp::Copy {
                sources: vec![sb.src("bench")],
                dest: engine_dest.clone(),
            },
            None,
            true,
        );
        eprintln!(
            "IFileOperation copy of 10,000 files: {:?} ({:?})",
            started.elapsed(),
            result.as_ref().map_err(ToString::to_string)
        );
        assert_eq!(result.map_err(|e| e.to_string()), Ok(OpOutcome::Done));
        assert_eq!(
            fs::read_dir(engine_dest.join(r"bench\d099"))
                .unwrap()
                .count(),
            100
        );
        if copied.made.len() == 1 {
            assert_eq!(fs::read_dir(sb.dst(r"bench\d099")).unwrap().count(), 100);
        }
    }

    /// A tree copied to a real share (`ARKE_TEST_SHARE`, a UNC path the user can write to) is
    /// taken whole and lands as it was: big text that compresses, random bytes that don't, small
    /// files in a subfolder. Run by hand against a test machine's share.
    #[test]
    #[ignore = "needs a share: set ARKE_TEST_SHARE to a writable UNC folder"]
    #[expect(clippy::print_stderr, reason = "a check run by hand prints its timing")]
    fn a_tree_copied_to_a_share_is_taken_whole_and_lands_as_it_was() {
        let share = PathBuf::from(std::env::var_os("ARKE_TEST_SHARE").expect("ARKE_TEST_SHARE"));
        assert!(on_share(&share), "{}", share.display());
        let sb = Scratch::new("share");
        let line = b"Arke network fast copy test line, the same text again and again.\r\n";
        let text: Vec<u8> = line.iter().copied().cycle().take(64 << 20).collect();
        sb.file(r"net\text.txt", &text);
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let random: Vec<u8> = (0..8 << 20)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed.to_le_bytes()[0]
            })
            .collect();
        sb.file(r"net\random.bin", &random);
        for i in 0..200 {
            sb.file(
                &format!(r"net\small\f{i:03}.txt"),
                &text[i * 997..i * 997 + 4096],
            );
        }
        let dest = share.join(format!("arke-test-fastcopy-{}", std::process::id()));
        fs::create_dir_all(&dest).unwrap();
        let progress = OpProgress::default();
        let started = std::time::Instant::now();
        let copied = copy_with(&[sb.src("net")], &dest, &progress, true, true);
        let took = started.elapsed();
        eprintln!(
            "fast copy to {}: {took:?} ({} made, {} left to Windows, {} failed)",
            dest.display(),
            copied.made.len(),
            copied.rest.len(),
            copied.failed.len()
        );
        let landed = snapshot(&dest.join("net"));
        // And back from the share to a local drive.
        let started = std::time::Instant::now();
        let back = copy_with(&[dest.join("net")], &sb.dst(""), &progress, true, true);
        eprintln!(
            "fast copy from the share: {:?} ({} made, {} left to Windows, {} failed)",
            started.elapsed(),
            back.made.len(),
            back.rest.len(),
            back.failed.len()
        );
        let returned = snapshot(&sb.dst("net"));
        let wanted = snapshot(&sb.src("net"));
        fs::remove_dir_all(&dest).unwrap();
        for (what, done, tree) in [("to", &copied, &landed), ("from", &back, &returned)] {
            assert!(done.rest.is_empty(), "{what} the share: taken by fast copy");
            assert!(
                done.failed.is_empty(),
                "{what} the share: {:?}",
                done.failed
            );
            assert_eq!(done.made.len(), 1, "{what} the share");
            assert_eq!(tree.len(), wanted.len(), "{what} the share");
            for (got, want) in tree.iter().zip(&wanted) {
                assert_eq!(
                    (&got.0, &got.1),
                    (&want.0, &want.1),
                    "{what}: same names, bytes"
                );
            }
        }
    }

    /// An exclusive oplock held on `path` whose break is never acknowledged: anyone else opening
    /// the file waits in the kernel, as on a drive that doesn't answer. Let go when dropped.
    struct HeldOplock(
        windows::Win32::Foundation::HANDLE,
        #[expect(
            dead_code,
            reason = "held: the request completes into it when the oplock breaks"
        )]
        Box<windows::Win32::System::IO::OVERLAPPED>,
    );

    impl HeldOplock {
        fn hold(path: &Path) -> Self {
            use windows::Win32::Storage::FileSystem::{
                CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_SHARE_DELETE,
                FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
            };
            use windows::Win32::System::IO::DeviceIoControl;
            let name = HSTRING::from(path.as_os_str());
            // SAFETY: name is NUL-terminated; the handle is closed on drop.
            let handle = unsafe {
                CreateFileW(
                    &name,
                    FILE_GENERIC_READ.0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    None,
                )
            }
            .unwrap();
            // REQUEST_OPLOCK_INPUT_BUFFER: version 1, length 12, read|write|handle, request.
            let mut input = [0u8; 12];
            input[0..2].copy_from_slice(&1u16.to_le_bytes());
            input[2..4].copy_from_slice(&12u16.to_le_bytes());
            input[4..8].copy_from_slice(&7u32.to_le_bytes());
            input[8..12].copy_from_slice(&1u32.to_le_bytes());
            let mut output = [0u8; 24];
            output[0..2].copy_from_slice(&1u16.to_le_bytes());
            output[2..4].copy_from_slice(&24u16.to_le_bytes());
            let mut overlapped = Box::<windows::Win32::System::IO::OVERLAPPED>::default();
            // SAFETY: the buffers outlive the call; `overlapped` lives as long as the handle (the
            // request completes into it when the oplock breaks). `output` is only written then,
            // after this returns: leaked so it outlives that too.
            let granted = unsafe {
                DeviceIoControl(
                    handle,
                    0x0009_0240,
                    Some(input.as_ptr().cast()),
                    12,
                    Some(Box::leak(Box::new(output)).as_mut_ptr().cast()),
                    24,
                    None,
                    Some(&raw mut *overlapped),
                )
            };
            assert_eq!(
                granted.map_err(|e| e.code()),
                Err(windows::Win32::Foundation::ERROR_IO_PENDING.to_hresult()),
                "oplock granted"
            );
            Self(handle, overlapped)
        }
    }

    impl Drop for HeldOplock {
        fn drop(&mut self) {
            // SAFETY: opened in `hold`, closed once.
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.0) };
        }
    }

    // SAFETY: the handle and the request's OVERLAPPED are only used to let go, from any thread.
    unsafe impl Send for HeldOplock {}

    /// A copy stuck opening a file (an oplock nobody lets go, like a drive that doesn't answer) is
    /// cut short by Cancel: the open is cancelled and the copy returns at once. Run by hand: it
    /// depends on how `CopyFile2` opens its source, which differs between builds. Passed on x64
    /// Windows 11 build 26300 (back within 1 s of the cancel; 15 s without it); failed on the ARM
    /// test machine (build 28000, x64 emulated), where a plain open is cut short but
    /// `CopyFile2`'s isn't, so the app lets go of the job instead (`op_center.rs`).
    #[test]
    #[ignore = "depends on the Windows build's CopyFile2: run by hand"]
    fn a_copy_stuck_opening_a_file_returns_once_cancelled() {
        let sb = Scratch::new("stuck");
        // Big enough to report its progress as it goes, as a big file does (another way through
        // `CopyFile2`).
        let held = sb.file(r"in\held.bin", &vec![7u8; 4 << 20]);
        sb.file(r"in\a.txt", b"a");
        let holder = HeldOplock::hold(&held);
        let progress = OpProgress::default();
        let started = std::time::Instant::now();
        let took = std::thread::scope(|scope| {
            // Let go after a while in any case, so a failure doesn't hang the test run.
            let release = scope.spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(15));
                drop(holder);
            });
            scope.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(800));
                progress.cancel.store(true, Ordering::Relaxed);
            });
            let copied = copy_with(&[sb.src("in")], &sb.dst(""), &progress, false, true);
            let took = started.elapsed();
            assert!(copied.cancelled || !copied.failed.is_empty(), "{copied:?}");
            drop(release);
            took
        });
        assert!(
            took < std::time::Duration::from_secs(4),
            "returned {took:?} after the start, cancelled at 0.8 s"
        );
    }
}
