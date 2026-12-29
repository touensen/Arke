// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Cloud sync states of the current folder's items (syncing, not synced), for the badges after the
//! names.
//!
//! - Read on a background thread once the listing completes, and again when it changes (the sync
//!   client updates attributes as files finish, which the watcher reports), at most every
//!   [`RESCAN_GAP`]. Only the rows on screen and near it are asked about, the others as they are
//!   scrolled to ([`Explorer::cloud_rows_shown`]).
//! - Only local folders; network locations are skipped like thumbnails.
//! - Results are cached per folder, so going back shows the last states at once while rereading.
//! - Folders the Cloud Files API places inside a sync root are remembered as cloud folders even
//!   when the provider isn't listed in the sidebar, so their badges and cloud menu items show too.
//! - The first scan of a folder that finds it inside a sync root also tells the shell the pane
//!   shows it, as File Explorer does ([`crate::shell::Shell::folder_visit`]): some sync clients
//!   only add a folder's online-only items then (#319). The announcement lasts while the pane
//!   shows that folder ([`VisitRule`]; [`VisitGuard`] ends it when the pane goes away); F5 tells
//!   the shell of it again on the same announcement ([`crate::shell::Shell::folder_revisit`]).
//!   Folders outside a sync root cost nothing more: the scan reads whether it is one anyway.
//! - A hint from the shell that the folder's items changed (see `platform/src/windows/folder_visit.rs`) lists it
//!   again on a background thread, one listing at a time ([`Recheck`]), and reloads only when
//!   items came or went: placeholders may arrive without a watcher event.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use arke_core::Gen;
use arke_core::entry::{CloudSync, Entry, EntryKind, holds_placeholders};
use gpui::{Context, Task, Window};

use super::{AppEvent, Explorer, spawn_thread};
use crate::shell::WindowRef;
use crate::shell::{CloudScan, Shell};

/// Shortest time between two reads of the same folder while it keeps changing.
const RESCAN_GAP: Duration = Duration::from_millis(500);
/// How often the items found uploading are read again (#619). The sync client's last change
/// notice can come just before an item reads as synced, with nothing after it, so the arrows
/// would stay; reading only the uploading items, only while there are any, costs nothing
/// otherwise.
const PENDING_POLL: Duration = Duration::from_secs(3);
/// Folders whose last states are kept for going back.
const CACHED_FOLDERS: usize = 32;

/// The sync client's states of one folder's items, by name; an item without one is in sync.
pub(super) type States = Arc<HashMap<Arc<str>, CloudSync>>;

/// This tab's cloud states.
#[derive(Default)]
pub(crate) struct CloudStates {
    /// Folder the states belong to
    dir: Option<PathBuf>,
    /// Listing version last read (or being read)
    version: Option<u64>,
    inflight: bool,
    states: States,
    /// Last read finished at, for [`RESCAN_GAP`]
    last_scan: Option<Instant>,
    rescan: Option<Task<()>>,
    /// Folders found inside a sync root
    roots: HashSet<PathBuf>,
    /// Last states per folder, newest last
    cache: VecDeque<(PathBuf, States)>,
    /// The pane's window, for telling the shell what it shows.
    window: Option<WindowRef>,
    visit_rule: VisitRule,
    /// The shell's announcement of the current folder; dropping it ends the announcement.
    visit: Option<VisitGuard>,
    recheck: Recheck,
    /// Hints since the last recheck log line that found one running (merged into its follow-up)
    /// or the list not ready (waiting for it).
    hints_merged: u32,
    hints_waiting: u32,
    /// The last scan found the current folder inside a sync root.
    sync_root: bool,
    /// While a scan is about to start: the rows drawn meanwhile, to ask about.
    drawn: Option<Vec<Row>>,
    /// Rows asked about since the current folder last changed.
    asked: HashSet<Arc<str>>,
    /// What the scans of the current folder found, before items still uploading are added.
    scanned: States,
    reads: ProviderReads,
}

/// A row the Cloud Files API may be asked about.
struct Row {
    name: Arc<str>,
    /// Listed as a plain item ([`Entry::is_plain_item`]), not as a local placeholder.
    plain: bool,
}

/// The rows a scan asked about ([`AppEvent::CloudScan`]).
pub(crate) struct ScannedRows {
    asked: Vec<Arc<str>>,
    /// The folder was new or had changed.
    whole: bool,
}

/// The rows worth asking about among `drawn` of `entries` and up to `around` rows on either side.
fn rows_in(
    entries: &[Entry],
    drawn: &std::ops::Range<usize>,
    around: usize,
) -> impl Iterator<Item = Row> {
    let end = drawn.end.saturating_add(around).min(entries.len());
    let start = drawn.start.saturating_sub(around).min(end);
    entries
        .get(start..end)
        .unwrap_or_default()
        .iter()
        .filter(|e| e.wants_sync_check() || e.is_plain_item())
        .map(|e| Row {
            name: Arc::clone(&e.name),
            plain: e.is_plain_item(),
        })
}

/// `before` with what `scan` found of the rows it `asked` about.
fn with_scanned(before: &States, asked: &[Arc<str>], scan: CloudScan) -> States {
    let mut states = (**before).clone();
    for name in asked {
        states.remove(name);
    }
    let not_synced = scan.not_synced.into_iter();
    states.extend(not_synced.map(|name| (name, CloudSync::NotSynced)));
    let syncing = scan.syncing.into_iter();
    states.extend(syncing.map(|name| (name, CloudSync::Syncing)));
    Arc::new(states)
}

/// An item of the current folder and whether it is a folder.
type Item = (Arc<str>, bool);

/// The items of the current folder whose upload state was read (#619). A folder's own Cloud Files
/// state says in sync while a file inside still uploads, and a file the sync client hasn't taken
/// over (or lists as a plain file) has no state; File Explorer shows arrows for both, from
/// `System.StorageProviderState`, one property read per item. So only drawn items are read, on a
/// background thread, once per visit and again after every scan or recheck of the folder (an
/// upload starts or ends without the folder's own state changing); the ones found pending are
/// also read again while scrolled out of view.
#[derive(Default)]
struct ProviderReads {
    /// Read, or being read.
    asked: HashSet<Arc<str>>,
    /// Read as still uploading (the flag: a folder).
    pending: HashMap<Arc<str>, bool>,
    /// What was read of the others that their attributes don't tell: a folder that holds
    /// something online-only, an item left out of the sync.
    told: HashMap<Arc<str>, CloudSync>,
    /// A read is running; one at a time.
    inflight: bool,
    /// Asked for while one ran.
    queued: HashMap<Arc<str>, bool>,
    /// The next read of the items still uploading, while there are any.
    poll: Option<Task<()>>,
}

