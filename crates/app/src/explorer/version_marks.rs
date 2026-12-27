// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What Git and Subversion say of the items shown, for the marks after their names (#271).
//!
//! - Read on a background thread once the listing is complete ([`arke_core::vcs`]), for the folder
//!   shown and the folders expanded in it, and again when one of them changes, when version control
//!   writes its records (a commit, a file added), and when the window is come back to: something
//!   deeper may have changed, which the folder's own watch doesn't tell.
//! - In a folder in no working copy, the folders that are one themselves have the mark of what is
//!   in them. When the folder changes, only those that did are read again. One without folders is
//!   looked at once and left alone.
//! - What takes long to read (a large project, or many) is shown as far as it is known.
//! - Records that can't be read for a moment (another program holds them) take nothing away: what
//!   was shown stays until the next read, for one of the reasons above.
//! - The next read waits as long as the last one took, so a huge repository keeps no more than
//!   half a processor busy while it is built in; and the thread that reads lets others go first.
//! - Only places on this PC's file system, and on a network only where thumbnails are read too.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use arke_core::fs::{Fs, WatchEvent};
use arke_core::vcs::{Compared, Scanner, Seen, Told, Unread, VcsStatus};
use arke_core::{Entry, EntryKind};
use gpui::{Context, Task};
use parking_lot::Mutex;

use super::{Explorer, spawn_thread};

/// Shortest time between two reads of the same folder while it keeps changing.
const REREAD_GAP: Duration = Duration::from_millis(500);
/// How often what is known already is shown while the rest is still being read.
const SHOW_GAP: Duration = Duration::from_millis(100);

/// The marks of the items shown, by row name.
pub(super) type Statuses = Arc<HashMap<Arc<str>, VcsStatus>>;

/// What was listed when the marks were read: the folder's version and that of what is expanded.
type Version = (u64, u64);

/// The folders outside of a working copy that were looked into, by row name: their date then, and
/// whether they are working copies.
type Looked = HashMap<Arc<str>, (SystemTime, bool)>;

/// What is known already while the marks are still being read.
#[derive(Default)]
struct Coming {
    /// The folder shown is in no working copy; these in it are one.
    own: Option<HashSet<Arc<str>>>,
    statuses: Vec<(Arc<str>, VcsStatus)>,
}

/// This tab's marks.
#[derive(Default)]
pub(crate) struct VersionMarks {
    /// The folder they are of.
    dir: Option<PathBuf>,
    /// The listing last read, or being read. `None`: something deeper than that may have changed,
    /// or nothing was read yet, so all is.
    version: Option<Version>,
    /// A read is running; set to end it.
    reading: Option<Arc<AtomicBool>>,
    /// Shows what the read has found so far.
    showing: Option<Task<()>>,
    /// Whether the folder shown is in a working copy, once that is known.
    inside: Option<bool>,
    /// The working copies in the folder shown whose marks are still being read.
    own: HashSet<Arc<str>>,
    looked: Arc<Looked>,
    /// Some of what is shown is in a working copy, or is one.
    any: bool,
    statuses: Statuses,
    /// Changes with `statuses` ([`Explorer::states_stamp`]).
    revision: u64,
    /// The next read waits for this.
    wait: Option<Task<()>>,
    /// When the last read ended, and how long it took; `None` once that is long enough ago for the
    /// next one.
    last: Option<(Instant, Duration)>,
    /// Version control's records of the folder shown, while it is in a working copy.
    records: Option<Records>,
    /// [`Self::records`] are of the folder shown, not of the one shown before.
    records_known: bool,
    /// The last read couldn't read some of the records.
    unread: bool,
    compared: Arc<Mutex<Compared>>,
}

/// The records' folder and its watch.
struct Records {
    folder: PathBuf,
    /// `None` when it couldn't be watched.
    watch: Option<Box<dyn Send>>,
    /// Hears of the changes.
    _heard: Task<()>,
}

impl Drop for Records {
    fn drop(&mut self) {
        // Closing a watch waits for its thread.
        if let Some(watch) = self.watch.take() {
            spawn_thread("version-marks-unwatch", move || drop(watch));
        }
    }
}

/// What a read found.
struct Found {
    statuses: HashMap<Arc<str>, VcsStatus>,
    /// The records of the folder shown; `None` when it is in no working copy.
    records: Result<Option<PathBuf>, Unread>,
    /// Some folder's records couldn't be read: it has the marks it had.
    unread: bool,
    looked: Looked,
    /// See [`VersionMarks::any`].
    any: bool,
    /// The watch of [`Self::records`], when it wasn't watched yet.
    watch: Option<Watched>,
    took: Duration,
}

