// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! File system abstraction. All directory I/O goes through `Fs`, so tests can swap in
//! `FakeFs` with delays or permanent hangs.
//!
//! Also a UI thread guard: the UI thread calls [`mark_ui_thread`] at startup, after which
//! any `Fs` call on that thread panics (always in `FakeFs`, in debug builds for `RealFs`).
//! That turns "the UI thread never waits on I/O" into something tests can catch.

use rust_i18n::t;
use std::cell::Cell;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use crate::archive_fs::FolderFacts;
use crate::entry::{Entry, EntryKind};

/// Directory listing stream; each item is one entry or a per-entry error.
pub type DirIter = Box<dyn Iterator<Item = io::Result<Entry>> + Send>;

/// File with random access (archive previews read only the central directory).
pub trait ReadSeek: io::Read + io::Seek + Send {}
impl<T: io::Read + io::Seek + Send> ReadSeek for T {}

/// Largest file the default [`Fs::open`] reads fully into memory.
const OPEN_IN_MEMORY_MAX: u64 = 64 * 1024 * 1024;

/// The whole file at `path`, of which `head` is the start already read: the rest is read in
/// pieces that double, each as long as all read before it, and between two pieces `keep` is asked
/// whether the bytes are still wanted. Once it says no, the read stops with
/// [`io::ErrorKind::Interrupted`]. So a big file read for a thumbnail over a slow network stops
/// soon after its row scrolls away, having read at most twice what it had when it was let go,
/// while a fast line reads big files in big pieces and few round trips (about twenty for a file
/// a million times the head). No piece size is fixed: the first is the head the caller read
/// anyway. Each piece is read into room set aside for it, never filled with zeros first, so no
/// byte of a big file is written twice. For files on the network: a local file is read whole with
/// [`Fs::read`], in one go. Errors without reading when the file is longer than `max_len` (as
/// [`Fs::read`]). Background thread.
pub fn read_rest(
    fs: &dyn Fs,
    path: &Path,
    head: Vec<u8>,
    max_len: u64,
    keep: &dyn Fn() -> bool,
) -> io::Result<Vec<u8>> {
    let mut file = fs.open(path)?;
    read_rest_of(&mut *file, head, max_len, keep)
}

/// [`read_rest`] of an open file.
fn read_rest_of(
    file: &mut dyn ReadSeek,
    head: Vec<u8>,
    max_len: u64,
    keep: &dyn Fn() -> bool,
) -> io::Result<Vec<u8>> {
    use io::SeekFrom;
    // Its length as the open file has it (the listing's may be older): what is read, in one
    // allocation, and a file grown too big isn't read.
    let len = file.seek(SeekFrom::End(0))?;
    if len > max_len {
        return Err(io::Error::other(t!("io.too_large").into_owned()));
    }
    let len = usize::try_from(len)
        .map_err(|_too_big| io::Error::other(t!("io.too_large").into_owned()))?;
    let mut bytes = head;
    file.seek(SeekFrom::Start(bytes.len() as u64))?;
    bytes.reserve_exact(len.saturating_sub(bytes.len()));
    while bytes.len() < len {
        if !keep() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "no longer wanted",
            ));
        }
        let start = bytes.len();
        let piece = start.max(1).min(len - start);
        // One read call per piece, into zeroed room: zeroing costs a few milliseconds for a large
        // file, while reading through `Take::read_to_end` would split each piece into dozens of
        // small reads that each wait a round trip on a share.
        bytes.resize(start + piece, 0);
        let got = read_full(file, &mut bytes[start..])?;
        bytes.truncate(start + got);
        // Shorter than it said: it was cut short meanwhile.
        if got < piece {
            break;
        }
    }
    Ok(bytes)
}