impl ProviderReads {
    /// Items among rows `range` of `entries` that were not asked for since the last scan: folders
    /// and files. Links, hidden and system items, and online-only items (which can't be
    /// uploading) are never read.
    fn unread(&self, entries: &[Entry], range: std::ops::Range<usize>) -> Vec<Item> {
        let end = range.end.min(entries.len());
        entries
            .get(range.start.min(end)..end)
            .unwrap_or_default()
            .iter()
            .filter(|e| {
                matches!(e.kind, EntryKind::Dir | EntryKind::File)
                    && !e.is_hidden()
                    && !e.is_system()
                    && !e.is_cloud_placeholder()
                    && !self.asked.contains(&e.name)
            })
            .map(|e| (Arc::clone(&e.name), e.kind == EntryKind::Dir))
            .collect()
    }

    /// The folder was scanned or rechecked: its drawn items are read again.
    fn rescan(&mut self) {
        self.asked.clear();
    }

    /// The read items still uploading, to read again.
    fn pending_items(&self) -> Vec<Item> {
        self.pending
            .iter()
            .map(|(n, folder)| (Arc::clone(n), *folder))
            .collect()
    }

    /// `items` are to be read (`again`: even if read before). Returns the ones to start reading
    /// now; while a read runs they wait for it.
    fn ask(&mut self, items: Vec<Item>, again: bool) -> Option<Vec<Item>> {
        let items: Vec<Item> = items
            .into_iter()
            .filter(|(n, _)| again || !self.asked.contains(n))
            .collect();
        self.asked.extend(items.iter().map(|(n, _)| Arc::clone(n)));
        if items.is_empty() {
            return None;
        }
        if self.inflight {
            self.queued.extend(items);
            return None;
        }
        self.inflight = true;
        Some(items)
    }

    /// A read of `checked` `found` these states. Returns what was asked for meanwhile, to read
    /// next.
    fn finished(&mut self, checked: &[Item], found: &[(Arc<str>, CloudSync)]) -> Option<Vec<Item>> {
        let found: HashMap<&Arc<str>, CloudSync> = found.iter().map(|(n, s)| (n, *s)).collect();
        for (name, folder) in checked {
            self.pending.remove(name);
            self.told.remove(name);
            match found.get(name) {
                Some(CloudSync::Syncing) => {
                    self.pending.insert(Arc::clone(name), *folder);
                }
                Some(state @ (CloudSync::OnlineOnly | CloudSync::Excluded)) => {
                    self.told.insert(Arc::clone(name), *state);
                }
                Some(CloudSync::NotSynced) | None => {}
            }
        }
        self.inflight = false;
        if self.queued.is_empty() {
            return None;
        }
        Some(self.queued.drain().collect())
    }
}

/// `scanned` states plus what was `read` of single items: the ones still uploading show as
/// syncing, the rest as they were read ([`ProviderReads::told`]).
fn with_read(scanned: &States, read: &ProviderReads) -> States {
    if read.pending.is_empty() && read.told.is_empty() {
        return Arc::clone(scanned);
    }
    let mut states = (**scanned).clone();
    let told = read.told.iter().map(|(n, sync)| (n, *sync));
    let pending = read.pending.keys().map(|n| (n, CloudSync::Syncing));
    states.extend(told.chain(pending).map(|(n, sync)| (Arc::clone(n), sync)));
    Arc::new(states)
}

/// What a listing of a cloud folder holds, for the log: how many items are online-only, local
/// placeholders, or plain (not taken over by the sync client).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CloudCounts {
    items: usize,
    online_only: usize,
    placeholders: usize,
    plain_files: usize,
    plain_folders: usize,
}

impl CloudCounts {
    /// Counts `entries` (links count as items only).
    fn of<'a>(entries: impl IntoIterator<Item = &'a Entry>) -> Self {
        /// `FILE_ATTRIBUTE_REPARSE_POINT`
        const REPARSE: u32 = 0x400;
        let mut counts = Self::default();
        for entry in entries {
            counts.items += 1;
            if matches!(entry.kind, EntryKind::Link { .. }) {
                continue;
            }
            if entry.is_cloud_placeholder() {
                counts.online_only += 1;
            } else if entry.attributes & REPARSE != 0 {
                counts.placeholders += 1;
            } else if entry.kind == EntryKind::Dir {
                counts.plain_folders += 1;
            } else {
                counts.plain_files += 1;
            }
        }
        counts
    }
}

impl std::fmt::Display for CloudCounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} items (online-only {}, local placeholders {}, plain files {}, plain folders {})",
            self.items, self.online_only, self.placeholders, self.plain_files, self.plain_folders
        )
    }
}

/// When the shell is told what a pane shows: from the first scan that finds the folder inside a
/// sync root until the pane shows another folder (or goes away, see [`VisitGuard`]). Refreshes and
/// later scans of the same folder change nothing.
#[derive(Default)]
struct VisitRule {
    /// The current folder's first scan hasn't come back yet.
    due: bool,
    /// The current folder is announced.
    active: bool,
}

impl VisitRule {
    /// The pane shows another folder. Returns whether the last one's announcement ends.
    const fn folder_changed(&mut self) -> bool {
        self.due = true;
        let ended = self.active;
        self.active = false;
        ended
    }

    /// A scan of the current folder came back. Returns whether to announce the folder now.
    const fn scanned(&mut self, sync_root: bool) -> bool {
        let announce = self.due && sync_root;
        self.due = false;
        if announce {
            self.active = true;
        }
        announce
    }
}

/// Ends the pane's announcement when dropped: when the pane shows another folder, or closes (with
/// its window, too).
struct VisitGuard {
    shell: Arc<dyn Shell>,
    slot: u64,
}

impl Drop for VisitGuard {
    fn drop(&mut self) {
        self.shell.folder_visit(self.slot, None);
    }
}

/// Listing the folder again after a hint that its items changed: one listing at a time, and
/// one more after it for hints that came meanwhile, however many. While the list isn't ready (a
/// listing or navigation is running) the request waits for it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Recheck {
    #[default]
    Idle,
    /// Asked while the list wasn't ready.
    Waiting,
    Running {
        /// Asked again meanwhile.
        again: bool,
    },
}

impl Recheck {
    /// A hint came. Returns whether to start a listing now.
    const fn ask(&mut self, ready: bool) -> bool {
        match *self {
            Self::Idle | Self::Waiting if ready => {
                *self = Self::Running { again: false };
                true
            }
            Self::Idle | Self::Waiting => {
                *self = Self::Waiting;
                false
            }
            Self::Running { .. } => {
                *self = Self::Running { again: true };
                false
            }
        }
    }

    /// The list may have become ready (before each render). Returns whether to start a listing.
    const fn ready(&mut self, ready: bool) -> bool {
        if ready && matches!(self, Self::Waiting) {
            *self = Self::Running { again: false };
            return true;
        }
        false
    }

    /// The running listing found items came or went, but the list can't take that from it (it
    /// changed meanwhile, or a listing is running): one more after it, against the list as it is
    /// then, so the change isn't lost.
    const fn rerun(&mut self) {
        if let Self::Running { .. } = *self {
            *self = Self::Running { again: true };
        }
    }

    /// The listing finished. Returns whether to start another one now.
    const fn finished(&mut self, ready: bool) -> bool {
        match *self {
            Self::Running { again: true } if ready => {
                *self = Self::Running { again: false };
                true
            }
            Self::Running { again: true } => {
                *self = Self::Waiting;
                false
            }
            Self::Running { again: false } => {
                *self = Self::Idle;
                false
            }
            Self::Idle | Self::Waiting => false,
        }
    }
}

