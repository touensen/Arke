// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! In-memory file system for tests. It can:
//! - delay a directory (slow network drive)
//! - hang a directory until `release` (disconnected SMB share)
//! - fire watch events by hand
//!
//! Any call on the UI thread (see [`crate::fs::mark_ui_thread`]) panics.

use parking_lot::{Condvar, Mutex};
use rust_i18n::t;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime};

use crate::entry::{Entry, EntryKind};
use crate::fs::{DirIter, Fs, HeldUp, WatchCallback, WatchEvent, is_ui_thread};

#[derive(Default)]
struct State {
    dirs: HashMap<PathBuf, Vec<Entry>>,
    delays: HashMap<PathBuf, Duration>,
    hung: HashSet<PathBuf>,
    /// Watching these blocks until [`FakeFs::release`] ([`FakeFs::hang_watch`]).
    watch_hung: HashSet<PathBuf>,
    crashing: HashSet<PathBuf>,
    failing: HashMap<PathBuf, io::ErrorKind>,
    contents: HashMap<PathBuf, Vec<u8>>,
    links: HashMap<PathBuf, PathBuf>,
    watchers: Vec<(PathBuf, Weak<WatchCallback>)>,
    /// How often each directory was listed ([`FakeFs::listings_of`]).
    listings: HashMap<PathBuf, usize>,
    /// Every path asked for with [`Fs::stat`], in order ([`FakeFs::statted`]).
    statted: Vec<PathBuf>,
    /// Every file read ([`Fs::read`], [`Fs::read_head`]), in order ([`FakeFs::read_paths`]).
    read_paths: Vec<PathBuf>,
    /// Whether names match whatever their case ([`Fs::folds_case`]); yes if unset, as the fake
    /// finds items whatever their case, the way Windows does.
    folds_case: Option<bool>,
    /// What holds up each path ([`FakeFs::hold_up`]).
    #[expect(
        clippy::zero_sized_map_values,
        reason = "one reason so far; the map takes the next ones as they come"
    )]
    held_up: HashMap<PathBuf, HeldUp>,
    /// The paths the user stopped waiting for ([`Fs::give_up`]), in order.
    given_up: Vec<PathBuf>,
}

/// In-memory [`Fs`] with configurable delays, hangs and manual watch events.
#[derive(Default)]
pub struct FakeFs {
    state: Mutex<State>,
    released: Condvar,
    read_dir_calls: AtomicUsize,
    /// File reads under way now, and the most there were at once ([`FakeFs::most_reads_at_once`]).
    reading: AtomicUsize,
    most_reading: AtomicUsize,
}

