// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Search history: which files the user opens and which folders they visit, so "This PC" search
//! ranks the copy they actually use first (`arke_core::frecency`, `arke_core::rank`).
//!
//! Local only: `%APPDATA%\Arke\search_history.json`, next to the settings but not inside them (it
//! holds this computer's paths, so it stays out of settings export and backups). At most
//! [`arke_core::frecency::MAX_ITEMS`] items, each fading with time. Settings › Search turns it off
//! (nothing is recorded or used) and clears it.
//!
//! Like `folder_views.rs`, the file is only read and written on background threads
//! (`json_store.rs`): read at startup, written with the session (`session_state.rs`): when Arke may
//! not be used for a while or may end, not after every folder opened, which changes it every time.
//! Clearing it is written at once.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use arke_core::frecency::{Frecency, FrecencySnapshot, Visit};
use gpui::{App, AppContext, Context, Entity, Global};
use serde::{Deserialize, Serialize};

use crate::json_store::{self, JsonFile, JsonStore, Parsed};
use crate::settings::SettingsStore;

/// Written into the file so a later format can tell old files apart.
const FILE_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct StoredVisit {
    path: PathBuf,
    #[serde(default)]
    folder: bool,
    weight: f64,
    /// Unix seconds.
    last: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub(crate) struct StoredFile {
    version: u32,
    items: Vec<StoredVisit>,
}

/// Unix seconds now.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn to_file(frecency: &Frecency) -> StoredFile {
    let mut items: Vec<StoredVisit> = frecency
        .visits()
        .map(|v| StoredVisit {
            path: v.path.clone(),
            folder: v.is_dir,
            weight: v.weight,
            last: v.last,
        })
        .collect();
    // Stable output (a hash map underneath), newest first, for anyone reading the file.
    items.sort_by(|a, b| b.last.cmp(&a.last).then_with(|| a.path.cmp(&b.path)));
    StoredFile {
        version: FILE_VERSION,
        items,
    }
}

fn from_file(mut file: serde_json::Map<String, serde_json::Value>, now: u64) -> Parsed<Frecency> {
    let visits: Parsed<Vec<StoredVisit>> = json_store::entries(&mut file, "items");
    let whole = visits.whole;
    let visits = visits.value.into_iter().map(|v| Visit {
        path: v.path,
        is_dir: v.folder,
        weight: v.weight,
        last: v.last,
    });
    Parsed {
        value: Frecency::from_visits(visits, now),
        whole,
    }
}

/// `%APPDATA%\Arke\search_history.json`, next to the settings (string work only).
pub(crate) fn default_path() -> Option<PathBuf> {
    crate::paths::roaming_file("search_history.json")
}

/// Whether `path` is worth remembering: a local or network path, not a server (SFTP, WebDAV), a
/// place in an archive (the computer's index has none to rank) or a virtual location.
fn recordable(path: &Path) -> bool {
    path.is_absolute() && !arke_core::site::off_disk(path)
}

/// The app-wide history. Explorers record into it; global search reads a snapshot.
pub(crate) struct SearchHistory {
    frecency: Frecency,
    /// Values as of the last change, handed to queries on background threads.
    snapshot: Arc<FrecencySnapshot>,
    file: JsonFile<StoredFile>,
    /// Set by [`Self::clear`]: a clear before the file arrived drops what it holds.
    cleared: bool,
}

/// The snapshot as of the last change, for searches on threads that have no GPUI context (the
/// integration API's `search`, see `global_search::search_published`).
static PUBLISHED: parking_lot::RwLock<Option<Arc<FrecencySnapshot>>> =
    parking_lot::RwLock::new(None);

/// Whether the history is used at all (Settings › Search), as the last settings change said.
static USED: AtomicBool = AtomicBool::new(true);

/// The values [`SearchHistory::snapshot_for_search`] gives, readable from any thread; `None` while
/// history is off in settings (or nothing is remembered).
pub(crate) fn published_for_search() -> Option<Arc<FrecencySnapshot>> {
    if !USED.load(Ordering::Relaxed) {
        return None;
    }
    PUBLISHED
        .read()
        .clone()
        .filter(|snapshot| !snapshot.is_empty())
}

/// Settings changed: whether history is used.
pub(crate) fn publish_used(used: bool) {
    USED.store(used, Ordering::Relaxed);
}

struct GlobalHistory(Entity<SearchHistory>);

impl Global for GlobalHistory {}

impl JsonStore for SearchHistory {
    const NAME: &'static str = "search-history";
    /// Written with the session, not after each folder opened (see the module's comment).
    const SAVE_DELAY: Option<Duration> = None;
    type Read = Frecency;
    type Written = StoredFile;