impl CloudStates {
    /// The sync client's state for an item of the current folder.
    #[cfg(test)]
    pub(crate) fn sync_of(&self, name: &str) -> Option<CloudSync> {
        self.states.get(name).copied()
    }

    /// States of the current folder's items, to look up while drawing rows.
    pub(crate) fn snapshot(&self) -> States {
        Arc::clone(&self.states)
    }

    /// Whether `path` is inside a folder found to be in a sync root.
    pub(crate) fn detected(&self, path: &Path) -> bool {
        // Up from the path, so it costs the same however many are known.
        !self.roots.is_empty() && path.ancestors().any(|dir| self.roots.contains(dir))
    }

    fn remember(&mut self, dir: &Path, states: &States) {
        self.cache.retain(|(d, _)| d != dir);
        self.cache
            .push_back((dir.to_path_buf(), Arc::clone(states)));
        while self.cache.len() > CACHED_FOLDERS {
            self.cache.pop_front();
        }
    }

    fn note_root(&mut self, dir: &Path) {
        if !self.detected(dir) {
            self.roots.insert(dir.to_path_buf());
        }
    }
}

impl Explorer {
    /// Before each render: read the current folder's sync states when it is new or changed.
    pub(super) fn sync_cloud_states(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(model) = self.model.as_ref() else {
            return;
        };
        // Compared in place: the usual frame (same folder, states read) copies no path.
        if self.cloud.dir.as_deref() != Some(model.path.as_path()) {
            if self.cloud.visit_rule.folder_changed() {
                // Dropping it ends the announcement of the folder left.
                self.cloud.visit = None;
            }
            self.cloud.window = Self::owner_from(window);
            self.cloud.recheck = Recheck::default();
            self.cloud.hints_merged = 0;
            self.cloud.hints_waiting = 0;
            // Another folder: show its last known states while rereading.
            self.cloud.states = self
                .cloud
                .cache
                .iter()
                .find(|(d, _)| *d == model.path)
                .map_or_default(|(_, s)| Arc::clone(s));
            self.cloud.scanned = Arc::clone(&self.cloud.states);
            self.cloud.reads = ProviderReads::default();
            self.cloud.dir = Some(model.path.clone());
            self.cloud.version = None;
            self.cloud.sync_root = false;
            self.cloud.drawn = None;
            self.cloud.asked.clear();
            self.cloud.inflight = false;
            self.cloud.last_scan = None;
            self.cloud.rescan = None;
        }
        let ready = model.complete && self.pending.is_none();
        if self.cloud.recheck.ready(ready) {
            self.start_recheck();
        }
        if !model.complete || self.cloud.inflight || self.cloud.version == Some(model.version) {
            return;
        }
        if !self.media.update(cx, |m, _| m.media_allowed(&model.path)) {
            return;
        }
        if let Some(last) = self.cloud.last_scan
            && last.elapsed() < RESCAN_GAP
        {
            if self.cloud.rescan.is_none() {
                let wait = RESCAN_GAP.saturating_sub(last.elapsed());
                self.cloud.rescan = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = this.update(cx, |this, cx| {
                        this.cloud.rescan = None;
                        cx.notify();
                    });
                }));
            }
            return;
        }
        self.cloud.version = Some(model.version);
        self.cloud.inflight = true;
        // It starts once this frame is drawn, which tells the rows to ask about.
        self.cloud.drawn = Some(Vec::new());
        let this = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = this.update(cx, |this, _| {
                if let Some(rows) = this.cloud.drawn.take() {
                    this.scan_cloud_rows(rows, true);
                }
            });
        });
    }

    /// Asks the Cloud Files API about `rows` of the folder shown on a background thread; `whole`
    /// when the folder is new or changed, so that what was asked of other rows is out of date.
    fn scan_cloud_rows(&self, rows: Vec<Row>, whole: bool) {
        let (Some(model), Some(version)) = (self.model.as_ref(), self.cloud.version) else {
            return;
        };
        let (path, entries) = (model.path.clone(), Arc::clone(&model.entries));
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        // The folder's first scan of this visit: what it holds goes in the log (#319).
        let first = self.cloud.visit_rule.due;
        spawn_thread("cloud-scan", move || {
            let asked = rows.iter().map(|row| Arc::clone(&row.name)).collect();
            let (plain, placeholders): (Vec<Row>, Vec<Row>) =
                rows.into_iter().partition(|row| row.plain);
            let names = |rows: Vec<Row>| rows.into_iter().map(|row| row.name).collect::<Vec<_>>();
            let mut scan = shell.cloud_scan(&path, &names(placeholders));
            if scan.sync_root {
                // What the attributes call not synced, checked with the items themselves: a
                // placeholder can list as a plain item (#319).
                if !plain.is_empty() && holds_placeholders(&entries) {
                    let (not_synced, syncing) = shell.cloud_verify(&path, names(plain));
                    scan.not_synced = not_synced;
                    scan.syncing.extend(syncing);
                }
                if first {
                    let counts = CloudCounts::of(entries.iter());
                    log::info!("cloud folder {} listed: {counts}", path.display());
                }
            }
            let _ = tx.send(AppEvent::CloudScan {
                dir: path,
                version,
                rows: ScannedRows { asked, whole },
                scan,
            });
        });
    }

    pub(super) fn handle_cloud_scan(
        &mut self,
        dir: PathBuf,
        version: u64,
        rows: ScannedRows,
        scan: CloudScan,
        cx: &mut Context<Self>,
    ) {
        let sync_root = scan.sync_root;
        if sync_root {
            self.cloud.note_root(&dir);
        }
        if self.cloud.dir.as_deref() != Some(dir.as_path()) || self.cloud.version != Some(version) {
            return;
        }
        // What was asked about other rows stays until they are asked about again.
        self.cloud.scanned = if sync_root {
            with_scanned(&self.cloud.scanned, &rows.asked, scan)
        } else {
            States::default()
        };
        self.cloud.sync_root = sync_root;
        self.cloud.inflight = false;
        if rows.whole {
            self.cloud.asked.clear();
            // The drawn items are read again: an upload may have started or ended.
            self.cloud.reads.rescan();
            self.cloud.last_scan = Some(Instant::now());
        }
        self.cloud.asked.extend(rows.asked);
        // What was read of single items stays until a later read says otherwise.
        let states = with_read(&self.cloud.scanned, &self.cloud.reads);
        self.cloud.remember(&dir, &states);
        if self.cloud.visit_rule.scanned(sync_root) {
            self.announce_visit(dir, cx);
        }
        if self.cloud.states != states {
            self.cloud.states = states;
        }
        // Repaint either way: the listing may have changed again while reading, or other rows may
        // be drawn now.
        cx.notify();
        if rows.whole {
            self.reread_pending_items();
        }
    }

    /// The rows `range` of `entries` are drawn. The Cloud Files API is asked about those not asked
    /// about since the folder last changed, and about a screen of rows either side with them, so
    /// that they have their state when they are scrolled to: a folder of any size costs what is
    /// looked at. Only inside a sync root, on a background thread; nothing here waits for it.
    pub(super) fn cloud_rows_shown(
        &mut self,
        entries: &[Entry],
        range: std::ops::Range<usize>,
        cx: &mut Context<Self>,
    ) {
        let screen = range.len();
        if let Some(drawn) = &mut self.cloud.drawn {
            drawn.extend(rows_in(entries, &range, screen));
            return;
        }
        if !self.cloud.sync_root || self.cloud.inflight {
            return;
        }
        let asked = |row: &Row| self.cloud.asked.contains(&row.name);
        // Half a screen before they come into view.
        if rows_in(entries, &range, screen / 2).all(|row| asked(&row)) {
            return;
        }
        let rows: Vec<Row> = rows_in(entries, &range, screen)
            .filter(|row| !asked(row))
            .collect();
        self.cloud.inflight = true;
        let this = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = this.update(cx, |this, _| this.scan_cloud_rows(rows, false));
        });
    }

    /// The rows `range` of `entries` are drawn: folders among them, and files found not synced,
    /// whose upload state wasn't read yet are read on a background thread, only inside a sync
    /// root (#619). Nothing is read for rows scrolled past or outside one, and nothing here waits
    /// for the read.
    pub(super) fn cloud_items_shown(
        &mut self,
        entries: &[Entry],
        range: std::ops::Range<usize>,
        cx: &mut Context<Self>,
    ) {
        self.cloud_rows_shown(entries, range.clone(), cx);
        if !self.current_path().is_some_and(|dir| self.in_cloud(dir)) {
            return;
        }
        let unread = self.cloud.reads.unread(entries, range);
        if unread.is_empty() {
            return;
        }
        // Not while drawing: the result comes back as an event anyway.
        let this = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = this.update(cx, |this, _| this.read_cloud_items(unread, false));
        });
    }

    /// Reads the items found uploading again, when the folder was scanned or rechecked.
    fn reread_pending_items(&mut self) {
        let pending = self.cloud.reads.pending_items();
        if !pending.is_empty() {
            self.read_cloud_items(pending, true);
        }
    }

    /// Stats `names` (items of the current folder) on a background thread; those whose cloud
    /// attributes differ from the list's go in as a delta, so their mark follows. A few items at a
    /// time (the ones that just finished moving), and nothing changes in the list for the rest.
    fn refresh_cloud_items(&self, names: Vec<Arc<str>>) {
        let (Some(model), Some(dir)) = (self.model.as_ref(), self.cloud.dir.clone()) else {
            return;
        };
        let (generation, entries) = (model.generation, Arc::clone(&model.entries));
        let (fs, show_hidden, tx) = (
            Arc::clone(&self.services.fs),
            self.display.show_hidden,
            self.events_tx.clone(),
        );
        spawn_thread("cloud-stat-again", move || {
            let now: Vec<Entry> = names
                .iter()
                .filter_map(|name| fs.stat(&dir.join(&**name)).ok())
                .collect();
            let upserts = changed_cloud_attributes(&entries, &now, show_hidden);
            if !upserts.is_empty() {
                let delta = arke_core::Delta {
                    upserts,
                    removed: Vec::new(),
                };
                let _ = tx.send(AppEvent::Io(arke_core::IoEvent::Delta {
                    generation,
                    delta,
                }));
            }
        });
    }

    /// Items were pinned or freed by a command (`paths`): those in the folder shown are read
    /// again, so their mark follows. The sync client sets the pin state in the item's attributes,
    /// and the watcher does not always hear of it.
    pub(super) fn cloud_pinned(&self, paths: &[PathBuf]) {
        let Some(dir) = self.cloud.dir.as_deref().filter(|dir| self.in_cloud(dir)) else {
            return;
        };
        let names = names_in(dir, paths);
        if !names.is_empty() {
            self.refresh_cloud_items(names);
        }
    }

    /// Starts reading the upload state of `items` (of the current folder) unless a read is
    /// running, in which case they follow it.
    fn read_cloud_items(&mut self, items: Vec<Item>, again: bool) {
        let Some(dir) = self.cloud.dir.clone() else {
            return;
        };
        let Some(items) = self.cloud.reads.ask(items, again) else {
            return;
        };
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("cloud-items", move || {
            let found = shell.cloud_item_states(&dir, &items);
            log::debug!(
                "cloud items of {}: read {}, found {found:?}",
                dir.display(),
                items.len()
            );
            let _ = tx.send(AppEvent::CloudItems {
                dir,
                checked: items,
                found,
            });
        });
    }

    pub(super) fn handle_cloud_items(
        &mut self,
        dir: &Path,
        checked: &[Item],
        found: &[(Arc<str>, CloudSync)],
        cx: &mut Context<Self>,
    ) {
        // Another folder since: its reads started over.
        if self.cloud.dir.as_deref() != Some(dir) {
            return;
        }
        let was_pending: Vec<Arc<str>> = checked
            .iter()
            .filter(|(name, _)| self.cloud.reads.pending.contains_key(name))
            .map(|(name, _)| Arc::clone(name))
            .collect();
        let next = self.cloud.reads.finished(checked, found);
        // An item that was moving and no longer is (a download from "Always keep on this device"
        // done): its attributes changed as it finished, perhaps without a watcher event, and the
        // list still has the old ones.
        let done: Vec<Arc<str>> = was_pending
            .into_iter()
            .filter(|name| !self.cloud.reads.pending.contains_key(name))
            .collect();
        if !done.is_empty() {
            self.refresh_cloud_items(done);
        }
        let states = with_read(&self.cloud.scanned, &self.cloud.reads);
        if self.cloud.states != states {
            self.cloud.states = states;
            cx.notify();
        }
        if let Some(next) = next {
            // Asked for meanwhile: already marked asked, so start it directly.
            self.read_cloud_items(next, true);
        }
        if self.cloud.reads.pending.is_empty() {
            self.cloud.reads.poll = None;
        } else if self.cloud.reads.poll.is_none() {
            self.cloud.reads.poll = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(PENDING_POLL).await;
                let _ = this.update(cx, |this, _| {
                    this.cloud.reads.poll = None;
                    this.reread_pending_items();
                });
            }));
        }
    }
}