/// Fills `buf` from `file` as far as the file goes: as many read calls as the system needs (one
/// for a whole piece, almost always), fewer bytes only at the end of the file.
fn read_full(file: &mut dyn ReadSeek, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// Watch event handler; called on the watcher's background thread.
pub type WatchCallback = Box<dyn Fn(WatchEvent) + Send + Sync>;

/// Change notification from [`Fs::watch`] / [`Fs::watch_tree`].
#[derive(Debug, Clone)]
pub enum WatchEvent {
    /// These paths may have changed (created, deleted, modified, renamed).
    Changed(Vec<PathBuf>),
    /// Events were lost (buffer overflow etc.); relist the directory.
    Rescan,
    /// A tree watch covers only part of the tree from now on: the system's limit on watched
    /// folders, or Arke's share of it, ran out (Linux's inotify, `tree_watch.rs`). Changes in the
    /// folders left out aren't reported; those that are still are.
    Partial,
}

/// What a change notification said about one item (see [`Fs::watch_changes`]).
#[derive(Debug, Clone)]
pub enum Change {
    /// Something about this path changed: stat it to see what it is now.
    Unknown(PathBuf),
    /// This path is gone (deleted, or renamed to another name).
    Removed(PathBuf),
    /// This path exists, and the notification described it: the entry [`Fs::stat`] would give,
    /// under the name the notification used.
    Present(PathBuf, Entry),
}

impl Change {
    /// The path this change is about.
    pub fn path(&self) -> &Path {
        match self {
            Self::Unknown(path) | Self::Removed(path) | Self::Present(path, _) => path,
        }
    }
}

/// Change notification from [`Fs::watch_changes`].
#[derive(Debug, Clone)]
pub enum ChangeEvent {
    /// These items changed; later changes of one path supersede earlier ones.
    Changed(Vec<Change>),
    /// Events were lost (buffer overflow etc.); relist the directory.
    Rescan,
}

impl From<WatchEvent> for ChangeEvent {
    fn from(event: WatchEvent) -> Self {
        match event {
            WatchEvent::Changed(paths) => {
                Self::Changed(paths.into_iter().map(Change::Unknown).collect())
            }
            WatchEvent::Rescan => Self::Rescan,
            // Only tree watches say it, and they report nothing less for the folders they keep.
            WatchEvent::Partial => Self::Changed(Vec::new()),
        }
    }
}

/// Handler of [`Fs::watch_changes`]; called on the watcher's background thread, which it must
/// not block (and from which it must not start or close watches).
pub type ChangeCallback = Box<dyn Fn(ChangeEvent) + Send + Sync>;

/// One entry seen by a folder size walk ([`Fs::scan_sizes`]).
#[derive(Debug)]
pub enum SizeItem {
    /// A file and its size.
    File(u64),
    /// A subfolder, to walk next, with its modified time as listed here.
    Dir {
        /// Folder name.
        name: OsString,
        /// Last modified, as [`Entry::modified`] has it.
        modified: Option<SystemTime>,
    },
    /// A link or junction: not followed, so nothing is counted twice and there are no cycles.
    Link,
    /// An entry that could not be read; the total is an undercount.
    Unreadable,
    /// Nothing to count (`.` and `..`).
    Skip,
}

/// Says whether a listing isn't wanted any more ([`Fs::read_dir_until`]).
pub type Stale = Box<dyn Fn() -> bool + Send + Sync>;

/// Says whether what a listing was read from is in another state by now ([`Listed::outdated`]).
/// Reads the disk.
pub type Outdated = Box<dyn Fn() -> bool + Send>;

/// The listing of a folder the user opened ([`Fs::read_dir_until`]).
pub struct Listed {
    /// Its items.
    pub entries: DirIter,
    /// For a folder that is listed from one state of a file, as those in archives are: asked once
    /// the folder's watch is open, since that opens after the file was looked at and hears nothing
    /// of a change in between.
    pub outdated: Option<Outdated>,
}

impl From<DirIter> for Listed {
    fn from(entries: DirIter) -> Self {
        Self {
            entries,
            outdated: None,
        }
    }
}

/// File system operations used by the directory service, search and previews.
pub trait Fs: Send + Sync + 'static {
    /// Starts listing. The iterator is consumed on a background thread.
    fn read_dir(&self, path: &Path) -> io::Result<DirIter>;
    /// [`Fs::read_dir`] for a folder the user opened: where waiting for an item can take long
    /// (a compressed archive is read through for it), the wait ends once `stale` says so.
    fn read_dir_until(&self, path: &Path, stale: Stale) -> io::Result<Listed> {
        drop(stale);
        self.read_dir(path).map(Listed::from)
    }
    /// Stats a single entry without following symlinks.
    fn stat(&self, path: &Path) -> io::Result<Entry>;
    /// The name `path`'s item has in its folder, when it differs from the last part of `path`: a
    /// change notification can name an item in another case than it now has (renamed to only
    /// change the case) or by its short 8.3 name, and the item is found either way (#310).
    /// `None` when it is the same, or unknown.
    fn listed_name(&self, path: &Path) -> Option<String> {
        let _ = path;
        None
    }
    /// Whether names in `folder` match whatever their letter case, so that `a.txt` and `A.TXT`
    /// are one item there and a copy of one meets the other. The default is the system's rule:
    /// yes on Windows, no elsewhere. Asks the file system on Linux, where a FAT or exFAT disk, a
    /// Windows share or a casefolded folder matches names that way.
    fn folds_case(&self, folder: &Path) -> bool {
        let _ = folder;
        cfg!(windows)
    }
    /// Watches a directory (non-recursive). Dropping the returned value stops watching.
    fn watch(&self, path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>>;
    /// Like [`Fs::watch`], but a change may say what the item is now ([`Change::Present`]) or
    /// that it is gone ([`Change::Removed`]), so the owner needn't stat it. The default reports
    /// every change as [`Change::Unknown`].
    fn watch_changes(&self, path: &Path, on_change: ChangeCallback) -> io::Result<Box<dyn Send>> {
        self.watch(
            path,
            Box::new(move |event| on_change(ChangeEvent::from(event))),
        )
    }
    /// Reads a whole file (for thumbnails). Errors without reading if larger than `max_len`.
    fn read(&self, path: &Path, max_len: u64) -> io::Result<Vec<u8>>;
    /// Reads up to `len` bytes from the start of a file (for text previews).
    fn read_head(&self, path: &Path, len: u64) -> io::Result<Vec<u8>>;
    /// Opens for random access. The default reads the whole file into memory (up to 64 MB);
    /// the real file system opens the file directly.
    fn open(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        let bytes = self.read(path, OPEN_IN_MEMORY_MAX)?;
        Ok(Box::new(io::Cursor::new(bytes)))
    }
    /// Opens for one read from start to end (checksums, content search). The real file system on
    /// Windows returns the file unbuffered (callers read in large blocks) and hints
    /// the cache manager to read ahead; everything else is [`Fs::open`].
    fn open_sequential(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        self.open(path)
    }
    /// Where the symlink or junction at `path` points, as an absolute path (see
    /// [`crate::link::link_target`]). Never follows the link any further.
    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("read_link({})", path.display()),
        ))
    }
    /// Lists `dir` for a folder size walk: calls `each` once per entry. Same entries as
    /// [`Fs::read_dir`]; the real file system skips building an [`Entry`] for each file.
    fn scan_sizes(&self, dir: &Path, each: &mut dyn FnMut(SizeItem)) -> io::Result<()> {
        scan_sizes_by_listing(self, dir, each)
    }
    /// What the archive says of the folder `folder` in it and of its items
    /// ([`crate::archive_fs::ArchiveFs::facts`]). Only places in archives have any.
    fn archive_facts(&self, folder: &Path) -> io::Result<FolderFacts> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("archive_facts({})", folder.display()),
        ))
    }
    /// Watches a whole tree (recursive, used by the global search index). The default only
    /// watches one level, like [`Fs::watch`].
    fn watch_tree(&self, path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
        self.watch(path, on_event)
    }
    /// Why what was asked at `path` has had no answer for a while, when the place knows: the UI
    /// says so instead of only "Loading" (`explorer/held_up.rs`). Memory only, for the UI thread;
    /// `None` when nothing is known to hold it up.
    fn held_up(&self, path: &Path) -> Option<HeldUp> {
        let _ = path;
        None
    }
    /// The user stopped waiting for `path` (left the folder) while it was [`Fs::held_up`]: what
    /// only looked at it may be withdrawn where the place can. Returns at once.
    fn give_up(&self, path: &Path) {
        let _ = path;
    }
}