/// A watch just set up.
struct Watched {
    /// `None` when that failed.
    watch: Option<Box<dyn Send>>,
    /// Told of each change.
    changed: flume::Receiver<()>,
}

/// One folder to read: the row its items are below (`None`: the folder shown), and its listing.
struct Listing {
    row: Option<Arc<str>>,
    dir: PathBuf,
    entries: Arc<Vec<Entry>>,
}

impl Listing {
    /// The row of the item `name`.
    fn row_of(&self, name: &Arc<str>) -> Arc<str> {
        match &self.row {
            Some(row) => arke_core::tree::join(Some(row), name),
            None => Arc::clone(name),
        }
    }
}

/// What was known before a read.
struct Before {
    statuses: Statuses,
    looked: Arc<Looked>,
    /// The records watched already.
    watched: Option<PathBuf>,
    /// Only the listing is known to have changed since.
    listing_only: bool,
}

impl Before {
    /// What is known of the folder `entry`, the row `row`.
    fn seen(&self, row: &str, entry: &Entry) -> Seen {
        match self.looked.get(row) {
            Some((modified, own)) if entry.modified == Some(*modified) => {
                match (own, self.listing_only) {
                    (false, _) => Seen::Plain,
                    (true, true) => Seen::Same,
                    (true, false) => Seen::New,
                }
            }
            _ => Seen::New,
        }
    }
}

impl VersionMarks {
    /// The marks, to look up while drawing rows.
    pub(super) fn snapshot(&self) -> Statuses {
        Arc::clone(&self.statuses)
    }

    /// Counts the changes of the marks.
    pub(super) const fn revision(&self) -> u64 {
        self.revision
    }

    /// The mark of the row `name`.
    pub(crate) fn of(&self, name: &str) -> Option<VcsStatus> {
        self.statuses.get(name).copied()
    }

    /// Whether the row `name` has a mark, or is about to have one.
    pub(super) fn marks(&self, name: &str) -> bool {
        self.statuses.contains_key(name) || self.own.contains(name)
    }

    /// Another folder is shown: nothing is known of it but the records, which may be the same.
    fn turn_to(&mut self, dir: PathBuf) {
        self.give_up();
        let mut fresh = Self::default();
        fresh.dir = Some(dir);
        fresh.revision = self.revision + 1;
        fresh.records = self.records.take();
        fresh.compared = Arc::clone(&self.compared);
        *self = fresh;
    }

    /// Ends a read that is running: its folder isn't shown any more.
    fn give_up(&mut self) {
        self.showing = None;
        if let Some(reading) = self.reading.take() {
            reading.store(true, Ordering::Relaxed);
        }
    }

    /// Whether version control's records of the folder shown are known.
    #[cfg(test)]
    pub(crate) fn in_working_copy(&self) -> bool {
        self.records.is_some()
    }

    /// Whether the last read couldn't read some of the records.
    #[cfg(test)]
    pub(crate) const fn unread(&self) -> bool {
        self.unread
    }

    /// Whether the folder shown is in a Git or Subversion working copy; `None` until it was
    /// looked at.
    pub(super) const fn is_working_copy(&self) -> Option<bool> {
        self.inside
    }

    /// Takes over what is known already. Whether anything changed.
    fn show(&mut self, coming: Coming) -> bool {
        let mut changed = false;
        if let Some(own) = coming.own {
            changed = self.inside != Some(false) || self.own != own;
            self.inside = Some(false);
            self.own = own;
        }
        let new = |(name, status): &(Arc<str>, VcsStatus)| self.of(name) != Some(*status);
        if coming.statuses.iter().any(new) {
            Arc::make_mut(&mut self.statuses).extend(coming.statuses);
            changed = true;
        }
        if changed {
            self.revision += 1;
        }
        changed
    }
}

impl Drop for VersionMarks {
    fn drop(&mut self) {
        self.give_up();
    }
}

/// Whether a change in the records' folder may change what is told of a file. Locks come and go
/// with every command, and what they are renamed to follows.
fn tells(event: &WatchEvent) -> bool {
    match event {
        WatchEvent::Changed(paths) => paths.iter().any(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    [
                        "index",
                        "HEAD",
                        "ORIG_HEAD",
                        "MERGE_HEAD",
                        "packed-refs",
                        "wc.db",
                    ]
                    .iter()
                    .any(|known| name.eq_ignore_ascii_case(known))
                })
        }),
        WatchEvent::Rescan | WatchEvent::Partial => true,
    }
}