impl Explorer {
    /// Tells the shell this pane shows `dir`, a folder inside a sync root.
    fn announce_visit(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let slot = cx.entity_id().as_u64();
        // Any earlier announcement of this pane ends first.
        self.cloud.visit = None;
        let (hint_tx, hint_dir) = (self.events_tx.clone(), dir.clone());
        let (select_tx, select_dir) = (self.events_tx.clone(), dir.clone());
        self.services.shell.folder_visit(
            slot,
            Some(crate::shell::FolderVisit {
                window: self.cloud.window,
                dir,
                changed: Box::new(move || {
                    let _ = hint_tx.send(AppEvent::CloudFolderHint(hint_dir.clone()));
                }),
                select: Box::new(move |names| {
                    let _ = select_tx.send(AppEvent::ShellSelected {
                        dir: select_dir.clone(),
                        names,
                    });
                }),
            }),
        );
        self.cloud.visit = Some(VisitGuard {
            shell: Arc::clone(&self.services.shell),
            slot,
        });
    }

    /// F5: the folder this pane announces is announced again, on the same announcement, so a sync
    /// client that fills a folder when a shell window navigates to it hears of it again.
    pub(super) fn revisit_cloud_folder(&self) {
        if let Some(visit) = &self.cloud.visit
            && self.cloud.dir.as_deref() == self.current_path()
        {
            visit.shell.folder_revisit(visit.slot);
        }
    }