/// A file read under way, counted until it is dropped.
struct Reading<'a>(&'a AtomicUsize);

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl FakeFs {
    /// Creates an empty file system (no directories).
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Sets whether every folder matches names whatever their case ([`Fs::folds_case`]), as on
    /// Windows, or as written, as on Linux.
    pub fn set_folds_case(&self, folds: bool) {
        self.state.lock().folds_case = Some(folds);
    }

    #[track_caller]
    fn guard(op: &str, path: &Path) {
        assert!(
            !is_ui_thread(),
            "file system call on the UI thread: {op}({})",
            path.display()
        );
    }

    /// Creates a directory (and all parents) with the given entries.
    pub fn insert_dir(&self, path: impl Into<PathBuf>, entries: Vec<Entry>) {
        let path = path.into();
        let mut state = self.state.lock();
        let mut cur = path.clone();
        while let Some(parent) = cur.parent().map(Path::to_path_buf) {
            let name = cur.file_name().map(|n| n.to_string_lossy().into_owned());
            let siblings = state.dirs.entry(parent.clone()).or_default();
            if let Some(name) = name
                && !siblings.iter().any(|e| *e.name == *name)
            {
                siblings.push(Entry::new(name, EntryKind::Dir, 0, None, 0));
            }
            cur = parent;
        }
        state.dirs.entry(path).or_default().extend(entries);
    }

    /// Makes `link` read back as a link to `target` ([`Fs::read_link`]). The listing entry itself
    /// comes from [`Self::insert_dir`] (with [`EntryKind::Link`]).
    pub fn insert_link(&self, link: impl Into<PathBuf>, target: impl Into<PathBuf>) {
        self.state.lock().links.insert(link.into(), target.into());
    }

    /// Creates a directory with `count` files (file_000000.txt ...).
    pub fn insert_many(&self, path: impl Into<PathBuf>, count: usize) {
        let entries = (0..count)
            .map(|i| {
                Entry::new(
                    format!("file_{i:06}.txt"),
                    EntryKind::File,
                    i as u64,
                    Some(SystemTime::UNIX_EPOCH),
                    0,
                )
            })
            .collect();
        self.insert_dir(path, entries);
    }

    /// Adds or replaces a file entry of `size` bytes in `dir`; no watch event.
    pub fn add_file(&self, dir: &Path, name: &str, size: u64) {
        self.add_entry(dir, Entry::new(name, EntryKind::File, size, None, 0));
    }

    /// Adds or replaces an entry. Emits no watch event; call `emit_changed` if needed.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "False positive: `list` borrows from the guard until the last line"
    )]
    pub fn add_entry(&self, dir: &Path, entry: Entry) {
        let mut state = self.state.lock();
        let list = state.dirs.entry(dir.to_path_buf()).or_default();
        list.retain(|e| e.name != entry.name);
        list.push(entry);
    }

    /// Removes the entry `name` from `dir`; no watch event.
    pub fn remove(&self, dir: &Path, name: &str) {
        let mut state = self.state.lock();
        if let Some(list) = state.dirs.get_mut(dir) {
            list.retain(|e| &*e.name != name);
        }
    }

    /// Removes the folder `path` with everything in it; no watch event.
    pub fn remove_dir(&self, path: &Path) {
        let mut state = self.state.lock();
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
            && let Some(list) = state.dirs.get_mut(parent)
        {
            list.retain(|e| *e.name != *name.to_string_lossy());
        }
        state.dirs.retain(|dir, _| !dir.starts_with(path));
    }

    /// Moves folder `from` with everything in it to `to` (a rename, or a move on the same drive);
    /// no watch event.
    pub fn rename_dir(&self, from: &Path, to: &Path) {
        let mut state = self.state.lock();
        let mut entry = None;
        if let (Some(parent), Some(name)) = (from.parent(), from.file_name())
            && let Some(list) = state.dirs.get_mut(parent)
            && let Some(at) = list.iter().position(|e| *e.name == *name.to_string_lossy())
        {
            entry = Some(list.remove(at));
        }
        let inside: Vec<PathBuf> = state
            .dirs
            .keys()
            .filter(|dir| dir.starts_with(from))
            .cloned()
            .collect();
        for dir in inside {
            let Some(list) = state.dirs.remove(&dir) else {
                continue;
            };
            let moved = dir
                .strip_prefix(from)
                .ok()
                .filter(|rest| !rest.as_os_str().is_empty())
                .map_or_else(|| to.to_path_buf(), |rest| to.join(rest));
            state.dirs.insert(moved, list);
        }
        if let (Some(parent), Some(name), Some(entry)) = (to.parent(), to.file_name(), entry) {
            let name = name.to_string_lossy().into_owned();
            let list = state.dirs.entry(parent.to_path_buf()).or_default();
            list.retain(|e| *e.name != *name);
            list.push(Entry::new(
                name,
                entry.kind,
                entry.size,
                entry.modified,
                entry.attributes,
            ));
        }
        drop(state);
    }

    /// Sets file content for `read`. `hang` works on file paths too.
    pub fn set_content(&self, path: impl Into<PathBuf>, bytes: Vec<u8>) {
        self.state.lock().contents.insert(path.into(), bytes);
    }

    /// Makes `read` of `path` fail until it has content again; it stays listed.
    pub fn clear_content(&self, path: impl AsRef<Path>) {
        self.state.lock().contents.remove(path.as_ref());
    }

    /// Makes every read of `path` sleep for `delay` first.
    pub fn set_delay(&self, path: impl Into<PathBuf>, delay: Duration) {
        self.state.lock().delays.insert(path.into(), delay);
    }

    /// Makes `read_dir` on `path` block until [`Self::release`].
    pub fn hang(&self, path: impl Into<PathBuf>) {
        self.state.lock().hung.insert(path.into());
    }

    /// Makes reads of `path` panic, as a bug on a worker thread would.
    pub fn crash(&self, path: impl Into<PathBuf>) {
        self.state.lock().crashing.insert(path.into());
    }

    /// Makes listing and watching `path` fail with `kind` (a drive that is offline, or that the
    /// user may not list), until [`Self::stop_failing`].
    pub fn fail(&self, path: impl Into<PathBuf>, kind: io::ErrorKind) {
        self.state.lock().failing.insert(path.into(), kind);
    }

    /// `path` can be listed and watched again after [`Self::fail`].
    pub fn stop_failing(&self, path: &Path) {
        self.state.lock().failing.remove(path);
    }

    /// Makes watching `path` block until [`Self::release`], as a drive that doesn't answer (a
    /// network, cloud or virtual one) holds up opening a watch on it.
    pub fn hang_watch(&self, path: impl Into<PathBuf>) {
        self.state.lock().watch_hung.insert(path.into());
    }

    /// Unblocks reads hung on `path` by [`Self::hang`], and watches by [`Self::hang_watch`].
    pub fn release(&self, path: &Path) {
        {
            let mut state = self.state.lock();
            state.hung.remove(path);
            state.watch_hung.remove(path);
        }
        self.released.notify_all();
    }

    /// Has `path` say what holds it up ([`Fs::held_up`]), or nothing again with `None`.
    pub fn hold_up(&self, path: impl Into<PathBuf>, why: Option<HeldUp>) {
        let mut state = self.state.lock();
        match why {
            Some(why) => state.held_up.insert(path.into(), why),
            None => state.held_up.remove(&path.into()),
        };
    }

    /// The paths given up on so far ([`Fs::give_up`]), in order.
    pub fn given_up(&self) -> Vec<PathBuf> {
        self.state.lock().given_up.clone()
    }

    /// Unblocks every hung path.
    pub fn release_all(&self) {
        {
            let mut state = self.state.lock();
            state.hung.clear();
            state.watch_hung.clear();
        }
        self.released.notify_all();
    }

    /// Number of `read_dir` calls so far, including ones still blocked.
    pub fn read_dir_calls(&self) -> usize {
        self.read_dir_calls.load(Ordering::SeqCst)
    }

    /// Number of `read_dir` calls on `path` so far, including ones still blocked.
    pub fn listings_of(&self, path: &Path) -> usize {
        self.state.lock().listings.get(path).copied().unwrap_or(0)
    }

    /// The files read so far ([`Fs::read`] and [`Fs::read_head`]), in order, each when it started
    /// (a read that hangs is in it).
    pub fn read_paths(&self) -> Vec<PathBuf> {
        self.state.lock().read_paths.clone()
    }

    /// The most file reads that were under way at once, a hung one included.
    pub fn most_reads_at_once(&self) -> usize {
        self.most_reading.load(Ordering::SeqCst)
    }

    /// Counts a file read of `path` as started, until the result is dropped.
    fn start_read(&self, path: &Path) -> Reading<'_> {
        self.state.lock().read_paths.push(path.to_path_buf());
        let now = self.reading.fetch_add(1, Ordering::SeqCst) + 1;
        self.most_reading.fetch_max(now, Ordering::SeqCst);
        Reading(&self.reading)
    }

    /// The paths asked for with [`Fs::stat`] so far, in order: what a test says was never touched
    /// (a file on a server that is asleep).
    pub fn statted(&self) -> Vec<PathBuf> {
        self.state.lock().statted.clone()
    }

    /// Sends a change event to watchers of `dir`.
    pub fn emit_changed(&self, dir: &Path, names: &[&str]) {
        let paths: Vec<PathBuf> = names.iter().map(|n| dir.join(n)).collect();
        self.emit(dir, &WatchEvent::Changed(paths));
    }

    /// Delivers `event` to every live watcher registered on exactly `dir`.
    pub fn emit(&self, dir: &Path, event: &WatchEvent) {
        let callbacks: Vec<Arc<WatchCallback>> = {
            let mut state = self.state.lock();
            state.watchers.retain(|(_, w)| w.strong_count() > 0);
            state
                .watchers
                .iter()
                .filter(|(p, _)| p == dir)
                .filter_map(|(_, w)| w.upgrade())
                .collect()
        };
        for cb in callbacks {
            cb(event.clone());
        }
    }

    /// Number of live (not yet dropped) watchers on `dir`.
    pub fn watcher_count(&self, dir: &Path) -> usize {
        self.state
            .lock()
            .watchers
            .iter()
            .filter(|(p, w)| p == dir && w.strong_count() > 0)
            .count()
    }
}

