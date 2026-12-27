// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! How much each Recycle Bin holds, kept in memory for the fast Recycle Bin (#379).
//!
//! Windows' `SHQueryRecycleBinW` lists the whole bin and reads every `$I` record each time it is
//! called: with tens of thousands of items in the bin, a delete waited tens of seconds for it.
//! Here a background thread per bin folder (`X:\$Recycle.Bin\<SID>`) sums the sizes the `$I`
//! records hold once, then keeps the sum up to date from change notifications on the folder. It
//! sleeps until the folder changes (no polling), and a delete only reads the number.
//!
//! The first sum opens every record, which real-time antivirus may scan. What it read is kept in
//! `%LOCALAPPDATA%\Arke\bin-usage\`, matched to the records by name, creation time and length
//! (all in the folder listing, no file opened), so later starts read only the records added since.
//! A record is written once and never changed, so those three tell it apart.
//!
//! On a big bin on a slow disk the first sum can take many minutes (96,000 records on a hard
//! disk, #1163). A delete doesn't wait for it then ([`Tracker::usage`]): it goes through Windows
//! until the sum is done. A long scan keeps what it has read every so often, so the next start
//! goes on from there.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arke_core::EntryKind;
use arke_core::fs::{Fs, WatchEvent};
use parking_lot::{Condvar, Mutex};

use crate::windows::fast_recycle::{HEAD_LEN, Head, VERSION, head};

/// A scan that read at least this many records saves what it knows for the next start.
const SAVE_AFTER_READS: usize = 64;

/// While a scan is still reading records, it saves what it knows at most this often (and only
/// after another [`SAVE_AFTER_READS`] reads): Arke may close before a scan of a huge bin is done.
const SAVE_EVERY: Duration = Duration::from_secs(30);

/// The tracker for the real bins.
pub(crate) fn tracker() -> &'static Tracker {
    static TRACKER: LazyLock<Tracker> =
        LazyLock::new(|| Tracker::new(Arc::new(arke_core::RealFs), cache_dir()));
    &TRACKER
}

/// `%LOCALAPPDATA%\Arke\bin-usage`; nothing is kept from tests.
fn cache_dir() -> Option<PathBuf> {
    // The app's tests leave the real records alone too.
    if cfg!(any(test, feature = "test-support")) {
        return None;
    }
    crate::paths::bin_usage_dir()
}

/// What tells a record apart from another one under the same name, from a listing alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    /// Creation time, ns since 1970; [`Self::UNKNOWN`] when not known.
    created: u64,
    len: u64,
}

impl Stamp {
    const UNKNOWN: u64 = u64::MAX;

    fn new(created: Option<SystemTime>, len: u64) -> Self {
        let created = created
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .and_then(|d| u64::try_from(d.as_nanos()).ok())
            .unwrap_or(Self::UNKNOWN);
        Self { created, len }
    }

    /// The stamp of a record from its metadata (as the fast path has it after writing one).
    pub(crate) fn of(meta: &std::fs::Metadata) -> Self {
        Self::new(meta.created().ok(), meta.len())
    }

    /// The same record as when `other` was taken. Never without a creation time.
    fn same(self, other: Self) -> bool {
        self.created != Self::UNKNOWN && self == other
    }
}

/// One `$I` record as the tracker knows it.
#[derive(Clone, Copy, Debug)]
struct Rec {
    head: Head,
    stamp: Stamp,
    /// The scan that last saw it listed, or that was running when it was noted.
    seen: u64,
}

impl Rec {
    /// Bytes it counts for: the size versions 1 and 2 record; nothing for a layout not known.
    const fn bytes(&self) -> u64 {
        if self.head.version == 1 || self.head.version == VERSION {
            self.head.size
        } else {
            0
        }
    }
}

/// A bin item that could be deleted for good to make room (see `windows/bin_evict.rs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Candidate {
    /// Its `$I` record's name.
    pub(crate) name: String,
    /// Bytes its record says it holds.
    pub(crate) size: u64,
    /// Deletion time its record holds, FILETIME.
    pub(crate) deleted: i64,
}

#[derive(Default)]
struct State {
    /// By `$I` name.
    records: HashMap<String, Rec>,
    /// Sum of the records' [`Rec::bytes`].
    total: u64,
    /// `None` until the first scan is done; then whether the folder could be listed last time.
    listed: Option<bool>,
    /// Records the watcher named, to look at again.
    pending: HashSet<String>,
    /// Records a fast delete of this process is writing ([`Tracker::writing`]): the watcher leaves
    /// them alone until it ends, as the delete counts them itself ([`Tracker::note_added`]).
    /// Reading one as it was written made closing it wait for real-time antivirus, now and then
    /// for 60 ms (20,000 files took 27 s where the same calls alone took 8, 12-18).
    own: HashSet<String>,
    /// The watcher lost changes: list the folder again.
    rescan: bool,
    /// Bumped by each scan, so it tells the records it saw from ones gone since.
    scan: u64,
    /// While a scan reads the records it doesn't know yet.
    reading: Option<Reading>,
    stopped: bool,
}