    /// Whether the folder `dir` is shown and fully listed, with no navigation running.
    fn list_ready(&self, dir: &Path) -> bool {
        self.pending.is_none()
            && self
                .model
                .as_ref()
                .is_some_and(|m| m.complete && m.path == dir)
    }

    /// The shell hints that the items of `dir` changed (a sync client may have added placeholders
    /// without a watcher event): list it again, unless one is running already.
    pub(super) fn cloud_folder_hint(&mut self, dir: &Path) {
        if self.current_path() != Some(dir) {
            return;
        }
        let ready = self.list_ready(dir);
        if self.cloud.recheck.ask(ready) {
            self.start_recheck();
        } else if self.cloud.recheck == Recheck::Waiting {
            self.cloud.hints_waiting += 1;
        } else {
            self.cloud.hints_merged += 1;
        }
    }

    /// Lists the current folder again on a background thread and compares it with the list.
    fn start_recheck(&self) {
        let Some(model) = self.model.as_ref() else {
            return;
        };
        let (generation, version) = (model.generation, model.version);
        let entries = Arc::clone(&model.entries);
        let fs = Arc::clone(&self.services.fs);
        let (dir, show_hidden, tx) = (
            model.path.clone(),
            self.display.show_hidden,
            self.events_tx.clone(),
        );
        spawn_thread("cloud-recheck", move || {
            let listed: Option<Vec<io::Result<Entry>>> =
                fs.read_dir(&dir).ok().map(Iterator::collect);
            let counts = listed.as_ref().map_or_default(|listed| {
                CloudCounts::of(
                    listed
                        .iter()
                        .flatten()
                        .filter(|e| !e.concealed(show_hidden)),
                )
            });
            // Items already shown whose pinned or online-only attributes changed: the watcher
            // doesn't always say (the sync client sets them through the cloud driver), and nothing
            // else does, so the mark would stay as it was (a file set to "Always keep on this
            // device" kept its old one). Their new entries go in as a delta, with no relisting.
            let updated = listed
                .as_ref()
                .map_or_default(|listed| cloud_attribute_changes(&entries, listed, show_hidden));
            let changed = listed.is_some_and(|listed| items_changed(&entries, listed, show_hidden));
            if !changed && !updated.is_empty() {
                let delta = arke_core::Delta {
                    upserts: updated,
                    removed: Vec::new(),
                };
                let _ = tx.send(AppEvent::Io(arke_core::IoEvent::Delta {
                    generation,
                    delta,
                }));
            }
            let _ = tx.send(AppEvent::CloudRechecked {
                dir,
                generation,
                version,
                changed,
                counts,
            });
        });
    }

    /// A recheck finished: reload when items came or went, and run the next one if hints came
    /// meanwhile. One log line says what it found and did.
    pub(super) fn cloud_rechecked(
        &mut self,
        dir: &Path,
        recheck: Rechecked,
        cx: &mut Context<Self>,
    ) {
        // Another folder since: its own state started over.
        if self.current_path() != Some(dir) {
            return;
        }
        let current = self
            .model
            .as_ref()
            .is_some_and(|m| m.generation == recheck.generation && m.version == recheck.version);
        let list = ListState::of(current, self.pending.is_none());
        let action = recheck_action(recheck.changed, list);
        log::info!(
            "cloud recheck of {}: on disk {}; changed {}, list moved {}: {action:?}; hints merged {}, waiting {}",
            dir.display(),
            recheck.counts,
            recheck.changed,
            !current,
            std::mem::take(&mut self.cloud.hints_merged),
            std::mem::take(&mut self.cloud.hints_waiting),
        );
        match action {
            RecheckAction::Reload => self.reload(cx),
            // Compared with a list that has changed since (a watcher delta, a re-sort) or is
            // being listed again: dropping the result would lose the hint that asked for it.
            RecheckAction::RunAgain => self.cloud.recheck.rerun(),
            RecheckAction::Nothing => {}
        }
        let ready = self.list_ready(dir);
        if self.cloud.recheck.finished(ready) {
            self.start_recheck();
        }
        // The hint may be an upload ending: the items marked uploading are read again. Not every
        // drawn item: each read asks the sync client, and one that answers with another hint kept
        // Arke and itself busy every few seconds, slowing the programs opening files there
        // (#1059). Items that came or went reload the folder, whose scan reads them all.
        self.reread_pending_items();
        cx.notify();
    }
}

/// What a finished recheck found ([`AppEvent::CloudRechecked`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Rechecked {
    /// The list it compared with.
    pub(crate) generation: Gen,
    pub(crate) version: u64,
    /// Items came or went.
    pub(crate) changed: bool,
    /// What the folder holds now.
    pub(crate) counts: CloudCounts,
}

/// What a finished recheck leads to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecheckAction {
    /// Nothing came or went.
    Nothing,
    /// Items came or went and the list is the one compared with: list the folder again.
    Reload,
    /// Items came or went, but the list changed meanwhile or is being listed: compare again.
    RunAgain,
}

/// The list a finished recheck compared with, as it is when the result arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListState {
    /// Still the one compared with, and no listing or navigation is running.
    Same,
    /// It changed since (a watcher delta, a re-sort), or the folder is being listed again.
    Moved,
}

impl ListState {
    const fn of(current: bool, idle: bool) -> Self {
        if current && idle {
            Self::Same
        } else {
            Self::Moved
        }
    }
}

/// See [`RecheckAction`].
const fn recheck_action(changed: bool, list: ListState) -> RecheckAction {
    match (changed, list) {
        (false, _) => RecheckAction::Nothing,
        (true, ListState::Same) => RecheckAction::Reload,
        (true, ListState::Moved) => RecheckAction::RunAgain,
    }
}

/// Whether listing a folder again found items come or go compared with `shown` (names and kinds;
/// changes to items already shown come through the watcher). `false` when the listing failed part
/// way: nothing to act on.
fn items_changed(
    shown: &[Entry],
    listed: impl IntoIterator<Item = io::Result<Entry>>,
    show_hidden: bool,
) -> bool {
    let known: HashMap<&str, &EntryKind> = shown.iter().map(|e| (&*e.name, &e.kind)).collect();
    let mut seen = 0;
    let mut changed = false;
    for entry in listed {
        // A listing that fails part way says nothing, even about what it found before failing.
        let Ok(entry) = entry else {
            return false;
        };
        if entry.concealed(show_hidden) {
            continue;
        }
        changed |= known
            .get(&*entry.name)
            .is_none_or(|kind| **kind != entry.kind);
        seen += 1;
    }
    changed || seen != known.len()
}