/// Reads the marks of `listings`; the first is the folder shown. What is found goes to `coming`
/// as soon as it is.
fn read(
    fs: &dyn Fs,
    listings: &[Listing],
    before: &Before,
    compared: &Mutex<Compared>,
    given_up: &AtomicBool,
    coming: &Mutex<Coming>,
) -> Found {
    let started = Instant::now();
    let stale = || given_up.load(Ordering::Relaxed);
    let mut statuses = HashMap::new();
    let mut looked = Looked::new();
    let mut records = Ok(None);
    let mut unread = false;
    let mut any = false;
    let mut compared = compared.lock();
    let mut scanner = Scanner::new(fs, &mut compared, &stale);
    for listing in listings {
        let seen = |entry: &Entry| before.seen(&listing.row_of(&entry.name), entry);
        let mut tell = |told: Told<'_>| match told {
            Told::Own(names) if listing.row.is_none() => {
                coming.lock().own = Some(names.iter().cloned().collect());
            }
            Told::Own(_) => {}
            Told::Is(name, status) => {
                coming.lock().statuses.push((listing.row_of(name), status));
            }
        };
        let scan = match scanner.scan(&listing.dir, &listing.entries, &seen, &mut tell) {
            Ok(scan) => scan,
            Err(err) => {
                unread = true;
                if listing.row.is_none() {
                    records = Err(err);
                }
                let of_these = before
                    .statuses
                    .iter()
                    .filter(|(row, _)| arke_core::tree::parent(row) == listing.row.as_deref());
                statuses.extend(of_these.map(|(row, status)| (Arc::clone(row), *status)));
                continue;
            }
        };
        any |= scan.records.is_some() || !scan.own.is_empty();
        unread |= !scan.unread.is_empty();
        if scan.records.is_none() {
            let folders = listing.entries.iter();
            let dated = folders
                .filter(|entry| entry.kind == EntryKind::Dir)
                .filter_map(|entry| Some((listing.row_of(&entry.name), (entry.modified?, false))));
            looked.extend(dated);
            for name in &scan.own {
                if let Some((_, own)) = looked.get_mut(&listing.row_of(name)) {
                    *own = true;
                }
            }
        }
        for name in &scan.unread {
            looked.remove(&listing.row_of(name));
        }
        for name in scan.same.iter().chain(&scan.unread) {
            let row = listing.row_of(name);
            if let Some(status) = before.statuses.get(&row) {
                statuses.insert(row, *status);
            }
        }
        if listing.row.is_none() {
            records = Ok(scan.records);
        }
        let items = scan.items.into_iter();
        statuses.extend(items.map(|(name, status)| (listing.row_of(&name), status)));
    }
    drop(scanner);
    drop(compared);
    let watch = records
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .filter(|folder| before.watched.as_ref() != Some(*folder))
        .map(|folder| {
            let (changed_tx, changed_rx) = flume::bounded(1);
            let watch = fs.watch(
                folder,
                Box::new(move |event| {
                    if tells(&event) {
                        // One waiting to be heard says as much as ten.
                        let _ = changed_tx.try_send(());
                    }
                }),
            );
            if let Err(err) = &watch {
                log::info!("version control's records not watched: {err}");
            }
            Watched {
                watch: watch.ok(),
                changed: changed_rx,
            }
        });
    Found {
        statuses,
        records,
        unread,
        looked,
        any,
        watch,
        took: started.elapsed(),
    }
}