/// How far a scan is in reading the records it doesn't know yet.
#[derive(Clone, Copy, Debug)]
struct Reading {
    since: Instant,
    /// Records to read in all.
    total: usize,
    /// Records read so far.
    done: usize,
}

/// What a delete knows of how much a bin holds ([`Tracker::usage`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Usage {
    /// Bytes its records hold.
    Known(u64),
    /// Its first scan isn't done, and wouldn't be in time (or the delete was cancelled).
    Counting,
    /// The folder can't be listed or watched.
    Unknown,
}

impl State {
    fn insert(&mut self, name: String, rec: Rec) {
        let added = rec.bytes();
        if let Some(old) = self.records.insert(name, rec) {
            self.total = self.total.saturating_sub(old.bytes());
        }
        self.total = self.total.saturating_add(added);
    }

    fn remove(&mut self, name: &str) {
        if let Some(old) = self.records.remove(name) {
            self.total = self.total.saturating_sub(old.bytes());
        }
    }
}

/// One bin folder and its thread.
struct Bin {
    path: PathBuf,
    state: Mutex<State>,
    /// Wakes the bin's thread: something to look at, or stop.
    work: Condvar,
    /// Wakes those waiting for the first scan.
    ready: Condvar,
}

/// The bins being kept track of, each with its own thread.
pub(crate) struct Tracker {
    fs: Arc<dyn Fs>,
    /// Where scans keep what they read; `None` keeps nothing.
    cache: Option<PathBuf>,
    /// [`SAVE_EVERY`]; tests shorten it.
    save_every: Duration,
    bins: Mutex<HashMap<PathBuf, Arc<Bin>>>,
}

impl Tracker {
    pub(crate) fn new(fs: Arc<dyn Fs>, cache: Option<PathBuf>) -> Self {
        Self {
            fs,
            cache,
            save_every: SAVE_EVERY,
            bins: Mutex::default(),
        }
    }

    /// Starts keeping `bin`'s total (once), without waiting for the first scan.
    pub(crate) fn track(&self, bin: &Path) {
        let _ = self.bin(bin);
    }

    /// How much `bin`'s records hold. Until its first scan is done this waits, off the UI thread,
    /// but only until `deadline` and only while the scan would be done by then at the pace it
    /// reads ([`worth_waiting`]); `stop` ends the wait at once (the delete was cancelled). A bin
    /// that couldn't be listed last time (a drive back, its bin folder made again) is started
    /// over once.
    pub(crate) fn usage(&self, bin: &Path, deadline: Instant, stop: &dyn Fn() -> bool) -> Usage {
        let tracked = self.bin(bin);
        let usage = tracked.usage_by(deadline, stop);
        if usage != Usage::Unknown {
            return usage;
        }
        self.forget(&tracked);
        self.bin(bin).usage_by(deadline, stop)
    }

    /// Bytes `bin`'s records hold, waiting up to a minute for its first scan.
    #[cfg(test)]
    fn bytes(&self, bin: &Path) -> Option<u64> {
        let deadline = Instant::now() + Duration::from_secs(60);
        match self.usage(bin, deadline, &|| false) {
            Usage::Known(total) => Some(total),
            Usage::Counting | Usage::Unknown => None,
        }
    }

    /// The fast path wrote this record: counted now, and not read again when the watcher names
    /// it.
    pub(crate) fn note_added(&self, bin: &Path, name: &str, head: Head, stamp: Stamp) {
        if let Some(tracked) = self.get(bin) {
            let mut state = tracked.state.lock();
            let seen = state.scan;
            state.insert(name.to_owned(), Rec { head, stamp, seen });
        }
    }

    /// The fast path is about to write the record `name`: the watcher leaves it alone until
    /// [`Self::settled`].
    pub(crate) fn writing(&self, bin: &Path, name: &str) {
        if let Some(tracked) = self.get(bin) {
            tracked.state.lock().own.insert(name.to_owned());
        }
    }

    /// The fast delete that wrote the records `names` ended: the watcher looks at them again
    /// when it names them (they were counted, [`Self::note_added`], or never written).
    pub(crate) fn settled(&self, bin: &Path, names: &[String]) {
        if let Some(tracked) = self.get(bin) {
            let mut state = tracked.state.lock();
            for name in names {
                state.own.remove(name);
            }
        }
    }

    /// This record was deleted (with its item, to make room).
    pub(crate) fn note_removed(&self, bin: &Path, name: &str) {
        if let Some(tracked) = self.get(bin) {
            tracked.state.lock().remove(name);
        }
    }

