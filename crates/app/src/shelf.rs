// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The shelf: files and folders collected from anywhere, to copy or move together later.
//!
//! - Items are paths only; nothing is copied until an action runs ("Copy here", "Move here", or
//!   dragging items out of the shelf).
//! - Items that no longer exist stay listed as missing until removed. Existence is rechecked on a
//!   background thread (on activation, after file operations, when the shelf opens). One whose
//!   drive or server isn't there may well exist: it stays as it was.
//! - Items moved out of the shelf leave it once the move is done; copies stay.
//! - Kept across restarts in `%APPDATA%\Arke\shelf.json` (`json_store.rs`; see `folder_views.rs`
//!   for why it isn't in `settings.json`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use arke_core::Fs;
use gpui::{App, AppContext, Context, Entity, Global, Task};
use serde::{Deserialize, Serialize};

use crate::folder_views::folder_key;
use crate::json_store::{self, JsonFile, JsonStore, Parsed};
use crate::session_state::SessionState;
use crate::settings::SettingsStore;

/// A burst of changes becomes one write.
const SAVE_DELAY: Duration = Duration::from_millis(400);
/// Written into the file so a later format can tell old files apart.
const FILE_VERSION: u32 = 1;

/// One item on the shelf.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ShelfItem {
    pub(crate) path: PathBuf,
    #[serde(default)]
    pub(crate) is_dir: bool,
    /// [`folder_key`] of the path, made once: every change to the shelf compares all of them.
    #[serde(skip)]
    key: Arc<str>,
    /// Gone from its folder at the last check (not stored)
    #[serde(skip)]
    pub(crate) missing: bool,
}

impl ShelfItem {
    pub(crate) fn new(path: PathBuf, is_dir: bool) -> Self {
        Self {
            key: folder_key(&path).into(),
            path,
            is_dir,
            missing: false,
        }
    }
}

/// The items themselves, without GPUI or files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Shelf {
    items: Vec<ShelfItem>,
}

impl Shelf {
    pub(crate) fn items(&self) -> &[ShelfItem] {
        &self.items
    }

    pub(crate) const fn len(&self) -> usize {
        self.items.len()
    }

    pub(crate) const fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn position(&self, path: &Path) -> Option<usize> {
        let key = folder_key(path);
        self.items.iter().position(|i| *i.key == *key)
    }

    /// Adds items in order, skipping ones already there (same path in any case or spelling).
    /// Returns how many were new.
    pub(crate) fn add(&mut self, paths: impl IntoIterator<Item = (PathBuf, bool)>) -> usize {
        let items = paths.into_iter();
        self.append(items.map(|(path, is_dir)| ShelfItem::new(path, is_dir)))
    }

    fn append(&mut self, items: impl IntoIterator<Item = ShelfItem>) -> usize {
        let mut seen: HashSet<Arc<str>> = self.items.iter().map(|i| Arc::clone(&i.key)).collect();
        let before = self.items.len();
        let new = items.into_iter();
        self.items
            .extend(new.filter(|item| seen.insert(Arc::clone(&item.key))));
        self.items.len() - before
    }

    /// Removes one item. Returns whether it was there.
    pub(crate) fn remove(&mut self, path: &Path) -> bool {
        let Some(ix) = self.position(path) else {
            return false;
        };
        self.items.remove(ix);
        true
    }

    /// Removes these items, making each key once. Returns how many were there.
    fn remove_all(&mut self, paths: &[PathBuf]) -> usize {
        let keys: HashSet<String> = paths.iter().map(|p| folder_key(p)).collect();
        let before = self.items.len();
        self.items.retain(|i| !keys.contains(&*i.key));
        before - self.items.len()
    }

    pub(crate) fn clear(&mut self) {
        self.items.clear();
    }

    /// Paths of the items that still exist, for copying or moving.
    pub(crate) fn present(&self) -> Vec<PathBuf> {
        self.items
            .iter()
            .filter(|i| !i.missing)
            .map(|i| i.path.clone())
            .collect()
    }