/// What holds up a place that has stopped answering ([`Fs::held_up`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldUp {
    /// Windows is reading everything on a phone or other portable device again, which takes
    /// minutes on a full one; it answers nothing else meanwhile.
    DeviceRereading,
}

/// [`Fs::scan_sizes`] over [`Fs::read_dir`]: what the trait does unless the file system has a
/// walk of its own. For a wrapper that sends only some paths to a file system with one.
pub fn scan_sizes_by_listing<F: Fs + ?Sized>(
    fs: &F,
    dir: &Path,
    each: &mut dyn FnMut(SizeItem),
) -> io::Result<()> {
    for entry in fs.read_dir(dir)? {
        each(match entry {
            Ok(e) => match e.kind {
                EntryKind::File => SizeItem::File(e.size),
                EntryKind::Dir => SizeItem::Dir {
                    name: OsString::from(&*e.name),
                    modified: e.modified,
                },
                EntryKind::Link { .. } => SizeItem::Link,
            },
            Err(_) => SizeItem::Unreadable,
        });
    }
    Ok(())
}

thread_local! {
    static IS_UI_THREAD: Cell<bool> = const { Cell::new(false) };
}

/// Marks the current thread as the UI thread.
pub fn mark_ui_thread() {
    IS_UI_THREAD.with(|c| c.set(true));
}

/// Whether the current thread was marked with [`mark_ui_thread`].
pub fn is_ui_thread() -> bool {
    IS_UI_THREAD.with(Cell::get)
}