impl FakeFs {
    /// Blocks or delays as configured by `hang` / `set_delay`.
    fn block_on(&self, path: &Path) {
        let delay = {
            let mut state = self.state.lock();
            while state.hung.contains(path) {
                self.released.wait(&mut state);
            }
            let crash = state.crashing.contains(path);
            drop(state);
            assert!(!crash, "fake read of {} panicked", path.display());
            self.state.lock().delays.get(path).copied()
        };
        if let Some(delay) = delay {
            std::thread::sleep(delay);
        }
    }

    /// Fails as configured by `fail`.
    fn check_failing(&self, path: &Path) -> io::Result<()> {
        let failing = self.state.lock().failing.get(path).copied();
        failing.map_or(Ok(()), |kind| Err(kind.into()))
    }
}

impl Fs for FakeFs {
    /// Memory only, as the trait says: the UI thread may ask.
    fn held_up(&self, path: &Path) -> Option<HeldUp> {
        self.state.lock().held_up.get(path).copied()
    }

    fn give_up(&self, path: &Path) {
        self.state.lock().given_up.push(path.to_path_buf());
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        Self::guard("read_link", path);
        self.block_on(path);
        self.state
            .lock()
            .links
            .get(path)
            .cloned()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
    }

    fn read(&self, path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
        Self::guard("read", path);
        let _reading = self.start_read(path);
        self.block_on(path);
        let bytes = self
            .state
            .lock()
            .contents
            .get(path)
            .cloned()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        if bytes.len() as u64 > max_len {
            return Err(io::Error::other(t!("io.too_large").into_owned()));
        }
        Ok(bytes)
    }

