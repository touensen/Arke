// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Linux: watching a whole tree for the search index ([`crate::fs::Fs::watch_tree`]), on inotify
//! directly.
//!
//! inotify watches one folder at a time. notify's recursive watch adds one for every folder
//! below the root, other file systems mounted below it included (`/proc`, other disks), and once
//! the system's limit on watched folders runs out it gives up: the whole watch fails, or, when
//! it happens later, its error became a rescan, so a rebuild that watched everything again.
//! Here instead:
//! - The folders are the index walk's ([`crate::index::Boundary`]): not into other file systems,
//!   never `/proc`, `/sys`, `/dev` or `/run`.
//! - Breadth first, so when there are too many the upper levels are the ones watched.
//! - All tree watches together use at most a quarter of `fs.inotify.max_user_watches`
//!   ([`Budget`]): each watch holds about a kilobyte of kernel memory that can't be swapped out,
//!   and the user's other programs (editors, sync clients) need watches from the same allowance.
//!   When that share or the system's limit runs out, the watch says [`WatchEvent::Partial`] once
//!   and goes on with the folders it has. The background service has no such limit (`arke-indexd`
//!   reads fanotify for whole file systems).
//! - A folder created or moved in is watched too, and what is already in it is reported: it may
//!   have filled before its watch was added. A folder moved away loses its watches (moved within
//!   the tree, it is watched again under its new name).
//! - A disk mounted at the root, or unmounted from it, asks for a walk: the root has other
//!   contents now, and inotify, watching the folder underneath, says nothing.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::fs::{WatchCallback, WatchEvent};
use crate::index::Boundary;
use crate::watches::Armed;

/// What each folder's watch reports: entries created, deleted, moved in or out, written or
/// changed (permissions, times). `IN_ONLYDIR` and `IN_DONT_FOLLOW` keep a folder replaced by a
/// file or a link from being watched through it.
const MASK: u32 = libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_MODIFY
    | libc::IN_CLOSE_WRITE
    | libc::IN_ATTRIB
    | libc::IN_ONLYDIR
    | libc::IN_DONT_FOLLOW
    | libc::IN_EXCL_UNLINK;

/// Most items reported from a folder that was created or moved in; more is as many changes as a
/// rebuild costs, so the watch asks for one ([`WatchEvent::Rescan`]).
const REPORT_MAX: usize = 50_000;

/// How long [`Armed::close`] waits for the watch's thread to let go of its folders.
const CLOSE_WAIT: Duration = Duration::from_secs(2);

/// Arke's share of the user's inotify watches, for all its tree watches together.
pub(crate) struct Budget {
    used: AtomicUsize,
    max: usize,
}

impl Budget {
    pub(crate) const fn new(max: usize) -> Self {
        Self {
            used: AtomicUsize::new(0),
            max,
        }
    }

    /// The process's budget: a quarter of `/proc/sys/fs/inotify/max_user_watches` (8192, the
    /// kernel's smallest default, when it can't be read).
    fn system() -> &'static Self {
        static BUDGET: OnceLock<Budget> = OnceLock::new();
        BUDGET.get_or_init(|| {
            let limit = std::fs::read_to_string("/proc/sys/fs/inotify/max_user_watches")
                .ok()
                .and_then(|s| s.trim().parse::<usize>().ok())
                .unwrap_or(8192);
            Self::new((limit / 4).max(1))
        })
    }

    /// Takes one watch from the budget; false when it's used up.
    fn take(&self) -> bool {
        self.used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                (used < self.max).then_some(used + 1)
            })
            .is_ok()
    }

    fn give(&self, count: usize) {
        self.used.fetch_sub(count, Ordering::AcqRel);
    }

    #[cfg(test)]
    fn used(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }
}

/// Watches `root` and the folders below it within the index's boundary; see the module docs.
pub(crate) fn arm(root: &Path, on_event: Arc<WatchCallback>) -> io::Result<Box<dyn Armed>> {
    arm_with(root, on_event, Budget::system())
}