impl Explorer {
    /// Before each render: reads the marks when the folder is new or changed.
    pub(super) fn sync_version_marks(&mut self, cx: &mut Context<Self>) {
        let shown = self
            .model
            .as_ref()
            .filter(|_| self.display.status_marks && !self.off_disk());
        let Some(model) = shown else {
            if self.version_marks.dir.is_some() {
                self.version_marks = VersionMarks::default();
            }
            return;
        };
        if self.version_marks.dir.as_deref() != Some(model.path.as_path()) {
            self.version_marks.turn_to(model.path.clone());
        }
        let version = (model.version, self.tree_revision());
        let marks = &self.version_marks;
        if !model.complete || marks.reading.is_some() || marks.version == Some(version) {
            return;
        }
        // In no working copy the last time, nor any in it: only one made there changes that.
        if marks.version.is_some()
            && !marks.any
            && !marks.unread
            && !model
                .entries
                .iter()
                .any(|entry| entry.kind == EntryKind::Dir || &*entry.name == ".git")
        {
            self.version_marks.version = Some(version);
            return;
        }
        if !self.media.update(cx, |m, _| m.media_allowed(&model.path)) {
            return;
        }
        if let Some((ended, took)) = marks.last {
            let left = REREAD_GAP.max(took).saturating_sub(ended.elapsed());
            if !left.is_zero() {
                if marks.wait.is_none() {
                    self.version_marks.wait = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(left).await;
                        let _ = this.update(cx, |this, cx| {
                            this.version_marks.wait = None;
                            this.version_marks.last = None;
                            cx.notify();
                        });
                    }));
                }
                return;
            }
        }
        self.read_version_marks(version, cx);
    }

    /// Reads the marks of what is listed, `version`, on a thread of its own.
    fn read_version_marks(&mut self, version: Version, cx: &mut Context<Self>) {
        let Some(model) = &self.model else {
            return;
        };
        let shown = Listing {
            row: None,
            dir: model.path.clone(),
            entries: Arc::clone(&model.entries),
        };
        let expanded = self
            .expanded_listings()
            .filter(|(_, model)| model.complete)
            .map(|(row, model)| Listing {
                row: Some(Arc::clone(row)),
                dir: model.path.clone(),
                entries: Arc::clone(&model.entries),
            });
        let listings: Vec<Listing> = std::iter::once(shown).chain(expanded).collect();
        let marks = &mut self.version_marks;
        let given_up = Arc::new(AtomicBool::new(false));
        marks.reading = Some(Arc::clone(&given_up));
        let before = Before {
            statuses: Arc::clone(&marks.statuses),
            looked: Arc::clone(&marks.looked),
            watched: marks.records.as_ref().map(|records| records.folder.clone()),
            listing_only: marks.version.is_some(),
        };
        marks.version = Some(version);
        let compared = Arc::clone(&marks.compared);
        let fs = Arc::clone(&self.services.fs);
        let (tx, rx) = flume::bounded(1);
        let ended = Arc::clone(&given_up);
        let coming = Arc::new(Mutex::new(Coming::default()));
        let known = Arc::clone(&coming);
        marks.showing = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(SHOW_GAP).await;
                let shown = this.update(cx, |this, cx| {
                    if this.version_marks.show(std::mem::take(&mut *known.lock())) {
                        cx.notify();
                    }
                });
                if shown.is_err() {
                    break;
                }
            }
        }));
        spawn_thread("version-marks", move || {
            // Not in tests, which wait for the marks.
            #[cfg(not(test))]
            crate::platform::sys::lower_io_priority();
            let found = read(&*fs, &listings, &before, &compared, &given_up, &coming);
            let _ = tx.send(found);
        });
        cx.spawn(async move |this, cx| {
            let Ok(found) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                // Another folder is shown by now, or the marks were turned off.
                if !ended.load(Ordering::Relaxed) {
                    this.version_marks_read(found, cx);
                }
            });
        })
        .detach();
    }

    fn version_marks_read(&mut self, found: Found, cx: &mut Context<Self>) {
        let listed = self
            .model
            .as_ref()
            .map(|model| (model.version, self.tree_revision()));
        let marks = &mut self.version_marks;
        let was_working_copy = marks.is_working_copy();
        marks.reading = None;
        marks.showing = None;
        marks.last = Some((Instant::now(), found.took));
        marks.unread = found.unread;
        marks.any = found.any;
        marks.looked = Arc::new(found.looked);
        // One that has no mark after all may have another program's.
        let changed =
            !std::mem::take(&mut marks.own).is_empty() || *marks.statuses != found.statuses;
        if changed {
            marks.statuses = Arc::new(found.statuses);
            marks.revision += 1;
        }
        let known = found.records.is_ok();
        match (found.records, found.watch) {
            // What is known of the folder still holds; of another one it says nothing here.
            (Err(Unread), _) if marks.records_known => {}
            (Err(Unread) | Ok(None), _) => marks.records = None,
            (Ok(Some(folder)), Some(Watched { watch, changed })) => {
                let heard = cx.spawn(async move |this, cx| {
                    while changed.recv_async().await.is_ok() {
                        let read = this.update(cx, Self::reread_version_marks);
                        if read.is_err() {
                            break;
                        }
                    }
                });
                marks.records = Some(Records {
                    folder,
                    watch,
                    _heard: heard,
                });
            }
            (Ok(Some(_)), None) => {}
        }
        marks.inside = Some(marks.records.is_some());
        marks.records_known |= known;
        // The listing, or the records, may have changed again while reading.
        if changed || marks.is_working_copy() != was_working_copy || marks.version != listed {
            cx.notify();
        }
    }

    /// Something in a working copy may have changed that no listing tells: the marks are read
    /// again, if any of what is shown is in one, or that couldn't be told.
    pub(super) fn reread_version_marks(&mut self, cx: &mut Context<Self>) {
        if self.version_marks.any || self.version_marks.unread {
            self.version_marks.version = None;
            cx.notify();
        }
    }
}