    fn read_head(&self, path: &Path, len: u64) -> io::Result<Vec<u8>> {
        Self::guard("read_head", path);
        let _reading = self.start_read(path);
        self.block_on(path);
        let mut bytes = self
            .state
            .lock()
            .contents
            .get(path)
            .cloned()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        bytes.truncate(usize::try_from(len).unwrap_or(usize::MAX));
        Ok(bytes)
    }

    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
        Self::guard("read_dir", path);
        self.read_dir_calls.fetch_add(1, Ordering::SeqCst);
        *self
            .state
            .lock()
            .listings
            .entry(path.to_path_buf())
            .or_default() += 1;
        self.block_on(path);
        self.check_failing(path)?;
        let listed = self.state.lock().dirs.get(path).cloned();
        if let Some(entries) = listed {
            return Ok(Box::new(entries.into_iter().map(Ok)));
        }
        // Listing a file fails like on Windows (ERROR_DIRECTORY).
        let is_file = self.stat(path).is_ok_and(|e| !e.is_dir_like());
        Err(io::Error::from(if is_file {
            io::ErrorKind::NotADirectory
        } else {
            io::ErrorKind::NotFound
        }))
    }

    fn stat(&self, path: &Path) -> io::Result<Entry> {
        Self::guard("stat", path);
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(io::ErrorKind::NotFound.into());
        };
        let name = name.to_string_lossy();
        let mut state = self.state.lock();
        state.statted.push(path.to_path_buf());
        // As on NTFS: found in any case, under the name asked for.
        state
            .dirs
            .get(dir)
            .and_then(|list| {
                list.iter().find(|e| *e.name == *name).cloned().or_else(|| {
                    list.iter()
                        .find(|e| e.name.eq_ignore_ascii_case(&name))
                        .map(|e| e.renamed(&name))
                })
            })
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    fn listed_name(&self, path: &Path) -> Option<String> {
        let (dir, name) = (path.parent()?, path.file_name()?.to_string_lossy());
        let listed = self
            .state
            .lock()
            .dirs
            .get(dir)?
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(&name))
            .map(|e| Arc::clone(&e.name))?;
        (*listed != *name).then(|| listed.to_string())
    }

    fn folds_case(&self, _folder: &Path) -> bool {
        self.state.lock().folds_case.unwrap_or(true)
    }

    fn watch(&self, path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
        Self::guard("watch", path);
        {
            let mut state = self.state.lock();
            while state.watch_hung.contains(path) {
                self.released.wait(&mut state);
            }
        }
        self.check_failing(path)?;
        let cb = Arc::new(on_event);
        self.state
            .lock()
            .watchers
            .push((path.to_path_buf(), Arc::downgrade(&cb)));
        Ok(Box::new(cb))
    }
}