/// Whether `path` is on a file server (`\\server\share\…` or a mapped drive), where every listing
/// waits on the server: walks there list several folders at once. No network access.
pub fn is_network_path(path: &Path) -> bool {
    #[cfg(windows)]
    {
        crate::winfs::is_network(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// Sets how the network shares of Windows' own file sharing are told from those of other network
/// clients: `check` is given `\\server\share` or a drive (`Z:`), on a background thread. Only
/// folders on Windows' own are asked what changed with the newer request that tells the details
/// (see `winfs::share`).
#[cfg(windows)]
pub fn set_windows_share_check(check: fn(&Path) -> bool) {
    crate::winfs::share::set_check(check);
}

/// Whether folders are listed the way they were before 0.14 (`ARKE_OLD_LISTING=1`): with
/// `FindFirstFileExW` instead of by their handle, and not before their window is there. For a
/// PC where the new way goes wrong, until that is fixed. Windows only; read once.
pub fn old_listing() -> bool {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    cfg!(windows)
        && *ASKED.get_or_init(|| asks_for_old_listing(std::env::var_os("ARKE_OLD_LISTING")))
}

/// Whether the variable's `value` turns it on: anything but nothing and `0`.
fn asks_for_old_listing(value: Option<OsString>) -> bool {
    value.is_some_and(|value| !value.is_empty() && value != "0")
}

/// Replaces `path` with `bytes` so that it is always either the old file or the whole new one:
/// written to `tmp`, flushed to the disk, then renamed over `path`. Without the flush a power cut
/// right after the rename can leave `path` full of zeros (the rename reaches the disk before the
/// data does), which for settings.json meant losing every setting. Background threads only.
pub fn replace_file(path: &Path, tmp: &Path, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::File::create(tmp)?;
    file.write_all(bytes.as_ref())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(tmp, path)
}

/// Gives the file or folder at `path` the date of change `time`, for a copy that is to keep its
/// original's. A folder's changes with everything put into it, so it gets its date last.
/// Background threads only.
pub fn set_modified(path: &Path, time: SystemTime) -> io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        /// Only the dates are written.
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        /// What opening a folder takes.
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        options
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    }
    #[cfg(not(windows))]
    options.read(true);
    options.open(path)?.set_modified(time)
}

/// Panics (debug builds) on file system calls from the UI thread.
#[track_caller]
pub(crate) fn debug_assert_not_ui_thread(op: &str, path: &Path) {
    debug_assert!(
        !is_ui_thread(),
        "file system call on the UI thread: {op}({})",
        path.display()
    );
}

/// Whether the file system `folder` is on matches names whatever their case ([`Fs::folds_case`]):
/// FAT, exFAT and Windows shares do, as does a folder casefolded on ext4 or F2FS. NTFS mounted by
/// ntfs3 or ntfs-3g tells case apart, as Linux asks of it. A folder that can't be asked doesn't.
#[cfg(target_os = "linux")]
fn folds_case(folder: &Path) -> bool {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::ffi::OsStrExt as _;
    /// `statfs` magic numbers (`linux/magic.h`, `fs/smb/client/cifsglob.h`).
    const MSDOS: u32 = 0x4d44;
    const EXFAT: u32 = 0x2011_bab0;
    const CIFS: u32 = 0xff53_4d42;
    const SMB2: u32 = 0xfe53_4d42;
    const SMB: u32 = 0x517b;
    /// `FS_CASEFOLD_FL` (`linux/fs.h`): the folder's names match whatever their case.
    const CASEFOLD: libc::c_int = 0x4000_0000;
    let Ok(c_path) = std::ffi::CString::new(folder.as_os_str().as_bytes()) else {
        return false;
    };
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: `c_path` is a NUL-terminated string alive for the call, and `stat` has room for
    // the `statfs` the kernel writes.
    if unsafe { libc::statfs(c_path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: `statfs` returned 0, so it wrote the whole struct.
    let stat = unsafe { stat.assume_init() };
    // The type is 32 bits whatever the width of `f_type` (signed on some targets).
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "statfs magic numbers are 32-bit; the field's width and sign vary by target"
    )]
    let kind = stat.f_type as u32;
    if matches!(kind, MSDOS | EXFAT | CIFS | SMB2 | SMB) {
        return true;
    }
    let Ok(dir) = std::fs::File::open(folder) else {
        return false;
    };
    let mut flags: libc::c_int = 0;
    // SAFETY: the descriptor is the open folder's, alive for the call, and `flags` is the int
    // FS_IOC_GETFLAGS writes.
    let asked = unsafe { libc::ioctl(dir.as_raw_fd(), libc::FS_IOC_GETFLAGS, &raw mut flags) };
    asked == 0 && flags & CASEFOLD != 0
}

/// Real file system: std::fs + notify.
#[derive(Debug, Default, Clone, Copy)]
pub struct RealFs;

impl Fs for RealFs {
    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
        debug_assert_not_ui_thread("read_dir", path);
        // Large fetches: far fewer round trips to a file server (see `winfs::read_dir`).
        #[cfg(windows)]
        if let Some(listed) = crate::winfs::read_dir(path) {
            return listed;
        }
        // On Windows std::fs::read_dir uses FindFirstFileExW and DirEntry::metadata() reuses
        // the find data, so there is no extra syscall.
        let rd = std::fs::read_dir(path)?;
        #[cfg(unix)]
        let rd = inode_ordered(rd);
        Ok(Box::new(rd.filter_map(|item| match item {
            Ok(de) => Entry::from_dir_entry(&de).map(Ok),
            Err(err) => Some(Err(err)),
        })))
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        debug_assert_not_ui_thread("read_link", path);
        crate::link::link_target(path)
    }

    fn stat(&self, path: &Path) -> io::Result<Entry> {
        debug_assert_not_ui_thread("stat", path);
        let meta = std::fs::symlink_metadata(path)?;
        let name = path
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        Ok(Entry::from_metadata(&name, &meta, || path.to_path_buf()))
    }

    #[cfg(windows)]
    fn listed_name(&self, path: &Path) -> Option<String> {
        debug_assert_not_ui_thread("listed_name", path);
        let listed = crate::winfs::listed_name(path)?;
        (path.file_name() != Some(listed.as_os_str()))
            .then(|| listed.to_string_lossy().into_owned())
    }

    #[cfg(target_os = "linux")]
    fn folds_case(&self, folder: &Path) -> bool {
        debug_assert_not_ui_thread("folds_case", folder);
        folds_case(folder)
    }

    fn read(&self, path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
        use std::io::Read as _;
        debug_assert_not_ui_thread("read", path);
        let file = std::fs::File::open(path)?;
        if file.metadata()?.len() > max_len {
            return Err(io::Error::other(t!("io.too_large").into_owned()));
        }
        let mut bytes = Vec::new();
        file.take(max_len).read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    fn read_head(&self, path: &Path, len: u64) -> io::Result<Vec<u8>> {
        use std::io::Read as _;
        debug_assert_not_ui_thread("read_head", path);
        let file = std::fs::File::open(path)?;
        // Only what is asked for: a disk set to read far ahead (8 MiB on many NAS disks) would
        // otherwise read ten times the 128 KiB a photo's preview takes, for each photo shown. A
        // read of the whole file opens it again, with the kernel's usual readahead.
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd as _;
            // SAFETY: the descriptor is the open file's own, alive for the call; the advice only
            // changes how this open file is read ahead.
            let _ = unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_RANDOM) };
        }
        let mut bytes = Vec::new();
        file.take(len).read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        debug_assert_not_ui_thread("open", path);
        Ok(Box::new(io::BufReader::new(std::fs::File::open(path)?)))
    }

    fn open_sequential(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
        debug_assert_not_ui_thread("open_sequential", path);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            /// `FILE_FLAG_SEQUENTIAL_SCAN`.
            const SEQUENTIAL_SCAN: u32 = 0x0800_0000;
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(SEQUENTIAL_SCAN)
                .open(path)?;
            Ok(Box::new(file))
        }
        #[cfg(not(windows))]
        {
            Ok(Box::new(std::fs::File::open(path)?))
        }
    }

    fn watch(&self, path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
        debug_assert_not_ui_thread("watch", path);
        watch_with(path, notify::RecursiveMode::NonRecursive, on_event)
    }

    #[cfg(windows)]
    fn scan_sizes(&self, dir: &Path, each: &mut dyn FnMut(SizeItem)) -> io::Result<()> {
        debug_assert_not_ui_thread("scan_sizes", dir);
        crate::winfs::scan_sizes(dir, each)
    }

    fn watch_tree(&self, path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
        debug_assert_not_ui_thread("watch_tree", path);
        watch_with(path, notify::RecursiveMode::Recursive, on_event)
    }

    /// Asks for the extended change records (`ReadDirectoryChangesExW`) where the file system has
    /// them, so changed items needn't be stat'ed (see `winfs`).
    #[cfg(windows)]
    fn watch_changes(&self, path: &Path, on_change: ChangeCallback) -> io::Result<Box<dyn Send>> {
        debug_assert_not_ui_thread("watch_changes", path);
        let on_change: Arc<ChangeCallback> = Arc::new(on_change);
        let target = path.to_path_buf();
        let events = Arc::clone(&on_change);
        let guard = crate::watches::registry().watch(
            path,
            Box::new(move || {
                let sink = crate::winfs::Sink::Changes(Arc::clone(&events));
                let watcher = crate::winfs::DirWatcher::start(&target, false, sink)?;
                Ok(Box::new(watcher) as Box<dyn crate::watches::Armed>)
            }),
            Box::new(move || on_change(ChangeEvent::Rescan)),
        )?;
        Ok(Box::new(guard))
    }
}