    /// Lists `bin`'s folder again and forgets the records no longer in it, or whose item (`$R`)
    /// is gone, returning what the rest hold. A delete goes by this before deleting older items
    /// for good to make room: a record the watcher missed going, or one left without its item,
    /// would count bytes that aren't there (Windows doesn't count them), and room would be made
    /// for nothing, deleting items Windows would have kept (#1163). `None` when the folder can't
    /// be listed or the bin isn't kept track of: no room is made then.
    pub(crate) fn reconcile(&self, bin: &Path) -> Option<u64> {
        let tracked = self.get(bin)?;
        let listed: HashSet<String> = match self.fs.read_dir(&tracked.path).and_then(|it| {
            let mut records = HashSet::new();
            let mut items = HashSet::new();
            for entry in it {
                let entry = entry?;
                if let Some(rest) = entry.name.strip_prefix("$R") {
                    items.insert(rest.to_owned());
                } else if entry.kind == EntryKind::File && entry.name.starts_with("$I") {
                    records.insert((*entry.name).to_owned());
                }
            }
            records.retain(|name| items.contains(&name[2..]));
            Ok(records)
        }) {
            Ok(listed) => listed,
            Err(e) => {
                log::info!(
                    "recycle bin {}: can't be listed to check its total ({e}); no room made",
                    bin.display()
                );
                return None;
            }
        };
        let mut state = tracked.state.lock();
        let before = state.total;
        let gone: Vec<String> = state
            .records
            .keys()
            .filter(|name| !listed.contains(*name))
            .cloned()
            .collect();
        for name in &gone {
            state.remove(name);
        }
        let total = state.total;
        drop(state);
        if !gone.is_empty() {
            log::warn!(
                "recycle bin {}: {} records counted were gone ({before} bytes counted, {total} there); corrected before making room",
                bin.display(),
                gone.len(),
            );
        }
        Some(total)
    }

    /// The items in `bin` whose record is version 2 (the layout the fast path reads), in no order.
    pub(crate) fn candidates(&self, bin: &Path) -> Vec<Candidate> {
        let Some(tracked) = self.get(bin) else {
            return Vec::new();
        };
        let state = tracked.state.lock();
        state
            .records
            .iter()
            .filter(|(_, rec)| rec.head.version == VERSION)
            .map(|(name, rec)| Candidate {
                name: name.clone(),
                size: rec.head.size,
                deleted: rec.head.deleted,
            })
            .collect()
    }

    fn get(&self, bin: &Path) -> Option<Arc<Bin>> {
        self.bins.lock().get(bin).map(Arc::clone)
    }

    fn bin(&self, path: &Path) -> Arc<Bin> {
        let mut bins = self.bins.lock();
        if let Some(bin) = bins.get(path) {
            return Arc::clone(bin);
        }
        let bin = Arc::new(Bin {
            path: path.to_path_buf(),
            state: Mutex::default(),
            work: Condvar::new(),
            ready: Condvar::new(),
        });
        bins.insert(path.to_path_buf(), Arc::clone(&bin));
        drop(bins);
        let fs = Arc::clone(&self.fs);
        let cache = self.cache.as_deref().and_then(|dir| cache_file(dir, path));
        let save_every = self.save_every;
        let worker = Arc::clone(&bin);
        let spawned = std::thread::Builder::new()
            .name("bin-usage".into())
            .spawn(move || {
                // A bin of tens of thousands of items takes a while to sum: it mustn't compete with
                // what the user is doing on the disk, as folder sizes don't.
                #[cfg(not(any(test, feature = "test-support")))]
                crate::windows::lower_io_priority();
                run(&*fs, &worker, cache.as_deref(), save_every);
            });
        if let Err(e) = spawned {
            log::warn!("recycle bin {}: not summed: {e}", path.display());
            bin.finish_scan(false);
        }
        bin
    }

    fn forget(&self, bin: &Arc<Bin>) {
        let mut bins = self.bins.lock();
        if bins.get(&bin.path).is_some_and(|b| Arc::ptr_eq(b, bin)) {
            bins.remove(&bin.path);
        }
        drop(bins);
        bin.stop();
    }
}

impl Drop for Tracker {
    fn drop(&mut self) {
        for bin in self.bins.lock().values() {
            bin.stop();
        }
    }
}

/// The bin's thread: watches the folder, sums it, then sleeps until the watcher names a change.
fn run(fs: &dyn Fs, bin: &Arc<Bin>, cache: Option<&Path>, save_every: Duration) {
    // Watching first, so nothing that changes during the first scan is missed.
    let weak = Arc::downgrade(bin);
    let watching = fs.watch(
        &bin.path,
        Box::new(move |event| {
            if let Some(bin) = weak.upgrade() {
                bin.on_event(event);
            }
        }),
    );
    let _watch = match watching {
        Ok(guard) => guard,
        Err(e) => {
            log::info!(
                "recycle bin {}: not watched ({e}); deletes there go through Windows",
                bin.path.display()
            );
            bin.finish_scan(false);
            return;
        }
    };
    if let Some(file) = cache {
        bin.load(file);
    }
    let mut read = bin.scan(fs, cache, save_every);
    loop {
        if read >= SAVE_AFTER_READS
            && let Some(file) = cache
        {
            bin.save(file);
        }
        let Some((names, rescan)) = bin.next_work() else {
            return;
        };
        read = if rescan {
            bin.scan(fs, cache, save_every)
        } else {
            bin.refresh(fs, names);
            0
        };
    }
}

