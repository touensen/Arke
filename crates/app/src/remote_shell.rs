// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Remote locations (SFTP, WebDAV) in the shell layer: [`RemoteShell`] wraps the Windows shell
//! and handles every call that involves a remote URL, so the explorer runs its usual file
//! operations (copy, move, rename, new folder, delete, open, clipboard) on servers too.
//!
//! - Copying in uploads, copying out downloads, moves on one server are renames. Name conflicts
//!   are settled with the user first, as for any copy or move (`explorer/conflicts.rs`); nothing
//!   is written over but a file the user chose to replace, and a name taken after that is
//!   refused.
//! - Deleting on a server is permanent (the explorer confirms first); there is no undo.
//! - Opening downloads to the cache under `%TEMP%` and opens that copy. Changes to it are not
//!   uploaded back.
//! - Shell-only features (context menu extensions, Explorer, terminals, shortcuts, icons read
//!   from the file) answer "not available" for remote paths.
//! - Phones and other portable devices go the same way, as far as each says it allows; what it
//!   doesn't is refused before anything is asked or written (`phone`, #737).
//!
//! It is also where places in archives ([`arke_core::archive_path`]) stop: every call with a path
//! asks whether that is one on this PC's file system before the Windows shell sees it. What comes
//! out of an archive does so in `unpack`, and file operations with one are in `archive_ops`.

mod archive_ops;
mod phone;
mod unpack;

pub(crate) use archive_ops::barred;
pub(crate) use phone::{device_allows, phone_access};
pub(crate) use unpack::{Staged, start as start_archives};

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use arke_core::archive_fs::ArchiveFs as _;
use arke_core::archive_path::{ArchivePath, in_archive};
use arke_core::archive_service::Archives;
use arke_core::failure::FailReason;
use arke_core::remote::RemoteUrl;
use arke_core::site::{Site, off_disk, site_of};
use arke_core::{Entry, EntryKind};
use arke_remote::{RemoteError, Remotes, TransferSink};
use parking_lot::Mutex;

use crate::shell::WindowRef;
use crate::shell::{
    ClipboardFiles, CloudPin, CloudScan, DragImage, DragImageRequest, DragOutEnd, FileOp, Found,
    ItemFailure, Landing, NetConnect, OpOutcome, OpProgress, PdfRender, PickRequest, Place, Placed,
    RecycledItem, Seen, SettledOp, Shell, ShellError, ShellMenu, Undo,
};

/// Largest file opened from a server (it is downloaded first).
const OPEN_MAX: u64 = 4 * 1024 * 1024 * 1024;
/// Most bytes downloaded to put remote items on the clipboard when they can't go there as
/// virtual files.
pub(crate) const STAGE_MAX: u64 = 512 * 1024 * 1024;

/// Where on which server `path` is. `None` doesn't make it a path on the disk: what goes on to
/// the Windows shell asks [`on_disk`] or [`off_disk`].
fn remote(path: &Path) -> Option<RemoteUrl> {
    RemoteUrl::from_path(path)
}

/// Lets only a path on this PC's file system on to the Windows shell.
fn on_disk(path: &Path) -> Result<(), ShellError> {
    match site_of(path) {
        Site::Disk => Ok(()),
        Site::Server(_) => Err(ShellError::NotOnRemote),
        Site::Archive(_) => Err(ShellError::NotInArchive),
        Site::Unknown => Err(std::io::Error::from(std::io::ErrorKind::NotFound).into()),
    }
}

/// [`on_disk`] for every one of `paths`.
fn all_on_disk(paths: &[PathBuf]) -> Result<(), ShellError> {
    paths.iter().try_for_each(|path| on_disk(path))
}

/// Progress of a remote transfer, written into the explorer's [`OpProgress`].
struct Sink<'a>(&'a OpProgress);

impl TransferSink for Sink<'_> {
    /// Asked before each item and between the pieces of a transfer: a paused job waits here.
    fn cancelled(&self) -> bool {
        self.0.wait_if_paused();
        self.0.cancel.load(Ordering::Relaxed)
    }
    fn add_bytes(&self, n: u64) {
        self.0.bytes.fetch_add(n, Ordering::Relaxed);
        self.0.add_work_done(n);
    }
}

impl Sink<'_> {
    fn item_done(&self) {
        self.0.done.fetch_add(1, Ordering::Relaxed);
    }
    fn add_total(&self, bytes: u64) {
        self.0.bytes_total.fetch_add(bytes, Ordering::Relaxed);
        self.0.grow_work_total(bytes, true);
    }
}

/// Name free in `taken` (lowercase names), Explorer style: `a (2).txt`, `folder (2)`.
pub(crate) fn free_name(name: &str, is_dir: bool, taken: &HashSet<String>) -> String {
    let exists = |n: &str| taken.contains(n);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !is_dir && !stem.is_empty() => {
            arke_core::path::unique_file_name(stem, ext, exists)
        }
        _ => arke_core::path::unique_name(name, exists),
    }
}

/// Local size of a file or folder tree (links are not followed into).
fn local_size(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_dir() {
        std::fs::read_dir(path).map_or(0, |rd| {
            rd.filter_map(Result::ok)
                .map(|e| local_size(&e.path()))
                .sum()
        })
    } else {
        std::fs::metadata(path).map_or(0, |m| m.len())
    }
}

/// Copies a local file or folder to `url` (which must not exist yet). Whether nothing was left
/// out: folder links aren't followed, so what they are in must not be deleted after a move.
fn upload_tree(
    remotes: &Remotes,
    local: &Path,
    url: &RemoteUrl,
    sink: &Sink<'_>,
) -> Result<bool, RemoteError> {
    if sink.cancelled() {
        return Err(RemoteError::Cancelled);
    }
    let meta = std::fs::symlink_metadata(local)?;
    if meta.is_dir() {
        let made = make_folder(remotes, url)?;
        let mut whole = true;
        for item in std::fs::read_dir(local)? {
            let item = item?;
            let name = item.file_name().to_string_lossy().into_owned();
            whole &= upload_tree(remotes, &item.path(), &url.join(&name), sink)?;
        }
        // Once nothing more goes into it; one that was there keeps its date.
        if made && let Ok(time) = meta.modified() {
            remotes.set_modified(url, time);
        }
        sink.item_done();
        return Ok(whole);
    }
    if meta.is_symlink() && std::fs::metadata(local).is_ok_and(|m| m.is_dir()) {
        // A folder link: skipped rather than followed (it may loop).
        return Ok(false);
    }
    let mut file = std::fs::File::open(local)?;
    let len = file.metadata()?.len();
    remotes.upload_file(local, url, &mut file, len, sink)?;
    sink.item_done();
    Ok(true)
}

/// Makes the folder `url` for a copy going into it; `false` when it was there.
fn make_folder(remotes: &Remotes, url: &RemoteUrl) -> Result<bool, RemoteError> {
    match remotes.mkdir(url) {
        Ok(()) => Ok(true),
        Err(RemoteError::Exists) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Copies a remote file or folder to `local` (which must not exist yet). Names a server keeps
/// apart can be one name here (`A.txt` and `a.txt`, `a:b` and `a?b`): each item in a folder gets
/// a name of its own, so none is written over another. Whether nothing was left out, as for
/// [`upload_tree`].
fn download_tree(
    remotes: &Remotes,
    url: &RemoteUrl,
    entry: &Entry,
    local: &Path,
    sink: &Sink<'_>,
) -> Result<bool, RemoteError> {
    fetch_tree(remotes, url, entry, local, sink, false)
}

/// [`download_tree`] for a move off a device: each file must come out of the size the device
/// gives it, or it is removed and the move stops there, the original kept (#737). Only for a
/// move: a device may hand a photo over in another format than it holds it in, which a copy
/// takes as it comes.
fn download_whole(
    remotes: &Remotes,
    url: &RemoteUrl,
    entry: &Entry,
    local: &Path,
    sink: &Sink<'_>,
) -> Result<bool, RemoteError> {
    fetch_tree(remotes, url, entry, local, sink, true)
}

/// [`download_tree`], with each file's size `checked`.
fn fetch_tree(
    remotes: &Remotes,
    url: &RemoteUrl,
    entry: &Entry,
    local: &Path,
    sink: &Sink<'_>,
    checked: bool,
) -> Result<bool, RemoteError> {
    if sink.cancelled() {
        return Err(RemoteError::Cancelled);
    }
    let mut whole = true;
    match entry.kind {
        EntryKind::Dir => {
            let made = std::fs::symlink_metadata(local).is_err();
            std::fs::create_dir_all(local)?;
            let mut taken = local_names(local);
            for child in remotes.list(url)? {
                if child.kind == EntryKind::File {
                    sink.add_total(child.size);
                }
                let place = own_place(&child, local, &mut taken);
                let inside = url.join(&child.name);
                whole &= fetch_tree(remotes, &inside, &child, &place, sink, checked)?;
            }
            // Once nothing more goes into it; one that was there keeps its date.
            if made && let Some(time) = entry.modified {
                let _ = arke_core::fs::set_modified(local, time);
            }
        }
        // A folder link on the server is not followed (it may loop).
        EntryKind::Link { is_dir: true } => return Ok(false),
        EntryKind::File | EntryKind::Link { is_dir: false } => {
            remotes.download_file(url, local, file_date(entry), sink)?;
            if checked {
                same_size(local, entry.size)?;
            }
        }
    }
    sink.item_done();
    Ok(whole)
}

/// The date a copy of the file `entry` is to have. A link's is the link's own, not that of the
/// file its contents come from.
fn file_date(entry: &Entry) -> Option<SystemTime> {
    entry.modified.filter(|_| entry.kind == EntryKind::File)
}

/// Removes the copy `local` that didn't come out of `size` bytes, and says so.
fn same_size(local: &Path, size: u64) -> Result<(), RemoteError> {
    if std::fs::metadata(local).is_ok_and(|meta| meta.len() == size) {
        return Ok(());
    }
    let _ = std::fs::remove_file(local);
    Err(RemoteError::Incomplete)
}

/// Where the server's `entry` goes in the local folder `dir`: under a Windows name that isn't in
/// `taken` (lowercase names), which it is added to, and that nothing there has (Windows may hold
/// two names for one that differ in lowercase).
fn own_place(entry: &Entry, dir: &Path, taken: &mut HashSet<String>) -> PathBuf {
    loop {
        let name = free_name(
            &arke_remote::hub::local_name(&entry.name),
            entry.is_dir_like(),
            taken,
        );
        taken.insert(name.to_lowercase());
        let place = dir.join(name);
        if std::fs::symlink_metadata(&place).is_err() {
            return place;
        }
    }
}

/// Copies a remote file or folder to `to` on a server (which must not exist yet), each file
/// through the local folder `stage`, so every item keeps the name the server gave it. Whether
/// nothing was left out, as for [`upload_tree`]. With `checked`, for a move off a device, each
/// file must arrive in the stage whole first ([`download_whole`]).
fn copy_between(
    remotes: &Remotes,
    from: &RemoteUrl,
    entry: &Entry,
    to: &RemoteUrl,
    stage: &Path,
    sink: &Sink<'_>,
    checked: bool,
) -> Result<bool, RemoteError> {
    if sink.cancelled() {
        return Err(RemoteError::Cancelled);
    }
    match entry.kind {
        EntryKind::Dir => {
            let made = make_folder(remotes, to)?;
            let mut whole = true;
            for child in remotes.list(from)? {
                if child.kind == EntryKind::File {
                    sink.add_total(child.size);
                }
                let (from, to) = (from.join(&child.name), to.join(&child.name));
                whole &= copy_between(remotes, &from, &child, &to, stage, sink, checked)?;
            }
            if made && let Some(time) = entry.modified {
                remotes.set_modified(to, time);
            }
            sink.item_done();
            Ok(whole)
        }
        // Not followed (it may loop).
        EntryKind::Link { is_dir: true } => Ok(false),
        EntryKind::File | EntryKind::Link { is_dir: false } => {
            let local = stage.join("file");
            // The upload dates the copy by this one.
            remotes.download_file(from, &local, file_date(entry), sink)?;
            if checked {
                same_size(&local, entry.size)?;
            }
            let whole = upload_tree(remotes, &local, to, sink)?;
            std::fs::remove_file(&local)?;
            Ok(whole)
        }
    }
}

/// A name beside `url` nothing else uses, for something on its way in or out.
fn beside(url: &RemoteUrl, what: &str) -> Result<RemoteUrl, RemoteError> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let folder = url.parent().ok_or(RemoteError::NotFound)?;
    Ok(folder.join(&format!("arke-{what}-{stamp}-{n}.tmp")))
}

/// Puts `new`, already on the server, in the place of what is at `url`. That is renamed out of
/// the way first and deleted last, and put back if `new` can't take its place.
fn swap_in(remotes: &Remotes, new: &RemoteUrl, url: &RemoteUrl) -> Result<(), RemoteError> {
    let old = beside(url, "old")?;
    remotes.rename(url, &old)?;
    if let Err(e) = remotes.rename(new, url) {
        if let Err(back) = remotes.rename(&old, url) {
            log::error!("{url} could not be put back, it is now {old}: {back}");
        }
        return Err(e);
    }
    // Not stopped by a cancel: half of the old folder would stay under its odd name.
    remotes.delete(&old, &arke_remote::hub::NoProgress)
}

/// Writes to `url` with `put`; with something there to replace (`replace`), to a name beside it
/// first, so a transfer that fails or is cancelled leaves the old one as it was.
fn put_remote(
    remotes: &Remotes,
    url: &RemoteUrl,
    replace: bool,
    put: impl FnOnce(&RemoteUrl) -> Result<bool, RemoteError>,
) -> Result<bool, RemoteError> {
    if !replace {
        return put(url);
    }
    // A device that can't rename has no way to put a file beside the old one and swap them: the
    // old one is deleted, then the new one written (#2281).
    if url.scheme.is_mtp()
        && remotes
            .phone_access(url)
            .is_some_and(|access| !access.rename)
    {
        remotes.delete(url, &arke_remote::hub::NoProgress)?;
        return put(url);
    }
    let part = beside(url, "new")?;
    let result = put(&part).and_then(|whole| swap_in(remotes, &part, url).map(|()| whole));
    if result.is_err() {
        // Nothing there any more when it took its place.
        let _ = remotes.delete(&part, &arke_remote::hub::NoProgress);
    }
    result
}

/// A moved item whose original stays: folder links in it weren't copied.
fn kept_for_links(source: &Path) -> ItemFailure {
    ItemFailure::new(
        source.to_path_buf(),
        FailReason::Other,
        t!("error.links_not_copied").into_owned(),
    )
}

/// Lowercase names already in a local folder.
pub(crate) fn local_names(dir: &Path) -> HashSet<String> {
    std::fs::read_dir(dir).map_or_default(|rd| {
        rd.filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().to_lowercase())
            .collect()
    })
}