/// Folders with more entries than this are stat'ed in inode order ([`inode_ordered`]).
#[cfg(unix)]
const INODE_ORDER_FROM: usize = 2000;

/// The entries of a big folder (over [`INODE_ORDER_FROM`]) put in inode order before they are
/// stat'ed, as GNU's `fts` does: the inodes are then read from the disk in the order they lie on
/// it, which on a spinning disk makes listing a big cold folder nearly twice as quick. A small
/// folder streams as listed. Listing order means nothing anyway (ext4 lists by hash): everything
/// shown is sorted afterwards.
#[cfg(unix)]
fn inode_ordered(
    mut rd: std::fs::ReadDir,
) -> impl Iterator<Item = io::Result<std::fs::DirEntry>> + Send {
    use std::os::unix::fs::DirEntryExt;
    let mut first: Vec<io::Result<std::fs::DirEntry>> =
        rd.by_ref().take(INODE_ORDER_FROM + 1).collect();
    if first.len() > INODE_ORDER_FROM {
        first.extend(rd.by_ref());
        // Errors carry no inode: they go first, in the order met.
        first.sort_by_key(|item| item.as_ref().map_or(0, DirEntryExt::ino));
    }
    first.into_iter().chain(rd)
}

/// Watches through the volume registry ([`crate::watches`]), so the watcher can be closed when
/// its drive is ejected or locked and reopened if that is cancelled.
fn watch_with(
    path: &Path,
    mode: notify::RecursiveMode,
    on_event: WatchCallback,
) -> io::Result<Box<dyn Send>> {
    let on_event: Arc<WatchCallback> = Arc::new(on_event);
    let target = path.to_path_buf();
    let events = Arc::clone(&on_event);
    let guard = crate::watches::registry().watch(
        path,
        Box::new(move || arm_watcher(&target, mode, Arc::clone(&events))),
        Box::new(move || on_event(WatchEvent::Rescan)),
    )?;
    Ok(Box::new(guard))
}