fn arm_with(
    root: &Path,
    on_event: Arc<WatchCallback>,
    budget: &'static Budget,
) -> io::Result<Box<dyn Armed>> {
    // SAFETY: no pointers; the flags are valid for inotify_init1.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: inotify_init1 returned a new descriptor that nothing else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: no pointers; the flags are valid for eventfd.
    let stop = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if stop < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: eventfd returned a new descriptor that nothing else owns.
    let stop = Arc::new(unsafe { OwnedFd::from_raw_fd(stop) });
    let mut tree = Tree {
        fd,
        boundary: Boundary::of(&[root.to_path_buf()]),
        budget,
        by_wd: HashMap::new(),
        by_path: BTreeMap::new(),
        partial: false,
        root: root.to_path_buf(),
        root_dev: device(root),
        mounts: std::fs::File::open("/proc/self/mountinfo").ok(),
    };
    match tree.add(root) {
        Added::Watched | Added::Known => {}
        // Nothing of the tree can be watched now; it may later, after a rebuild watches again.
        Added::Full => tree.partial = true,
        Added::Failed(err) => return Err(err),
    }
    if !tree.partial {
        tree.watch_below(root, None);
    }
    if tree.partial {
        log::info!(
            "tree watch: {} folders of {} watched, the rest isn't (limit reached)",
            tree.by_wd.len(),
            root.display()
        );
        on_event(WatchEvent::Partial);
    }
    let (done_tx, done) = flume::bounded::<()>(1);
    let thread_stop = Arc::clone(&stop);
    std::thread::Builder::new()
        .name("tree-watch".into())
        .spawn(move || {
            tree.run(&thread_stop, on_event.as_ref());
            drop(tree);
            let _ = done_tx.send(());
        })?;
    Ok(Box::new(Handle { stop, done }))
}

/// The watch as the registry holds it: dropping it stops the thread, which then closes inotify.
struct Handle {
    stop: Arc<OwnedFd>,
    done: flume::Receiver<()>,
}

impl Handle {
    fn signal(&self) {
        let one: u64 = 1;
        // SAFETY: writes the 8 bytes of `one`, as eventfd expects, to a descriptor this handle
        // keeps open. A failure (the counter full) still leaves it readable, which is the point.
        let _ = unsafe {
            libc::write(
                self.stop.as_raw_fd(),
                (&raw const one).cast(),
                std::mem::size_of::<u64>(),
            )
        };
    }
}

impl Armed for Handle {
    fn close(self: Box<Self>) {
        self.signal();
        let _ = self.done.recv_timeout(CLOSE_WAIT);
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.signal();
    }
}

enum Added {
    Watched,
    /// Already watched: the same folder reached by another path (a bind mount).
    Known,
    /// The budget or the system's limit ran out.
    Full,
    Failed(io::Error),
}

/// The watches of one tree; lives on the watch's thread once armed.
struct Tree {
    fd: OwnedFd,
    boundary: Boundary,
    budget: &'static Budget,
    by_wd: HashMap<i32, PathBuf>,
    by_path: BTreeMap<PathBuf, i32>,
    /// Some folders aren't watched for want of watches.
    partial: bool,
    root: PathBuf,
    /// The file system the root was on when watching started.
    root_dev: Option<u64>,
    /// The mount table, which says when it changes: a disk mounted at the root (or unmounted
    /// from it) gives the root other contents, and no inotify event says so.
    mounts: Option<std::fs::File>,
}

/// The file system `path` is on.
fn device(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(path).ok().map(|m| m.dev())
}

impl Drop for Tree {
    fn drop(&mut self) {
        // Closing the descriptor removes every watch.
        self.budget.give(self.by_wd.len());
    }
}