// ───────────────────────── Virtual files (#529) ─────────────────────────

/// Longest relative name a file descriptor holds (`cFileName`: 260 units with the terminator).
const MAX_VIRTUAL_NAME: usize = 259;

/// Where an item is that another program gets as a virtual file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    /// On a server or a phone.
    Server(RemoteUrl),
    Archive(ArchivePath),
}

impl Origin {
    fn of(path: &Path) -> Option<Self> {
        match site_of(path) {
            Site::Server(url) => Some(Self::Server(url)),
            Site::Archive(place) => Some(Self::Archive(place)),
            Site::Disk | Site::Unknown => None,
        }
    }

    fn join(&self, name: &str) -> Self {
        match self {
            Self::Server(url) => Self::Server(url.join(name)),
            Self::Archive(place) => Self::Archive(place.join(name)),
        }
    }

    /// The server's address; `None` in an archive.
    pub(crate) const fn url(&self) -> Option<&RemoteUrl> {
        match self {
            Self::Server(url) => Some(url),
            Self::Archive(_) => None,
        }
    }
}

impl std::fmt::Display for Origin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Server(url) => write!(f, "{url}"),
            Self::Archive(place) => write!(f, "{place}"),
        }
    }
}

/// What items for other programs are listed and read from.
#[derive(Clone, Copy)]
pub(crate) struct Sites<'a> {
    remotes: &'a Remotes,
    archives: Option<&'a Archives>,
}

impl Sites<'_> {
    fn stat(self, item: &Origin) -> Result<Entry, RemoteError> {
        match item {
            Origin::Server(url) => self.remotes.stat(url),
            Origin::Archive(place) => Ok(self.archives()?.stat(place)?),
        }
    }

    fn list(self, folder: &Origin) -> Result<Vec<Entry>, RemoteError> {
        match folder {
            Origin::Server(url) => self.remotes.list(url),
            Origin::Archive(place) => {
                let entries = self.archives()?.list(place)?;
                Ok(entries.collect::<std::io::Result<_>>()?)
            }
        }
    }

    fn archives(&self) -> Result<&Archives, RemoteError> {
        self.archives.ok_or(RemoteError::NotFound)
    }
}

/// One file or folder of remote items handed to another program as a virtual file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VirtualItem {
    /// Where it goes in the target folder: a Windows name for each level, joined by `\`.
    pub(crate) rel: String,
    /// The file on the server or in the archive; `None` for a folder.
    pub(crate) url: Option<Origin>,
    /// Bytes, for files whose size is listed.
    pub(crate) size: Option<u64>,
    pub(crate) modified: Option<SystemTime>,
}

impl VirtualItem {
    pub(crate) const fn is_dir(&self) -> bool {
        self.url.is_none()
    }
}

/// An item given, and the part of [`Listing::items`] it is.
#[derive(Debug)]
#[cfg_attr(
    all(not(windows), not(test)),
    expect(
        dead_code,
        reason = "virtual files for other programs are Windows only (#529)"
    )
)]
pub(crate) struct Top {
    pub(crate) url: Origin,
    /// The item as it was given (the path the panes show it under).
    pub(crate) path: PathBuf,
    pub(crate) range: std::ops::Range<usize>,
    /// Nothing under it was left out (a folder link, a name too long).
    pub(crate) whole: bool,
}

/// Every file and folder of some remote items, each folder before what is in it.
#[derive(Debug, Default)]
pub(crate) struct Listing {
    pub(crate) items: Vec<VirtualItem>,
    pub(crate) tops: Vec<Top>,
    /// The zone of the internet an archive they are in came from, for the program that takes them
    /// to mark the files with.
    #[cfg(windows)]
    pub(crate) zone: Option<u32>,
    /// Per item: a program read all of its bytes (folders: from the start).
    read: Vec<std::sync::atomic::AtomicBool>,
    /// A program said it moved the items (a cut): each original goes once it is read in full.
    #[cfg_attr(
        all(not(windows), not(test)),
        expect(
            dead_code,
            reason = "virtual files for other programs are Windows only (#529)"
        )
    )]
    moved_out: std::sync::atomic::AtomicBool,
    /// Per top: its original was handed over for deletion already.
    taken: Vec<std::sync::atomic::AtomicBool>,
}

#[cfg_attr(
    all(not(windows), not(test)),
    expect(
        dead_code,
        reason = "virtual files for other programs are Windows only (#529)"
    )
)]
impl Listing {
    /// A program read all of item `index`.
    pub(crate) fn mark_read(&self, index: usize) {
        if let Some(read) = self.read.get(index) {
            read.store(true, Ordering::Relaxed);
        }
    }

    /// Whether a program read all of item `index`.
    pub(crate) fn was_read(&self, index: usize) -> bool {
        self.read
            .get(index)
            .is_some_and(|read| read.load(Ordering::Relaxed))
    }

    /// The items given on a server that a program read in full, all of what is under them
    /// included: after it moved them, only these originals may be deleted.
    pub(crate) fn fully_read(&self) -> Vec<RemoteUrl> {
        self.tops
            .iter()
            .filter(|top| top.whole && !top.range.is_empty())
            .filter(|top| top.range.clone().all(|i| self.was_read(i)))
            .filter_map(|top| top.url.url().cloned())
            .collect()
    }

    /// Records that a program moved the items; whether it had said so before.
    pub(crate) fn set_moved_out(&self) -> bool {
        self.moved_out.swap(true, Ordering::Relaxed)
    }

    /// Whether a program said it moved the items.
    pub(crate) fn moved_out(&self) -> bool {
        self.moved_out.load(Ordering::Relaxed)
    }

    /// The items given that are read in full (as [`Self::fully_read`]) and not handed over for
    /// deletion yet, with their paths; each is handed over once.
    pub(crate) fn take_fully_read(&self) -> Vec<(Origin, PathBuf)> {
        self.tops
            .iter()
            .zip(&self.taken)
            .filter(|(top, _)| top.whole && !top.range.is_empty())
            .filter(|(top, _)| top.range.clone().all(|i| self.was_read(i)))
            .filter(|(_, taken)| !taken.swap(true, Ordering::Relaxed))
            .map(|(top, _)| (top.url.clone(), top.path.clone()))
            .collect()
    }
}

/// Lists remote items as virtual files: each one, and everything under a folder. Folder links
/// are not followed (they may loop); names too long for a descriptor are left out. Background
/// thread.
pub(crate) fn list_virtual(sites: Sites<'_>, sources: &[PathBuf]) -> Result<Listing, RemoteError> {
    let mut listing = Listing::default();
    let mut taken = HashSet::new();
    for source in sources {
        let url = Origin::of(source).ok_or(RemoteError::NotFound)?;
        #[cfg(windows)]
        if let Origin::Archive(place) = &url {
            listing.zone = listing.zone.max(Archives::zone(place));
        }
        let entry = sites.stat(&url)?;
        let name = free_name(
            &arke_remote::hub::local_name(&entry.name),
            entry.is_dir_like(),
            &taken,
        );
        taken.insert(name.to_lowercase());
        let start = listing.items.len();
        let whole = list_tree(sites, &url, &entry, name, &mut listing.items)?;
        let range = start..listing.items.len();
        listing.tops.push(Top {
            url,
            path: source.clone(),
            range,
            whole,
        });
    }
    listing.read = listing
        .items
        .iter()
        .map(|item| std::sync::atomic::AtomicBool::new(item.is_dir()))
        .collect();
    listing.taken = listing
        .tops
        .iter()
        .map(|_| std::sync::atomic::AtomicBool::new(false))
        .collect();
    Ok(listing)
}

/// Adds `entry` as `rel`, and what is in it; whether nothing was left out.
fn list_tree(
    sites: Sites<'_>,
    url: &Origin,
    entry: &Entry,
    rel: String,
    out: &mut Vec<VirtualItem>,
) -> Result<bool, RemoteError> {
    if rel.encode_utf16().count() > MAX_VIRTUAL_NAME {
        log::warn!("not handed to another program, the name is too long: {rel}");
        return Ok(false);
    }
    match entry.kind {
        EntryKind::Dir => {
            let mut whole = true;
            let mut taken = HashSet::new();
            out.push(VirtualItem {
                rel: rel.clone(),
                url: None,
                size: None,
                modified: entry.modified,
            });
            for child in sites.list(url)? {
                let name = free_name(
                    &arke_remote::hub::local_name(&child.name),
                    child.is_dir_like(),
                    &taken,
                );
                taken.insert(name.to_lowercase());
                let child_url = url.join(&child.name);
                whole &= list_tree(sites, &child_url, &child, format!("{rel}\\{name}"), out)?;
            }
            Ok(whole)
        }
        // A folder link on the server is not followed (it may loop).
        EntryKind::Link { is_dir: true } => Ok(false),
        EntryKind::File | EntryKind::Link { is_dir: false } => {
            out.push(VirtualItem {
                rel,
                url: Some(url.clone()),
                size: (entry.kind == EntryKind::File).then_some(entry.size),
                modified: entry.modified,
            });
            Ok(true)
        }
    }
}

/// Remote items copied, cut or dragged to other programs as virtual files (#529): listed when a
/// program first asks what they are, read from the server only as it reads their bytes. Items in
/// archives are copied and dragged the same way (#515).
pub(crate) struct RemoteItems {
    pub(crate) remotes: Arc<Remotes>,
    archives: Option<Arc<Archives>>,
    /// The pass over the archives whose files can't be read one by one, once one of them is.
    #[cfg(any(windows, test))]
    unpacking: Mutex<Option<Arc<unpacking::Unpacking>>>,
    /// The items given (remote paths), in order.
    pub(crate) sources: Vec<PathBuf>,
    /// Cut: a program that moves them may have the originals deleted.
    #[cfg_attr(
        all(not(windows), not(test)),
        expect(
            dead_code,
            reason = "virtual files for other programs are Windows only (#529)"
        )
    )]
    pub(crate) cut: bool,
    listing: Mutex<Option<Arc<Listing>>>,
}

impl RemoteItems {
    pub(crate) fn new(remotes: Arc<Remotes>, sources: Vec<PathBuf>, cut: bool) -> Arc<Self> {
        Self::with_archives(remotes, None, sources, cut)
    }

    /// [`Self::new`] for items that may be in archives too.
    pub(crate) fn with_archives(
        remotes: Arc<Remotes>,
        archives: Option<Arc<Archives>>,
        sources: Vec<PathBuf>,
        cut: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            remotes,
            archives,
            #[cfg(any(windows, test))]
            unpacking: Mutex::new(None),
            sources,
            cut,
            listing: Mutex::new(None),
        })
    }

    /// The first of the items whose archive needs a password nobody has given yet: nothing of it
    /// can be read. Background thread.
    pub(crate) fn locked(&self) -> Option<&PathBuf> {
        let archives = self.archives.as_ref()?;
        self.sources.iter().find(|path| {
            ArchivePath::from_path(path).is_some_and(|place| archives.needs_password(&place))
        })
    }

    /// Deletes `places`, which another program moved out of their zip. Links aren't given to it,
    /// so a folder stays where there are any. Background thread.
    #[cfg(windows)]
    pub(crate) fn delete_moved(&self, places: &[&ArchivePath]) -> Result<(), RemoteError> {
        use arke_core::archive::ZipChange;
        let (Some(archives), Some(first)) = (&self.archives, places.first()) else {
            return Ok(());
        };
        let never = std::sync::atomic::AtomicBool::new(false);
        let job = arke_core::archive_service::Job::quiet(&never);
        let plan = &mut |tree: &arke_core::archive::ArchiveTree| {
            let left_out = tree.left_out();
            let links = left_out.links + left_out.unsafe_names > 0;
            let items = places.iter().filter_map(|place| tree.find(place.inner()));
            let items = items.filter(|id| !(links && tree.node(*id).is_dir));
            let path = |id| ZipChange::Delete {
                path: tree.path(id),
            };
            Ok(items.map(path).collect())
        };
        archives
            .change(first, plan, &job)
            .map(drop)
            .map_err(unpack::as_remote)
    }

    /// Hands item `index` of `listing` to `out`: from the server as it comes, out of a zip as it
    /// is unpacked, and out of any other archive once it is there. Background thread.
    #[cfg(any(windows, test))]
    pub(crate) fn send(
        &self,
        listing: &Listing,
        index: usize,
        out: &mut (dyn std::io::Write + Send),
        sink: &dyn TransferSink,
    ) -> Result<(), RemoteError> {
        let item = listing.items.get(index).and_then(|item| item.url.as_ref());
        match item.ok_or(RemoteError::NotFound)? {
            Origin::Server(url) => self.remotes.download_to(url, out, sink),
            Origin::Archive(place) if Archives::is_direct(place) => {
                let archives = self.archives.as_ref().ok_or(RemoteError::NotFound)?;
                // Ended by `out`, which fails once the program is done with the file.
                let cancel = std::sync::atomic::AtomicBool::new(false);
                archives
                    .pour(place, out, &cancel)
                    .map_err(unpack::as_remote)
            }
            Origin::Archive(_) => self.unpacking(listing)?.read(index, out, sink),
        }
    }

    /// The pass over the archives for all the files in `listing` that need one: started by the
    /// first that is read, and again when nobody read for a while.
    #[cfg(any(windows, test))]
    fn unpacking(&self, listing: &Listing) -> Result<Arc<unpacking::Unpacking>, RemoteError> {
        let archives = self.archives.as_ref().ok_or(RemoteError::NotFound)?;
        let mut slot = self.unpacking.lock();
        if let Some(running) = slot.as_ref().filter(|running| !running.given_up()) {
            return Ok(Arc::clone(running));
        }
        let files: Vec<(usize, ArchivePath)> = listing
            .items
            .iter()
            .enumerate()
            .filter_map(|(n, item)| match &item.url {
                Some(Origin::Archive(place)) if !Archives::is_direct(place) => {
                    Some((n, place.clone()))
                }
                _ => None,
            })
            .collect();
        let started = unpacking::Unpacking::start(archives, &self.remotes, &files)?;
        let started = Arc::new(started);
        *slot = Some(Arc::clone(&started));
        drop(slot);
        Ok(started)
    }

    /// The listing, made from the server on the first call (one caller lists, the others wait
    /// for it). Background thread.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "held while listing, so the other callers wait for this one instead of listing too"
    )]
    pub(crate) fn listing(&self) -> Result<Arc<Listing>, RemoteError> {
        let mut slot = self.listing.lock();
        if let Some(listing) = &*slot {
            return Ok(Arc::clone(listing));
        }
        let sites = Sites {
            remotes: &self.remotes,
            archives: self.archives.as_deref(),
        };
        let listing = Arc::new(list_virtual(sites, &self.sources)?);
        *slot = Some(Arc::clone(&listing));
        Ok(listing)
    }

    /// The listing if it is made already; never waits.
    #[cfg_attr(
        all(not(windows), not(test)),
        expect(
            dead_code,
            reason = "virtual files for other programs are Windows only (#529)"
        )
    )]
    pub(crate) fn listed(&self) -> Option<Arc<Listing>> {
        self.listing.try_lock().and_then(|slot| slot.clone())
    }
}