    /// Applies an existence check: `found` holds each checked item's key ([`folder_key`], made by
    /// the checking thread) and what was found. Items in `moved` (moved out of the shelf) that are
    /// gone now leave it. Returns whether anything changed that is stored in the file.
    ///
    /// Runs on the UI thread, so no item's key is made here: looking items up one by one made
    /// every other item's key again, which took half a second with a full shelf (#1648).
    fn apply_check(&mut self, found: &[(String, Found)], moved: &HashSet<String>) -> bool {
        let index: HashMap<Arc<str>, usize> = self
            .items
            .iter()
            .enumerate()
            .map(|(ix, item)| (Arc::clone(&item.key), ix))
            .collect();
        let mut leaves = vec![false; self.items.len()];
        let mut stored_changed = false;
        for (key, state) in found {
            let Some(&ix) = index.get(key.as_str()) else {
                continue;
            };
            if leaves[ix] {
                continue;
            }
            match state {
                Found::Gone if moved.contains(key) => {
                    leaves[ix] = true;
                    stored_changed = true;
                }
                Found::Gone => self.items[ix].missing = true,
                Found::Unknown => {}
                Found::There { is_dir } => {
                    let item = &mut self.items[ix];
                    item.missing = false;
                    stored_changed |= item.is_dir != *is_dir;
                    item.is_dir = *is_dir;
                }
            }
        }
        let mut leaves = leaves.into_iter();
        self.items.retain(|_| !leaves.next().unwrap_or(false));
        stored_changed
    }

    /// Puts what the file holds before what was added since the start, but for the items taken
    /// off meanwhile (`removed`, by key).
    fn put_behind(&mut self, mut file: Self, removed: &HashSet<String>) {
        file.items.retain(|i| !removed.contains(&*i.key));
        file.append(self.items.drain(..));
        *self = file;
    }
}

/// What looking for an item found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Found {
    There {
        is_dir: bool,
    },
    Gone,
    /// It can't be asked about: its drive or server isn't there, or doesn't let Arke look.
    Unknown,
}

/// Looks for each of `paths`, giving its key ([`folder_key`]) with what was found.
fn look_for(paths: Vec<PathBuf>, fs: &dyn Fs) -> Vec<(String, Found)> {
    // Whether the place of a missing item can be asked, once for each folder.
    let mut places: HashMap<PathBuf, bool> = HashMap::new();
    let mut find = |path: &Path| match fs.stat(path) {
        Ok(entry) => Found::There {
            is_dir: entry.is_dir_like(),
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let folder = path.parent().unwrap_or(path);
            let there = places.get(folder).copied().unwrap_or_else(|| {
                let there = json_store::reachable(path, |above| fs.stat(above).map(drop));
                places.insert(folder.to_path_buf(), there);
                there
            });
            if there { Found::Gone } else { Found::Unknown }
        }
        Err(_) => Found::Unknown,
    };
    paths
        .into_iter()
        .map(|path| (folder_key(&path), find(&path)))
        .collect()
}

/// The file as it is written.
#[derive(Debug, Serialize)]
pub(crate) struct StoredFile {
    version: u32,
    items: Vec<ShelfItem>,
}

/// `%APPDATA%\Arke\shelf.json`, next to the settings.
pub(crate) fn default_path() -> Option<PathBuf> {
    crate::paths::roaming_file("shelf.json")
}

/// The app-wide shelf, shared by every window and tab.
pub(crate) struct ShelfStore {
    shelf: Shelf,
    file: JsonFile<StoredFile>,
    /// Keys of items taken off before the file was read: they aren't to come back with it.
    removed: HashSet<String>,
    /// Keys of items being moved out; they leave once gone from their old place
    moving: HashSet<String>,
    check_task: Option<Task<()>>,
}

struct GlobalShelf(Entity<ShelfStore>);

impl Global for GlobalShelf {}

impl JsonStore for ShelfStore {
    const NAME: &'static str = "shelf";
    const SAVE_DELAY: Option<Duration> = Some(SAVE_DELAY);
    type Read = Shelf;
    type Written = StoredFile;

    fn parse(mut file: serde_json::Map<String, serde_json::Value>) -> Parsed<Shelf> {
        let items: Parsed<Vec<ShelfItem>> = json_store::entries(&mut file, "items");
        let mut shelf = Shelf::default();
        shelf.add(items.value.into_iter().map(|i| (i.path, i.is_dir)));
        Parsed {
            value: shelf,
            whole: items.whole,
        }
    }