/// The names of the items of `paths` that are right in `dir`.
fn names_in(dir: &Path, paths: &[PathBuf]) -> Vec<Arc<str>> {
    paths
        .iter()
        .filter(|p| {
            p.parent()
                .is_some_and(|parent| arke_core::path::same(parent, dir))
        })
        .filter_map(|p| p.file_name())
        .map(|name| Arc::from(name.to_string_lossy().as_ref()))
        .collect()
}

/// The entries of `now` (items read again) whose cloud attributes ([`Entry::cloud_attributes`])
/// differ from those of the same item in `shown`, hidden ones left out unless hidden items are
/// shown.
fn changed_cloud_attributes<'a>(
    shown: &[Entry],
    now: impl IntoIterator<Item = &'a Entry>,
    show_hidden: bool,
) -> Vec<Entry> {
    let known: HashMap<&str, &Entry> = shown.iter().map(|e| (&*e.name, e)).collect();
    now.into_iter()
        .filter(|now| !now.concealed(show_hidden))
        .filter(|now| {
            known.get(&*now.name).is_some_and(|old| {
                old.kind == now.kind && old.cloud_attributes() != now.cloud_attributes()
            })
        })
        .cloned()
        .collect()
}

/// The entries of `listed` for items in `shown` whose cloud attributes ([`Entry::cloud_attributes`])
/// differ from the shown ones: pinned, freed or downloaded since the list was made. Items that
/// came, went or changed kind are [`items_changed`]'s. Empty when the listing failed part way.
fn cloud_attribute_changes(
    shown: &[Entry],
    listed: &[io::Result<Entry>],
    show_hidden: bool,
) -> Vec<Entry> {
    if listed.iter().any(Result::is_err) {
        return Vec::new();
    }
    changed_cloud_attributes(shown, listed.iter().flatten(), show_hidden)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// After a pin command only the items of the folder shown are read again, and only those
    /// whose pinned, freed or online-only bits changed come back.
    #[test]
    fn a_pin_refreshes_the_items_whose_cloud_bits_changed() {
        const PINNED: u32 = 0x8_0000;
        const UNPINNED: u32 = 0x10_0000;
        let dir = Path::new("top");
        let paths = [
            dir.join("a.txt"),
            dir.join("b.txt"),
            dir.join("sub").join("c.txt"),
            Path::new("elsewhere").join("d.txt"),
        ];
        let names = names_in(dir, &paths);
        assert_eq!(names, [Arc::from("a.txt"), Arc::from("b.txt")]);
        let shown = [file("a.txt", UNPINNED), file("b.txt", PINNED)];
        // `a` was pinned (bits differ); `b` is as shown; an item the list doesn't have is ignored.
        let now = [
            file("a.txt", PINNED),
            file("b.txt", PINNED),
            file("new.txt", PINNED),
        ];
        let changed = changed_cloud_attributes(&shown, &now, false);
        let names: Vec<&str> = changed.iter().map(|e| &*e.name).collect();
        assert_eq!(names, ["a.txt"]);
        // Freed up again: the unpinned bit differs from the pinned one shown.
        let freed = [file("b.txt", UNPINNED)];
        assert_eq!(changed_cloud_attributes(&shown, &freed, false).len(), 1);
        // A bit that is no cloud state (hidden) alone changes nothing.
        let hidden = [file("b.txt", PINNED | HIDDEN)];
        assert!(changed_cloud_attributes(&shown, &hidden, true).is_empty());
    }

    /// A change the list can take reloads; one it can't runs again.
    #[test]
    fn a_recheck_reloads_or_runs_again() {
        use RecheckAction as A;
        let (same, moved) = (ListState::Same, ListState::Moved);
        assert_eq!(recheck_action(false, same), A::Nothing);
        assert_eq!(recheck_action(false, moved), A::Nothing);
        assert_eq!(recheck_action(true, same), A::Reload);
        assert_eq!(recheck_action(true, moved), A::RunAgain);
        // The list moved, or a listing is running: either way it can't take the change.
        assert_eq!(ListState::of(true, true), same);
        assert_eq!(ListState::of(false, true), moved, "list moved");
        assert_eq!(ListState::of(true, false), moved, "listing");
        assert_eq!(ListState::of(false, false), moved);
    }

    /// The log's counts: online-only, local placeholders, plain files and folders.
    #[test]
    fn cloud_counts_tell_placeholders_from_plain_items() {
        const REPARSE: u32 = 0x400;
        const RECALL: u32 = 0x40_0000;
        let entries = [
            Entry::new("online.docx", EntryKind::File, 1, None, REPARSE | RECALL),
            Entry::new("local.docx", EntryKind::File, 1, None, REPARSE),
            Entry::new("Synced", EntryKind::Dir, 0, None, REPARSE),
            Entry::new("plain.txt", EntryKind::File, 1, None, 0),
            Entry::new("Plain", EntryKind::Dir, 0, None, 0),
            Entry::new("Other", EntryKind::Dir, 0, None, 0),
        ];
        let counts = CloudCounts::of(entries.iter());
        assert_eq!(
            counts.to_string(),
            "6 items (online-only 1, local placeholders 2, plain files 1, plain folders 2)"
        );
        assert_eq!(CloudCounts::of([].iter()), CloudCounts::default());
    }

    /// Announced from the first scan that finds a sync root until the pane shows another folder;
    /// later scans (the list changed, F5) don't announce again, coming back does.
    #[test]
    fn a_folder_is_announced_while_the_pane_shows_it() {
        let mut rule = VisitRule::default();
        assert!(!rule.folder_changed(), "nothing announced yet");
        assert!(rule.scanned(true));
        assert!(!rule.scanned(true), "a rescan of the same folder");
        assert!(rule.folder_changed(), "leaving ends it");
        assert!(!rule.scanned(false), "a folder outside sync roots");
        assert!(
            !rule.scanned(true),
            "only the first scan of a folder counts"
        );
        assert!(!rule.folder_changed(), "nothing to end");
        assert!(rule.scanned(true), "coming back announces again");
    }

    /// One listing at a time; hints meanwhile make exactly one more; hints while the list isn't
    /// ready wait for it.
    #[test]
    fn rechecks_run_one_at_a_time() {
        let mut r = Recheck::default();
        assert!(r.ask(true));
        assert!(!r.ask(true));
        assert!(!r.ask(true));
        assert!(r.finished(true), "one more for the hints meanwhile");
        assert!(!r.finished(true));
        assert_eq!(r, Recheck::Idle);

        assert!(!r.ask(false), "the list isn't ready");
        assert!(!r.ready(false));
        assert!(r.ready(true));
        assert!(!r.ready(true), "started once");
        assert!(!r.ask(true));
        assert!(!r.finished(false), "asked again, but a reload is running");
        assert_eq!(r, Recheck::Waiting);
        assert!(r.ready(true));
        assert!(!r.finished(true));
        assert!(!r.ready(true));
        assert_eq!(r, Recheck::Idle);
    }

    /// A listing that found a change the list couldn't take (it moved meanwhile) runs once more,
    /// also when no hint came meanwhile; with hints meanwhile, still only once more.
    #[test]
    fn a_change_found_against_a_moved_list_runs_again() {
        let mut r = Recheck::default();
        assert!(r.ask(true));
        r.rerun();
        assert!(r.finished(true), "once more");
        assert!(!r.finished(true));
        assert_eq!(r, Recheck::Idle);

        assert!(r.ask(true));
        assert!(!r.ask(true));
        r.rerun();
        assert!(r.finished(true), "once more for both");
        assert!(!r.finished(true));

        assert!(r.ask(true));
        r.rerun();
        assert!(!r.finished(false), "a reload is running");
        assert_eq!(r, Recheck::Waiting);
        assert!(r.ready(true));

        let mut idle = Recheck::default();
        idle.rerun();
        assert_eq!(idle, Recheck::Idle, "nothing running, nothing to repeat");
    }

    const HIDDEN: u32 = 0x2;
    /// `FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`: online-only.
    const ONLINE_ONLY: u32 = 0x400 | 0x40_0000;

    fn file(name: &str, attributes: u32) -> Entry {
        Entry::new(name, EntryKind::File, 1, None, attributes)
    }

    fn folder(name: &str) -> Entry {
        Entry::new(name, EntryKind::Dir, 0, None, 0)
    }

    fn items(list: &[(&str, bool)]) -> Vec<Item> {
        list.iter().map(|(n, f)| (Arc::from(*n), *f)).collect()
    }

    fn uploading(list: &[&str]) -> Vec<(Arc<str>, CloudSync)> {
        list.iter()
            .map(|n| (Arc::from(*n), CloudSync::Syncing))
            .collect()
    }

    fn scanned(list: &[(&str, CloudSync)]) -> States {
        Arc::new(list.iter().map(|(n, s)| (Arc::from(*n), *s)).collect())
    }

    /// The Cloud Files API is asked about the rows drawn and as many either side as said, with
    /// what each lists as; never about online-only and system items or links.
    #[test]
    fn rows_near_the_drawn_ones_are_asked_about() {
        const REPARSE: u32 = 0x400;
        let entries = [
            file("a", REPARSE),
            file("b", 0),
            file("online", ONLINE_ONLY),
            file("system", 0x6),
            Entry::new("link", EntryKind::Link { is_dir: false }, 0, None, 0),
            folder("c"),
            file("d", REPARSE),
        ];
        let asked = |drawn: std::ops::Range<usize>, around: usize| -> Vec<(String, bool)> {
            rows_in(&entries, &drawn, around)
                .map(|row| (row.name.to_string(), row.plain))
                .collect()
        };
        let row = |name: &str, plain: bool| (name.to_owned(), plain);
        assert_eq!(asked(1..2, 0), [row("b", true)]);
        assert_eq!(asked(1..2, 1), [row("a", false), row("b", true)]);
        assert_eq!(asked(2..5, 0), []);
        assert_eq!(asked(4..99, 1), [row("c", true), row("d", false)]);
        assert_eq!(asked(50..60, 2), []);
    }

    /// Asking about some rows leaves what is known of the others, and replaces what was known of
    /// those.
    #[test]
    fn a_scan_of_some_rows_keeps_the_others() {
        let before = scanned(&[
            ("busy", CloudSync::Syncing),
            ("done now", CloudSync::Syncing),
            ("fresh", CloudSync::NotSynced),
        ]);
        let scan = CloudScan {
            sync_root: true,
            syncing: vec![Arc::from("fresh")],
            not_synced: vec![Arc::from("new")],
        };
        let asked = ["done now", "fresh", "new"].map(Arc::from);
        let after = with_scanned(&before, &asked, scan);
        assert_eq!(
            after,
            scanned(&[
                ("busy", CloudSync::Syncing),
                ("fresh", CloudSync::Syncing),
                ("new", CloudSync::NotSynced),
            ])
        );
    }

    /// Only the rows drawn are read, and each only once until the folder is scanned again.
    #[test]
    fn only_visible_items_are_read_once_per_scan() {
        let rows = [folder("a"), file("f.txt", 0), folder("b"), folder("c")];
        let mut reads = ProviderReads::default();
        assert_eq!(
            reads.unread(&rows, 0..3),
            items(&[("a", true), ("f.txt", false), ("b", true)])
        );
        // Rows past the end of the list (the list may ask for them) are ignored.
        assert_eq!(reads.unread(&rows, 3..99), items(&[("c", true)]));
        assert!(reads.unread(&rows, 9..12).is_empty());
        let first = items(&[("a", true), ("f.txt", false), ("b", true)]);
        assert_eq!(reads.ask(first.clone(), false), Some(first.clone()));
        // Asked for already: nothing more to read, and nothing is asked twice.
        assert_eq!(reads.unread(&rows, 0..3), Vec::<Item>::new());
        assert_eq!(reads.ask(items(&[("a", true)]), false), None);
        // A scan or recheck of the folder: the drawn rows are asked again.
        assert_eq!(reads.finished(&first, &[]), None);
        reads.rescan();
        assert_eq!(reads.unread(&rows, 0..3), first);
    }

    /// Plain files in a sync root are read; links, hidden and system items and online-only
    /// items are not.
    #[test]
    fn plain_files_are_read_but_not_hidden_or_online_only_ones() {
        let rows = [
            file("plain.txt", 0),
            file("placeholder.txt", 0x400),
            file("hidden.txt", 0x2),
            file("desktop.ini", 0x6),
            file("online.pdf", ONLINE_ONLY),
            Entry::new("link", EntryKind::Link { is_dir: false }, 0, None, 0),
        ];
        let reads = ProviderReads::default();
        assert_eq!(
            reads.unread(&rows, 0..6),
            items(&[("plain.txt", false), ("placeholder.txt", false)])
        );
    }

    /// A file that starts uploading after it was read is found by the next read after a recheck.
    #[test]
    fn a_file_that_becomes_pending_after_the_first_read_is_picked_up() {
        let rows = [file("up.bin", 0)];
        let mut reads = ProviderReads::default();
        let all = items(&[("up.bin", false)]);
        assert_eq!(
            reads.ask(reads.unread(&rows, 0..1), false),
            Some(all.clone())
        );
        // Synced when first read.
        assert_eq!(reads.finished(&all, &[]), None);
        assert!(reads.unread(&rows, 0..1).is_empty());
        assert!(reads.pending_items().is_empty());
        // The recheck when the upload starts.
        reads.rescan();
        assert_eq!(
            reads.ask(reads.unread(&rows, 0..1), false),
            Some(all.clone())
        );
        assert_eq!(reads.finished(&all, &uploading(&["up.bin"])), None);
        assert_eq!(reads.pending_items(), all);
    }

    /// A pending file shows as syncing; one that reads as another value stays not synced.
    #[test]
    fn a_pending_file_becomes_syncing_and_others_stay_not_synced() {
        let found = scanned(&[
            ("up.bin", CloudSync::NotSynced),
            ("held.txt", CloudSync::NotSynced),
        ]);
        let mut reads = ProviderReads::default();
        let both = items(&[("up.bin", false), ("held.txt", false)]);
        assert!(reads.ask(both.clone(), false).is_some());
        assert_eq!(reads.finished(&both, &uploading(&["up.bin"])), None);
        let shown = with_read(&found, &reads);
        assert_eq!(shown.get("up.bin"), Some(&CloudSync::Syncing));
        assert_eq!(shown.get("held.txt"), Some(&CloudSync::NotSynced));
    }

    /// Only the items found pending are read again, and none when nothing is pending.
    #[test]
    fn only_pending_items_are_read_again() {
        let mut reads = ProviderReads::default();
        assert!(
            reads.pending_items().is_empty(),
            "nothing pending, nothing to read"
        );
        let both = items(&[("a", true), ("b", false)]);
        assert!(reads.ask(both.clone(), false).is_some());
        assert_eq!(reads.finished(&both, &uploading(&["b"])), None);
        assert_eq!(reads.pending_items(), items(&[("b", false)]));
        assert_eq!(
            reads.ask(reads.pending_items(), true),
            Some(items(&[("b", false)]))
        );
        // It finished uploading: no longer pending, so nothing is read again.
        assert_eq!(reads.finished(&items(&[("b", false)]), &[]), None);
        assert!(reads.pending_items().is_empty());
    }

    /// One read runs at a time; what was asked for meanwhile follows it.
    #[test]
    fn item_reads_run_one_at_a_time() {
        let mut reads = ProviderReads::default();
        let (a, b) = (items(&[("a", true)]), items(&[("b", false)]));
        assert_eq!(reads.ask(a.clone(), false), Some(a.clone()));
        assert_eq!(reads.ask(b.clone(), false), None);
        assert_eq!(reads.finished(&a, &[]), Some(b.clone()));
        assert_eq!(reads.ask(b.clone(), true), Some(b));
    }

    /// Without anything pending the scan's states are shared as they are.
    #[test]
    fn nothing_pending_changes_nothing() {
        let found = scanned(&[("f.txt", CloudSync::NotSynced)]);
        assert!(Arc::ptr_eq(
            &with_read(&found, &ProviderReads::default()),
            &found
        ));
    }

    /// A folder holding something online-only shows so until a read says otherwise, and isn't
    /// read again and again meanwhile. So does one left out of the sync (#2834), also where the
    /// scan says that it isn't synced.
    #[test]
    fn what_was_read_of_a_folder_shows_until_the_next_read() {
        for state in [CloudSync::OnlineOnly, CloudSync::Excluded] {
            let mut reads = ProviderReads::default();
            let folder = items(&[("docs", true)]);
            assert!(reads.ask(folder.clone(), false).is_some());
            assert_eq!(reads.finished(&folder, &[(Arc::from("docs"), state)]), None);
            let scan = scanned(&[("docs", CloudSync::NotSynced)]);
            let shown = |reads: &ProviderReads| with_read(&scan, reads).get("docs").copied();
            assert_eq!(shown(&reads), Some(state));
            assert!(reads.pending_items().is_empty());
            // All of it was downloaded since, or it is synced again.
            assert_eq!(reads.finished(&folder, &[]), None);
            assert_eq!(shown(&reads), Some(CloudSync::NotSynced));
        }
    }

    fn listed(entries: &[Entry]) -> Vec<io::Result<Entry>> {
        entries.iter().cloned().map(Ok).collect()
    }

    #[test]
    fn the_same_items_are_no_change() {
        let shown = [file("a.txt", 0), file("b.txt", ONLINE_ONLY)];
        assert!(!items_changed(&shown, listed(&shown), false));
        assert!(!items_changed(&[], Vec::new(), false));
    }

    #[test]
    fn items_added_by_the_sync_client_are_a_change() {
        let shown = [file("local.txt", 0)];
        let now = [file("local.txt", 0), file("remote.txt", ONLINE_ONLY)];
        assert!(items_changed(&shown, listed(&now), false));
        // An empty folder that got its online-only items.
        assert!(items_changed(&[], listed(&now), false));
    }

    #[test]
    fn items_gone_or_of_another_kind_are_a_change() {
        let shown = [file("a.txt", 0), file("b.txt", 0)];
        assert!(items_changed(&shown, listed(&shown[..1]), false));
        let now = [
            file("a.txt", 0),
            Entry::new("b.txt", EntryKind::Dir, 0, None, 0),
        ];
        assert!(items_changed(&shown, listed(&now), false));
    }

    #[test]
    fn hidden_items_count_only_when_shown() {
        let shown = [file("a.txt", 0)];
        let now = [file("a.txt", 0), file("secret", HIDDEN)];
        assert!(!items_changed(&shown, listed(&now), false));
        assert!(items_changed(&shown, listed(&now), true));
    }

    #[test]
    fn a_failed_listing_changes_nothing() {
        let mut now = listed(&[file("a.txt", 0)]);
        now.push(Err(io::Error::other("network")));
        assert!(!items_changed(&[], now, false));
    }

    /// Size changes of items already shown reach the list through the watcher; so do other
    /// attribute changes. Items that came or went are not what [`items_changed`] says here.
    #[test]
    fn changes_to_shown_items_are_left_to_the_watcher() {
        let shown = [file("a.txt", 0)];
        let now = [Entry::new("a.txt", EntryKind::File, 99, None, ONLINE_ONLY)];
        assert!(!items_changed(&shown, listed(&now), false));
    }

    /// An item set to "Always keep on this device" (or freed, or downloaded) after the list was
    /// made: its new entry is found by the recheck, and only the cloud attributes count.
    #[test]
    fn a_pinned_item_is_found_by_its_attributes() {
        const PINNED: u32 = 0x8_0000;
        let shown = [
            file("a.txt", 0),
            file("b.txt", ONLINE_ONLY),
            file("c.txt", 0),
        ];
        let now = [
            // Pinned.
            Entry::new("a.txt", EntryKind::File, 1, None, PINNED),
            // Downloaded.
            file("b.txt", 0),
            // Written to, same marks.
            Entry::new("c.txt", EntryKind::File, 500, None, 0x20),
        ];
        let found = cloud_attribute_changes(&shown, &listed(&now), false);
        let names: Vec<&str> = found.iter().map(|e| &*e.name).collect();
        assert_eq!(names, ["a.txt", "b.txt"]);
        assert!(found[0].is_cloud_pinned());
        // Nothing differs: nothing found; a listing that failed part way says nothing; an item
        // that came or changed kind is another check's.
        assert!(cloud_attribute_changes(&shown, &listed(&shown), false).is_empty());
        let mut failed = listed(&now);
        failed.push(Err(io::Error::other("network")));
        assert!(cloud_attribute_changes(&shown, &failed, false).is_empty());
        let new = [
            file("new.txt", PINNED),
            Entry::new("a.txt", EntryKind::Dir, 0, None, PINNED),
        ];
        assert!(cloud_attribute_changes(&shown, &listed(&new), false).is_empty());
    }
}