/// What is said about remote items downloaded for a program they were dropped on, which only
/// takes files with a path (#1433).
#[cfg_attr(
    not(windows),
    expect(dead_code, reason = "drags of remote items are Windows only (#529)")
)]
pub(crate) enum DropCopy {
    /// The download started; the progress can cancel it.
    Started(Arc<OpProgress>),
    Ended(Result<OpOutcome, ShellError>),
}

#[cfg_attr(
    not(windows),
    expect(dead_code, reason = "drags of remote items are Windows only (#529)")
)]
impl RemoteItems {
    /// A new staging folder and where the items' copies go in it; `None` without a listing or the
    /// folder.
    pub(crate) fn drop_places(&self) -> Option<(PathBuf, Vec<PathBuf>)> {
        let listing = self.listed()?;
        let dir = stage_dir(&self.remotes)
            .inspect_err(|err| log::warn!("no staging folder for a drop: {err}"))
            .ok()?;
        let paths = listing
            .tops
            .iter()
            .filter(|top| !top.range.is_empty())
            .filter_map(|top| listing.items.get(top.range.start))
            .map(|item| dir.join(&item.rel))
            .collect();
        Some((dir, paths))
    }

    /// Whether the items can be downloaded for a program that wants files: something is there,
    /// and no more than a file opened from a server may have.
    pub(crate) fn fit_a_drop(&self) -> bool {
        self.listed().is_some_and(|listing| {
            let bytes: u64 = listing.items.iter().filter_map(|item| item.size).sum();
            !listing.items.is_empty() && bytes <= OPEN_MAX
        })
    }

    /// Downloads the items to `paths` (from [`Self::drop_places`]). Background thread.
    pub(crate) fn download_for_drop(
        &self,
        paths: &[PathBuf],
        progress: &OpProgress,
    ) -> Result<(), RemoteError> {
        let listing = self.listed().ok_or(RemoteError::NotFound)?;
        let sink = Sink(progress);
        // What comes out of archives does so in one pass, which counts its own bytes.
        let mut packed: Vec<(ArchivePath, PathBuf)> = Vec::new();
        // Dated last, once nothing more goes into them.
        let mut folders: Vec<(PathBuf, SystemTime)> = Vec::new();
        let on_servers = listing
            .items
            .iter()
            .filter(|item| matches!(item.url, Some(Origin::Server(_))));
        sink.add_total(on_servers.filter_map(|item| item.size).sum());
        let tops = listing.tops.iter().filter(|top| !top.range.is_empty());
        for (top, path) in tops.zip(paths) {
            for index in top.range.clone() {
                let item = &listing.items[index];
                if sink.cancelled() {
                    return Err(RemoteError::Cancelled);
                }
                // `rel` starts with the name `path` ends with.
                let below = item.rel.split_once('\\').map_or("", |(_, below)| below);
                let place = if below.is_empty() {
                    path.clone()
                } else {
                    path.join(below)
                };
                match &item.url {
                    None => {
                        std::fs::create_dir_all(&place)?;
                        folders.extend(item.modified.map(|time| (place, time)));
                    }
                    Some(Origin::Server(url)) => {
                        self.remotes
                            .download_file(url, &place, item.modified, &sink)?;
                    }
                    Some(Origin::Archive(inner)) => {
                        packed.push((inner.clone(), place));
                        continue;
                    }
                }
                sink.item_done();
            }
        }
        if !packed.is_empty() {
            let archives = self.archives.as_ref().ok_or(RemoteError::NotFound)?;
            let meter = unpack::Meter::new(progress);
            let report = |now| meter.report(now);
            let job = arke_core::archive_service::Job {
                progress: &report,
                ..arke_core::archive_service::Job::quiet(&progress.cancel)
            };
            archives
                .take_out(&packed, &|_| {}, &job)
                .map_err(unpack::as_remote)?;
        }
        for (folder, time) in folders {
            let _ = arke_core::fs::set_modified(&folder, time);
        }
        Ok(())
    }
}

/// A fresh folder under the cache for one staging (clipboard, drag out, copy between servers).
fn stage_dir(remotes: &Remotes) -> std::io::Result<PathBuf> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let dir = remotes
        .cache_dir()
        .join("staged")
        .join(format!("{stamp}-{n}"));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// A staging folder that is deleted when this is dropped, unless [`Self::keep`] is called: a
/// staging that fails partway leaves nothing behind (#529).
struct StageGuard(Option<PathBuf>);

impl StageGuard {
    /// The folder stays (its copies are in use).
    fn keep(&mut self) {
        self.0 = None;
    }
}

impl Drop for StageGuard {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take()
            && let Err(err) = std::fs::remove_dir_all(&dir)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            log::info!("staging folder {} not removed: {err}", dir.display());
        }
    }
}

/// Downloads remote items into a new staging folder and returns their local copies, in order
/// (local paths pass through). Refuses past `max` bytes in total. If anything fails, the
/// staging folder is deleted again. Background thread.
pub(crate) fn stage_local_copies(
    remotes: &Remotes,
    paths: &[PathBuf],
    max: u64,
) -> Result<Vec<PathBuf>, RemoteError> {
    let progress = OpProgress::default();
    let sink = Sink(&progress);
    let mut staged = StageGuard(None);
    let mut taken = HashSet::new();
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let Some(url) = remote(path) else {
            out.push(path.clone());
            continue;
        };
        let entry = remotes.stat(&url)?;
        if progress.bytes.load(Ordering::Relaxed) + entry.size > max {
            return Err(RemoteError::TooLarge);
        }
        let dir = if let Some(d) = &staged.0 {
            d.clone()
        } else {
            let d = stage_dir(remotes)?;
            staged.0 = Some(d.clone());
            d
        };
        let local = own_place(&entry, &dir, &mut taken);
        download_tree(remotes, &url, &entry, &local, &sink)?;
        if progress.bytes.load(Ordering::Relaxed) > max {
            return Err(RemoteError::TooLarge);
        }
        out.push(local);
    }
    staged.keep();
    Ok(out)
}

/// How long copies in the download cache are kept: older ones go at the next start (#529).
const CACHE_MAX_AGE: Duration = Duration::from_hours(24);

/// Deletes what earlier runs left in the download cache `dir` (#529): staging folders older
/// than [`CACHE_MAX_AGE`] (copies made for the clipboard or a drag out), and downloaded copies
/// (opened files, previews) not used for as long and not open in a program now. Only touches
/// the folders Arke makes there. Background thread.
pub(crate) fn prune_cache(dir: &Path, now: SystemTime) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == "staged" {
            prune_staged(&entry.path(), now);
        } else if is_fetch_folder(&name) {
            prune_fetched(&entry.path(), now);
        }
    }
}

/// Whether `time` is longer ago than [`CACHE_MAX_AGE`]; unknown times are not.
fn is_stale(time: Option<SystemTime>, now: SystemTime) -> bool {
    time.is_some_and(|t| now.duration_since(t).is_ok_and(|age| age > CACHE_MAX_AGE))
}

/// The download cache's folders are named by 16 hex digits of a hash (`Remotes::fetch`).
fn is_fetch_folder(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// When a staging folder was made, from its name (`<milliseconds since 1970>-<n>`, see
/// [`stage_dir`]).
fn staged_time(name: &str) -> Option<SystemTime> {
    let millis: u64 = name.split_once('-')?.0.parse().ok()?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_millis(millis))
}

fn prune_staged(staged: &Path, now: SystemTime) {
    let Ok(read) = std::fs::read_dir(staged) else {
        return;
    };
    for entry in read.flatten() {
        let time = staged_time(&entry.file_name().to_string_lossy())
            .or_else(|| entry.metadata().ok().and_then(|m| m.created().ok()));
        if !is_stale(time, now) {
            continue;
        }
        let path = entry.path();
        let removed = if entry.file_type().is_ok_and(|t| t.is_dir()) {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if let Err(err) = removed {
            log::info!("old staging {} not removed: {err}", path.display());
        }
    }
}

fn prune_fetched(folder: &Path, now: SystemTime) {
    let Ok(read) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in read.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        // Last used: downloaded (created), or found in the cache again (`Remotes::fetch` sets
        // the access time then, as Windows may not keep it).
        let used = [meta.created().ok(), meta.accessed().ok()]
            .into_iter()
            .flatten()
            .max();
        let path = entry.path();
        if meta.is_file()
            && is_stale(used, now)
            && !in_use(&path)
            && let Err(err) = std::fs::remove_file(&path)
        {
            log::debug!("old download {} not removed: {err}", path.display());
        }
    }
    // An old folder left empty goes too (a new one may be about to get a download).
    let made = std::fs::metadata(folder).and_then(|m| m.created()).ok();
    if is_stale(made, now) {
        let _ = std::fs::remove_dir(folder);
    }
}

/// Whether a program has the file open: opening it without sharing then fails.
fn in_use(path: &Path) -> bool {
    crate::platform::sys::file_in_use(path)
}

/// HTTP that always fails (WinHTTP unavailable, tests).
struct NoHttp;

impl arke_remote::dav::Transport for NoHttp {
    fn send(
        &self,
        _: arke_remote::dav::Request<'_>,
        _: &mut dyn std::io::Write,
        _: arke_remote::dav::Progress<'_>,
    ) -> Result<u16, RemoteError> {
        Err(RemoteError::Server("HTTP is unavailable".into()))
    }
}

/// Windows' phones and other devices, or in a `demo-devices` build a made-up one
/// ([`crate::demo_phone`]).
fn system_portable() -> Arc<dyn arke_remote::mtp::Portable> {
    let system: Arc<dyn arke_remote::mtp::Portable> =
        Arc::new(crate::platform::sys::SystemPortable::new());
    #[cfg(feature = "demo-devices")]
    let system = crate::demo_phone::portable(system);
    system
}

/// The app's remote hub: host keys in `%APPDATA%\Arke\known_hosts`, downloads
/// under `%TEMP%\Arke\remote`, passwords in Credential Manager. Applies the saved locations' key
/// files. Touches no network.
pub(crate) fn start(
    store: &gpui::Entity<crate::settings::SettingsStore>,
    cx: &gpui::App,
) -> Arc<Remotes> {
    let known_hosts = crate::paths::known_hosts_file();
    let transport: Arc<dyn arke_remote::dav::Transport> =
        match crate::platform::sys::webdav_transport() {
            Some(http) => http,
            None => Arc::new(NoHttp),
        };
    let remotes = Remotes::new(arke_remote::RemotesConfig {
        known_hosts,
        cache_dir: crate::paths::remote_cache_dir(),
        secrets: Arc::new(crate::platform::sys::SystemSecrets),
        transport,
        portable: system_portable(),
    });
    remotes.set_name_encoding(crate::platform::sys::ansi_encoding());
    phone::keep_book(&remotes);
    let mut places = Vec::new();
    for place in &store.read(cx).settings.remote_places {
        if let Some(url) = remote(&place.url) {
            remotes.set_key_file(&url, place.key_file.clone());
            places.push(url);
        }
    }
    // Passwords saved by host alone, before 0.12.3, go under their location's name.
    crate::explorer::spawn_thread("remote-saved-passwords", move || {
        use arke_remote::creds::SecretStore as _;
        crate::platform::sys::SystemSecrets.adopt_host_passwords(&places);
    });
    for origin in &store.read(cx).settings.insecure_http {
        if let Some(url) = remote(Path::new(origin)) {
            remotes.set_insecure_allowed(&url, true);
        }
    }
    for (origin, servers) in &store.read(cx).settings.dav_redirects {
        if let Some(url) = remote(Path::new(origin)) {
            for server in servers {
                remotes.set_redirect_allowed(&url, server, true);
            }
        }
    }
    let cache = remotes.cache_dir().to_path_buf();
    crate::explorer::spawn_thread("remote-cache-prune", move || {
        prune_cache(&cache, SystemTime::now());
    });
    let (changed, folders) = flume::unbounded::<PathBuf>();
    if CHANGED.set(changed).is_ok() {
        cx.spawn(async move |cx| {
            while let Ok(folder) = folders.recv_async().await {
                cx.update(|cx| crate::workspace::reload_remote_everywhere(&folder, cx));
            }
        })
        .detach();
    }
    remotes
}

/// Where [`changed_elsewhere`] sends folders, for the UI ([`start`]).
static CHANGED: std::sync::OnceLock<flume::Sender<PathBuf>> = std::sync::OnceLock::new();

/// A remote folder changed outside Arke's own operations: a program moved cut items out of it
/// (#529). Servers send no change notifications, so the panes showing it relist, as after an
/// operation of Arke's. Any thread.
#[cfg_attr(
    not(windows),
    expect(
        dead_code,
        reason = "virtual files for other programs are Windows only (#529)"
    )
)]
pub(crate) fn changed_elsewhere(folder: PathBuf) {
    if let Some(changed) = CHANGED.get() {
        let _ = changed.send(folder);
    }
}

/// Whether the user allowed sending the password over plain http to the server of `path`.
/// Menus use this to offer [`revoke_insecure_http`] only where it applies.
pub(crate) fn insecure_http_allowed(remotes: &Remotes, path: &Path) -> bool {
    remote(path).is_some_and(|url| remotes.insecure_allowed(&url))
}

/// Takes back the plain-http allowance for the server of `path` (a saved location's menu
/// entry "Require a secure connection"). The next sign-in over http asks again.
pub(crate) fn revoke_insecure_http(remotes: &Remotes, path: &Path, cx: &mut gpui::App) {
    let Some(url) = remote(path) else {
        return;
    };
    remotes.set_insecure_allowed(&url, false);
    let origin = url.origin();
    crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
        s.update(|st| st.set_insecure_http(&origin, false), cx);
    });
}

/// Lets the location of `path` be sent on to `server` from now on, as the user agreed (#381):
/// followed without the sign-in, and remembered in the settings.
pub(crate) fn allow_redirect(remotes: &Remotes, path: &Path, server: &str, cx: &mut gpui::App) {
    let Some(url) = remote(path) else {
        return;
    };
    remotes.set_redirect_allowed(&url, server, true);
    let origin = url.origin();
    log::info!(
        "redirects from {} allowed to {server}",
        arke_remote::redirect::shown_server(&origin)
    );
    crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
        s.update(|st| st.set_dav_redirect(&origin, server, true), cx);
    });
}

/// A hub for tests: keys in memory, nothing remembered, no HTTP.
#[cfg(test)]
pub(crate) fn test_remotes() -> Arc<Remotes> {
    Remotes::new(arke_remote::RemotesConfig {
        known_hosts: None,
        cache_dir: std::env::temp_dir().join(format!("arke-test-remote-{}", std::process::id())),
        secrets: Arc::new(arke_remote::creds::NoSecrets),
        transport: Arc::new(NoHttp),
        portable: Arc::new(arke_remote::mtp::NoDevices),
    })
}