    fn file(&mut self) -> &mut JsonFile<StoredFile> {
        &mut self.file
    }

    fn to_write(&self) -> StoredFile {
        StoredFile {
            version: FILE_VERSION,
            items: self.shelf.items.clone(),
        }
    }

    fn was_read(&mut self, read: Shelf, cx: &mut Context<Self>) {
        let removed = std::mem::take(&mut self.removed);
        self.shelf.put_behind(read, &removed);
        json_store::loaded(self, cx);
    }
}

impl ShelfStore {
    /// Creates the shelf and reads the file in the background. `None` keeps it in memory only
    /// (tests, benchmarks).
    pub(crate) fn init(path: Option<PathBuf>, cx: &mut App) -> Entity<Self> {
        let store = cx.new(|_| Self {
            shelf: Shelf::default(),
            file: JsonFile::default(),
            removed: HashSet::new(),
            moving: HashSet::new(),
            check_task: None,
        });
        cx.set_global(GlobalShelf(store.clone()));
        json_store::open(&store, path, cx);
        store
    }

    /// The app-wide shelf; in memory only if nothing set it up (GPUI tests).
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        match cx.try_global::<GlobalShelf>() {
            Some(g) => g.0.clone(),
            None => Self::init(None, cx),
        }
    }

    /// The app-wide shelf if it exists, for read-only use.
    pub(crate) fn global_ref(cx: &App) -> Option<&Self> {
        cx.try_global::<GlobalShelf>().map(|g| g.0.read(cx))
    }

    pub(crate) const fn shelf(&self) -> &Shelf {
        &self.shelf
    }

    /// Adds items; returns how many were new.
    pub(crate) fn add(
        &mut self,
        paths: impl IntoIterator<Item = (PathBuf, bool)>,
        cx: &mut Context<Self>,
    ) -> usize {
        let added = self.shelf.add(paths);
        if added > 0 {
            if let Some(settings) = SettingsStore::try_global(cx) {
                let state = &settings.read(cx).state;
                state.change_if(SessionState::shelf_used);
            }
            self.changed(cx);
        }
        added
    }

    /// The items changed: shown, and saved soon.
    fn changed(&mut self, cx: &mut Context<Self>) {
        json_store::changed(self, cx);
        cx.notify();
    }

    pub(crate) fn remove(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.shelf.remove(path) {
            if !self.file.is_loaded() {
                self.removed.insert(folder_key(path));
            }
            self.changed(cx);
        }
    }

    /// Takes these items off the shelf; returns how many were on it. Nothing on disk changes.
    pub(crate) fn remove_all(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) -> usize {
        let removed = self.shelf.remove_all(paths);
        if removed > 0 {
            if !self.file.is_loaded() {
                self.removed.extend(paths.iter().map(|p| folder_key(p)));
            }
            self.changed(cx);
        }
        removed
    }

    /// Takes everything shown off the shelf. What its file holds and wasn't read yet stays.
    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        if self.shelf.is_empty() {
            return;
        }
        if !self.file.is_loaded() {
            let shown = self.shelf.items.iter().map(|i| i.key.to_string());
            self.removed.extend(shown);
        }
        self.shelf.clear();
        self.changed(cx);
    }

    /// These items are being moved somewhere; once the move is done (and they're gone from the
    /// old place) they leave the shelf.
    pub(crate) fn note_moving(&mut self, paths: &[PathBuf]) {
        let held: HashSet<&str> = self.shelf.items.iter().map(|i| &*i.key).collect();
        let moving = paths.iter().map(|p| folder_key(p));
        self.moving
            .extend(moving.filter(|key| held.contains(key.as_str())));
    }

    /// Items renamed, or below a folder that was, stay on the shelf under their new path, which
    /// `rebased` gives (`None`: not renamed).
    pub(crate) fn follow_renames(
        &mut self,
        rebased: impl Fn(&Path) -> Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let mut followed = false;
        for item in &mut self.shelf.items {
            if let Some(path) = rebased(&item.path) {
                *item = ShelfItem::new(path, item.is_dir);
                followed = true;
            }
        }
        if followed {
            self.changed(cx);
        }
    }

    /// Checks on a background thread which items still exist.
    pub(crate) fn recheck(&mut self, fs: Arc<dyn Fs>, cx: &mut Context<Self>) {
        if self.shelf.is_empty() {
            self.moving.clear();
            return;
        }
        let paths: Vec<PathBuf> = self.shelf.items.iter().map(|i| i.path.clone()).collect();
        let (tx, rx) = flume::bounded(1);
        crate::explorer::spawn_thread("shelf-check", move || {
            // The keys are made here too: they are string work, which the UI thread has no need
            // to do for every item (#1648).
            let _ = tx.send(look_for(paths, &*fs));
        });
        self.check_task = Some(cx.spawn(async move |this, cx| {
            let Ok(found) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |store, cx| {
                let moving = store.moving.clone();
                // A check can land while a move is still running: only moves whose items are gone
                // are done; the rest stay pending for a later check.
                let kept: HashSet<&str> = found
                    .iter()
                    .filter(|(_, state)| *state != Found::Gone)
                    .map(|(key, _)| key.as_str())
                    .collect();
                store.moving.retain(|key| kept.contains(key.as_str()));
                let before = store.shelf.clone();
                if store.shelf.apply_check(&found, &moving) {
                    if !store.file.is_loaded() {
                        let gone = |key: &String| !kept.contains(key.as_str());
                        store.removed.extend(moving.into_iter().filter(gone));
                    }
                    json_store::changed(store, cx);
                }
                if store.shelf != before {
                    cx.notify();
                }
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    /// What the checking thread hands over for one item.
    fn checked(path: &str, state: Option<bool>) -> (String, Found) {
        let found = state.map_or(Found::Gone, |is_dir| Found::There { is_dir });
        (folder_key(Path::new(path)), found)
    }

    /// An item whose drive isn't there can't be asked about: it keeps its place on the shelf and
    /// isn't called missing, even when it was being moved.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn an_item_on_a_drive_that_is_away_is_not_gone() {
        let fs = arke_core::fake::FakeFs::new();
        fs.insert_dir(r"C:\there", Vec::new());
        let paths = [r"C:\there\moved", r"E:\stick\a", r"E:\stick\b"].map(p);
        let found = look_for(paths.to_vec(), &*fs);
        let states: Vec<Found> = found.iter().map(|(_, state)| *state).collect();
        assert_eq!(states, [Found::Gone, Found::Unknown, Found::Unknown]);
        let mut shelf = Shelf::default();
        shelf.add(paths.clone().map(|path| (path, false)));
        let moving = paths.iter().map(|path| folder_key(path)).collect();
        assert!(shelf.apply_check(&found, &moving));
        assert_eq!(shelf.present(), paths[1..]);
    }

    /// What was added and taken off before the file was read is merged with it; the rest of the
    /// file stays.
    #[test]
    fn the_file_is_merged_with_what_changed_before_it_was_read() {
        let mut file = Shelf::default();
        file.add([p("/a"), p("/b"), p("/c")].map(|path| (path, false)));
        let mut now = Shelf::default();
        now.add([p("/b"), p("/d")].map(|path| (path, false)));
        let removed = [folder_key(Path::new("/c"))].into();
        now.put_behind(file, &removed);
        assert_eq!(now.present(), ["/a", "/b", "/d"].map(p));
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
    fn adds_once_in_order() {
        let mut shelf = Shelf::default();
        assert_eq!(
            shelf.add([(p(r"C:\a\x.txt"), false), (p(r"D:\b"), true)]),
            2
        );
        // Same path in another case or with a trailing separator: not added again.
        assert_eq!(
            shelf.add([
                (p(r"c:\A\X.TXT"), false),
                (p(r"D:\b\"), true),
                (p(r"E:\c"), false)
            ]),
            1
        );
        let paths: Vec<_> = shelf.items().iter().map(|i| i.path.clone()).collect();
        assert_eq!(paths, [p(r"C:\a\x.txt"), p(r"D:\b"), p(r"E:\c")]);
        assert!(shelf.remove(Path::new(r"C:\A\x.txt")));
        assert!(!shelf.remove(Path::new(r"C:\a\x.txt")));
        assert_eq!(shelf.len(), 2);
        shelf.add([(p(r"E:\d"), false)]);
        assert_eq!(shelf.remove_all(&[p(r"d:\B"), p(r"E:\d"), p(r"E:\no")]), 2);
        assert_eq!(shelf.items()[0].path, p(r"E:\c"));
        shelf.clear();
        assert!(shelf.is_empty());
    }

    /// None is dropped for another: they came off the shelf without a word (#2879).
    #[test]
    fn every_item_stays_however_many_there_are() {
        let mut shelf = Shelf::default();
        shelf.add((0..5000).map(|n| (p(&format!("/f{n}")), false)));
        assert_eq!(shelf.add([(p("/one more"), false)]), 1);
        assert_eq!(shelf.len(), 5001);
        assert_eq!(shelf.items()[0].path, p("/f0"));
    }

    #[test]
    fn missing_items_stay_unless_moved_away() {
        let mut shelf = Shelf::default();
        shelf.add([
            (p(r"C:\kept"), false),
            (p(r"C:\gone"), false),
            (p(r"C:\moved"), false),
            (p(r"C:\now_dir"), false),
        ]);
        let moved: HashSet<String> = [folder_key(Path::new(r"C:\moved"))].into();
        let changed = shelf.apply_check(
            &[
                checked(r"C:\kept", Some(false)),
                checked(r"C:\gone", None),
                checked(r"C:\moved", None),
                checked(r"C:\now_dir", Some(true)),
            ],
            &moved,
        );
        assert!(changed);
        let state: Vec<_> = shelf
            .items()
            .iter()
            .map(|i| (i.path.clone(), i.missing, i.is_dir))
            .collect();
        assert_eq!(
            state,
            [
                (p(r"C:\kept"), false, false),
                (p(r"C:\gone"), true, false),
                (p(r"C:\now_dir"), false, true),
            ]
        );
        assert_eq!(shelf.present(), [p(r"C:\kept"), p(r"C:\now_dir")]);
        // Back again: no longer missing.
        shelf.apply_check(&[checked(r"C:\gone", Some(false))], &HashSet::new());
        assert!(!shelf.items()[1].missing);
    }

    /// #1648: a check of a full shelf took half a second on the UI thread, since every item
    /// looked its place up by making the keys of the others again. The work has to grow with the
    /// items, not with their square.
    #[test]
    fn applying_a_check_makes_no_keys() {
        const COUNT: usize = 300;
        let mut shelf = Shelf::default();
        shelf.add((0..COUNT).map(|n| (p(&format!(r"C:\f{n}")), false)));
        let found: Vec<_> = (0..COUNT)
            .map(|n| checked(&format!(r"C:\f{n}"), Some(n % 2 == 0)))
            .collect();
        crate::folder_views::KEY_CALLS.with(|calls| calls.set(0));
        shelf.apply_check(&found, &HashSet::new());
        let made = crate::folder_views::KEY_CALLS.with(std::cell::Cell::get);
        assert_eq!(made, 0, "the items have theirs");
        assert!(shelf.items()[0].is_dir && !shelf.items()[1].is_dir);
    }

    #[test]
    fn file_round_trip_skips_bad_items() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let file = dir.join("shelf.json");
        let mut shelf = Shelf::default();
        shelf.add([(p(r"C:\a b\c.txt"), false), (p(r"\\nas\share\d"), true)]);
        let written = StoredFile {
            version: FILE_VERSION,
            items: shelf.items().to_vec(),
        };
        json_store::write(&file, &written).unwrap();
        let load = |path: &Path| {
            json_store::read(path, |bytes| {
                json_store::object(bytes, path).map(ShelfStore::parse)
            })
            .unwrap()
            .value
        };
        assert_eq!(load(&file), shelf);
        std::fs::write(
            &file,
            br#"{"version":1,"items":[{"path":"C:\\ok"},{"nope":1},{"path":"C:\\ok"}]}"#,
        )
        .unwrap();
        let loaded = load(&file);
        assert_eq!(loaded.len(), 1, "bad and repeated items are skipped");
        assert!(!loaded.items()[0].is_dir);
        assert!(load(&dir.join("absent.json")).is_empty());
    }
}