    fn parse(file: serde_json::Map<String, serde_json::Value>) -> Parsed<Frecency> {
        from_file(file, now())
    }

    fn file(&mut self) -> &mut JsonFile<StoredFile> {
        &mut self.file
    }

    fn to_write(&self) -> StoredFile {
        to_file(&self.frecency)
    }

    /// Visits made while the file was being read are added to what it holds.
    fn was_read(&mut self, mut read: Frecency, cx: &mut Context<Self>) {
        if !self.cleared {
            read.absorb(&self.frecency, now());
            self.frecency = read;
            self.refresh_snapshot();
        }
        json_store::loaded(self, cx);
        if self.cleared {
            json_store::save_now(self);
        }
    }
}

impl SearchHistory {
    /// Creates the app-wide history and reads the file in the background. `path` is `None` to keep
    /// it in memory only (tests, benchmarks).
    pub(crate) fn init(path: Option<PathBuf>, cx: &mut App) -> Entity<Self> {
        let store = cx.new(|_| Self {
            frecency: Frecency::default(),
            snapshot: Arc::default(),
            file: JsonFile::default(),
            cleared: false,
        });
        cx.set_global(GlobalHistory(store.clone()));
        json_store::open(&store, path, cx);
        store
    }

    /// The app-wide history; created in memory only if nothing set it up (GPUI tests).
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        match cx.try_global::<GlobalHistory>() {
            Some(g) => g.0.clone(),
            None => Self::init(None, cx),
        }
    }

    /// Values for ranking, or `None` while history is off (or nothing is remembered).
    pub(crate) fn snapshot_for_search(cx: &App) -> Option<Arc<FrecencySnapshot>> {
        if SettingsStore::try_global(cx).is_some_and(|s| !s.read(cx).settings.search_history) {
            return None;
        }
        let snapshot = Arc::clone(&cx.try_global::<GlobalHistory>()?.0.read(cx).snapshot);
        (!snapshot.is_empty()).then_some(snapshot)
    }

    pub(crate) fn len(&self) -> usize {
        self.frecency.len()
    }

    /// Records an opened file or visited folder, unless history is off in settings.
    pub(crate) fn record(path: &Path, is_dir: bool, cx: &mut App) {
        if !recordable(path) || !SettingsStore::global(cx).read(cx).settings.search_history {
            return;
        }
        let store = Self::global(cx);
        store.update(cx, |store, _| {
            store.frecency.record(path, is_dir, now());
            store.refresh_snapshot();
            store.file.note_change();
        });
    }

    /// Forgets everything ("Clear history"): written at once, as any choice the user makes.
    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        self.frecency.clear();
        self.cleared = true;
        self.refresh_snapshot();
        self.file.note_change();
        json_store::save_now(self);
        cx.notify();
    }

    fn refresh_snapshot(&mut self) {
        self.snapshot = Arc::new(self.frecency.snapshot(now()));
        *PUBLISHED.write() = Some(Arc::clone(&self.snapshot));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_round_trips_and_skips_bad_items() {
        let mut f = Frecency::default();
        let t = now();
        f.record(Path::new(r"C:\Users\me\report.docx"), false, t);
        f.record(Path::new(r"C:\Users\me\Projects"), true, t);
        let parse = |bytes: &[u8], now| {
            from_file(json_store::object(bytes, Path::new("h.json")).unwrap(), now)
        };
        let json = serde_json::to_vec(&to_file(&f)).unwrap_or_default();
        let back = parse(&json, t);
        assert!(back.whole);
        assert_eq!(back.value.len(), 2);
        assert!(back.value.value(Path::new(r"C:\Users\me\Projects"), t) > 0.99);

        let mixed = br#"{"version":1,"items":[{"path":"C:\\a","weight":1.0,"last":4102444800},{"path":7}]}"#;
        let back = parse(mixed, 4_102_444_800);
        assert_eq!(back.value.len(), 1);
        assert!(!back.whole, "one was left out");
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "UNC paths")]
    fn servers_and_relative_paths_are_not_recorded() {
        assert!(recordable(Path::new(r"C:\Users")));
        assert!(recordable(Path::new(r"\\nas\share\x")));
        assert!(!recordable(Path::new("relative")));
    }

    #[test]
    fn only_paths_on_the_disk_are_remembered_for_search() {
        for elsewhere in ["sftp://u@h/x", "archive:///home/me/pack.zip!/photos"] {
            assert!(!recordable(Path::new(elsewhere)), "{elsewhere}");
        }
    }
}