/// A hub for tests with these phones, its download cache in `cache_dir`.
#[cfg(test)]
pub(crate) fn test_remotes_with(
    portable: Arc<dyn arke_remote::mtp::Portable>,
    cache_dir: PathBuf,
) -> Arc<Remotes> {
    Remotes::new(arke_remote::RemotesConfig {
        known_hosts: None,
        cache_dir,
        secrets: Arc::new(arke_remote::creds::NoSecrets),
        transport: Arc::new(NoHttp),
        portable,
    })
}

/// The Windows shell plus remote locations (see the module docs).
pub(crate) struct RemoteShell {
    inner: Arc<dyn Shell>,
    remotes: Arc<Remotes>,
    /// The archives whose items may be taken out; `None` where there are no archives as folders.
    archives: Option<Arc<Archives>>,
    /// The operations on archives that can be undone, the last one last.
    archive_done: Mutex<Vec<archive_ops::Done>>,
    /// Remote items last copied or cut to the clipboard.
    clip: Mutex<Option<ClipRecord>>,
}

/// Remote items Arke put on the clipboard: pasted inside Arke, the originals are copied or moved
/// straight from the server (with progress), whatever other programs are given.
#[derive(Clone)]
struct ClipRecord {
    /// The clipboard sequence number right after.
    seq: u32,
    paths: Vec<PathBuf>,
    cut: bool,
}

impl RemoteShell {
    pub(crate) fn new(inner: Arc<dyn Shell>, remotes: Arc<Remotes>) -> Self {
        Self {
            inner,
            remotes,
            archives: None,
            archive_done: Mutex::default(),
            clip: Mutex::new(None),
        }
    }

    /// `paths` as virtual files for another program; `None` when some are on the disk.
    fn virtual_items(&self, paths: &[PathBuf], cut: bool) -> Option<Arc<RemoteItems>> {
        let all = !paths.is_empty() && paths.iter().all(|path| Origin::of(path).is_some());
        all.then(|| {
            let (remotes, archives) = (Arc::clone(&self.remotes), self.archives.clone());
            RemoteItems::with_archives(remotes, archives, paths.to_vec(), cut)
        })
    }

    /// Remote items on the clipboard as virtual files, nothing downloaded (#529). `None` if they
    /// can't be (some are local, or the system refused): then they are staged.
    fn set_virtual(&self, files: &ClipboardFiles) -> Result<Option<u32>, ShellError> {
        let Some(items) = self.virtual_items(&files.paths, files.cut) else {
            return Ok(None);
        };
        match self.inner.set_clipboard_remote(&items) {
            Ok(seq) => Ok(Some(seq)),
            // Staging would only download to find the clipboard still busy.
            Err(ShellError::ClipboardBusy) => Err(ShellError::ClipboardBusy),
            Err(err) => {
                log::warn!("remote items not on the clipboard as virtual files: {err}");
                Ok(None)
            }
        }
    }

    /// Local copies on the clipboard, downloaded first (up to [`STAGE_MAX`]): what other
    /// programs get when the items can't go there as virtual files.
    fn set_staged(&self, files: &ClipboardFiles) -> Result<u32, ShellError> {
        let mut paths = files.paths.clone();
        if paths.iter().any(|path| in_archive(path)) {
            let items = self.virtual_items(&paths, false);
            let listing = items.ok_or(ShellError::NotInArchive)?.listing()?;
            let bytes: u64 = listing.items.iter().filter_map(|item| item.size).sum();
            if bytes > STAGE_MAX {
                return Err(ShellError::RemoteClipTooLarge);
            }
            let progress = OpProgress::default();
            paths = self.staged(&paths, &progress)?.keep();
        }
        let staged = match stage_local_copies(&self.remotes, &paths, STAGE_MAX) {
            Ok(staged) => staged,
            Err(RemoteError::TooLarge) => return Err(ShellError::RemoteClipTooLarge),
            Err(err) => return Err(err.into()),
        };
        self.inner.set_clipboard_files(&ClipboardFiles {
            paths: staged,
            cut: false,
        })
    }

    fn touches_remote(op: &FileOp) -> bool {
        Self::touches(op, |path| remote(path).is_some())
    }

    /// Whether `op` has nothing to do with archives. One that has is `archive_ops`' business, and
    /// refused whole where there are none as folders.
    fn outside_archives(&self, op: &FileOp) -> Result<bool, ShellError> {
        let outside = !Self::touches(op, in_archive);
        if !outside && self.archives.is_none() {
            return Err(ShellError::NotInArchive);
        }
        Ok(outside)
    }

    /// Whether any path of `op` is one of `these`.
    fn touches(op: &FileOp, these: impl Fn(&Path) -> bool) -> bool {
        match op {
            FileOp::Copy { sources, dest } | FileOp::Move { sources, dest } => {
                these(dest) || sources.iter().any(|p| these(p))
            }
            FileOp::Delete { paths, .. } => paths.iter().any(|p| these(p)),
            FileOp::Rename { path, .. } => these(path),
            FileOp::RenameMany { items } => items.iter().any(|(p, _)| these(p)),
            FileOp::NewFolder { parent, .. } | FileOp::NewFile { parent, .. } => these(parent),
        }
    }

    fn need(path: &Path) -> Result<RemoteUrl, RemoteError> {
        remote(path).ok_or(RemoteError::NotFound)
    }

    fn remote_op(
        &self,
        op: &FileOp,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<(), ShellError> {
        let remotes = &*self.remotes;
        let sink = Sink(progress);
        match op {
            // Not settled with the user: every item under its own name, and one whose name is
            // taken is refused.
            FileOp::Copy { .. } | FileOp::Move { .. } => {
                self.transfer(&SettledOp::unchecked(op.clone()), owner, progress)
            }
            FileOp::Delete { paths, .. } => {
                for path in paths {
                    remotes.delete(&Self::need(path)?, &sink)?;
                    sink.item_done();
                }
                Ok(())
            }
            FileOp::Rename { path, new_name } => {
                let from = Self::need(path)?;
                let to = from.parent().unwrap_or_else(|| from.clone()).join(new_name);
                Ok(remotes.rename(&from, &to)?)
            }
            FileOp::RenameMany { items } => {
                for (path, new_name) in items {
                    let from = Self::need(path)?;
                    let to = from.parent().unwrap_or_else(|| from.clone()).join(new_name);
                    remotes.rename(&from, &to)?;
                }
                Ok(())
            }
            FileOp::NewFolder { parent, name } => {
                Ok(remotes.mkdir(&Self::need(parent)?.join(name))?)
            }
            FileOp::NewFile { parent, name } => {
                Ok(remotes.create_empty(&Self::need(parent)?.join(name))?)
            }
        }
    }

    /// The names in `folder`, local or on a server, lowercased.
    fn names_in(&self, folder: &Path) -> HashSet<String> {
        match remote(folder) {
            Some(url) => self
                .remotes
                .list(&url)
                .map_or_default(|entries| entries.iter().map(|e| e.name.to_lowercase()).collect()),
            None => local_names(folder),
        }
    }

    /// What is at `target` now, on a server or here.
    fn found_at(&self, target: &Path) -> Option<Found> {
        let found = |is_dir: bool, size: u64, modified: Option<SystemTime>| Found {
            is_dir,
            size,
            modified,
        };
        match remote(target) {
            Some(url) => match self.remotes.stat(&url) {
                Ok(e) => Some(found(e.is_dir_like(), e.size, e.modified)),
                Err(RemoteError::NotFound) => None,
                Err(_) => Some(Found::UNKNOWN),
            },
            None => match std::fs::symlink_metadata(target) {
                Ok(m) => Some(found(m.is_dir(), m.len(), m.modified().ok())),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(_) => Some(Found::UNKNOWN),
            },
        }
    }

    /// What the listing of its folder says is at `target` now, which is on a server or device.
    fn listed_at(&self, target: &Path) -> Option<Found> {
        let (folder, name) = (remote(target.parent()?)?, target.file_name()?.to_str()?);
        let entries = self.remotes.list(&folder).ok()?;
        let entry = entries.iter().find(|entry| &*entry.name == name)?;
        Some(Found {
            is_dir: entry.is_dir_like(),
            size: entry.size,
            modified: entry.modified,
        })
    }

    /// Whether an item can be written at `target`, where `found` is now: nothing, or still the
    /// file of `replaced` the user chose to replace.
    fn may_write(&self, replaced: &[Seen], target: &Path, found: Option<&Found>) -> bool {
        if SettledOp::may_write(replaced, None, target, found) {
            return true;
        }
        let (Some(found), Some(_)) = (found, remote(target)) else {
            return false;
        };
        let key = arke_core::path::key(target);
        let mut chosen = (replaced.iter())
            .filter(|seen| arke_core::path::key(&seen.path) == key && seen.size == found.size);
        chosen.any(|seen| {
            // A device or server that dates nothing can only be told by size that the file there
            // is the one chosen (#2281).
            seen.is_undated(found)
                // An FTP server's listing can give times to the minute, or the day, where the
                // file asked about alone has the second: read again as the user saw it.
                || (seen.modified.is_some() && !found.is_dir)
                    && self.listed_at(target).is_some_and(|listed| seen.is(&listed))
        })
    }

    /// A settled copy or move between any mix of local and remote locations: each item lands
    /// where it was settled (`explorer/conflicts.rs`), and one whose target is taken by
    /// anything but a file the user chose to replace, still as they saw it, is refused and
    /// reported. Items from here to here go through the Windows shell, settled the same way.
    #[expect(
        clippy::too_many_lines,
        reason = "one item at a time, whichever way it goes: up, down, across or on one server"
    )]
    fn transfer(
        &self,
        op: &SettledOp,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<(), ShellError> {
        let remotes = &*self.remotes;
        let sink = Sink(progress);
        let is_move = op.is_move();
        let (local, items): (Vec<Placed>, Vec<Placed>) = op
            .items
            .iter()
            .cloned()
            .partition(|item| remote(&item.source).is_none() && remote(&item.folder).is_none());
        // Totals first, so the progress bar is right from the start, and what goes onto a device
        // is known to fit before anything is written.
        let mut going = Vec::new();
        for item in &items {
            let size = match remote(&item.source) {
                None => Some(local_size(&item.source)),
                Some(url) => remotes
                    .stat(&url)
                    .ok()
                    .filter(|e| e.kind == EntryKind::File)
                    .map(|e| e.size),
            };
            if let Some(size) = size {
                sink.add_total(size);
                if !(is_move && phone::moves_within(remotes, &item.source, &item.folder)) {
                    going.push((item.folder.clone(), size));
                }
            }
        }
        phone::check_space(remotes, &going)?;
        let mut failed: Vec<ItemFailure> = Vec::new();
        let mut moved_local = Vec::new();
        // Names in the folders copies beside themselves go into, read once.
        let mut names: HashMap<String, HashSet<String>> = HashMap::new();
        for item in &items {
            if sink.cancelled() {
                return Err(RemoteError::Cancelled.into());
            }
            let entry = remote(&item.source)
                .map(|url| remotes.stat(&url))
                .transpose()?;
            let to_server = remote(&item.folder);
            let own = match &entry {
                Some(e) if to_server.is_none() => arke_remote::hub::local_name(&e.name),
                Some(e) => e.name.to_string(),
                None => item
                    .source
                    .file_name()
                    .map_or_default(|n| n.to_string_lossy().into_owned()),
            };
            let is_dir = entry
                .as_ref()
                .map_or_else(|| item.source.is_dir(), Entry::is_dir_like);
            let name = match &item.landing {
                Landing::Renamed(name) => name.clone(),
                Landing::Duplicate => {
                    let taken = names
                        .entry(arke_core::path::key(&item.folder))
                        .or_insert_with(|| self.names_in(&item.folder));
                    let name = free_name(&own, is_dir, taken);
                    taken.insert(name.to_lowercase());
                    name
                }
                Landing::Free | Landing::Replaces => own,
            };
            let target = item.folder.join(&name);
            let found = self.found_at(&target);
            let replacing = item.landing == Landing::Replaces;
            let replaced: &[Seen] = if replacing { &op.replaced } else { &[] };
            if !self.may_write(replaced, &target, found.as_ref()) {
                failed.push(ItemFailure::new(
                    target,
                    FailReason::NameTaken,
                    String::new(),
                ));
                continue;
            }
            match (remote(&item.source), to_server, entry) {
                (None, Some(folder), _) => {
                    let url = folder.join(&name);
                    let whole = put_remote(remotes, &url, replacing && found.is_some(), |to| {
                        upload_tree(remotes, &item.source, to, &sink)
                    })?;
                    if is_move && whole {
                        moved_local.push(item.source.clone());
                    } else if is_move {
                        failed.push(kept_for_links(&item.source));
                    }
                }
                (Some(from), Some(folder), Some(entry)) => {
                    let url = folder.join(&name);
                    let replace = replacing && found.is_some();
                    // On one server, or on a device that moves between its folders itself.
                    if is_move && from.same_origin(&folder) && remotes.moves_on_device(&from)? {
                        if replace {
                            swap_in(remotes, &from, &url)?;
                        } else {
                            remotes.rename(&from, &url)?;
                        }
                        sink.item_done();
                        continue;
                    }
                    // Between servers (or a copy on one server: SFTP has no server-side copy, and a
                    // device's own isn't used, see `mtp.rs`): through a local staging folder. A
                    // move off a device checks each file on its way.
                    let checked = is_move && from.scheme.is_mtp();
                    let stage = stage_dir(remotes)?;
                    let cleanup = StageGuard(Some(stage.clone()));
                    let result = put_remote(remotes, &url, replace, |to| {
                        copy_between(remotes, &from, &entry, to, &stage, &sink, checked)
                    });
                    drop(cleanup);
                    let whole = result?;
                    if is_move && whole {
                        remotes.delete(&from, &sink)?;
                    } else if is_move {
                        failed.push(kept_for_links(&item.source));
                    }
                }
                (Some(from), None, Some(entry)) => {
                    // A file here is replaced once the new one is complete (`download_file`). One
                    // moved off a device goes there only once its copy here is whole.
                    let whole = if is_move && from.scheme.is_mtp() {
                        download_whole(remotes, &from, &entry, &target, &sink)?
                    } else {
                        download_tree(remotes, &from, &entry, &target, &sink)?
                    };
                    if is_move && whole {
                        remotes.delete(&from, &sink)?;
                    } else if is_move {
                        failed.push(kept_for_links(&item.source));
                    }
                }
                // From here to here goes through the shell (`local`); a remote item that
                // couldn't be read has failed above.
                _ => {}
            }
        }
        if !local.is_empty() {
            let (result, _) = self
                .inner
                .file_op_settled(&op.with_items(local), owner, progress);
            match result {
                Ok(OpOutcome::Done) => {}
                Ok(OpOutcome::Cancelled) => return Err(RemoteError::Cancelled.into()),
                Err(ShellError::Items { failed: more }) => failed.extend(more),
                Err(e) => return Err(e),
            }
        }
        if !moved_local.is_empty() {
            // Moved to a server: the local originals go to the Recycle Bin, so a mistake is
            // recoverable.
            self.inner.file_op(
                &FileOp::Delete {
                    paths: moved_local,
                    recycle: true,
                },
                owner,
            )?;
            // Folders here whose items were moved one by one into folders of the same names on
            // the server; one that still holds anything stays. Folders on a server stay: a
            // delete there takes everything in them.
            for folder in op.emptied.iter().filter(|f| remote(f).is_none()) {
                let _ = std::fs::remove_dir(folder);
            }
        }
        if failed.is_empty() {
            Ok(())
        } else {
            Err(ShellError::Items { failed })
        }
    }
}