impl Tree {
    fn add(&mut self, dir: &Path) -> Added {
        if !self.budget.take() {
            return Added::Full;
        }
        let Ok(c_path) = CString::new(dir.as_os_str().as_bytes()) else {
            self.budget.give(1);
            return Added::Failed(io::ErrorKind::InvalidInput.into());
        };
        // SAFETY: `c_path` is a NUL-terminated path that outlives the call; the descriptor is
        // this tree's inotify instance.
        let wd = unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), c_path.as_ptr(), MASK) };
        if wd < 0 {
            self.budget.give(1);
            let err = io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(libc::ENOSPC | libc::ENOMEM) => Added::Full,
                _ => Added::Failed(err),
            };
        }
        if self.by_wd.contains_key(&wd) {
            self.budget.give(1);
            return Added::Known;
        }
        self.by_wd.insert(wd, dir.to_path_buf());
        self.by_path.insert(dir.to_path_buf(), wd);
        Added::Watched
    }

    /// Watches the folders below `dir` (already watched), breadth first. With `report`, every item
    /// found below is added to it, up to [`REPORT_MAX`]; returns false when there were more.
    fn watch_below(&mut self, dir: &Path, mut report: Option<&mut Vec<PathBuf>>) -> bool {
        let mut queue = VecDeque::from([dir.to_path_buf()]);
        let mut reported = 0usize;
        let mut full = false;
        while let Some(dir) = queue.pop_front() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if let Some(report) = report.as_deref_mut() {
                    if reported == REPORT_MAX {
                        return false;
                    }
                    reported += 1;
                    report.push(path.clone());
                }
                let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
                if !is_dir || self.boundary.stops(&path) {
                    continue;
                }
                if full {
                    // Still listed for the report, no longer watched.
                    if report.is_some() {
                        queue.push_back(path);
                    }
                    continue;
                }
                match self.add(&path) {
                    Added::Watched => queue.push_back(path),
                    Added::Full => {
                        full = true;
                        self.partial = true;
                        if report.is_some() {
                            queue.push_back(path);
                        }
                    }
                    Added::Known | Added::Failed(_) => {}
                }
            }
            if full && report.is_none() {
                return true;
            }
        }
        true
    }

    /// Drops the watches of `dir` and the folders below it (moved away, or deleted).
    fn remove_below(&mut self, dir: &Path) {
        let gone: Vec<(PathBuf, i32)> = self
            .by_path
            .range(dir.to_path_buf()..)
            .take_while(|(path, _)| path.starts_with(dir))
            .map(|(path, wd)| (path.clone(), *wd))
            .collect();
        for (path, wd) in &gone {
            self.by_path.remove(path);
            self.by_wd.remove(wd);
            // SAFETY: no pointers; a watch descriptor the kernel already dropped only makes this
            // fail with EINVAL.
            unsafe { libc::inotify_rm_watch(self.fd.as_raw_fd(), *wd) };
        }
        self.budget.give(gone.len());
    }

    /// The kernel dropped watch `wd` (its folder deleted, or its file system unmounted).
    fn forget(&mut self, wd: i32) {
        if let Some(path) = self.by_wd.remove(&wd) {
            if self.by_path.get(&path) == Some(&wd) {
                self.by_path.remove(&path);
            }
            self.budget.give(1);
        }
    }

    /// Reads events until `stop` becomes readable, passing them to `on_event` a read at a time.
    fn run(&mut self, stop: &OwnedFd, on_event: &(dyn Fn(WatchEvent) + Send + Sync)) {
        // u64s for the alignment of `inotify_event`.
        let mut buf = vec![0u64; 8192];
        loop {
            let mut fds = [
                libc::pollfd {
                    fd: self.fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: stop.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                // A negative descriptor is left out.
                libc::pollfd {
                    fd: self
                        .mounts
                        .as_ref()
                        .map_or(-1, std::os::fd::AsRawFd::as_raw_fd),
                    events: libc::POLLPRI,
                    revents: 0,
                },
            ];
            // SAFETY: `fds` holds three initialized pollfd structs and outlives the call.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), 3, -1) };
            if ready < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                log::warn!("tree watch: poll failed: {}", io::Error::last_os_error());
                return;
            }
            if fds[1].revents != 0 {
                return;
            }
            if fds[2].revents != 0 {
                let now = device(&self.root);
                if now != self.root_dev {
                    log::info!(
                        "tree watch: another disk at {} now, walking it again",
                        self.root.display()
                    );
                    self.root_dev = now;
                    on_event(WatchEvent::Rescan);
                }
            }
            if fds[0].revents == 0 {
                continue;
            }
            let bytes = std::mem::size_of_val(buf.as_slice());
            // SAFETY: reads at most `bytes` bytes into `buf`, which is that long.
            let read = unsafe { libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), bytes) };
            let Ok(read) = usize::try_from(read) else {
                let err = io::Error::last_os_error();
                if matches!(
                    err.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) {
                    continue;
                }
                log::warn!("tree watch: read failed: {err}");
                return;
            };
            // SAFETY: the first `read` bytes of `buf` were just written by the kernel; u8 has no
            // invalid values or alignment needs.
            let bytes =
                unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), read.min(bytes)) };
            let was_partial = self.partial;
            let (changed, rescan) = self.take(bytes);
            if rescan {
                on_event(WatchEvent::Rescan);
            }
            if self.partial && !was_partial {
                log::info!("tree watch: no watches left for new folders");
                on_event(WatchEvent::Partial);
            }
            if !changed.is_empty() {
                on_event(WatchEvent::Changed(changed));
            }
        }
    }

    /// Applies one read's events: the paths they name, and whether events were lost.
    fn take(&mut self, mut bytes: &[u8]) -> (Vec<PathBuf>, bool) {
        const HEADER: usize = std::mem::size_of::<libc::inotify_event>();
        let mut changed = Vec::new();
        let mut rescan = false;
        while bytes.len() >= HEADER {
            // SAFETY: at least HEADER bytes remain; read_unaligned has no alignment needs and any
            // bit pattern is a valid inotify_event (plain integers).
            let event: libc::inotify_event = unsafe {
                bytes
                    .as_ptr()
                    .cast::<libc::inotify_event>()
                    .read_unaligned()
            };
            let len = usize::try_from(event.len).unwrap_or(usize::MAX);
            let Some(name) = bytes.get(HEADER..HEADER.saturating_add(len)) else {
                break;
            };
            bytes = &bytes[HEADER + len..];
            let mask = event.mask;
            if mask & libc::IN_Q_OVERFLOW != 0 || mask & libc::IN_UNMOUNT != 0 {
                rescan = true;
                continue;
            }
            if mask & libc::IN_IGNORED != 0 {
                self.forget(event.wd);
                continue;
            }
            let Some(dir) = self.by_wd.get(&event.wd) else {
                continue;
            };
            let name = name.split(|b| *b == 0).next().unwrap_or_default();
            let path = if name.is_empty() {
                dir.clone()
            } else {
                dir.join(std::ffi::OsString::from_vec(name.to_vec()))
            };
            if mask & libc::IN_ISDIR != 0 {
                if mask & (libc::IN_MOVED_FROM | libc::IN_DELETE) != 0 {
                    self.remove_below(&path);
                } else if mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0
                    && !self.boundary.stops(&path)
                {
                    match self.add(&path) {
                        Added::Watched => {
                            if !self.watch_below(&path, Some(&mut changed)) {
                                rescan = true;
                            }
                        }
                        Added::Full => {
                            self.partial = true;
                            // Not watched, but what's in it is still new to the index.
                            if !self.list_below(&path, &mut changed) {
                                rescan = true;
                            }
                        }
                        Added::Known | Added::Failed(_) => {}
                    }
                }
            }
            changed.push(path);
        }
        (changed, rescan)
    }

    /// Reports what is below `dir` without watching it; false when there was more than
    /// [`REPORT_MAX`].
    fn list_below(&self, dir: &Path, report: &mut Vec<PathBuf>) -> bool {
        let mut queue = VecDeque::from([dir.to_path_buf()]);
        let mut reported = 0usize;
        while let Some(dir) = queue.pop_front() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if reported == REPORT_MAX {
                    return false;
                }
                reported += 1;
                let path = entry.path();
                if entry.file_type().is_ok_and(|t| t.is_dir()) && !self.boundary.stops(&path) {
                    queue.push_back(path.clone());
                }
                report.push(path);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::collections::HashSet;
    use std::time::Instant;

    /// What a watch said, gathered for the test to look at.
    #[derive(Default)]
    struct Seen {
        paths: HashSet<PathBuf>,
        partial: usize,
        rescans: usize,
    }

    fn watch(root: &Path, budget: usize) -> (Box<dyn Armed>, Arc<Mutex<Seen>>, &'static Budget) {
        let budget: &'static Budget = Box::leak(Box::new(Budget::new(budget)));
        let seen = Arc::new(Mutex::new(Seen::default()));
        let sink = Arc::clone(&seen);
        let armed = arm_with(
            root,
            Arc::new(Box::new(move |event| {
                let mut seen = sink.lock();
                match event {
                    WatchEvent::Changed(paths) => seen.paths.extend(paths),
                    WatchEvent::Rescan => seen.rescans += 1,
                    WatchEvent::Partial => seen.partial += 1,
                }
            })),
            budget,
        )
        .unwrap();
        (armed, seen, budget)
    }

    /// Waits until `path` was reported.
    fn saw(seen: &Mutex<Seen>, path: &Path) -> bool {
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            if seen.lock().paths.contains(path) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// Gives a missing report time to show up before saying it didn't.
    fn settle() {
        std::thread::sleep(Duration::from_millis(300));
    }

    /// As root (the container tests): a disk mounted at the root, then unmounted, each asks for
    /// a walk; one mounted elsewhere doesn't.
    #[test]
    fn a_disk_mounted_at_the_root_asks_for_a_walk() {
        // SAFETY: no arguments.
        if unsafe { libc::geteuid() } != 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("usb");
        let elsewhere = dir.path().join("other");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&elsewhere).unwrap();
        let (_armed, seen, _) = watch(&root, 100);
        let mount = |at: &Path| {
            let target = CString::new(at.as_os_str().as_bytes()).unwrap();
            // SAFETY: NUL-terminated strings that live across the call.
            let done = unsafe {
                libc::mount(
                    c"tmpfs".as_ptr(),
                    target.as_ptr(),
                    c"tmpfs".as_ptr(),
                    0,
                    std::ptr::null(),
                )
            };
            assert_eq!(done, 0, "{}", io::Error::last_os_error());
            target
        };
        let unmount = |target: &CString| {
            // SAFETY: a NUL-terminated string that lives across the call.
            let done = unsafe { libc::umount2(target.as_ptr(), libc::MNT_DETACH) };
            assert_eq!(done, 0);
        };
        let other = mount(&elsewhere);
        settle();
        assert_eq!(seen.lock().rescans, 0, "a mount elsewhere");
        let usb = mount(&root);
        settle();
        assert_eq!(seen.lock().rescans, 1, "mounted at the root");
        unmount(&usb);
        settle();
        assert_eq!(seen.lock().rescans, 2, "unmounted from the root");
        unmount(&other);
    }

    #[test]
    fn changes_at_any_depth_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let deep = dir.path().join("a/b/c");
        std::fs::create_dir_all(&deep).unwrap();
        let (_armed, seen, _) = watch(dir.path(), 100);
        let file = deep.join("new.txt");
        std::fs::write(&file, b"x").unwrap();
        assert!(saw(&seen, &file));
        std::fs::remove_file(&file).unwrap();
        let top = dir.path().join("top.txt");
        std::fs::write(&top, b"x").unwrap();
        assert!(saw(&seen, &top));
    }

    #[test]
    fn a_new_folder_is_watched_and_what_it_holds_reported() {
        let dir = tempfile::tempdir().unwrap();
        let (_armed, seen, _) = watch(dir.path(), 100);
        // Filled before the watcher can watch it.
        let staging = tempfile::tempdir().unwrap();
        let made = staging.path().join("made");
        std::fs::create_dir_all(made.join("inner")).unwrap();
        std::fs::write(made.join("inner/early.txt"), b"x").unwrap();
        let moved = dir.path().join("made");
        std::fs::rename(&made, &moved).unwrap();
        assert!(saw(&seen, &moved.join("inner/early.txt")));
        // And watched from then on.
        let later = moved.join("inner/later.txt");
        std::fs::write(&later, b"x").unwrap();
        assert!(saw(&seen, &later));
    }

    #[test]
    fn a_folder_renamed_inside_is_watched_under_its_new_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("old/sub")).unwrap();
        let (_armed, seen, budget) = watch(dir.path(), 100);
        assert_eq!(budget.used(), 3);
        std::fs::rename(dir.path().join("old"), dir.path().join("new")).unwrap();
        let file = dir.path().join("new/sub/after.txt");
        std::fs::write(&file, b"x").unwrap();
        assert!(saw(&seen, &file));
        assert_eq!(budget.used(), 3, "the old names' watches were given back");
    }

    #[test]
    fn a_folder_moved_away_is_no_longer_watched() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("going/sub")).unwrap();
        let (_armed, seen, budget) = watch(dir.path(), 100);
        let gone = outside.path().join("going");
        std::fs::rename(dir.path().join("going"), &gone).unwrap();
        assert!(saw(&seen, &dir.path().join("going")));
        std::fs::write(gone.join("sub/after.txt"), b"x").unwrap();
        settle();
        assert!(!seen.lock().paths.iter().any(|p| p.ends_with("after.txt")));
        assert_eq!(budget.used(), 1);
    }

    #[test]
    fn out_of_watches_it_keeps_the_upper_folders_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        // Breadth first: the root, a and b fit; a/deep doesn't.
        std::fs::create_dir_all(dir.path().join("a/deep")).unwrap();
        std::fs::create_dir_all(dir.path().join("b")).unwrap();
        let (_armed, seen, budget) = watch(dir.path(), 3);
        assert_eq!(seen.lock().partial, 1);
        assert_eq!(budget.used(), 3);
        let shallow = dir.path().join("b/shallow.txt");
        std::fs::write(&shallow, b"x").unwrap();
        assert!(saw(&seen, &shallow));
        std::fs::write(dir.path().join("a/deep/missed.txt"), b"x").unwrap();
        settle();
        let seen = seen.lock();
        assert!(!seen.paths.iter().any(|p| p.ends_with("missed.txt")));
        assert_eq!(seen.rescans, 0, "running out isn't a reason to rebuild");
    }

    #[test]
    fn a_new_folder_past_the_budget_is_still_reported() {
        let dir = tempfile::tempdir().unwrap();
        let (_armed, seen, _) = watch(dir.path(), 1);
        let staging = tempfile::tempdir().unwrap();
        std::fs::create_dir(staging.path().join("full")).unwrap();
        std::fs::write(staging.path().join("full/inside.txt"), b"x").unwrap();
        std::fs::rename(staging.path().join("full"), dir.path().join("full")).unwrap();
        assert!(saw(&seen, &dir.path().join("full/inside.txt")));
        assert_eq!(seen.lock().partial, 1);
    }

    #[test]
    fn closing_gives_the_watches_back() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a/b")).unwrap();
        let (armed, _seen, budget) = watch(dir.path(), 100);
        assert_eq!(budget.used(), 3);
        armed.close();
        assert_eq!(budget.used(), 0);
    }
}