/// Whether a first scan is worth waiting for until `deadline`: while it lists the folder there is
/// nothing to go by yet, so until then; once it reads the records it doesn't know, as long as at
/// its pace so far it would be done by then.
fn worth_waiting(reading: Option<Reading>, now: Instant, deadline: Instant) -> bool {
    /// Reading for less than this says nothing of the pace yet.
    const MEASURE: Duration = Duration::from_millis(250);
    let time_left = deadline.saturating_duration_since(now);
    if time_left.is_zero() {
        return false;
    }
    let Some(reading) = reading else {
        return true;
    };
    let spent = now.saturating_duration_since(reading.since);
    if spent < MEASURE {
        return true;
    }
    // Not one record read yet counts as one taking all of the time spent.
    let done = u32::try_from(reading.done).unwrap_or(u32::MAX).max(1);
    let left = reading.total.saturating_sub(reading.done);
    let left = u32::try_from(left).unwrap_or(u32::MAX);
    (spent / done).saturating_mul(left) <= time_left
}

impl Bin {
    /// [`Tracker::usage`] for this bin.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the lock is the condition variable's, released while it waits"
    )]
    fn usage_by(&self, deadline: Instant, stop: &dyn Fn() -> bool) -> Usage {
        /// How often `stop` is asked while waiting.
        const SLICE: Duration = Duration::from_millis(50);
        let mut state = self.state.lock();
        loop {
            match state.listed {
                Some(true) => return Usage::Known(state.total),
                Some(false) => return Usage::Unknown,
                None => {}
            }
            let now = Instant::now();
            if stop() || !worth_waiting(state.reading, now, deadline) {
                return Usage::Counting;
            }
            let wait = SLICE.min(deadline.saturating_duration_since(now));
            let _ = self.ready.wait_for(&mut state, wait);
        }
    }

    fn finish_scan(&self, listed: bool) {
        self.state.lock().listed = Some(listed);
        self.ready.notify_all();
    }

    fn stop(&self) {
        let mut state = self.state.lock();
        state.stopped = true;
        if state.listed.is_none() {
            state.listed = Some(false);
        }
        drop(state);
        self.work.notify_all();
        self.ready.notify_all();
    }

    /// Called on the watcher's thread: notes what to look at and wakes the bin's thread.
    fn on_event(&self, event: WatchEvent) {
        let mut state = self.state.lock();
        match event {
            WatchEvent::Changed(paths) => {
                let names: Vec<String> = paths
                    .into_iter()
                    .filter_map(|p| record_name(&p))
                    .filter(|name| !state.own.contains(name))
                    .collect();
                state.pending.extend(names);
            }
            WatchEvent::Rescan => state.rescan = true,
            // Only tree watches say it; this watches one folder.
            WatchEvent::Partial => {}
        }
        let wake = state.rescan || !state.pending.is_empty();
        drop(state);
        if wake {
            self.work.notify_one();
        }
    }

    /// Waits for the watcher: the records it named, and whether to list the folder again.
    /// `None` once stopped.
    fn next_work(&self) -> Option<(Vec<String>, bool)> {
        let mut state = self.state.lock();
        while !state.stopped && !state.rescan && state.pending.is_empty() {
            self.work.wait(&mut state);
        }
        if state.stopped {
            return None;
        }
        let rescan = std::mem::take(&mut state.rescan);
        let names = state.pending.drain().collect();
        drop(state);
        Some((names, rescan))
    }

    /// Lists the folder, reads the records not known yet and forgets those gone. Returns how
    /// many it read. A long one saves what it knows in `cache` on the way, every `save_every` at
    /// most.
    fn scan(&self, fs: &dyn Fs, cache: Option<&Path>, save_every: Duration) -> usize {
        let scan = {
            let mut state = self.state.lock();
            state.scan += 1;
            state.rescan = false;
            state.scan
        };
        // A listing that fails partway would undercount: the whole scan counts as failed.
        let listed: io::Result<Vec<(String, Stamp)>> = fs.read_dir(&self.path).and_then(|it| {
            let mut out = Vec::new();
            for entry in it {
                let entry = entry?;
                if entry.kind == EntryKind::File && entry.name.starts_with("$I") {
                    out.push((
                        (*entry.name).to_owned(),
                        Stamp::new(entry.created, entry.size),
                    ));
                }
            }
            Ok(out)
        });
        let listed = match listed {
            Ok(listed) => listed,
            Err(e) => {
                log::info!("recycle bin {}: can't be listed: {e}", self.path.display());
                self.finish_scan(false);
                return 0;
            }
        };
        let unknown: Vec<(String, Stamp)> = {
            let mut guard = self.state.lock();
            let state = &mut *guard;
            let unknown: Vec<(String, Stamp)> = listed
                .into_iter()
                .filter(|(name, stamp)| match state.records.get_mut(name) {
                    Some(rec) if rec.stamp.same(*stamp) => {
                        rec.seen = scan;
                        false
                    }
                    // Being written by a fast delete, which counts it ([`State::own`]).
                    _ => !state.own.contains(name),
                })
                .collect();
            state.reading = Some(Reading {
                since: Instant::now(),
                total: unknown.len(),
                done: 0,
            });
            drop(guard);
            unknown
        };
        let read = unknown.len();
        let mut saved = (Instant::now(), 0);
        for (done, (name, stamp)) in unknown.into_iter().enumerate() {
            if self.state.lock().stopped {
                return read;
            }
            let head = read_head(fs, &self.path.join(&name));
            let mut state = self.state.lock();
            if let Some(head) = head {
                let rec = Rec {
                    head,
                    stamp,
                    seen: scan,
                };
                state.insert(name, rec);
            }
            if let Some(reading) = &mut state.reading {
                reading.done = done + 1;
            }
            drop(state);
            // Arke may close before a scan of a huge bin is done: what it has read so far is kept,
            // so the next start goes on from there rather than from the start again (#1163).
            if let Some(file) = cache
                && done + 1 - saved.1 >= SAVE_AFTER_READS
                && saved.0.elapsed() >= save_every
            {
                self.save(file);
                saved = (Instant::now(), done + 1);
            }
        }
        let mut state = self.state.lock();
        state.reading = None;
        let gone: Vec<String> = state
            .records
            .iter()
            .filter(|(_, rec)| rec.seen < scan)
            .map(|(name, _)| name.clone())
            .collect();
        for name in gone {
            state.remove(&name);
        }
        drop(state);
        self.finish_scan(true);
        read
    }

    /// Looks again at the records the watcher named: new, gone or (in theory) replaced.
    fn refresh(&self, fs: &dyn Fs, names: Vec<String>) {
        for name in names {
            let path = self.path.join(&name);
            let stamp = match fs.stat(&path) {
                Ok(entry) if entry.kind == EntryKind::File => Stamp::new(entry.created, entry.size),
                Ok(_) => {
                    self.state.lock().remove(&name);
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    self.state.lock().remove(&name);
                    continue;
                }
                Err(_) => continue,
            };
            let known = self
                .state
                .lock()
                .records
                .get(&name)
                .is_some_and(|rec| rec.stamp.same(stamp));
            if known {
                continue;
            }
            let head = read_head(fs, &path);
            let mut state = self.state.lock();
            match head {
                Some(head) => {
                    let seen = state.scan;
                    state.insert(name, Rec { head, stamp, seen });
                }
                None => state.remove(&name),
            }
        }
    }

    /// Takes what an earlier start knew about this bin. Before the first scan, which keeps only
    /// the records still listed the same.
    fn load(&self, file: &Path) {
        let Ok(bytes) = std::fs::read(file) else {
            return;
        };
        let Some(records) = decode_cache(&bytes, &self.path) else {
            log::info!("recycle bin cache {} unreadable, ignored", file.display());
            return;
        };
        let mut state = self.state.lock();
        for (name, head, stamp) in records {
            state.insert(
                name,
                Rec {
                    head,
                    stamp,
                    seen: 0,
                },
            );
        }
    }

    fn save(&self, file: &Path) {
        let bytes = {
            let state = self.state.lock();
            encode_cache(&self.path, &state.records)
        };
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Written whole and flushed, then put in place: a crash or power cut leaves the old file.
        let tmp = file.with_extension("tmp");
        if let Err(e) = arke_core::fs::replace_file(file, &tmp, bytes) {
            log::warn!("recycle bin cache not saved: {e}");
        }
    }
}