fn outcome(result: Result<(), ShellError>) -> Result<OpOutcome, ShellError> {
    match result {
        Ok(()) => Ok(OpOutcome::Done),
        Err(e) if e.is_cancelled() => Ok(OpOutcome::Cancelled),
        Err(e) => Err(e),
    }
}

impl Shell for RemoteShell {
    fn load_places(&self) -> Vec<Place> {
        let mut places = self.inner.load_places();
        places.extend(phone_places());
        places
    }
    fn quick_access_pinned(&self) -> Option<Vec<PathBuf>> {
        self.inner.quick_access_pinned()
    }
    fn drives_now(&self) -> Option<Vec<(PathBuf, u32)>> {
        self.inner.drives_now()
    }
    fn recent_files_enabled(&self) -> bool {
        self.inner.recent_files_enabled()
    }
    fn window_at_cursor(&self) -> Option<(WindowRef, (i32, i32))> {
        self.inner.window_at_cursor()
    }
    fn disk_spaces(&self, roots: &[PathBuf]) -> Vec<(PathBuf, (u64, u64))> {
        self.inner.disk_spaces(roots)
    }
    fn open(&self, path: &Path, sort: Option<arke_core::SortSpec>) -> Result<(), ShellError> {
        if let Some(url) = remote(path) {
            let local = self.remotes.fetch(&url, OPEN_MAX).map_err(|e| match e {
                // The user is asked before it goes on there (#381, #1404).
                RemoteError::Elsewhere(server) => ShellError::Elsewhere(server),
                other => ShellError::from(std::io::Error::from(other)),
            })?;
            // A downloaded copy has no folder to step through.
            return self.inner.open(&local, None);
        }
        let sort = sort.filter(|_| !in_archive(path));
        self.inner.open(&self.local(path, true)?, sort)
    }
    fn open_many(
        &self,
        paths: &[PathBuf],
        sort: Option<arke_core::SortSpec>,
    ) -> Vec<(PathBuf, ShellError)> {
        // Remote files are downloaded and opened one by one. (Those in archives were unpacked all
        // at once before: `local_copies`.)
        let (elsewhere, local): (Vec<PathBuf>, Vec<PathBuf>) =
            paths.iter().cloned().partition(|p| off_disk(p));
        let mut failed = if local.is_empty() {
            Vec::new()
        } else {
            self.inner.open_many(&local, sort)
        };
        failed.extend(
            elsewhere
                .into_iter()
                .filter_map(|path| self.open(&path, sort).err().map(|e| (path, e))),
        );
        failed
    }
    fn opens_with_arke(&self, path: &Path) -> bool {
        // By its type: a downloaded copy of it would open the same way.
        self.inner.opens_with_arke(path)
    }
    fn opens_as_folder(&self, path: &Path) -> bool {
        // By its type, as above.
        self.inner.opens_as_folder(path)
    }
    fn expand_env(&self, input: &str) -> String {
        self.inner.expand_env(input)
    }
    fn format_time(&self, time: SystemTime) -> String {
        self.inner.format_time(time)
    }
    fn format_time_long(&self, time: SystemTime) -> String {
        self.inner.format_time_long(time)
    }
    fn format_time_short(&self, time: SystemTime) -> String {
        self.inner.format_time_short(time)
    }
    fn file_op(&self, op: &FileOp, owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        if !self.outside_archives(op)? {
            let progress = Arc::new(OpProgress::default());
            let op = SettledOp::unchecked(op.clone());
            return self.run_in_archives(&op, owner, &progress).0;
        }
        if Self::touches_remote(op) {
            let progress = Arc::new(OpProgress::default());
            return outcome(self.remote_op(op, owner, &progress));
        }
        self.inner.file_op(op, owner)
    }
    fn file_op_undoable(
        &self,
        op: &FileOp,
        owner: Option<WindowRef>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        match self.outside_archives(op) {
            Err(refused) => return (Err(refused), None),
            Ok(false) => {
                let op = SettledOp::unchecked(op.clone());
                return self.run_in_archives(&op, owner, &Arc::default());
            }
            Ok(true) => {}
        }
        if Self::touches_remote(op) {
            return (self.file_op(op, owner), None);
        }
        self.inner.file_op_undoable(op, owner)
    }
    fn file_op_tracked(
        &self,
        op: &FileOp,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        match self.outside_archives(op) {
            Err(refused) => return (Err(refused), None),
            Ok(false) => {
                let op = SettledOp::unchecked(op.clone());
                return self.run_in_archives(&op, owner, progress);
            }
            Ok(true) => {}
        }
        if Self::touches_remote(op) {
            // No undo on servers: there is no recycle bin to put things back from.
            return (outcome(self.remote_op(op, owner, progress)), None);
        }
        self.inner.file_op_tracked(op, owner, progress)
    }
    fn file_op_settled(
        &self,
        op: &SettledOp,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        match self.outside_archives(&op.op) {
            Err(refused) => return (Err(refused), None),
            Ok(false) => return self.run_in_archives(op, owner, progress),
            Ok(true) => {}
        }
        if Self::touches_remote(&op.op) {
            // No undo on servers, as above.
            return (outcome(self.transfer(op, owner, progress)), None);
        }
        self.inner.file_op_settled(op, owner, progress)
    }
    fn refuses(&self, op: &FileOp) -> Option<ShellError> {
        // A phone's paths are off the disk and remote; what the system has, it answers for.
        if !Self::touches(op, |path| off_disk(path) && remote(path).is_some()) {
            return self.inner.refuses(op);
        }
        phone::refused(&self.remotes, op)
    }
    fn refuses_new(&self, folder: &Path, files: bool, folders: bool) -> Option<std::io::Error> {
        if off_disk(folder) {
            return None;
        }
        self.inner.refuses_new(folder, files, folders)
    }
    fn can_elevate(&self, paths: &[PathBuf]) -> bool {
        // Servers and phones have permissions of their own, and an archive has none.
        !paths.iter().any(|p| off_disk(p)) && self.inner.can_elevate(paths)
    }
    fn file_op_elevated(
        &self,
        op: &SettledOp,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        // The helper that runs as administrator reads files, not archives.
        if !self.outside_archives(&op.op)? {
            return self.copy_out_as_admin(op, owner, progress);
        }
        if Self::touches_remote(&op.op) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.file_op_elevated(op, owner, progress)
    }
    fn drag_out(
        &self,
        paths: &[PathBuf],
        offers: crate::shell::DragOffers,
        image: Option<&DragImage>,
        after_lost_press: bool,
    ) -> Result<DragOutEnd, ShellError> {
        // Remote drags hand over virtual files (`drag_out_remote`), never URLs.
        if paths.iter().any(|p| off_disk(p)) {
            return Ok(DragOutEnd::Finished);
        }
        self.inner.drag_out(paths, offers, image, after_lost_press)
    }
    fn start_drag_out(
        &self,
        paths: &[PathBuf],
        offers: crate::shell::DragOffers,
        after_lost_press: bool,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> Option<flume::Receiver<DragOutEnd>> {
        // As `drag_out`: remote items go as virtual files, which only `drag_out_remote` has.
        if paths.iter().any(|p| off_disk(p)) {
            return None;
        }
        self.inner
            .start_drag_out(paths, offers, after_lost_press, window, cx)
    }
    fn drag_out_remote(
        &self,
        items: &Arc<RemoteItems>,
        image: Option<&DragImage>,
        after_lost_press: bool,
        copies: &flume::Sender<DropCopy>,
    ) -> Result<DragOutEnd, ShellError> {
        self.inner
            .drag_out_remote(items, image, after_lost_press, copies)
    }
    fn escape_pressed(&self) -> bool {
        self.inner.escape_pressed()
    }
    fn covered_at_cursor(&self, owner: Option<WindowRef>) -> bool {
        self.inner.covered_at_cursor(owner)
    }
    fn drag_image(
        &self,
        base: Option<arke_core::thumbs::Thumbnail>,
        request: &DragImageRequest,
    ) -> Option<DragImage> {
        if off_disk(&request.path) {
            let request = DragImageRequest {
                own_icon: false,
                ..request.clone()
            };
            return self.inner.drag_image(base, &request);
        }
        self.inner.drag_image(base, request)
    }
    fn undo(&self, undo: &Undo, owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        self.undo_in_archives(undo, owner, &Arc::default())
            .unwrap_or_else(|| self.inner.undo(undo, owner))
    }
    fn undo_tracked(
        &self,
        undo: &Undo,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        self.undo_in_archives(undo, owner, progress)
            .unwrap_or_else(|| self.inner.undo_tracked(undo, owner, progress))
    }
    fn recycle_bin_watch_dirs(&self) -> Vec<PathBuf> {
        self.inner.recycle_bin_watch_dirs()
    }
    fn recycle_bin_holds_any(&self) -> bool {
        self.inner.recycle_bin_holds_any()
    }
    fn recycle_bin(
        &self,
        found: &mut dyn FnMut(Vec<RecycledItem>) -> bool,
    ) -> Result<usize, ShellError> {
        self.inner.recycle_bin(found)
    }
    fn recycle_restore(
        &self,
        items: &[RecycledItem],
        owner: Option<WindowRef>,
    ) -> Result<OpOutcome, ShellError> {
        self.inner.recycle_restore(items, owner)
    }
    fn recycle_restore_to(
        &self,
        items: &[RecycledItem],
        dest: &Path,
        owner: Option<WindowRef>,
    ) -> Result<OpOutcome, ShellError> {
        on_disk(dest)?;
        self.inner.recycle_restore_to(items, dest, owner)
    }
    fn recycle_drag_ids(
        &self,
        items: &[RecycledItem],
    ) -> Result<crate::shell::RecycleIds, ShellError> {
        self.inner.recycle_drag_ids(items)
    }
    fn drag_out_recycled(
        &self,
        ids: &crate::shell::RecycleIds,
        image: Option<&DragImage>,
        after_lost_press: bool,
    ) -> Result<DragOutEnd, ShellError> {
        self.inner.drag_out_recycled(ids, image, after_lost_press)
    }
    fn recycle_purge(
        &self,
        items: &[RecycledItem],
        progress: &OpProgress,
    ) -> Result<OpOutcome, ShellError> {
        self.inner.recycle_purge(items, progress)
    }
    fn set_clipboard_files(&self, files: &ClipboardFiles) -> Result<u32, ShellError> {
        let packed: Vec<ArchivePath> = files
            .paths
            .iter()
            .filter(|path| in_archive(path))
            .filter_map(|path| ArchivePath::from_path(path))
            .collect();
        if !packed.is_empty() {
            // Moving something out of an archive changes it.
            if files.cut {
                let cut = FileOp::Delete {
                    paths: files.paths.clone(),
                    recycle: false,
                };
                barred(&cut).map_or(Ok(()), Err)?;
            }
            // Asked now, while the user is here: the program that pastes can't ask.
            self.archives()?.unlock(&packed, &|| false)?;
        }
        if !files.paths.iter().any(|p| off_disk(p)) {
            *self.clip.lock() = None;
            return self.inner.set_clipboard_files(files);
        }
        // Other programs get virtual files, read from the server as they paste, or else local
        // copies; inside Arke, a paste transfers the originals.
        let seq = match self.set_virtual(files)? {
            Some(seq) => seq,
            None => self.set_staged(files)?,
        };
        *self.clip.lock() = Some(ClipRecord {
            seq,
            paths: files.paths.clone(),
            cut: files.cut,
        });
        Ok(seq)
    }
    fn clipboard_files(&self) -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
        let record = self.clip.lock().clone();
        if let Some(record) = record
            && (self.inner.clipboard_seq() == record.seq
                || self.inner.clipboard_is_remote(record.seq))
        {
            let files = ClipboardFiles {
                paths: record.paths,
                cut: record.cut,
            };
            return Ok(Some((files, record.seq)));
        }
        self.inner.clipboard_files()
    }
    fn set_clipboard_remote(&self, items: &Arc<RemoteItems>) -> Result<u32, ShellError> {
        self.inner.set_clipboard_remote(items)
    }
    fn archive_items(&self, paths: &[PathBuf]) -> Option<Arc<RemoteItems>> {
        let archived = self.archives.is_some() && paths.iter().any(|path| in_archive(path));
        archived.then(|| self.virtual_items(paths, false)).flatten()
    }
    fn local_copies(
        &self,
        paths: &[PathBuf],
        ask: bool,
        progress: &OpProgress,
    ) -> Result<Vec<PathBuf>, ShellError> {
        if !paths.iter().any(|path| in_archive(path)) {
            return Ok(paths.to_vec());
        }
        self.locals(paths, ask, progress)
    }
    fn staged_copies(
        &self,
        paths: &[PathBuf],
        progress: &OpProgress,
    ) -> Result<Staged, ShellError> {
        if !paths.iter().any(|path| in_archive(path)) {
            return Ok(Staged::none_needed(paths.to_vec()));
        }
        self.staged(paths, progress)
    }
    fn needs_password(&self, path: &Path) -> bool {
        match (site_of(path), &self.archives) {
            (Site::Archive(place), Some(archives)) => archives.needs_password(&place),
            _ => false,
        }
    }
    fn unlock_archive(&self, path: &Path) -> Result<(), ShellError> {
        match site_of(path) {
            Site::Archive(place) => Ok(self.archives()?.unlock(&[place], &|| false)?),
            Site::Disk | Site::Server(_) | Site::Unknown => Ok(()),
        }
    }
    fn clipboard_is_remote(&self, seq: u32) -> bool {
        self.inner.clipboard_is_remote(seq)
    }
    fn clipboard_virtual_files(&self) -> Result<Option<crate::platform::VirtualDrop>, ShellError> {
        self.inner.clipboard_virtual_files()
    }
    fn clear_clipboard_if(&self, seq: u32) {
        self.inner.clear_clipboard_if(seq);
    }
    fn clipboard_seq(&self) -> u32 {
        self.inner.clipboard_seq()
    }
    fn clipboard_has_files(&self) -> bool {
        self.inner.clipboard_has_files()
    }
    fn clipboard_has_paths(&self) -> bool {
        self.inner.clipboard_has_paths()
    }
    fn clipboard_can_paste(&self) -> bool {
        self.inner.clipboard_can_paste()
    }
    fn clipboard_has_data(&self) -> bool {
        self.inner.clipboard_has_data()
    }
    fn clipboard_data(&self) -> Result<Option<crate::shell::ClipboardData>, ShellError> {
        self.inner.clipboard_data()
    }
    fn is_local_disk(&self, path: &Path) -> bool {
        !off_disk(path) && self.inner.is_local_disk(path)
    }
    fn is_fixed_disk(&self, path: &Path) -> bool {
        !off_disk(path) && self.inner.is_fixed_disk(path)
    }
    fn has_recycle_bin(&self, path: &Path) -> bool {
        !off_disk(path) && self.inner.has_recycle_bin(path)
    }
    fn file_icon(&self, path: &Path, size: u32) -> Option<arke_core::thumbs::Thumbnail> {
        if off_disk(path) {
            return None;
        }
        self.inner.file_icon(path, size)
    }
    fn file_icon_again(&self, path: &Path, size: u32) -> Option<arke_core::thumbs::Thumbnail> {
        if off_disk(path) {
            return None;
        }
        self.inner.file_icon_again(path, size)
    }
    fn type_icon(&self, ext: &str, px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        self.inner.type_icon(ext, px)
    }
    fn system_icon(
        &self,
        of: &crate::shell::SystemIcon,
        px: u32,
    ) -> Option<arke_core::thumbs::Thumbnail> {
        self.inner.system_icon(of, px)
    }
    fn app_icon(&self, ext: &str, px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        self.inner.app_icon(ext, px)
    }
    fn video_thumbnail(
        &self,
        path: &Path,
        max_side: u32,
    ) -> Result<Option<arke_core::thumbs::Thumbnail>, ShellError> {
        if off_disk(path) {
            return Ok(None);
        }
        self.inner.video_thumbnail(path, max_side)
    }
    fn cloud_thumbnail(
        &self,
        path: &Path,
        max_side: u32,
    ) -> Result<crate::shell::CloudThumb, ShellError> {
        if off_disk(path) {
            return Ok(crate::shell::CloudThumb::default());
        }
        self.inner.cloud_thumbnail(path, max_side)
    }
    fn device_thumbnail(&self, path: &Path) -> Result<Option<Vec<u8>>, ShellError> {
        remote(path).map_or(Ok(None), |url| Ok(self.remotes.thumbnail(&url)?))
    }
    fn media_details(
        &self,
        path: &Path,
    ) -> Result<Option<arke_core::media_info::MediaDetails>, ShellError> {
        if off_disk(path) {
            return Ok(None);
        }
        self.inner.media_details(path)
    }
    fn program_version(&self, path: &Path) -> Option<crate::shell::ProgramVersion> {
        on_disk(path).ok()?;
        self.inner.program_version(path)
    }
    fn kept_tags(&self, path: &Path) -> Vec<crate::shell::Mark> {
        if off_disk(path) {
            return Vec::new();
        }
        self.inner.kept_tags(path)
    }
    fn keep_tags(&self, path: &Path, now: &[crate::shell::Mark], ours: &dyn Fn(&str) -> bool) {
        if !off_disk(path) {
            self.inner.keep_tags(path, now, ours);
        }
    }
    fn file_id(&self, path: &Path) -> Option<crate::shell::FileId> {
        on_disk(path).ok()?;
        self.inner.file_id(path)
    }
    fn locate(&self, id: crate::shell::FileId, last: &Path) -> crate::shell::Whereabouts {
        if off_disk(last) {
            return crate::shell::Whereabouts::Unknown;
        }
        self.inner.locate(id, last)
    }
    fn mark_sources(&self) -> Vec<crate::shell::MarkSource> {
        self.inner.mark_sources()
    }
    fn marks_from(
        &self,
        source: usize,
        dir: &Path,
        items: &[(Arc<str>, u32)],
        px: u32,
    ) -> crate::shell::MarksAnswer {
        if off_disk(dir) {
            return crate::shell::MarksAnswer::Marks(vec![None; items.len()]);
        }
        self.inner.marks_from(source, dir, items, px)
    }
    fn follow_marks(&self, dir: &Path, heard: Box<dyn Fn() + Send>) -> Option<Box<dyn Send>> {
        on_disk(dir).ok()?;
        self.inner.follow_marks(dir, heard)
    }
    fn open_video(&self, path: &Path, max: (u32, u32)) -> Option<crate::video_host::VideoSession> {
        if off_disk(path) {
            return None;
        }
        self.inner.open_video(path, max)
    }
    fn icon_resource(
        &self,
        path: &Path,
        index: i32,
        px: u32,
    ) -> Option<arke_core::thumbs::Thumbnail> {
        if off_disk(path) {
            return None;
        }
        self.inner.icon_resource(path, index, px)
    }
    fn shell_menu(
        &self,
        paths: &[PathBuf],
        background: bool,
        extended: bool,
    ) -> Result<ShellMenu, ShellError> {
        all_on_disk(paths)?;
        self.inner.shell_menu(paths, background, extended)
    }
    fn has_shell_menu(&self, items: &[(PathBuf, bool)], background: bool) -> bool {
        items.iter().all(|(p, _)| !off_disk(p)) && self.inner.has_shell_menu(items, background)
    }
    fn shell_menu_prefetch(&self) -> bool {
        self.inner.shell_menu_prefetch()
    }
    fn invoke_shell_menu(
        &self,
        session: u64,
        id: u32,
        client_point: (i32, i32),
        owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        self.inner
            .invoke_shell_menu(session, id, client_point, owner)
    }
    fn share(
        &self,
        files: Vec<PathBuf>,
        title: &str,
        owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        all_on_disk(&files)?;
        self.inner.share(files, title, owner)
    }
    fn release_shell_menu(&self, session: u64) {
        self.inner.release_shell_menu(session);
    }
    fn network_shared(&self, folder: &Path) -> Option<bool> {
        on_disk(folder).ok()?;
        self.inner.network_shared(folder)
    }
    fn share_on_network(&self, folder: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        on_disk(folder)?;
        self.inner.share_on_network(folder, owner)
    }
    fn fill_shell_submenu(
        &self,
        session: u64,
        index: u32,
    ) -> Result<Vec<crate::shell::ShellMenuEntry>, ShellError> {
        self.inner.fill_shell_submenu(session, index)
    }
    fn shell_menu_kind(&self, paths: &[PathBuf], background: bool) -> Option<String> {
        if paths.iter().any(|p| off_disk(p)) {
            return None;
        }
        self.inner.shell_menu_kind(paths, background)
    }
    fn packaged_item_types(&self, clsid: &str) -> Vec<String> {
        self.inner.packaged_item_types(clsid)
    }
    fn com_class_registered(&self, clsid: &str) -> bool {
        self.inner.com_class_registered(clsid)
    }
    fn packaged_commands(&self, kind: &str) -> Vec<String> {
        self.inner.packaged_commands(kind)
    }
    fn packaged_commands_of_type(&self, kind: &str) -> Vec<String> {
        self.inner.packaged_commands_of_type(kind)
    }
    fn blocked_shell_extensions(&self) -> Arc<[String]> {
        self.inner.blocked_shell_extensions()
    }
    fn new_file_types(&self) -> crate::shell::NewTypes {
        self.inner.new_file_types()
    }
    fn fill_new_file(&self, path: &Path, fill: &crate::shell::NewFill) -> Result<(), ShellError> {
        on_disk(path)?;
        self.inner.fill_new_file(path, fill)
    }
    fn shell_menu_handlers(
        &self,
        paths: &[PathBuf],
        background: bool,
    ) -> Result<Vec<crate::shell::MenuHandler>, ShellError> {
        all_on_disk(paths)?;
        self.inner.shell_menu_handlers(paths, background)
    }
    fn shell_menu_handler(
        &self,
        paths: &[PathBuf],
        background: bool,
        extended: bool,
        handler: &crate::shell::MenuHandler,
        group: u64,
    ) -> Result<(ShellMenu, std::time::Duration), ShellError> {
        all_on_disk(paths)?;
        self.inner
            .shell_menu_handler(paths, background, extended, handler, group)
    }
    fn shell_drop_handlers(
        &self,
        folder: &Path,
    ) -> Result<Vec<crate::shell::MenuHandler>, ShellError> {
        on_disk(folder)?;
        self.inner.shell_drop_handlers(folder)
    }
    fn shell_drop_handler(
        &self,
        paths: &[PathBuf],
        folder: &Path,
        handler: &crate::shell::MenuHandler,
        group: u64,
    ) -> Result<(ShellMenu, std::time::Duration), ShellError> {
        on_disk(folder)?;
        all_on_disk(paths)?;
        self.inner.shell_drop_handler(paths, folder, handler, group)
    }
    fn set_clipboard_text(&self, text: &str) -> Result<(), ShellError> {
        self.inner.set_clipboard_text(text)
    }
    fn reveal_in_explorer(&self, path: &Path, select: bool) -> Result<(), ShellError> {
        on_disk(path)?;
        self.inner.reveal_in_explorer(path, select)
    }
    fn is_namespace_path(&self, text: &str) -> bool {
        self.inner.is_namespace_path(text)
    }
    fn open_namespace_in_explorer(&self, target: &str) -> Result<(), ShellError> {
        self.inner.open_namespace_in_explorer(target)
    }
    fn hand_drive_to_explorer(&self, root: &Path) {
        self.inner.hand_drive_to_explorer(root);
    }
    fn run_path_verb(&self, path: &Path, verb: &str) -> Result<(), ShellError> {
        on_disk(path)?;
        self.inner.run_path_verb(path, verb)
    }
    fn run_disc_default(&self, root: &Path) -> Result<bool, ShellError> {
        on_disk(root)?;
        self.inner.run_disc_default(root)
    }
    fn file_details(&self, path: &Path) -> crate::shell::FileDetails {
        if off_disk(path) {
            return crate::shell::FileDetails::default();
        }
        self.inner.file_details(path)
    }
    fn set_attributes(&self, paths: &[PathBuf], set: u32, clear: u32) -> Result<(), ShellError> {
        all_on_disk(paths)?;
        self.inner.set_attributes(paths, set, clear)
    }
    fn is_blocked(&self, path: &Path) -> bool {
        !off_disk(path) && self.inner.is_blocked(path)
    }
    fn unblock(&self, path: &Path) -> Result<(), ShellError> {
        on_disk(path)?;
        self.inner.unblock(path)
    }
    fn default_app(&self, path: &Path) -> Option<String> {
        if off_disk(path) {
            return None;
        }
        self.inner.default_app(path)
    }
    fn volume_info(&self, root: &Path) -> Option<crate::shell::VolumeInfo> {
        if off_disk(root) {
            return None;
        }
        self.inner.volume_info(root)
    }
    fn show_properties(
        &self,
        paths: &[PathBuf],
        owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        all_on_disk(paths)?;
        self.inner.show_properties(paths, owner)
    }
    fn shortcut_target(&self, path: &Path) -> Option<(PathBuf, bool)> {
        if off_disk(path) {
            return None;
        }
        self.inner.shortcut_target(path)
    }
    fn shortcut_record(&self, path: &Path) -> Option<(PathBuf, Option<bool>)> {
        if off_disk(path) {
            return None;
        }
        self.inner.shortcut_record(path)
    }
    fn set_cloud_pin(&self, paths: &[PathBuf], pin: CloudPin) -> Result<(), ShellError> {
        all_on_disk(paths)?;
        self.inner.set_cloud_pin(paths, pin)
    }
    fn create_shortcuts(
        &self,
        sources: &[PathBuf],
        dest: &Path,
    ) -> Result<Vec<PathBuf>, ShellError> {
        on_disk(dest)?;
        all_on_disk(sources)?;
        self.inner.create_shortcuts(sources, dest)
    }
    fn add_to_start(&self, sources: &[PathBuf]) -> Result<Vec<PathBuf>, ShellError> {
        all_on_disk(sources)?;
        self.inner.add_to_start(sources)
    }
    fn recent_files(&self, limit: usize) -> Vec<crate::home::RecentFile> {
        self.inner.recent_files(limit)
    }
    fn remove_recent_file(&self, path: &Path) -> Result<(), ShellError> {
        self.inner.remove_recent_file(path)
    }
    fn recent_items_paths(&self) -> Option<(PathBuf, PathBuf)> {
        self.inner.recent_items_paths()
    }
    fn is_ejectable(&self, root: &Path) -> bool {
        !off_disk(root) && self.inner.is_ejectable(root)
    }
    fn is_optical(&self, root: &Path) -> bool {
        !off_disk(root) && self.inner.is_optical(root)
    }
    fn disc_media(&self, root: &Path) -> crate::shell::DiscMedia {
        if off_disk(root) {
            return crate::shell::DiscMedia::NotOptical;
        }
        self.inner.disc_media(root)
    }
    fn eject_drive(&self, root: &Path) -> Result<(), ShellError> {
        self.inner.eject_drive(root)
    }
    fn eject_with_windows(&self, root: &Path) -> Result<(), ShellError> {
        self.inner.eject_with_windows(root)
    }
    fn drive_look(&self, root: &Path) -> crate::drive_looks::DriveLook {
        if off_disk(root) {
            return crate::drive_looks::DriveLook::default();
        }
        self.inner.drive_look(root)
    }
    fn drive_icon(&self, root: &Path, read_drive: bool) -> Option<(PathBuf, i32)> {
        if off_disk(root) {
            return None;
        }
        self.inner.drive_icon(root, read_drive)
    }
    fn font_weights(&self, family: &str, locale: &str) -> Vec<(u16, String)> {
        self.inner.font_weights(family, locale)
    }
    fn is_drive_locked(&self, root: &Path) -> bool {
        !off_disk(root) && self.inner.is_drive_locked(root)
    }
    fn is_drive_unconnected(&self, root: &Path) -> bool {
        !off_disk(root) && self.inner.is_drive_unconnected(root)
    }
    fn is_connection_lost(&self, root: &Path) -> bool {
        !off_disk(root) && self.inner.is_connection_lost(root)
    }
    fn drive_fault(&self, root: &Path) -> Option<crate::shell::DriveFault> {
        if off_disk(root) {
            return None;
        }
        self.inner.drive_fault(root)
    }
    fn unlock_drive(&self, root: &Path) -> Result<bool, ShellError> {
        on_disk(root)?;
        self.inner.unlock_drive(root)
    }
    fn folder_access(&self, path: &Path) -> crate::shell::FolderAccess {
        // Servers and phones have permissions of their own.
        if off_disk(path) {
            return crate::shell::FolderAccess::NotDenied;
        }
        self.inner.folder_access(path)
    }
    fn grant_folder_access(&self, path: &Path) -> Result<crate::shell::AccessGrant, ShellError> {
        on_disk(path)?;
        self.inner.grant_folder_access(path)
    }
    fn ejects_with_windows(&self) -> bool {
        self.inner.ejects_with_windows()
    }
    fn format_drive(&self, root: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        on_disk(root)?;
        self.inner.format_drive(root, owner)
    }
    fn disk_cleanup(&self, root: &Path) -> Result<(), ShellError> {
        on_disk(root)?;
        self.inner.disk_cleanup(root)
    }
    fn choose_app(&self, path: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        self.inner.choose_app(&self.local(path, true)?, owner)
    }
    fn type_apps(&self, path: &Path, icon_px: u32) -> Vec<crate::shell::TypeApp> {
        if off_disk(path) {
            return Vec::new();
        }
        self.inner.type_apps(path, icon_px)
    }
    fn open_with_type_app(
        &self,
        path: &Path,
        id: &str,
        sort: Option<arke_core::SortSpec>,
    ) -> Result<bool, ShellError> {
        on_disk(path)?;
        self.inner.open_with_type_app(path, id, sort)
    }
    fn set_default_app(&self, path: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        on_disk(path)?;
        self.inner.set_default_app(path, owner)
    }
    fn sets_default_app(&self) -> bool {
        self.inner.sets_default_app()
    }
    fn open_terminal(&self, dir: &Path) -> Result<(), ShellError> {
        on_disk(dir)?;
        self.inner.open_terminal(dir)
    }
    fn run_in(&self, command_line: &str, dir: &Path) -> Result<(), ShellError> {
        on_disk(dir)?;
        self.inner.run_in(command_line, dir)
    }
    fn run_program(&self, program: &Path, args: &std::ffi::OsStr) -> Result<(), ShellError> {
        self.inner.run_program(program, args)
    }
    fn run_command(
        &self,
        program: &Path,
        args: &std::ffi::OsStr,
        dir: &Path,
    ) -> Result<(), ShellError> {
        on_disk(dir)?;
        self.inner.run_command(program, args, dir)
    }
    fn run_with_files(&self, program: &Path, files: &[PathBuf]) -> Result<(), ShellError> {
        on_disk(program)?;
        let files = self.locals(files, true, &OpProgress::default())?;
        self.inner.run_with_files(program, &files)
    }
    fn write_pipe(&self, pipe: &str, line: &str) -> Result<(), ShellError> {
        self.inner.write_pipe(pipe, line)
    }
    fn local_parts(&self, time: SystemTime) -> Option<[u16; 6]> {
        self.inner.local_parts(time)
    }
    fn decode_ansi(&self, bytes: &[u8]) -> String {
        self.inner.decode_ansi(bytes)
    }
    fn solid_state(&self, path: &Path) -> bool {
        !off_disk(path) && self.inner.solid_state(path)
    }
    fn net_probe(&self) -> Option<Arc<dyn arke_core::net::NetProbe>> {
        self.inner.net_probe()
    }
    fn net_connect(&self, request: &NetConnect) -> Result<Option<u32>, ShellError> {
        self.inner.net_connect(request)
    }
    fn mounts_smb(&self) -> bool {
        self.inner.mounts_smb()
    }
    fn smb_folder(&self, address: &str) -> Option<PathBuf> {
        self.inner.smb_folder(address)
    }
    fn connects_smb(&self) -> bool {
        self.inner.connects_smb()
    }
    fn net_disconnect(&self, drive: &Path) -> Result<(), ShellError> {
        self.inner.net_disconnect(drive)
    }
    fn add_network_location(&self, share: &Path) -> Result<(), ShellError> {
        self.inner.add_network_location(share)
    }
    fn network_locations_to(&self, target: &Path) -> Vec<PathBuf> {
        self.inner.network_locations_to(target)
    }
    fn set_autostart(&self, on: bool) -> Result<(), ShellError> {
        self.inner.set_autostart(on)
    }
    fn set_start_menu(&self, on: bool) -> Result<(), ShellError> {
        self.inner.set_start_menu(on)
    }
    fn taskbar_app_id(&self) -> Option<String> {
        self.inner.taskbar_app_id()
    }
    fn update_pinned_shortcuts(&self) -> Result<usize, ShellError> {
        self.inner.update_pinned_shortcuts()
    }
    fn map_drive_dialog(&self, owner: Option<WindowRef>) -> Result<bool, ShellError> {
        self.inner.map_drive_dialog(owner)
    }
    fn disconnect_drive_dialog(&self, owner: Option<WindowRef>) -> Result<bool, ShellError> {
        self.inner.disconnect_drive_dialog(owner)
    }
    fn pick_file(
        &self,
        request: &PickRequest,
        owner: Option<WindowRef>,
    ) -> Result<Option<PathBuf>, ShellError> {
        self.inner.pick_file(request, owner)
    }
    fn drive_key(&self, path: &Path) -> String {
        match site_of(path) {
            Site::Disk => self.inner.drive_key(path),
            // One queue per server connection: jobs on the same server take turns.
            Site::Server(url) => url.origin(),
            // The drive the archive file is on is what is read.
            Site::Archive(place) => self.inner.drive_key(place.file()),
            Site::Unknown => String::new(),
        }
    }
    fn render_pdf(&self, path: &Path, page: u32, max: (u32, u32)) -> Result<PdfRender, ShellError> {
        self.inner.render_pdf(&self.local(path, false)?, page, max)
    }
    fn pdf_thumbnail(
        &self,
        path: &Path,
        max_side: u32,
    ) -> Result<Option<arke_core::thumbs::Thumbnail>, ShellError> {
        if off_disk(path) {
            return Ok(None);
        }
        // The local shell renders it in the thumbnail host; the trait's default would render it
        // in this process.
        self.inner.pdf_thumbnail(path, max_side)
    }
    fn cloud_scan(&self, dir: &Path, items: &[Arc<str>]) -> CloudScan {
        if off_disk(dir) {
            return CloudScan::default();
        }
        self.inner.cloud_scan(dir, items)
    }
    fn cloud_verify(&self, dir: &Path, plain: Vec<Arc<str>>) -> (Vec<Arc<str>>, Vec<Arc<str>>) {
        if off_disk(dir) {
            return (plain, Vec::new());
        }
        self.inner.cloud_verify(dir, plain)
    }
    fn cloud_item_states(
        &self,
        dir: &Path,
        items: &[(Arc<str>, bool)],
    ) -> Vec<(Arc<str>, arke_core::entry::CloudSync)> {
        if off_disk(dir) {
            return Vec::new();
        }
        self.inner.cloud_item_states(dir, items)
    }
    fn folder_visit(&self, slot: u64, visit: Option<crate::shell::FolderVisit>) {
        if visit.as_ref().is_some_and(|v| off_disk(&v.dir)) {
            return;
        }
        self.inner.folder_visit(slot, visit);
    }
    fn folder_revisit(&self, slot: u64) {
        // Folders off the disk are never announced, so the pane's announcement is one on it.
        self.inner.folder_revisit(slot);
    }
    fn beep(&self) {
        self.inner.beep();
    }
}