fn forward(on_event: &WatchCallback, res: notify::Result<notify::Event>) {
    match res {
        Ok(event) if event.need_rescan() => on_event(WatchEvent::Rescan),
        Ok(event) => on_event(WatchEvent::Changed(event.paths)),
        Err(_) => on_event(WatchEvent::Rescan),
    }
}

/// `ReadDirectoryChangesW` watcher that can report when its directory handle is closed.
#[cfg(windows)]
struct DirWatch {
    watcher: Option<notify::ReadDirectoryChangesWatcher>,
    /// The watcher's thread reports here once the handle is closed.
    closed: std::sync::mpsc::Receiver<notify::windows::MetaEvent>,
}

#[cfg(windows)]
impl crate::watches::Armed for DirWatch {
    fn close(mut self: Box<Self>) {
        const WAIT: std::time::Duration = std::time::Duration::from_secs(2);
        drop(self.watcher.take());
        let deadline = std::time::Instant::now() + WAIT;
        while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
            match self.closed.recv_timeout(left) {
                Ok(notify::windows::MetaEvent::SingleWatchComplete) | Err(_) => break,
                Ok(_) => {}
            }
        }
    }
}

#[cfg(windows)]
impl crate::watches::Armed for crate::winfs::DirWatcher {
    fn close(self: Box<Self>) {
        (*self).close();
    }
}

/// Single folders use Arke's own watcher ([`crate::winfs::DirWatcher`]: no polling, one thread
/// for all of them, and a full change buffer asks for a relist). Whole trees for the search index
/// stay on notify.
#[cfg(windows)]
fn arm_watcher(
    path: &Path,
    mode: notify::RecursiveMode,
    on_event: Arc<WatchCallback>,
) -> io::Result<Box<dyn crate::watches::Armed>> {
    use notify::Watcher;
    if mode == notify::RecursiveMode::NonRecursive {
        let sink = crate::winfs::Sink::Paths(on_event);
        return Ok(Box::new(crate::winfs::DirWatcher::start(
            path, false, sink,
        )?));
    }
    let (closed_tx, closed) = std::sync::mpsc::channel();
    #[expect(
        clippy::disallowed_types,
        reason = "notify's own API takes a std mutex here"
    )]
    let handler: Arc<std::sync::Mutex<dyn notify::EventHandler>> = Arc::new(std::sync::Mutex::new(
        move |res: notify::Result<notify::Event>| forward(&on_event, res),
    ));
    let mut watcher = notify::ReadDirectoryChangesWatcher::create(handler, closed_tx)
        .map_err(io::Error::other)?;
    // Can block on network paths, but this only runs on background threads.
    watcher.watch(path, mode).map_err(io::Error::other)?;
    Ok(Box::new(DirWatch {
        watcher: Some(watcher),
        closed,
    }))
}

#[cfg(target_family = "wasm")]
use crate::told::arm_watcher;

#[cfg(not(any(windows, target_family = "wasm")))]
struct DirWatch(
    #[expect(
        dead_code,
        reason = "held to keep watching; dropping it stops the watch"
    )]
    notify::RecommendedWatcher,
);

#[cfg(not(any(windows, target_family = "wasm")))]
impl crate::watches::Armed for DirWatch {
    fn close(self: Box<Self>) {}
}