/// The `$I` record a change notification names, if it names one.
fn record_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    name.starts_with("$I").then(|| name.to_owned())
}

fn read_head(fs: &dyn Fs, path: &Path) -> Option<Head> {
    fs.read_head(path, HEAD_LEN as u64)
        .ok()
        .and_then(|bytes| head(&bytes))
}

/// The cache file of the bin on drive `X:`: `X.bin` (the folder is per user already).
fn cache_file(dir: &Path, bin: &Path) -> Option<PathBuf> {
    let mut chars = bin.to_str()?.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    (chars.next() == Some(':')).then(|| dir.join(format!("{}.bin", letter.to_ascii_uppercase())))
}

const CACHE_MAGIC: &[u8; 8] = b"ARKEBIN1";

/// `CACHE_MAGIC`, the bin folder's path (u16 LE length, UTF-8), then per record: its name (u16 LE
/// length, UTF-8), creation time and length (u64 LE each), and version, size and deletion time
/// (i64, u64, i64 LE).
fn encode_cache(bin: &Path, records: &HashMap<String, Rec>) -> Vec<u8> {
    let mut out = CACHE_MAGIC.to_vec();
    let text = |out: &mut Vec<u8>, s: &str| -> bool {
        let Ok(len) = u16::try_from(s.len()) else {
            return false;
        };
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(s.as_bytes());
        true
    };
    if !bin.to_str().is_some_and(|path| text(&mut out, path)) {
        return Vec::new();
    }
    for (name, rec) in records {
        if !text(&mut out, name) {
            continue;
        }
        out.extend_from_slice(&rec.stamp.created.to_le_bytes());
        out.extend_from_slice(&rec.stamp.len.to_le_bytes());
        out.extend_from_slice(&rec.head.version.to_le_bytes());
        out.extend_from_slice(&rec.head.size.to_le_bytes());
        out.extend_from_slice(&rec.head.deleted.to_le_bytes());
    }
    out
}