/// The phones connected now, as last read ([`refresh_phones`]). Reading them takes WPD a moment
/// (the first time, while it starts), so the sidebar never waits for it: it takes this list and
/// is reloaded once a new one is in.
static PHONES: parking_lot::Mutex<Vec<arke_remote::mtp::Device>> =
    parking_lot::Mutex::new(Vec::new());

/// The phones in [`PHONES`] as places under This PC (#292).
fn phone_places() -> Vec<Place> {
    PHONES
        .lock()
        .iter()
        .map(|device| Place {
            label: device.name.clone(),
            path: PathBuf::from(format!("mtp://{}", device.key)),
            kind: crate::shell::PlaceKind::Phone,
        })
        .collect()
}

/// The last of the reads of [`PHONES`] asked for: what an older one answers is dropped.
static PHONES_ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How long after a notice of a portable device the phones are read again, one after the other: a
/// phone changes its USB mode as it is plugged in and is gone from the list in between, and the
/// last notice can come before it is back (#1713).
const PHONES_AGAIN: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(4)];

/// Reads which phones are connected at startup; see [`phones_changed`] for later.
pub(crate) fn refresh_phones(remotes: Arc<Remotes>, cx: &mut gpui::App) {
    read_phones(remotes, &[], cx);
}

/// Windows says a portable device came or went: reads the phones now and, as that can be too
/// early or fail, twice more ([`PHONES_AGAIN`]).
pub(crate) fn phones_changed(remotes: Arc<Remotes>, cx: &mut gpui::App) {
    read_phones(remotes, &PHONES_AGAIN, cx);
}