#[cfg(not(any(windows, target_family = "wasm")))]
fn arm_watcher(
    path: &Path,
    mode: notify::RecursiveMode,
    on_event: Arc<WatchCallback>,
) -> io::Result<Box<dyn crate::watches::Armed>> {
    use notify::Watcher;
    // Whole trees (the search index) keep to the index's folders and to a share of inotify's
    // watches (see tree_watch.rs).
    #[cfg(target_os = "linux")]
    if mode == notify::RecursiveMode::Recursive {
        return crate::tree_watch::arm(path, on_event);
    }
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        forward(&on_event, res);
    })
    .map_err(io::Error::other)?;
    watcher.watch(path, mode).map_err(io::Error::other)?;
    Ok(Box::new(DirWatch(watcher)))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    /// Hundreds of new items at once (an extracted archive) while the consumer is busy overflow
    /// the change buffer. That must ask for a relist, and watching must go on afterwards.
    /// Folders rather than files: they make the same change records, and an antivirus doesn't
    /// scan them. Long names make each record big (about 290 bytes), so the two 64 KB buffers a
    /// busy watch has (the pending read's and the kernel's) fill after about 450 items: 1,200
    /// overflow them for sure while creating far fewer folders than short names would need, which
    /// keeps the test quick when the whole suite runs at once. Every wait is for a condition.
    #[test]
    fn overflowing_watch_asks_for_a_rescan_and_keeps_watching() {
        const FILES: usize = 1200;
        /// Generous: under a loaded suite creating the folders alone can take many seconds.
        const WAIT: Duration = Duration::from_secs(60);
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let seen: Arc<Mutex<HashSet<String>>> = Arc::default();
        let rescans = Arc::new(AtomicUsize::new(0));
        let (seen2, rescans2) = (Arc::clone(&seen), Arc::clone(&rescans));
        // The consumer is busy (as the UI or an antivirus scan can be) until everything exists.
        let created = Arc::new(AtomicBool::new(false));
        let busy = Arc::clone(&created);
        let watch = RealFs
            .watch(
                &dir,
                Box::new(move |event| {
                    while !busy.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    match event {
                        WatchEvent::Changed(paths) => seen2.lock().extend(
                            paths
                                .iter()
                                .filter_map(|p| p.file_name())
                                .map(|n| n.to_string_lossy().into_owned()),
                        ),
                        WatchEvent::Rescan => {
                            rescans2.fetch_add(1, Ordering::Relaxed);
                        }
                        WatchEvent::Partial => {}
                    }
                }),
            )
            .unwrap();
        std::fs::write(dir.join("first.txt"), b"x").unwrap();
        let padding = "x".repeat(124);
        for i in 0..FILES {
            std::fs::create_dir(dir.join(format!("extracted-{i:05}-{padding}"))).unwrap();
        }
        created.store(true, Ordering::Relaxed);
        // Either a relist was asked for, or every change came through; anything else is lost.
        let got = || {
            seen.lock()
                .iter()
                .filter(|n| n.starts_with("extracted-"))
                .count()
        };
        let deadline = Instant::now() + WAIT;
        while rescans.load(Ordering::Relaxed) == 0 && got() < FILES {
            assert!(
                Instant::now() < deadline,
                "changes were lost without asking for a rescan: saw {} of {FILES}",
                got()
            );
            std::thread::sleep(Duration::from_millis(20));
        }

        // Still watching.
        std::fs::write(dir.join("after.txt"), b"y").unwrap();
        let deadline = Instant::now() + WAIT;
        while !seen.lock().contains("after.txt") {
            assert!(
                Instant::now() < deadline,
                "the watch stopped after the overflow"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(watch);
    }

    /// #1131: a watch inside a folder keeps Windows from moving the folder ("in use"), even
    /// though its handle shares delete. Held for the move ([`crate::watches::hold`]), the folder
    /// moves, and the watch left behind stays closed. A held folder that stays where it is is
    /// watched again once the hold ends, and its owner is told to relist what it missed.
    #[test]
    fn a_held_folder_moves_and_one_that_stays_is_watched_again() {
        const WAIT: Duration = Duration::from_secs(10);
        let tmp_dir = tempfile::tempdir().unwrap();
        let base = tmp_dir.path().to_path_buf();
        let folder = base.join("FolderA");
        std::fs::create_dir_all(folder.join("dev")).unwrap();
        let inside = RealFs
            .watch_changes(&folder.join("dev"), Box::new(|_: ChangeEvent| {}))
            .unwrap();
        let done = base.join("Done");
        assert!(
            std::fs::rename(&folder, &done).is_err(),
            "the watch inside keeps the folder where it is"
        );
        let hold = crate::watches::hold([folder.as_path()]);
        std::fs::rename(&folder, &done).unwrap();
        drop(hold);
        assert!(done.join("dev").is_dir());
        drop(inside);

        let stays = done.join("dev");
        let (tx, rx) = flume::unbounded();
        let watch = RealFs
            .watch_changes(
                &stays,
                Box::new(move |event: ChangeEvent| {
                    let _ = tx.send(event);
                }),
            )
            .unwrap();
        let hold = crate::watches::hold([done.as_path()]);
        std::fs::write(stays.join("while-held.txt"), b"x").unwrap();
        drop(hold);
        let rescanned = rx
            .recv_timeout(WAIT)
            .is_ok_and(|event| matches!(event, ChangeEvent::Rescan));
        assert!(rescanned, "what changed while held is relisted");
        std::fs::write(stays.join("after.txt"), b"y").unwrap();
        let deadline = Instant::now() + WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let event = rx
                .recv_timeout(left)
                .expect("the folder is watched again after the hold");
            if let ChangeEvent::Changed(changes) = event
                && changes
                    .iter()
                    .any(|c| c.path().file_name() == Some(std::ffi::OsStr::new("after.txt")))
            {
                break;
            }
        }
        drop(watch);
    }
}

#[cfg(all(test, unix))]
mod inode_order_tests {
    use super::*;
    use std::os::unix::fs::DirEntryExt;

    /// A big folder comes in inode order, every entry once; a small one as listed, all of it.
    #[test]
    fn a_big_folder_is_listed_in_inode_order() {
        let tmp = tempfile::tempdir().unwrap();
        let big = tmp.path().join("big");
        std::fs::create_dir(&big).unwrap();
        for i in 0..=INODE_ORDER_FROM {
            std::fs::write(big.join(format!("f{i}")), b"").unwrap();
        }
        let inodes: Vec<u64> = inode_ordered(std::fs::read_dir(&big).unwrap())
            .map(|item| item.unwrap().ino())
            .collect();
        assert_eq!(inodes.len(), INODE_ORDER_FROM + 1);
        assert!(inodes.is_sorted(), "in inode order");
        assert_eq!(RealFs.read_dir(&big).unwrap().count(), INODE_ORDER_FROM + 1);

        let small = tmp.path().join("small");
        std::fs::create_dir(&small).unwrap();
        for i in 0..10 {
            std::fs::write(small.join(format!("f{i}")), b"").unwrap();
        }
        let listed: Vec<u64> = std::fs::read_dir(&small)
            .unwrap()
            .map(|item| item.unwrap().ino())
            .collect();
        let streamed: Vec<u64> = inode_ordered(std::fs::read_dir(&small).unwrap())
            .map(|item| item.unwrap().ino())
            .collect();
        assert_eq!(streamed, listed);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod folds_case_tests {
    use super::*;

    /// The usual Linux file systems tell case apart; a folder that can't be asked counts as
    /// one that does, never as one where a copy may land on another item.
    #[test]
    fn linux_file_systems_tell_case_apart() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!RealFs.folds_case(tmp.path()));
        assert!(!RealFs.folds_case(&tmp.path().join("missing")));
        assert!(!RealFs.folds_case(Path::new("/proc")));
    }

