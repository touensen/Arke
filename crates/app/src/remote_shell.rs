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

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use arke_core::failure::FailReason;
use arke_core::remote::RemoteUrl;
use arke_core::{Entry, EntryKind};
use arke_remote::{RemoteError, Remotes, TransferSink};
use parking_lot::Mutex;
use rust_i18n::t;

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

fn remote(path: &Path) -> Option<RemoteUrl> {
    RemoteUrl::from_path(path)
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
        self.0.work_done.fetch_add(n, Ordering::Relaxed);
    }
}

impl Sink<'_> {
    fn item_done(&self) {
        self.0.done.fetch_add(1, Ordering::Relaxed);
    }
    fn add_total(&self, bytes: u64) {
        self.0.work_in_bytes.store(true, Ordering::Relaxed);
        self.0.bytes_total.fetch_add(bytes, Ordering::Relaxed);
        self.0.work_total.fetch_add(bytes, Ordering::Relaxed);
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
        match remotes.mkdir(url) {
            Ok(()) | Err(RemoteError::Exists) => {}
            Err(e) => return Err(e),
        }
        let mut whole = true;
        for item in std::fs::read_dir(local)? {
            let item = item?;
            let name = item.file_name().to_string_lossy().into_owned();
            whole &= upload_tree(remotes, &item.path(), &url.join(&name), sink)?;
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
    if sink.cancelled() {
        return Err(RemoteError::Cancelled);
    }
    let mut whole = true;
    match entry.kind {
        EntryKind::Dir => {
            std::fs::create_dir_all(local)?;
            let mut taken = local_names(local);
            for child in remotes.list(url)? {
                if child.kind == EntryKind::File {
                    sink.add_total(child.size);
                }
                let place = own_place(&child, local, &mut taken);
                whole &= download_tree(remotes, &url.join(&child.name), &child, &place, sink)?;
            }
        }
        // A folder link on the server is not followed (it may loop).
        EntryKind::Link { is_dir: true } => return Ok(false),
        EntryKind::File | EntryKind::Link { is_dir: false } => {
            remotes.download_file(url, local, sink)?;
        }
    }
    sink.item_done();
    Ok(whole)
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
/// nothing was left out, as for [`upload_tree`].
fn copy_between(
    remotes: &Remotes,
    from: &RemoteUrl,
    entry: &Entry,
    to: &RemoteUrl,
    stage: &Path,
    sink: &Sink<'_>,
) -> Result<bool, RemoteError> {
    if sink.cancelled() {
        return Err(RemoteError::Cancelled);
    }
    match entry.kind {
        EntryKind::Dir => {
            match remotes.mkdir(to) {
                Ok(()) | Err(RemoteError::Exists) => {}
                Err(e) => return Err(e),
            }
            let mut whole = true;
            for child in remotes.list(from)? {
                if child.kind == EntryKind::File {
                    sink.add_total(child.size);
                }
                let (from, to) = (from.join(&child.name), to.join(&child.name));
                whole &= copy_between(remotes, &from, &child, &to, stage, sink)?;
            }
            sink.item_done();
            Ok(whole)
        }
        // Not followed (it may loop).
        EntryKind::Link { is_dir: true } => Ok(false),
        EntryKind::File | EntryKind::Link { is_dir: false } => {
            let local = stage.join("file");
            remotes.download_file(from, &local, sink)?;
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
fn local_names(dir: &Path) -> HashSet<String> {
    std::fs::read_dir(dir).map_or_default(|rd| {
        rd.filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().to_lowercase())
            .collect()
    })
}

// ───────────────────────── Virtual files (#529) ─────────────────────────

/// Longest relative name a file descriptor holds (`cFileName`: 260 units with the terminator).
const MAX_VIRTUAL_NAME: usize = 259;

/// One file or folder of remote items handed to another program as a virtual file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VirtualItem {
    /// Where it goes in the target folder: a Windows name for each level, joined by `\`.
    pub(crate) rel: String,
    /// The file on the server; `None` for a folder.
    pub(crate) url: Option<RemoteUrl>,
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
    pub(crate) url: RemoteUrl,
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

    /// The items given that a program read in full, all of what is under them included: after
    /// it moved them, only these originals may be deleted.
    pub(crate) fn fully_read(&self) -> Vec<RemoteUrl> {
        self.tops
            .iter()
            .filter(|top| top.whole && !top.range.is_empty())
            .filter(|top| top.range.clone().all(|i| self.was_read(i)))
            .map(|top| top.url.clone())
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
    pub(crate) fn take_fully_read(&self) -> Vec<(RemoteUrl, PathBuf)> {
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
pub(crate) fn list_virtual(remotes: &Remotes, sources: &[PathBuf]) -> Result<Listing, RemoteError> {
    let mut listing = Listing::default();
    let mut taken = HashSet::new();
    for source in sources {
        let url = remote(source).ok_or(RemoteError::NotFound)?;
        let entry = remotes.stat(&url)?;
        let name = free_name(
            &arke_remote::hub::local_name(&entry.name),
            entry.is_dir_like(),
            &taken,
        );
        taken.insert(name.to_lowercase());
        let start = listing.items.len();
        let whole = list_tree(remotes, &url, &entry, name, &mut listing.items)?;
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
    remotes: &Remotes,
    url: &RemoteUrl,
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
            for child in remotes.list(url)? {
                let name = free_name(
                    &arke_remote::hub::local_name(&child.name),
                    child.is_dir_like(),
                    &taken,
                );
                taken.insert(name.to_lowercase());
                let child_url = url.join(&child.name);
                whole &= list_tree(remotes, &child_url, &child, format!("{rel}\\{name}"), out)?;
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
/// program first asks what they are, read from the server only as it reads their bytes.
pub(crate) struct RemoteItems {
    pub(crate) remotes: Arc<Remotes>,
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
        Arc::new(Self {
            remotes,
            sources,
            cut,
            listing: Mutex::new(None),
        })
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
        let listing = Arc::new(list_virtual(&self.remotes, &self.sources)?);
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
        let bytes = listing.items.iter().filter_map(|item| item.size).sum();
        sink.add_total(bytes);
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
                    None => std::fs::create_dir_all(&place)?,
                    Some(url) => self.remotes.download_file(url, &place, &sink)?,
                }
                sink.item_done();
            }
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
        portable: Arc::new(crate::platform::sys::SystemPortable::new()),
    });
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
            clip: Mutex::new(None),
        }
    }

    /// Remote items on the clipboard as virtual files, nothing downloaded (#529). `None` if they
    /// can't be (some are local, or the system refused): then they are staged.
    fn set_virtual(&self, files: &ClipboardFiles) -> Result<Option<u32>, ShellError> {
        if !files.paths.iter().all(|p| remote(p).is_some()) {
            return Ok(None);
        }
        let items = RemoteItems::new(Arc::clone(&self.remotes), files.paths.clone(), files.cut);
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
        let staged = match stage_local_copies(&self.remotes, &files.paths, STAGE_MAX) {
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
        match op {
            FileOp::Copy { sources, dest } | FileOp::Move { sources, dest } => {
                remote(dest).is_some() || sources.iter().any(|p| remote(p).is_some())
            }
            FileOp::Delete { paths, .. } => paths.iter().any(|p| remote(p).is_some()),
            FileOp::Rename { path, .. } => remote(path).is_some(),
            FileOp::RenameMany { items } => items.iter().any(|(p, _)| remote(p).is_some()),
            FileOp::NewFolder { parent, .. } | FileOp::NewFile { parent, .. } => {
                remote(parent).is_some()
            }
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
        // Totals first, so the progress bar is right from the start.
        for item in &items {
            match remote(&item.source) {
                None => sink.add_total(local_size(&item.source)),
                Some(url) => {
                    if let Ok(e) = remotes.stat(&url)
                        && e.kind == EntryKind::File
                    {
                        sink.add_total(e.size);
                    }
                }
            }
        }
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
            if !SettledOp::may_write(replaced, None, &target, found.as_ref()) {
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
                    if is_move && from.same_origin(&folder) {
                        if replace {
                            swap_in(remotes, &from, &url)?;
                        } else {
                            remotes.rename(&from, &url)?;
                        }
                        sink.item_done();
                        continue;
                    }
                    // Between servers (or a copy on one server: SFTP has no server-side copy):
                    // through a local staging folder.
                    let stage = stage_dir(remotes)?;
                    let cleanup = StageGuard(Some(stage.clone()));
                    let result = put_remote(remotes, &url, replace, |to| {
                        copy_between(remotes, &from, &entry, to, &stage, &sink)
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
                    // A file here is replaced once the new one is complete (`download_file`).
                    let whole = download_tree(remotes, &from, &entry, &target, &sink)?;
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
        Err(ShellError::Remote(RemoteError::Cancelled)) => Ok(OpOutcome::Cancelled),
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
        match remote(path) {
            // A downloaded copy has no folder to step through.
            Some(url) => {
                let local = self.remotes.fetch(&url, OPEN_MAX).map_err(|e| match e {
                    // The user is asked before it goes on there (#381, #1404).
                    RemoteError::Elsewhere(server) => ShellError::Elsewhere(server),
                    other => ShellError::from(std::io::Error::from(other)),
                })?;
                self.inner.open(&local, None)
            }
            None => self.inner.open(path, sort),
        }
    }
    fn open_many(
        &self,
        paths: &[PathBuf],
        sort: Option<arke_core::SortSpec>,
    ) -> Vec<(PathBuf, ShellError)> {
        // Remote files are downloaded and opened one by one.
        let (remote, local): (Vec<PathBuf>, Vec<PathBuf>) =
            paths.iter().cloned().partition(|p| remote(p).is_some());
        let mut failed = if local.is_empty() {
            Vec::new()
        } else {
            self.inner.open_many(&local, sort)
        };
        failed.extend(
            remote
                .into_iter()
                .filter_map(|path| self.open(&path, sort).err().map(|e| (path, e))),
        );
        failed
    }
    fn opens_with_arke(&self, path: &Path) -> bool {
        // By its type: a downloaded copy of it would open the same way.
        self.inner.opens_with_arke(path)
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
        if Self::touches_remote(&op.op) {
            // No undo on servers, as above.
            return (outcome(self.transfer(op, owner, progress)), None);
        }
        self.inner.file_op_settled(op, owner, progress)
    }
    fn can_elevate(&self, paths: &[PathBuf]) -> bool {
        // Servers and phones have permissions of their own.
        !paths.iter().any(|p| remote(p).is_some()) && self.inner.can_elevate(paths)
    }
    fn file_op_elevated(
        &self,
        op: &SettledOp,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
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
        if paths.iter().any(|p| remote(p).is_some()) {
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
        if paths.iter().any(|p| remote(p).is_some()) {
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
        if remote(&request.path).is_some() {
            let request = DragImageRequest {
                own_icon: false,
                ..request.clone()
            };
            return self.inner.drag_image(base, &request);
        }
        self.inner.drag_image(base, request)
    }
    fn undo(&self, undo: &Undo, owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        self.inner.undo(undo, owner)
    }
    fn undo_tracked(
        &self,
        undo: &Undo,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        self.inner.undo_tracked(undo, owner, progress)
    }
    fn recycle_bin(
        &self,
        found: &mut dyn FnMut(Vec<RecycledItem>) -> bool,
    ) -> Result<(), ShellError> {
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
        if !files.paths.iter().any(|p| remote(p).is_some()) {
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
        remote(path).is_none() && self.inner.is_local_disk(path)
    }
    fn is_fixed_disk(&self, path: &Path) -> bool {
        remote(path).is_none() && self.inner.is_fixed_disk(path)
    }
    fn has_recycle_bin(&self, path: &Path) -> bool {
        remote(path).is_none() && self.inner.has_recycle_bin(path)
    }
    fn file_icon(&self, path: &Path, size: u32) -> Option<arke_core::thumbs::Thumbnail> {
        if remote(path).is_some() {
            return None;
        }
        self.inner.file_icon(path, size)
    }
    fn type_icon(&self, ext: &str, px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        self.inner.type_icon(ext, px)
    }
    fn app_icon(&self, ext: &str, px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        self.inner.app_icon(ext, px)
    }
    fn video_thumbnail(
        &self,
        path: &Path,
        max_side: u32,
    ) -> Result<Option<arke_core::thumbs::Thumbnail>, ShellError> {
        if remote(path).is_some() {
            return Ok(None);
        }
        self.inner.video_thumbnail(path, max_side)
    }
    fn cloud_thumbnail(
        &self,
        path: &Path,
        max_side: u32,
    ) -> Result<crate::shell::CloudThumb, ShellError> {
        if remote(path).is_some() {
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
        if remote(path).is_some() {
            return Ok(None);
        }
        self.inner.media_details(path)
    }
    fn open_video(&self, path: &Path, max: (u32, u32)) -> Option<crate::video_host::VideoSession> {
        if remote(path).is_some() {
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
        if remote(path).is_some() {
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
        if paths.iter().any(|p| remote(p).is_some()) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.shell_menu(paths, background, extended)
    }
    fn has_shell_menu(&self, items: &[(PathBuf, bool)], background: bool) -> bool {
        items.iter().all(|(p, _)| remote(p).is_none())
            && self.inner.has_shell_menu(items, background)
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
        self.inner.share(files, title, owner)
    }
    fn release_shell_menu(&self, session: u64) {
        self.inner.release_shell_menu(session);
    }
    fn fill_shell_submenu(
        &self,
        session: u64,
        index: u32,
    ) -> Result<Vec<crate::shell::ShellMenuEntry>, ShellError> {
        self.inner.fill_shell_submenu(session, index)
    }
    fn shell_menu_kind(&self, paths: &[PathBuf], background: bool) -> Option<String> {
        if paths.iter().any(|p| remote(p).is_some()) {
            return None;
        }
        self.inner.shell_menu_kind(paths, background)
    }
    fn packaged_item_types(&self, clsid: &str) -> Vec<String> {
        self.inner.packaged_item_types(clsid)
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
        if remote(path).is_some() {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.fill_new_file(path, fill)
    }
    fn shell_menu_handlers(
        &self,
        paths: &[PathBuf],
        background: bool,
    ) -> Result<Vec<crate::shell::MenuHandler>, ShellError> {
        if paths.iter().any(|p| remote(p).is_some()) {
            return Err(ShellError::NotOnRemote);
        }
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
        if paths.iter().any(|p| remote(p).is_some()) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner
            .shell_menu_handler(paths, background, extended, handler, group)
    }
    fn shell_drop_handlers(
        &self,
        folder: &Path,
    ) -> Result<Vec<crate::shell::MenuHandler>, ShellError> {
        if remote(folder).is_some() {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.shell_drop_handlers(folder)
    }
    fn shell_drop_handler(
        &self,
        paths: &[PathBuf],
        folder: &Path,
        handler: &crate::shell::MenuHandler,
        group: u64,
    ) -> Result<(ShellMenu, std::time::Duration), ShellError> {
        if remote(folder).is_some() || paths.iter().any(|p| remote(p).is_some()) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.shell_drop_handler(paths, folder, handler, group)
    }
    fn set_clipboard_text(&self, text: &str) -> Result<(), ShellError> {
        self.inner.set_clipboard_text(text)
    }
    fn reveal_in_explorer(&self, path: &Path, select: bool) -> Result<(), ShellError> {
        if remote(path).is_some() {
            return Err(ShellError::NotOnRemote);
        }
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
        if remote(path).is_some() {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.run_path_verb(path, verb)
    }
    fn file_details(&self, path: &Path) -> crate::shell::FileDetails {
        if remote(path).is_some() {
            return crate::shell::FileDetails::default();
        }
        self.inner.file_details(path)
    }
    fn set_attributes(&self, paths: &[PathBuf], set: u32, clear: u32) -> Result<(), ShellError> {
        if paths.iter().any(|p| remote(p).is_some()) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.set_attributes(paths, set, clear)
    }
    fn is_blocked(&self, path: &Path) -> bool {
        remote(path).is_none() && self.inner.is_blocked(path)
    }
    fn unblock(&self, path: &Path) -> Result<(), ShellError> {
        if remote(path).is_some() {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.unblock(path)
    }
    fn default_app(&self, path: &Path) -> Option<String> {
        if remote(path).is_some() {
            return None;
        }
        self.inner.default_app(path)
    }
    fn volume_info(&self, root: &Path) -> Option<crate::shell::VolumeInfo> {
        if remote(root).is_some() {
            return None;
        }
        self.inner.volume_info(root)
    }
    fn show_properties(
        &self,
        paths: &[PathBuf],
        owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        if paths.iter().any(|p| remote(p).is_some()) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.show_properties(paths, owner)
    }
    fn shortcut_target(&self, path: &Path) -> Option<(PathBuf, bool)> {
        if remote(path).is_some() {
            return None;
        }
        self.inner.shortcut_target(path)
    }
    fn set_cloud_pin(&self, paths: &[PathBuf], pin: CloudPin) -> Result<(), ShellError> {
        if paths.iter().any(|p| remote(p).is_some()) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.set_cloud_pin(paths, pin)
    }
    fn create_shortcuts(
        &self,
        sources: &[PathBuf],
        dest: &Path,
    ) -> Result<Vec<PathBuf>, ShellError> {
        if remote(dest).is_some() || sources.iter().any(|p| remote(p).is_some()) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.create_shortcuts(sources, dest)
    }
    fn recent_files(&self, limit: usize) -> Vec<crate::home::RecentFile> {
        self.inner.recent_files(limit)
    }
    fn remove_recent_file(&self, path: &Path) -> Result<(), ShellError> {
        self.inner.remove_recent_file(path)
    }
    fn is_ejectable(&self, root: &Path) -> bool {
        remote(root).is_none() && self.inner.is_ejectable(root)
    }
    fn is_optical(&self, root: &Path) -> bool {
        remote(root).is_none() && self.inner.is_optical(root)
    }
    fn disc_media(&self, root: &Path) -> crate::shell::DiscMedia {
        if remote(root).is_some() {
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
    fn is_drive_locked(&self, root: &Path) -> bool {
        remote(root).is_none() && self.inner.is_drive_locked(root)
    }
    fn unlock_drive(&self, root: &Path) -> Result<bool, ShellError> {
        if remote(root).is_some() {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.unlock_drive(root)
    }
    fn folder_access(&self, path: &Path) -> crate::shell::FolderAccess {
        // Servers and phones have permissions of their own.
        if remote(path).is_some() {
            return crate::shell::FolderAccess::NotDenied;
        }
        self.inner.folder_access(path)
    }
    fn grant_folder_access(&self, path: &Path) -> Result<crate::shell::AccessGrant, ShellError> {
        if remote(path).is_some() {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.grant_folder_access(path)
    }
    fn ejects_with_windows(&self) -> bool {
        self.inner.ejects_with_windows()
    }
    fn format_drive(&self, root: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        if remote(root).is_some() {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.format_drive(root, owner)
    }
    fn disk_cleanup(&self, root: &Path) -> Result<(), ShellError> {
        if remote(root).is_some() {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.disk_cleanup(root)
    }
    fn choose_app(&self, path: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        if remote(path).is_some() {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.choose_app(path, owner)
    }
    fn type_apps(&self, path: &Path, icon_px: u32) -> Vec<crate::shell::TypeApp> {
        if remote(path).is_some() {
            return Vec::new();
        }
        self.inner.type_apps(path, icon_px)
    }
    fn open_with_type_app(&self, path: &Path, id: &str) -> Result<bool, ShellError> {
        if remote(path).is_some() {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.open_with_type_app(path, id)
    }
    fn set_default_app(&self, path: &Path, owner: Option<WindowRef>) -> Result<(), ShellError> {
        if remote(path).is_some() {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.set_default_app(path, owner)
    }
    fn open_terminal(&self, dir: &Path) -> Result<(), ShellError> {
        if remote(dir).is_some() {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.open_terminal(dir)
    }
    fn run_in(&self, command_line: &str, dir: &Path) -> Result<(), ShellError> {
        if remote(dir).is_some() {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.run_in(command_line, dir)
    }
    fn run_program(&self, program: &Path, args: &std::ffi::OsStr) -> Result<(), ShellError> {
        self.inner.run_program(program, args)
    }
    fn run_with_files(&self, program: &Path, files: &[PathBuf]) -> Result<(), ShellError> {
        if remote(program).is_some() || files.iter().any(|f| remote(f).is_some()) {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.run_with_files(program, files)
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
        remote(path).is_none() && self.inner.solid_state(path)
    }
    fn net_probe(&self) -> Option<Arc<dyn arke_core::net::NetProbe>> {
        self.inner.net_probe()
    }
    fn net_connect(&self, request: &NetConnect) -> Result<Option<u32>, ShellError> {
        self.inner.net_connect(request)
    }
    fn net_disconnect(&self, drive: &Path) -> Result<(), ShellError> {
        self.inner.net_disconnect(drive)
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
        // One queue per server connection: jobs on the same server take turns.
        remote(path).map_or_else(|| self.inner.drive_key(path), |url| url.origin())
    }
    fn render_pdf(&self, path: &Path, page: u32, max: (u32, u32)) -> Result<PdfRender, ShellError> {
        if remote(path).is_some() {
            return Err(ShellError::NotOnRemote);
        }
        self.inner.render_pdf(path, page, max)
    }
    fn pdf_thumbnail(
        &self,
        path: &Path,
        max_side: u32,
    ) -> Result<Option<arke_core::thumbs::Thumbnail>, ShellError> {
        if remote(path).is_some() {
            return Ok(None);
        }
        // The local shell renders it in the thumbnail host; the trait's default would render it
        // in this process.
        self.inner.pdf_thumbnail(path, max_side)
    }
    fn cloud_scan(&self, dir: &Path, items: &[Arc<str>]) -> CloudScan {
        if remote(dir).is_some() {
            return CloudScan::default();
        }
        self.inner.cloud_scan(dir, items)
    }
    fn cloud_verify(&self, dir: &Path, plain: Vec<Arc<str>>) -> (Vec<Arc<str>>, Vec<Arc<str>>) {
        if remote(dir).is_some() {
            return (plain, Vec::new());
        }
        self.inner.cloud_verify(dir, plain)
    }
    fn cloud_item_states(
        &self,
        dir: &Path,
        items: &[(Arc<str>, bool)],
    ) -> Vec<(Arc<str>, arke_core::entry::CloudSync)> {
        if remote(dir).is_some() {
            return Vec::new();
        }
        self.inner.cloud_item_states(dir, items)
    }
    fn folder_visit(&self, slot: u64, visit: Option<crate::shell::FolderVisit>) {
        if visit.as_ref().is_some_and(|v| remote(&v.dir).is_some()) {
            return;
        }
        self.inner.folder_visit(slot, visit);
    }
    fn folder_revisit(&self, slot: u64) {
        // Remote folders are never announced, so the pane's announcement is a local folder's.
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

/// Reads which phones are connected (in the background) and, when that changed, has every
/// sidebar list its places again. At startup and whenever Windows says a portable device came
/// or went.
pub(crate) fn refresh_phones(remotes: Arc<Remotes>, cx: &mut gpui::App) {
    let read = cx
        .background_executor()
        .spawn(async move { remotes.portable_devices() });
    cx.spawn(async move |cx| {
        let devices = match read.await {
            Ok(devices) => devices,
            Err(err) => {
                log::info!("portable devices not listed: {err}");
                return;
            }
        };
        let changed = {
            let mut phones = PHONES.lock();
            let changed = *phones != devices;
            if changed {
                log::info!("portable devices: {}", devices.len());
                *phones = devices;
            }
            changed
        };
        if changed {
            cx.update(crate::workspace::reload_places_everywhere);
        }
    })
    .detach();
}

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
        let gone = remotes.download_file(&url.join("gone.txt"), &dest, &arke_remote::NoProgress);
        assert!(gone.is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"mine");
        assert_eq!(names(&here), ["a.txt"]);
        remotes
            .download_file(&a, &dest, &arke_remote::NoProgress)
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
        let listing = list_virtual(&remotes, &[dcim.clone(), dcim.join("a.jpg")]).unwrap();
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
            RemoteUrl::from_path(&dcim.join("a.jpg"))
        );
        assert_eq!(listing.tops.len(), 2);
        assert_eq!(listing.tops[0].range, 0..3);
        assert!(listing.tops.iter().all(|top| top.whole));

        assert!(listing.fully_read().is_empty());
        listing.mark_read(1);
        listing.mark_read(3);
        assert_eq!(
            listing.fully_read(),
            [listing.tops[1].url.clone()],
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
        let twice = list_virtual(&remotes, &[dcim.clone(), dcim]).unwrap();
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