/// Reads which phones are connected (in the background), now and after each of `again`, and, when
/// that changed, has every sidebar list its places again. A later call takes over from this one.
fn read_phones(remotes: Arc<Remotes>, again: &'static [Duration], cx: &mut gpui::App) {
    let turn = PHONES_ASKED.fetch_add(1, Ordering::Relaxed) + 1;
    let superseded = move || PHONES_ASKED.load(Ordering::Relaxed) != turn;
    cx.spawn(async move |cx| {
        for wait in std::iter::once(None).chain(again.iter().copied().map(Some)) {
            if let Some(wait) = wait {
                cx.background_executor().timer(wait).await;
                if superseded() {
                    return;
                }
            }
            let remotes = Arc::clone(&remotes);
            let read = cx
                .background_executor()
                .spawn(async move { remotes.portable_devices() })
                .await;
            if superseded() {
                return;
            }
            match read {
                Ok(devices) => {
                    if keep_phones(devices) {
                        cx.update(crate::workspace::reload_places_everywhere);
                    }
                }
                Err(err) => log::info!("portable devices not listed: {err}"),
            }
        }
    })
    .detach();
}

/// Takes `devices` as the phones connected now; whether that changed them.
fn keep_phones(devices: Vec<arke_remote::mtp::Device>) -> bool {
    let mut phones = PHONES.lock();
    let changed = *phones != devices;
    if changed {
        log::info!("portable devices: {}", devices.len());
        PHONE_NAMES
            .lock()
            .extend(devices.iter().map(|d| (d.key.clone(), d.name.clone())));
        *phones = devices;
    }
    changed
}

/// The names of the phones connected since Arke started, by key: a tab on one that was pulled out
/// keeps its name.
static PHONE_NAMES: parking_lot::Mutex<std::collections::BTreeMap<String, String>> =
    parking_lot::Mutex::new(std::collections::BTreeMap::new());

/// The name of the phone whose top `path` is, as the sidebar has it; `None` for any other path.
/// One that wasn't connected yet (a tab restored on it) goes by its key without the part that
/// tells two phones of one name apart (`pixel-7` for `pixel-7-3fa2c1`).
pub(crate) fn phone_name(path: &Path) -> Option<String> {
    let key = path
        .to_str()?
        .strip_prefix("mtp://")?
        .trim_end_matches(['/', '\\']);
    if key.is_empty() || key.contains(['/', '\\']) {
        return None;
    }
    if let Some(name) = PHONE_NAMES.lock().get(key) {
        return Some(name.clone());
    }
    let name = key
        .rsplit_once('-')
        .filter(|(_, tail)| tail.len() == 6 && tail.bytes().all(|b| b.is_ascii_hexdigit()))
        .map_or(key, |(name, _)| name);
    Some(name.to_owned())
}