/// What [`encode_cache`] wrote for `bin`; `None` for anything else.
fn decode_cache(bytes: &[u8], bin: &Path) -> Option<Vec<(String, Head, Stamp)>> {
    let mut at = Reader(bytes.strip_prefix(CACHE_MAGIC)?);
    if Path::new(at.text()?) != bin {
        return None;
    }
    let mut out = Vec::new();
    while !at.0.is_empty() {
        let name = at.text()?.to_owned();
        let stamp = Stamp {
            created: at.u64()?,
            len: at.u64()?,
        };
        let head = Head {
            version: at.i64()?,
            size: at.u64()?,
            deleted: at.i64()?,
        };
        out.push((name, head, stamp));
    }
    Some(out)
}

/// Reads [`encode_cache`]'s fields off the front of a byte slice.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*head)
    }

    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_le_bytes)
    }

    fn i64(&mut self) -> Option<i64> {
        self.take().map(i64::from_le_bytes)
    }

    fn text(&mut self) -> Option<&'a str> {
        let len = usize::from(u16::from_le_bytes(self.take()?));
        let (text, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        std::str::from_utf8(text).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::Entry;
    use arke_core::fake::FakeFs;
    use std::time::Duration;

    fn bin() -> PathBuf {
        PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-0-0-0-1001")
    }

    fn time(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_700_000_000 + secs)
    }

    /// A version `version` record of `size` bytes, as Windows names its pair: `$I` + `tag`.
    fn add_record(fs: &FakeFs, tag: &str, version: i64, size: u64) {
        let deleted = 0x01DA_0000_0000_0000 + i64::from(tag.as_bytes()[0]);
        let mut bytes = crate::windows::fast_recycle::encode(
            VERSION,
            size,
            deleted,
            Path::new(r"C:\Users\someone\x.txt"),
        );
        bytes[..8].copy_from_slice(&version.to_le_bytes());
        let name = format!("$I{tag}");
        let entry = Entry::new(name.as_str(), EntryKind::File, bytes.len() as u64, None, 0)
            .with_created(Some(time(u64::from(tag.as_bytes()[0]))));
        fs.add_entry(&bin(), entry);
        fs.set_content(bin().join(&name), bytes);
        fs.add_file(&bin(), &format!("$R{tag}"), size);
    }

    fn fake() -> Arc<FakeFs> {
        let fs = FakeFs::new();
        fs.insert_dir(bin(), Vec::new());
        fs.add_file(&bin(), "desktop.ini", 129);
        fs
    }

    /// Waits for the bin's thread to catch up with a change.
    fn settles(tracker: &Tracker, want: u64) {
        for _ in 0..500 {
            if tracker.bytes(&bin()) == Some(want) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(tracker.bytes(&bin()), Some(want));
    }

    #[test]
    fn the_total_is_what_the_records_hold() {
        let fs = fake();
        add_record(&fs, "AAAAAA.txt", VERSION, 100);
        add_record(&fs, "BBBBBB", VERSION, 2_000);
        add_record(&fs, "CCCCCC.v1", 1, 30);
        add_record(&fs, "DDDDDD.v9", 9, 50_000);
        let tracker = Tracker::new(fs, None);
        assert_eq!(
            tracker.bytes(&bin()),
            Some(2_130),
            "versions 1 and 2 count; a layout not known, desktop.ini and $R items don't"
        );
        let mut names: Vec<String> = tracker
            .candidates(&bin())
            .into_iter()
            .map(|c| c.name)
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["$IAAAAAA.txt", "$IBBBBBB"],
            "only version 2 records can make room"
        );
    }

    #[test]
    fn changes_the_watcher_reports_keep_the_total_current() {
        let fs = fake();
        add_record(&fs, "AAAAAA", VERSION, 100);
        let tracker = Tracker::new(Arc::clone(&fs) as Arc<dyn Fs>, None);
        assert_eq!(tracker.bytes(&bin()), Some(100));

        add_record(&fs, "BBBBBB", VERSION, 40);
        fs.emit_changed(&bin(), &["$IBBBBBB", "$RBBBBBB"]);
        settles(&tracker, 140);

        fs.remove(&bin(), "$IAAAAAA");
        fs.remove(&bin(), "$RAAAAAA");
        fs.emit_changed(&bin(), &["$RAAAAAA", "$IAAAAAA"]);
        settles(&tracker, 40);

        // Changes the watcher lost: a new listing finds them.
        add_record(&fs, "CCCCCC", VERSION, 5);
        fs.remove(&bin(), "$IBBBBBB");
        fs.emit(&bin(), &WatchEvent::Rescan);
        settles(&tracker, 5);
    }

    #[test]
    fn records_the_fast_path_notes_count_at_once_and_are_not_read_again() {
        let fs = fake();
        let tracker = Tracker::new(Arc::clone(&fs) as Arc<dyn Fs>, None);
        assert_eq!(tracker.bytes(&bin()), Some(0));
        let head = Head {
            version: VERSION,
            size: 70,
            deleted: 1,
        };
        let stamp = Stamp::new(Some(time(1)), 60);
        tracker.note_added(&bin(), "$INEWONE", head, stamp);
        assert_eq!(
            tracker.bytes(&bin()),
            Some(70),
            "counted before the watcher"
        );
        // Listed the same as noted, and no content to read: reading it would drop it.
        fs.add_entry(
            &bin(),
            Entry::new("$INEWONE", EntryKind::File, 60, None, 0).with_created(Some(time(1))),
        );
        fs.emit_changed(&bin(), &["$INEWONE"]);
        fs.emit(&bin(), &WatchEvent::Rescan);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(tracker.bytes(&bin()), Some(70));
        tracker.note_removed(&bin(), "$INEWONE");
        assert_eq!(tracker.bytes(&bin()), Some(0));
    }

    /// A record the fast path is writing isn't read when the watcher names it, nor by a new
    /// listing: the fast path counts it itself. Once its delete ends, the watcher's next word
    /// about it is looked at again.
    #[test]
    fn records_being_written_are_left_to_the_fast_path() {
        let fs = fake();
        let tracker = Tracker::new(Arc::clone(&fs) as Arc<dyn Fs>, None);
        assert_eq!(tracker.bytes(&bin()), Some(0));
        tracker.writing(&bin(), "$IOWNONE");
        add_record(&fs, "OWNONE", VERSION, 40);
        fs.emit_changed(&bin(), &["$IOWNONE", "$ROWNONE"]);
        fs.emit(&bin(), &WatchEvent::Rescan);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            tracker.bytes(&bin()),
            Some(0),
            "not read while it is written"
        );

        tracker.settled(&bin(), &["$IOWNONE".to_owned()]);
        fs.emit_changed(&bin(), &["$IOWNONE"]);
        settles(&tracker, 40);
    }

    /// #1163: records gone without the watcher saying so are dropped before room is made, so
    /// nothing is deleted for bytes that aren't there.
    #[test]
    fn records_gone_unnoticed_are_dropped_before_making_room() {
        let fs = fake();
        add_record(&fs, "AAAAAA", VERSION, 100);
        add_record(&fs, "BBBBBB", VERSION, 40);
        let tracker = Tracker::new(Arc::clone(&fs) as Arc<dyn Fs>, None);
        assert_eq!(tracker.bytes(&bin()), Some(140));
        // Gone, and no change reported.
        fs.remove(&bin(), "$IAAAAAA");
        fs.remove(&bin(), "$RAAAAAA");
        assert_eq!(tracker.bytes(&bin()), Some(140), "still counted");

        assert_eq!(tracker.reconcile(&bin()), Some(40));
        assert_eq!(tracker.bytes(&bin()), Some(40));
        let names: Vec<String> = tracker
            .candidates(&bin())
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(names, ["$IBBBBBB"], "no longer a candidate either");

        // A record left without its item holds nothing either.
        add_record(&fs, "CCCCCC", VERSION, 7);
        fs.emit_changed(&bin(), &["$ICCCCCC", "$RCCCCCC"]);
        settles(&tracker, 47);
        fs.remove(&bin(), "$RCCCCCC");
        assert_eq!(tracker.reconcile(&bin()), Some(40));

        assert_eq!(
            Tracker::new(FakeFs::new(), None).reconcile(&bin()),
            None,
            "a bin not kept track of makes no room"
        );
    }

    #[test]
    fn a_bin_that_cant_be_listed_has_no_total() {
        let fs = FakeFs::new();
        let tracker = Tracker::new(fs, None);
        assert_eq!(tracker.bytes(&bin()), None);
    }

    /// #1163: a delete waits for a bin's first scan only until its deadline, and not at all once
    /// it is cancelled; the scan goes on and the next delete has the total.
    #[test]
    fn a_delete_doesnt_wait_for_a_first_scan_past_its_deadline() {
        let fs = fake();
        add_record(&fs, "AAAAAA", VERSION, 100);
        fs.hang(bin());
        let tracker = Tracker::new(Arc::clone(&fs) as Arc<dyn Fs>, None);
        let started = Instant::now();
        let usage = tracker.usage(&bin(), started + Duration::from_millis(100), &|| false);
        assert_eq!(usage, Usage::Counting);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "gave up at the deadline"
        );

        let started = Instant::now();
        let usage = tracker.usage(&bin(), started + Duration::from_secs(600), &|| true);
        assert_eq!(usage, Usage::Counting, "a cancelled delete doesn't wait");
        assert!(started.elapsed() < Duration::from_secs(5));

        fs.release_all();
        assert_eq!(tracker.bytes(&bin()), Some(100));
    }

    #[test]
    fn a_first_scan_is_waited_for_only_while_it_would_be_done_in_time() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let window = Duration::from_secs(5);
        let worth = |spent, total, done| {
            let reading = Reading {
                since: start,
                total,
                done,
            };
            worth_waiting(Some(reading), at(spent), at(spent) + window)
        };
        assert!(worth_waiting(None, at(0), at(0) + window), "still listing");
        assert!(!worth_waiting(None, at(10), at(10)), "time is up");
        assert!(worth(100, 96_000, 0), "too early to tell the pace");
        assert!(
            !worth(1_000, 96_000, 50),
            "20 ms a record: half an hour left (#1163)"
        );
        assert!(worth(1_000, 200, 100), "a second left");
        assert!(worth(1_000, 3, 0), "none read in a second: 3 s at most");
        assert!(!worth(1_000, 10, 0), "none read in a second: 10 s");
    }

    /// #1163: Arke may close before a scan of a huge bin is done; what it read so far is kept.
    #[test]
    fn a_long_scan_keeps_what_it_read_so_far() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let fs = fake();
        let reads = SAVE_AFTER_READS + 6;
        for i in 0..reads {
            add_record(&fs, &format!("A{i:05}"), VERSION, 10);
        }
        add_record(&fs, "ZZZZZZ", VERSION, 5);
        fs.hang(bin().join("$IZZZZZZ"));
        let mut tracker = Tracker::new(Arc::clone(&fs) as Arc<dyn Fs>, Some(dir.clone()));
        tracker.save_every = Duration::ZERO;
        tracker.track(&bin());
        let file = cache_file(&dir, &bin()).unwrap();
        for _ in 0..500 {
            if file.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            tracker.usage(&bin(), Instant::now(), &|| false),
            Usage::Counting,
            "the scan is still reading"
        );
        let bytes = std::fs::read(&file).unwrap();
        let kept = decode_cache(&bytes, &bin()).unwrap();
        assert!(
            kept.len() >= SAVE_AFTER_READS,
            "saved before the scan is done: {} records",
            kept.len()
        );
        fs.release_all();
        assert_eq!(tracker.bytes(&bin()), Some(10 * reads as u64 + 5));
    }

    #[test]
    fn the_cache_reads_back_as_written() {
        let mut records = HashMap::new();
        let rec = |size, created| Rec {
            head: Head {
                version: VERSION,
                size,
                deleted: -5,
            },
            stamp: Stamp { created, len: 544 },
            seen: 3,
        };
        records.insert("$IAAAAAA.txt".to_owned(), rec(10, 7));
        records.insert("$I中文.md".to_owned(), rec(u64::MAX, Stamp::UNKNOWN));
        let bytes = encode_cache(&bin(), &records);
        let mut back = decode_cache(&bytes, &bin()).expect("reads back");
        back.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].0, "$IAAAAAA.txt");
        assert_eq!(back[0].1.size, 10);
        assert_eq!(back[0].1.deleted, -5);
        assert_eq!(
            back[0].2,
            Stamp {
                created: 7,
                len: 544
            }
        );
        assert_eq!(back[1].1.size, u64::MAX);
        assert!(
            decode_cache(&bytes, Path::new(r"D:\$Recycle.Bin\S-1")).is_none(),
            "another bin's"
        );
        assert!(
            decode_cache(&bytes[..bytes.len() - 1], &bin()).is_none(),
            "cut short"
        );
        assert!(decode_cache(b"nonsense", &bin()).is_none());
    }

    #[test]
    fn cache_files_are_per_drive() {
        let dir = Path::new(r"C:\cache");
        assert_eq!(
            cache_file(dir, Path::new(r"d:\$Recycle.Bin\S-1")),
            Some(dir.join("D.bin"))
        );
        assert_eq!(cache_file(dir, Path::new(r"\\server\share\x")), None);
    }

    /// A later start lists the bin and reads only what is new: the records it knew from the
    /// cache have no content here, so reading them would have dropped them.
    #[test]
    fn a_later_start_reads_only_new_records() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let tags: Vec<String> = (0..SAVE_AFTER_READS + 6)
            .map(|i| format!("A{i:05}.txt"))
            .collect();
        let first = fake();
        for tag in &tags {
            add_record(&first, tag, VERSION, 10);
        }
        let tracker = Tracker::new(first, Some(dir.clone()));
        assert_eq!(tracker.bytes(&bin()), Some(10 * tags.len() as u64));
        let file = cache_file(&dir, &bin()).unwrap();
        for _ in 0..500 {
            if file.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(tracker);

        let later = fake();
        for tag in &tags[1..] {
            add_record(&later, tag, VERSION, 10);
            later.set_content(bin().join(format!("$I{tag}")), Vec::new());
        }
        add_record(&later, "NEW", VERSION, 1_000);
        let tracker = Tracker::new(later, Some(dir));
        assert_eq!(
            tracker.bytes(&bin()),
            Some(10 * (tags.len() as u64 - 1) + 1_000),
            "the one gone is forgotten, the new one read, the rest from the cache"
        );
        drop(tracker);
    }
}