    /// A FAT disk matches names whatever their case. The EFI system partition is one, where a
    /// machine has it mounted.
    #[test]
    fn a_fat_disk_folds_case() {
        let efi = Path::new("/boot/efi");
        let on_fat = std::fs::read_to_string("/proc/self/mounts").is_ok_and(|mounts| {
            mounts.lines().any(|line| {
                let mut fields = line.split(' ').skip(1);
                (fields.next(), fields.next()) == (Some("/boot/efi"), Some("vfat"))
            })
        });
        if on_fat {
            assert!(RealFs.folds_case(efi));
        }
    }
}

#[cfg(test)]
mod read_rest_tests {
    use super::read_rest_of;
    use std::cell::Cell;
    use std::io::{self, Cursor, Read, Seek, SeekFrom};

    /// A file in memory that counts the bytes read from it.
    struct Counted {
        inner: Cursor<Vec<u8>>,
        read: usize,
    }

    impl Read for Counted {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.read += n;
            Ok(n)
        }
    }

    impl Seek for Counted {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    fn file(len: usize) -> (Vec<u8>, Counted) {
        let content: Vec<u8> = (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect();
        let counted = Counted {
            inner: Cursor::new(content.clone()),
            read: 0,
        };
        (content, counted)
    }

    /// The rest after the head comes in pieces that double, each asked for in turn: a thousand
    /// bytes after a head of ten take seven pieces (10, 20, 40, ... 320, then the 360 left), and
    /// the head isn't read again.
    #[test]
    fn the_rest_is_read_in_doubling_pieces() {
        let (content, mut counted) = file(1000);
        let asked = Cell::new(0);
        let keep = || {
            asked.set(asked.get() + 1);
            true
        };
        let bytes = read_rest_of(&mut counted, content[..10].to_vec(), 1 << 20, &keep).unwrap();
        assert_eq!(bytes, content);
        assert_eq!(asked.get(), 7, "one look before each piece");
        assert_eq!(counted.read, 990, "the head isn't read again");
    }

    /// A read let go stops before its next piece: after the head of ten, the pieces of 10 and 20
    /// were read when it was let go, and nothing more.
    #[test]
    fn a_read_let_go_stops_before_the_next_piece() {
        let (content, mut counted) = file(1000);
        let asked = Cell::new(0);
        let keep = || {
            asked.set(asked.get() + 1);
            asked.get() <= 2
        };
        let err = read_rest_of(&mut counted, content[..10].to_vec(), 1 << 20, &keep).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert_eq!(counted.read, 30);
    }

    /// A file longer than allowed isn't read at all; one that is exactly as long is.
    #[test]
    fn a_file_too_long_is_not_read() {
        let (content, mut counted) = file(1000);
        assert!(read_rest_of(&mut counted, content[..10].to_vec(), 999, &|| true).is_err());
        assert_eq!(counted.read, 0);
        let (content, mut counted) = file(1000);
        let bytes = read_rest_of(&mut counted, content[..10].to_vec(), 1000, &|| true).unwrap();
        assert_eq!(bytes, content);
    }

    /// A head that is the whole file: nothing more to read.
    #[test]
    fn a_head_that_is_the_whole_file_reads_nothing_more() {
        let (content, mut counted) = file(10);
        let bytes = read_rest_of(&mut counted, content.clone(), 1 << 20, &|| true).unwrap();
        assert_eq!(bytes, content);
        assert_eq!(counted.read, 0);
    }
}

#[cfg(test)]
mod old_listing_tests {
    use super::asks_for_old_listing;

    #[test]
    fn the_old_listing_is_asked_for_with_anything_but_0() {
        for value in [None, Some(""), Some("0")] {
            assert!(!asks_for_old_listing(value.map(Into::into)), "{value:?}");
        }
        for value in ["1", "true"] {
            assert!(asks_for_old_listing(Some(value.into())), "{value}");
        }
    }
}

#[cfg(test)]
mod replace_tests {
    use super::*;

    /// The new content replaces the old whole, and the temporary file doesn't stay behind.
    #[test]
    fn a_replaced_file_has_the_new_content_and_no_temporary_file_is_left() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let path = dir.join("settings.json");
        let tmp = dir.join("settings.json.tmp");
        std::fs::write(&path, "old").unwrap();
        replace_file(&path, &tmp, "new content").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new content");
        assert!(!tmp.exists());
        replace_file(&path, &tmp, b"bytes too").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"bytes too");
    }
}