// Only Windows takes virtual files.
#[cfg(any(windows, test))]
mod unpacking;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use arke_remote::testing_mtp::{FakeDevices, Node};

    const DAY: Duration = Duration::from_hours(24);

    /// A phone with two photos in `DCIM`, and the guard of the hub's download cache.
    fn phone() -> (Arc<FakeDevices>, Arc<Remotes>, tempfile::TempDir) {
        let devices = Arc::new(FakeDevices::default());
        devices.plug(
            "phone",
            "Phone",
            Node::folder([(
                "Internal",
                Node::folder([(
                    "DCIM",
                    Node::folder([
                        ("a.jpg", Node::file(b"jpeg bytes")),
                        ("b.jpg", Node::file(b"more jpeg bytes")),
                    ]),
                )]),
            )]),
        );
        let cache = tempfile::Builder::new()
            .prefix("arke-stage-test-")
            .tempdir()
            .unwrap();
        let remotes = test_remotes_with(
            Arc::clone(&devices) as Arc<dyn arke_remote::mtp::Portable>,
            cache.path().to_path_buf(),
        );
        (devices, remotes, cache)
    }

    fn entries(dir: &Path) -> usize {
        std::fs::read_dir(dir).map_or(0, Iterator::count)
    }

    /// The test SFTP server on `root`, signed in to: its address and the hub.
    pub(crate) fn server(root: &Path, cache: &Path) -> (RemoteUrl, Arc<Remotes>) {
        use arke_remote::testing::{PASSWORD, USER, serve_sftp};
        let port = serve_sftp(root.to_path_buf(), 5);
        let remotes = test_remotes_with(Arc::new(arke_remote::mtp::NoDevices), cache.to_path_buf());
        let url =
            RemoteUrl::from_path(Path::new(&format!("sftp://{USER}@127.0.0.1:{port}/"))).unwrap();
        match remotes.list(&url) {
            Err(RemoteError::HostKeyUnknown(key)) => remotes.trust(&key).unwrap(),
            other => panic!("expected an unknown host key, got {other:?}"),
        }
        remotes.sign_in(&url, Some(PASSWORD.into()), false).unwrap();
        (url, remotes)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Names a server keeps apart that are one name on Windows: every file arrives, under a name
    /// of its own.
    #[test]
    fn names_that_are_one_on_windows_all_arrive() {
        let devices = Arc::new(FakeDevices::default());
        let files: [(&str, &[u8]); 6] = [
            ("A.txt", b"1"),
            ("a.txt", b"2"),
            ("a:b", b"3"),
            ("a?b", b"4"),
            ("end", b"5"),
            ("end.", b"6"),
        ];
        devices.plug(
            "phone",
            "Phone",
            Node::folder([("Dir", Node::folder(files.map(|(n, b)| (n, Node::file(b)))))]),
        );
        let tmp = tempfile::tempdir().unwrap();
        let remotes = test_remotes_with(
            devices as Arc<dyn arke_remote::mtp::Portable>,
            tmp.path().join("cache"),
        );
        let url = RemoteUrl::from_path(Path::new("mtp://phone/Dir")).unwrap();
        let entry = remotes.stat(&url).unwrap();
        let local = tmp.path().join("Dir");
        let progress = OpProgress::default();
        assert!(download_tree(&remotes, &url, &entry, &local, &Sink(&progress)).unwrap());
        let mut bodies: Vec<Vec<u8>> = names(&local)
            .iter()
            .map(|n| std::fs::read(local.join(n)).unwrap())
            .collect();
        bodies.sort();
        assert_eq!(bodies, [b"1", b"2", b"3", b"4", b"5", b"6"]);
    }

    /// #1999: a copy from a server, and one from there to another folder on it, keep the
    /// originals' dates, folders too.
    #[test]
    fn copies_of_server_items_keep_their_dates() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let inner = root.join("Dir").join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join("a.txt"), "a").unwrap();
        let then = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        for path in [
            inner.join("a.txt"),
            inner.clone(),
            inner.parent().unwrap().into(),
        ] {
            arke_core::fs::set_modified(&path, then).unwrap();
        }
        let modified = |path: PathBuf| std::fs::metadata(path).unwrap().modified().unwrap();
        let (url, remotes) = server(&root, &tmp.path().join("cache"));
        let from = url.join("Dir");
        let entry = remotes.stat(&from).unwrap();
        let progress = OpProgress::default();
        let local = tmp.path().join("Dir");
        assert!(download_tree(&remotes, &from, &entry, &local, &Sink(&progress)).unwrap());
        let stage = tmp.path().join("stage");
        std::fs::create_dir(&stage).unwrap();
        let to = url.join("Copy");
        let sink = Sink(&progress);
        assert!(copy_between(&remotes, &from, &entry, &to, &stage, &sink, false).unwrap());
        for top in [local, root.join("Copy")] {
            assert_eq!(modified(top.clone()), then, "{}", top.display());
            assert_eq!(modified(top.join("inner")), then);
            assert_eq!(modified(top.join("inner").join("a.txt")), then);
        }
    }

    /// A phone's top goes by the name the phone gives itself, also once it was pulled out; one not
    /// seen yet by its key without the part only Arke needs. Its folders keep their own names.
    #[test]
    fn a_phone_goes_by_its_name() {
        let name = |path: &str| phone_name(Path::new(path));
        assert_eq!(
            name("mtp://pixel-8-pro-f519e4").as_deref(),
            Some("pixel-8-pro")
        );
        keep_phones(vec![arke_remote::mtp::Device {
            key: "pixel-8-pro-f519e4".into(),
            name: "Pixel 8 Pro".into(),
        }]);
        assert_eq!(
            name("mtp://pixel-8-pro-f519e4").as_deref(),
            Some("Pixel 8 Pro")
        );
        keep_phones(Vec::new());
        assert_eq!(
            name("mtp://pixel-8-pro-f519e4/").as_deref(),
            Some("Pixel 8 Pro")
        );
        assert_eq!(name("mtp://pixel-8-pro-f519e4/Internal"), None);
        assert_eq!(name("mtp://my-camera").as_deref(), Some("my-camera"));
        assert_eq!(name("sftp://pixel-8-pro-f519e4"), None);
    }

    /// Replacing on a server or here keeps the old file until the new one is complete: a transfer
    /// that fails leaves it as it was, and nothing beside it.
    #[test]
    fn a_failed_replace_keeps_the_old_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.txt"), "old").unwrap();
        std::fs::write(root.join("b.txt"), "other").unwrap();
        let (url, remotes) = server(&root, &tmp.path().join("cache"));
        let a = url.join("a.txt");
        let write = |to: &RemoteUrl, text: &str| {
            let mut bytes = text.as_bytes();
            let len = bytes.len() as u64;
            remotes.upload_file(Path::new(""), to, &mut bytes, len, &arke_remote::NoProgress)
        };
        let failed = put_remote(&remotes, &a, true, |to| {
            write(to, "half")?;
            Err(RemoteError::Cancelled)
        });
        assert!(matches!(failed, Err(RemoteError::Cancelled)), "{failed:?}");
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"old");
        assert_eq!(names(&root), ["a.txt", "b.txt"]);

        assert!(put_remote(&remotes, &a, true, |to| write(to, "new").map(|()| true)).unwrap());
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"new");
        assert_eq!(names(&root), ["a.txt", "b.txt"]);

        // A move on the server: what isn't there to take its place leaves it.
        assert!(swap_in(&remotes, &url.join("gone.txt"), &a).is_err());
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"new");
        swap_in(&remotes, &url.join("b.txt"), &a).unwrap();
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"other");
        assert_eq!(names(&root), ["a.txt"]);

        // Downloading over a file here.
        let here = tmp.path().join("here");
        std::fs::create_dir(&here).unwrap();
        let dest = here.join("a.txt");
        std::fs::write(&dest, "mine").unwrap();
        let gone =
            remotes.download_file(&url.join("gone.txt"), &dest, None, &arke_remote::NoProgress);
        assert!(gone.is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"mine");
        assert_eq!(names(&here), ["a.txt"]);
        remotes
            .download_file(&a, &dest, None, &arke_remote::NoProgress)
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"other");
        assert_eq!(names(&here), ["a.txt"]);
    }

    /// A staging that fails partway, or goes over the limit, deletes its folder again (#529).
    #[test]
    fn a_staging_that_fails_leaves_no_folder_behind() {
        let (_devices, remotes, _cache) = phone();
        let staged = remotes.cache_dir().join("staged");
        let dcim = PathBuf::from("mtp://phone/Internal/DCIM");
        let photo = dcim.join("a.jpg");
        // The first item is downloaded, then the second isn't there.
        let failed = stage_local_copies(&remotes, &[photo.clone(), dcim.join("gone.jpg")], 1 << 20);
        assert!(matches!(failed, Err(RemoteError::NotFound)), "{failed:?}");
        assert_eq!(entries(&staged), 0, "the partial staging was removed");
        // A folder is only found too large once its files are downloaded.
        let too_large = stage_local_copies(&remotes, std::slice::from_ref(&dcim), 12);
        assert!(
            matches!(too_large, Err(RemoteError::TooLarge)),
            "{too_large:?}"
        );
        assert_eq!(
            entries(&staged),
            0,
            "the staging over the limit was removed"
        );
        // One that works keeps its copies.
        let copies = stage_local_copies(&remotes, &[photo], 1 << 20).unwrap();
        assert_eq!(std::fs::read(&copies[0]).unwrap(), b"jpeg bytes");
        assert_eq!(entries(&staged), 1);
    }

    /// Remote items are listed for other programs as each item and everything under a folder,
    /// folders first, with free Windows names and the files' sizes; only items read in full
    /// (all under them) count as moved out (#529).
    #[test]
    fn remote_items_are_listed_with_relative_names_folders_and_sizes() {
        let (_devices, remotes, _cache) = phone();
        let dcim = PathBuf::from("mtp://phone/Internal/DCIM");
        let sites = Sites {
            remotes: &remotes,
            archives: None,
        };
        let listing = list_virtual(sites, &[dcim.clone(), dcim.join("a.jpg")]).unwrap();
        let listed: Vec<(&str, bool, Option<u64>)> = listing
            .items
            .iter()
            .map(|i| (i.rel.as_str(), i.is_dir(), i.size))
            .collect();
        assert_eq!(
            listed,
            [
                ("DCIM", true, None),
                (r"DCIM\a.jpg", false, Some(10)),
                (r"DCIM\b.jpg", false, Some(15)),
                ("a.jpg", false, Some(10)),
            ]
        );
        assert_eq!(
            listing.items[1].url,
            RemoteUrl::from_path(&dcim.join("a.jpg")).map(Origin::Server)
        );
        assert_eq!(listing.tops.len(), 2);
        assert_eq!(listing.tops[0].range, 0..3);
        assert!(listing.tops.iter().all(|top| top.whole));

        assert!(listing.fully_read().is_empty());
        listing.mark_read(1);
        listing.mark_read(3);
        assert_eq!(
            listing.fully_read(),
            [listing.tops[1].url.url().unwrap().clone()],
            "the folder isn't read in full yet"
        );
        listing.mark_read(2);
        assert_eq!(listing.fully_read().len(), 2);
        assert!(!listing.set_moved_out());
        assert!(listing.moved_out());
        assert_eq!(listing.take_fully_read().len(), 2);
        assert!(
            listing.take_fully_read().is_empty(),
            "each original is handed over once"
        );

        // The same name twice gets a free one, as a paste would.
        let twice = list_virtual(sites, &[dcim.clone(), dcim]).unwrap();
        let tops: Vec<&str> = twice
            .tops
            .iter()
            .map(|top| twice.items[top.range.start].rel.as_str())
            .collect();
        assert_eq!(tops, ["DCIM", "DCIM (2)"]);
    }

    /// Sets all of a file's times to `when`.
    fn age(path: &Path, when: SystemTime) {
        crate::platform::sys::set_file_times(path, when).unwrap();
    }

    /// At start, old staging folders and old downloads go; recent ones, a download open in a
    /// program and folders Arke doesn't make stay (#529).
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows creation times and sharing modes")]
    fn old_copies_are_pruned_and_recent_or_open_ones_kept() {
        let dir = tempfile::Builder::new()
            .prefix("arke-prune-test-")
            .tempdir()
            .unwrap();
        let root = dir.path();
        let now = SystemTime::now();
        let since = |t: SystemTime| t.duration_since(SystemTime::UNIX_EPOCH).unwrap();
        let old_stage = root
            .join("staged")
            .join(format!("{}-0", since(now - 2 * DAY).as_millis()));
        let new_stage = root
            .join("staged")
            .join(format!("{}-1", since(now).as_millis()));
        for stage in [&old_stage, &new_stage] {
            std::fs::create_dir_all(stage.join("DCIM")).unwrap();
            std::fs::write(stage.join("DCIM").join("a.jpg"), b"x").unwrap();
        }
        let fetched = root.join("0123456789abcdef");
        std::fs::create_dir_all(&fetched).unwrap();
        let (old, open, fresh) = (
            fetched.join("old.jpg"),
            fetched.join("open.jpg"),
            fetched.join("fresh.jpg"),
        );
        let other = root.join("not-ours");
        std::fs::create_dir_all(&other).unwrap();
        let foreign = other.join("keep.txt");
        for file in [&old, &open, &fresh, &foreign] {
            std::fs::write(file, b"x").unwrap();
        }
        for file in [&old, &open, &foreign] {
            age(file, now - 2 * DAY);
        }
        let held = std::fs::File::open(&open).unwrap();

        prune_cache(root, now);
        assert!(!old_stage.exists(), "an old staging folder goes");
        assert!(new_stage.join("DCIM").join("a.jpg").exists());
        assert!(!old.exists(), "an old download goes");
        assert!(open.exists(), "a download open in a program stays");
        assert!(fresh.exists());
        assert!(foreign.exists(), "folders Arke doesn't make are left alone");

        drop(held);
        prune_cache(root, now + 2 * DAY);
        assert!(!fetched.exists(), "an old folder left empty goes too");
        assert!(!new_stage.exists());
        assert!(foreign.exists());
    }

    #[test]
    fn staging_folders_are_dated_by_their_names() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_millis(1_767_323_045_123);
        assert_eq!(staged_time("1767323045123-4"), Some(t));
        assert_eq!(staged_time("photos"), None);
        assert!(is_fetch_folder("0123456789abcdef"));
        assert!(!is_fetch_folder("staged"));
        assert!(
            !is_stale(None, SystemTime::now()),
            "an unknown time is never old"
        );
    }

    /// A connected phone shows under This PC, opening its `mtp://` location (#292).
    #[test]
    fn phones_are_places_under_this_pc() {
        *PHONES.lock() = vec![arke_remote::mtp::Device {
            key: "pixel-7-3fa2c1".into(),
            name: "Pixel 7".into(),
        }];
        let places = phone_places();
        assert_eq!(places.len(), 1);
        assert_eq!(places[0].label, "Pixel 7");
        assert_eq!(places[0].path, PathBuf::from("mtp://pixel-7-3fa2c1"));
        assert_eq!(places[0].kind, crate::shell::PlaceKind::Phone);
        assert!(arke_core::remote::is_remote(&places[0].path));
        PHONES.lock().clear();
        assert!(phone_places().is_empty());
    }

    /// Windows' last notice about a phone can come before the phone is in its list: it is read
    /// again a little later, and gone again when it is pulled out (#1713).
    #[gpui::test]
    fn a_phone_listed_only_after_the_notice_is_found(cx: &mut gpui::TestAppContext) {
        let (devices, remotes, _cache) = phone();
        devices.unplug("phone");
        cx.update(|cx| phones_changed(Arc::clone(&remotes), cx));
        cx.run_until_parked();
        assert!(phone_places().is_empty(), "not listed yet");

        devices.plug("phone", "Phone", Node::folder([]));
        cx.executor().advance_clock(PHONES_AGAIN[0]);
        cx.run_until_parked();
        assert_eq!(phone_places().len(), 1, "read again after the notice");

        devices.unplug("phone");
        cx.executor().advance_clock(PHONES_AGAIN[1]);
        cx.run_until_parked();
        assert!(phone_places().is_empty());
    }

    /// Notices in quick succession are read side by side: the last one asked counts, whichever
    /// answers last (the order differs from one iteration to the next).
    #[gpui::test(iterations = 20)]
    fn an_older_read_of_the_phones_is_dropped(cx: &mut gpui::TestAppContext) {
        PHONES.lock().clear();
        let (_devices, with_phone, _cache) = phone();
        let (none, without, _other_cache) = phone();
        none.unplug("phone");
        cx.update(|cx| {
            phones_changed(without, cx);
            phones_changed(with_phone, cx);
        });
        cx.run_until_parked();
        assert_eq!(phone_places().len(), 1, "the older answer came last");
    }

    #[test]
    fn free_names_never_overwrite() {
        let taken: HashSet<String> = ["a.txt", "a (2).txt", "docs"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(free_name("a.txt", false, &taken), "a (3).txt");
        assert_eq!(free_name("A.TXT", false, &taken), "A (3).TXT");
        assert_eq!(free_name("docs", true, &taken), "docs (2)");
        assert_eq!(free_name("b.txt", false, &taken), "b.txt");
        assert_eq!(free_name(".env", false, &taken), ".env");
    }

    #[test]
    fn only_operations_on_servers_are_routed() {
        let local = PathBuf::from(r"C:\a");
        let server = PathBuf::from("sftp://u@h/home");
        assert!(!RemoteShell::touches_remote(&FileOp::Copy {
            sources: vec![local.clone()],
            dest: PathBuf::from(r"D:\"),
        }));
        assert!(RemoteShell::touches_remote(&FileOp::Copy {
            sources: vec![local.clone()],
            dest: server.clone(),
        }));
        assert!(RemoteShell::touches_remote(&FileOp::Delete {
            paths: vec![server.join("x")],
            recycle: true,
        }));
        assert!(RemoteShell::touches_remote(&FileOp::NewFolder {
            parent: server,
            name: "n".into(),
        }));
        assert!(!RemoteShell::touches_remote(&FileOp::Rename {
            path: local,
            new_name: "b".into(),
        }));
    }
}
