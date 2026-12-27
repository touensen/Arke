// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Per-folder view memory, like Windows File Explorer: the view mode, icon size and sort the user
//! picked in a folder come back whenever that folder is opened again, in any tab and after a restart.
//! So do its grouping and where its folders go (#309, #478) and its Details columns (#732, #1020),
//! once picked there.
//!
//! What is remembered for a folder is for that folder alone, unless "Also apply to subfolders" is
//! checked there (#2078, #2116). One rule says how a folder is shown, all of it (view, icon size,
//! sort, grouping, folder order, columns) from one place:
//! 1. what was picked in the folder itself;
//! 2. else the nearest folder above it that has the box checked. One in between that has a view
//!    of its own but no check is passed over: it speaks for itself only;
//! 3. else the defaults in Settings.
//!
//! The first pick in a folder that follows one above it keeps the rest as it is shown there, and
//! from then on the folder is on its own. Folders remembered before the box existed have it
//! unchecked. A folder checked later reaches the folders inside it the next time they open.
//!
//! Stored in its own file, `%APPDATA%\Arke\folder_views.json`, next to `settings.json` rather than
//! inside it:
//! - every folder with a view of its own is in it, however many (#2879); inside `settings.json` they
//!   would bury the settings a person might want to read or edit by hand;
//! - `SettingsStore::update` clones, compares and rewrites the whole settings file on every change,
//!   and a view is recorded far more often than a setting is changed;
//! - the entries are this computer's paths, so they don't belong in a settings backup: keeping them
//!   out of `settings.json` keeps them out of export and import without special cases;
//! - a damaged file only loses the remembered views, never the settings.
//!
//! Like the settings, the file is read and written on background threads only (never the UI
//! thread): reads at startup, writes after a short pause that merges a burst of changes
//! (`json_store.rs`). What is written is put together there too ([`Snapshot`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use arke_core::sort::{MAX_SORT_KEYS, SortColumn, SortKey};
use gpui::{App, AppContext, Context, Entity, Global};
use serde::{Deserialize, Serialize};

use crate::explorer::groups::Grouping;
use crate::explorer::{IconSize, ViewMode};
use crate::json_store::{self, JsonFile, JsonStore, Parsed};
use crate::prefs::FolderColumns;
use crate::settings::{FolderOrder, SortBy};

/// A burst of changes (clicking through sort columns) becomes one write.
const SAVE_DELAY: Duration = Duration::from_millis(500);
/// Written into the file so a later format can tell old files apart.
const FILE_VERSION: u32 = 1;

/// What is remembered for one folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FolderView {
    pub(crate) view: ViewMode,
    /// Icon size, also kept while the folder shows another view (Ctrl+Shift+2 goes back to it).
    pub(crate) icons: IconSize,
    pub(crate) column: SortColumn,
    pub(crate) ascending: bool,
    /// Further sort keys (Shift+click in the header).
    pub(crate) then: [Option<SortKey>; MAX_SORT_KEYS - 1],
    /// Its grouping, folder order and columns.
    pub(crate) picked: Picked,
}

/// What a folder may set beyond its view and sort; `None` where it hasn't, which takes the
/// settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Picked {
    /// How its list is grouped (#402, #478, #995).
    pub(crate) group: Option<Grouping>,
    /// Where its folders go (#309).
    pub(crate) folders: Option<FolderOrder>,
    /// Its Details columns (#732, #1020).
    pub(crate) columns: Option<FolderColumns>,
}

#[cfg(test)]
thread_local! {
    /// Keys made on this thread, so a test can count the work of the code that makes them.
    pub(crate) static KEY_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The key a folder is remembered under. Windows paths are case-insensitive and the same folder
/// can be typed with a trailing separator, forward slashes, `.` / `..` or the `\\?\` prefix, so all
/// of those have to land on one entry: [`arke_core::path::key`] with `.` and `..` resolved. The
/// key comes first so `normalize` sees a plain path (no `\\?\`, whose components are read
/// differently), and again after, for the separator `normalize` leaves at the end of a root.
/// String work only; the file system is never asked.
///
/// The file saves each folder's path, not this key, so a change to the key is picked up on load.
pub(crate) fn folder_key(path: &Path) -> String {
    #[cfg(test)]
    KEY_CALLS.with(|calls| calls.set(calls.get() + 1));
    let key = arke_core::path::key(path);
    arke_core::path::key(&arke_core::path::normalize(Path::new(&key)))
}

/// One folder as stored in the file. The path is kept as the user last saw it (not the lowercase
/// key) so the file stays readable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct StoredFolder {
    path: PathBuf,
    view: ViewMode,
    /// Missing in files from before icon sizes, or unknown: large icons, as it always was. Explorer's
    /// four sizes are stored by name, sizes in between (the slider) as pixels.
    #[serde(default, deserialize_with = "lenient")]
    icons: IconSize,
    sort_by: SortBy,
    #[serde(default)]
    descending: bool,
    /// Secondary and tertiary sort keys; left out when there are none. Older Arke ignores it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    then_by: Vec<StoredKey>,
    /// "Also apply to subfolders" is checked here; left out when it isn't, as in files from
    /// before it. Older Arke ignores it.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "std::ops::Not::not"
    )]
    subfolders: bool,
    /// Grouping picked here; left out when none was. One that can't be read (a newer Arke's) is
    /// dropped, not the folder. Older Arke ignores these three.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    group: Option<StoredGroup>,
    /// Where folders go, picked here.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    folders: Option<FolderOrder>,
    /// Details columns set here.
    #[serde(
        default,
        deserialize_with = "lenient",
        skip_serializing_if = "Option::is_none"
    )]
    columns: Option<StoredColumns>,
}

impl StoredFolder {
    fn of(slot: &Slot) -> Self {
        let view = &slot.view;
        Self {
            path: slot.path.to_path_buf(),
            view: view.view,
            icons: view.icons,
            sort_by: SortBy::from_column(view.column),
            descending: !view.ascending,
            then_by: view
                .then
                .iter()
                .flatten()
                .map(|k| StoredKey::from_key(*k))
                .collect(),
            subfolders: slot.subfolders,
            group: view.picked.group.map(StoredGroup::from_grouping),
            folders: view.picked.folders,
            columns: view
                .picked
                .columns
                .as_ref()
                .map(StoredColumns::from_columns),
        }
    }
}

/// A grouping as stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct StoredGroup {
    #[serde(default)]
    on: bool,
    /// Left out: by the sort's column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by: Option<SortBy>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    folders_own: bool,
}

impl StoredGroup {
    fn from_grouping(g: Grouping) -> Self {
        Self {
            on: g.on,
            by: g.by.map(SortBy::from_column),
            folders_own: g.folders_own,
        }
    }

    fn grouping(&self) -> Grouping {
        Grouping {
            on: self.on,
            by: self.by.map(SortBy::column),
            folders_own: self.folders_own,
        }
    }
}

/// Details columns as stored, by the keys `settings.json` uses for them (`prefs::Col::key`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct StoredColumns {
    /// The columns after Name that are shown.
    #[serde(default)]
    shown: Vec<String>,
    /// The columns after Name, left to right.
    #[serde(default)]
    order: Vec<String>,
    /// Widths given, in px.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    widths: std::collections::BTreeMap<String, u16>,
}

impl StoredColumns {
    fn from_columns(columns: &FolderColumns) -> Self {
        let (shown, order, widths) = columns.to_keys();
        Self {
            shown,
            order,
            widths: widths.into_iter().collect(),
        }
    }

    fn columns(&self) -> FolderColumns {
        let widths: Vec<(String, u16)> = self
            .widths
            .iter()
            .map(|(key, width)| (key.clone(), *width))
            .collect();
        FolderColumns::from_keys(&self.shown, &self.order, &widths)
    }
}

/// A value that can't be read (a newer Arke's, or a hand edit) falls back to the default rather
/// than dropping the folder.
fn lenient<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// A further sort key as stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct StoredKey {
    sort_by: SortBy,
    #[serde(default)]
    descending: bool,
}

impl StoredKey {
    const fn from_key(key: SortKey) -> Self {
        Self {
            sort_by: SortBy::from_column(key.column),
            descending: !key.ascending,
        }
    }

    const fn key(self) -> SortKey {
        SortKey {
            column: self.sort_by.column(),
            ascending: !self.descending,
        }
    }
}

/// Stored keys back into the fixed slots; extra ones (a hand edit) are dropped, and a key repeating
/// an earlier column is skipped.
fn then_keys(primary: SortColumn, stored: &[StoredKey]) -> [Option<SortKey>; MAX_SORT_KEYS - 1] {
    let mut out = [None; MAX_SORT_KEYS - 1];
    let mut seen = vec![primary];
    let mut slots = out.iter_mut();
    for key in stored.iter().map(|k| k.key()) {
        if seen.contains(&key.column) {
            continue;
        }
        let Some(slot) = slots.next() else { break };
        seen.push(key.column);
        *slot = Some(key);
    }
    out
}

/// The file: most recently used folder first.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
struct StoredFile {
    version: u32,
    folders: Vec<StoredFolder>,
}

#[derive(Clone)]
struct Slot {
    /// The path as last recorded, for the file
    path: Arc<Path>,
    view: FolderView,
    /// "Also apply to subfolders": the folders inside that have no view of their own take this one
    subfolders: bool,
    /// Logical clock of the last use
    used: u64,
}

/// The remembered folders as they were, to be written: cheap to take on the UI thread, and made
/// into the file's contents on the thread that writes it. The one used last comes first, as an
/// Arke before 0.15.1 reads only the first 1000.
pub(crate) struct Snapshot(Vec<Slot>);

impl Snapshot {
    fn to_file(&self) -> StoredFile {
        let mut slots: Vec<&Slot> = self.0.iter().collect();
        slots.sort_by_key(|s| std::cmp::Reverse(s.used));
        StoredFile {
            version: FILE_VERSION,
            folders: slots.into_iter().map(StoredFolder::of).collect(),
        }
    }
}

impl Serialize for Snapshot {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_file().serialize(serializer)
    }
}

/// The remembered views themselves, without GPUI or files: lookup and recording.
#[derive(Default)]
pub(crate) struct FolderViews {
    slots: HashMap<String, Slot>,
    clock: u64,
}

impl FolderViews {
    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    const fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// The remembered view for `path`, counting this as a use.
    #[cfg(test)]
    pub(crate) fn get(&mut self, path: &Path) -> Option<FolderView> {
        let now = self.tick();
        let slot = self.slots.get_mut(&folder_key(path))?;
        slot.used = now;
        Some(slot.view)
    }

    /// How `path` is to be shown: its own remembered view, or that of the nearest folder above it
    /// with "Also apply to subfolders" checked (see the module's rule). `None`: as the defaults in
    /// Settings say. Counts as a use of the folder the view comes from. String work over the path's
    /// few ancestors; the file system isn't asked.
    pub(crate) fn resolve(&mut self, path: &Path) -> Option<FolderView> {
        let now = self.tick();
        for (depth, dir) in path.ancestors().enumerate() {
            if dir.as_os_str().is_empty() {
                break;
            }
            if let Some(slot) = self.slots.get_mut(&folder_key(dir))
                && (depth == 0 || slot.subfolders)
            {
                slot.used = now;
                return Some(slot.view);
            }
        }
        None
    }

    /// Whether "Also apply to subfolders" is checked for `path`.
    pub(crate) fn for_subfolders(&self, path: &Path) -> bool {
        self.slots
            .get(&folder_key(path))
            .is_some_and(|slot| slot.subfolders)
    }

    /// Checks or unchecks it, for a folder that is remembered.
    pub(crate) fn set_for_subfolders(&mut self, path: &Path, on: bool) {
        if let Some(slot) = self.slots.get_mut(&folder_key(path)) {
            slot.subfolders = on;
        }
    }

    /// The remembered view for `path`, without counting it as a use.
    #[cfg(test)]
    pub(crate) fn peek(&self, path: &Path) -> Option<FolderView> {
        self.slots.get(&folder_key(path)).map(|s| s.view)
    }

    /// Remember `view` for `path`, whether it applies to its subfolders staying as it was.
    pub(crate) fn insert(&mut self, path: &Path, view: FolderView) {
        self.put(path.into(), view, None);
    }

    /// [`Self::insert`], with whether it applies to its subfolders where that is given.
    fn put(&mut self, path: Arc<Path>, view: FolderView, subfolders: Option<bool>) {
        let used = self.tick();
        let key = folder_key(&path);
        let subfolders =
            subfolders.unwrap_or_else(|| self.slots.get(&key).is_some_and(|slot| slot.subfolders));
        self.slots.insert(
            key,
            Slot {
                path,
                view,
                subfolders,
                used,
            },
        );
    }

    pub(crate) fn clear(&mut self) {
        self.slots.clear();
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot(self.slots.values().cloned().collect())
    }

    #[cfg(test)]
    fn to_file(&self) -> StoredFile {
        self.snapshot().to_file()
    }

    /// Rebuild from the file's list (most recent first). A folder listed twice (the file was
    /// edited by hand) keeps its first, most recent, entry.
    fn from_folders(folders: Vec<StoredFolder>) -> Self {
        let mut out = Self::default();
        out.slots.reserve(folders.len());
        for folder in folders.into_iter().rev() {
            out.put(
                folder.path.into(),
                FolderView {
                    view: folder.view,
                    icons: folder.icons,
                    column: folder.sort_by.column(),
                    ascending: !folder.descending,
                    then: then_keys(folder.sort_by.column(), &folder.then_by),
                    picked: Picked {
                        group: folder.group.as_ref().map(StoredGroup::grouping),
                        folders: folder.folders,
                        columns: folder.columns.as_ref().map(StoredColumns::columns),
                    },
                },
                Some(folder.subfolders),
            );
        }
        out
    }

    /// Lay `newer` (recorded before the file finished loading) over what was loaded.
    fn merge_newer(&mut self, newer: &Self) {
        let mut slots: Vec<&Slot> = newer.slots.values().collect();
        slots.sort_by_key(|slot| slot.used);
        for slot in slots {
            let checked = slot.subfolders.then_some(true);
            self.put(Arc::clone(&slot.path), slot.view, checked);
        }
    }
}

/// The views in the file as it is now, to only look at: nothing is copied aside or tried again,
/// and a file that isn't there or can't be read has none.
pub(crate) fn peek_file(path: &Path) -> FolderViews {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| json_store::object(&bytes, path))
        .map_or_default(|file| FolderViewStore::parse(file).value)
}

/// `%APPDATA%\Arke\folder_views.json`, next to the settings (string work only).
pub(crate) fn default_path() -> Option<PathBuf> {
    crate::paths::roaming_file("folder_views.json")
}

/// The app-wide memory. Tabs look up and record through it; it saves itself.
pub(crate) struct FolderViewStore {
    views: FolderViews,
    file: JsonFile<Snapshot>,
    /// Bumped by [`Self::clear`], so tabs showing a remembered view go back to the defaults
    resets: u64,
}

pub(crate) struct GlobalFolderViews(Entity<FolderViewStore>);

impl Global for GlobalFolderViews {}

impl JsonStore for FolderViewStore {
    const NAME: &'static str = "folder-views";
    const SAVE_DELAY: Option<Duration> = Some(SAVE_DELAY);
    /// The window already opens its folder the remembered way. A slow `%APPDATA%` doesn't hold it
    /// up: the views are applied once they arrive.
    const BEFORE_WINDOW: bool = true;
    type Read = FolderViews;
    type Written = Snapshot;

    fn parse(mut file: serde_json::Map<String, serde_json::Value>) -> Parsed<FolderViews> {
        let folders = json_store::entries(&mut file, "folders");
        Parsed {
            value: FolderViews::from_folders(folders.value),
            whole: folders.whole,
        }
    }

    fn file(&mut self) -> &mut JsonFile<Snapshot> {
        &mut self.file
    }

    fn to_write(&self) -> Snapshot {
        self.views.snapshot()
    }

    /// Anything recorded in the meantime is newer and wins; a reset in the meantime means the user
    /// wanted none of the old ones.
    fn was_read(&mut self, mut read: FolderViews, cx: &mut Context<Self>) {
        if self.resets == 0 {
            read.merge_newer(&self.views);
            self.views = read;
        }
        json_store::loaded(self, cx);
    }
}

impl FolderViewStore {
    /// Create the app-wide memory and read the file in the background. `path` is `None` to keep
    /// it in memory only (tests, benchmarks).
    pub(crate) fn init(path: Option<PathBuf>, cx: &mut App) -> Entity<Self> {
        let store = cx.new(|_| Self {
            views: FolderViews::default(),
            file: JsonFile::default(),
            resets: 0,
        });
        cx.set_global(GlobalFolderViews(store.clone()));
        json_store::open(&store, path, cx);
        store
    }

    /// The app-wide memory; created in memory only if nothing set it up (unit and GPUI tests).
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        match cx.try_global::<GlobalFolderViews>() {
            Some(g) => g.0.clone(),
            None => Self::init(None, cx),
        }
    }

    /// The app-wide memory as it is, for what is drawn from it; `None` before anything set it up.
    pub(crate) fn get(cx: &App) -> Option<&Self> {
        Some(cx.try_global::<GlobalFolderViews>()?.0.read(cx))
    }

    pub(crate) const fn loaded(&self) -> bool {
        self.file.is_loaded()
    }

    pub(crate) const fn resets(&self) -> u64 {
        self.resets
    }

    pub(crate) fn len(&self) -> usize {
        self.views.len()
    }

    /// How `path` is to be shown, its own view or that of a folder above it that applies to it
    /// ([`FolderViews::resolve`]; a use, for the order in the file). The new order is only kept in
    /// memory until the next save: opening a folder alone doesn't write the file.
    pub(crate) fn resolve(&mut self, path: &Path) -> Option<FolderView> {
        self.views.resolve(path)
    }

    /// Whether "Also apply to subfolders" is checked for `path`.
    pub(crate) fn for_subfolders(&self, path: &Path) -> bool {
        self.views.for_subfolders(path)
    }

    /// Checks or unchecks "Also apply to subfolders" for `path`, which is remembered, and saves
    /// soon. Doesn't notify, as [`Self::record`]: tabs in the folders inside change when they next
    /// open them.
    pub(crate) fn set_for_subfolders(&mut self, path: &Path, on: bool, cx: &mut Context<Self>) {
        self.views.set_for_subfolders(path, on);
        json_store::changed(self, cx);
    }

    /// The remembered view for `path` without touching the order.
    #[cfg(test)]
    pub(crate) fn peek(&self, path: &Path) -> Option<FolderView> {
        self.views.peek(path)
    }

    /// Remember `view` for `path` and save soon. Doesn't notify: open tabs don't change because
    /// another tab picked a view.
    pub(crate) fn record(&mut self, path: &Path, view: FolderView, cx: &mut Context<Self>) {
        self.views.insert(path, view);
        json_store::changed(self, cx);
    }

    /// Forget every folder ("Reset folder views").
    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        self.views.clear();
        self.resets += 1;
        json_store::changed(self, cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The folders in a file's contents that can be read.
    fn parse(bytes: &[u8], path: &Path) -> Option<Vec<StoredFolder>> {
        let mut file = json_store::object(bytes, path)?;
        Some(json_store::entries(&mut file, "folders").value)
    }

    fn fv(view: ViewMode, column: SortColumn, ascending: bool) -> FolderView {
        FolderView {
            view,
            icons: IconSize::default(),
            column,
            ascending,
            then: [None; MAX_SORT_KEYS - 1],
            picked: Picked::default(),
        }
    }

    fn icons() -> FolderView {
        fv(ViewMode::Icons, SortColumn::Name, true)
    }

    /// Case, trailing separators, forward slashes, `.`/`..` and `\\?\` all reach the same folder.
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
    fn keys_ignore_case_and_trailing_separators() {
        let key = |p: &str| folder_key(Path::new(p));
        let want = key(r"C:\Users\Me\Photos");
        for same in [
            r"c:\users\me\photos",
            r"C:\Users\Me\Photos\",
            r"C:\Users\Me\Photos\\",
            "C:/Users/Me/Photos/",
            r"C:\Users\Me\.\Photos",
            r"C:\Users\Me\Other\..\Photos",
            r"\\?\C:\Users\Me\Photos",
        ] {
            assert_eq!(key(same), want, "{same}");
        }
        assert_ne!(key(r"C:\Users\Me\Photos2"), want);
        assert_eq!(key(r"\\NAS\Share\Docs\"), key(r"\\nas\share\docs"));
        assert_eq!(key(r"\\?\UNC\nas\share\docs"), key(r"\\nas\share\docs"));
        assert_eq!(key(r"C:\"), key("c:/"), "drive roots too");
        // Non-ASCII names fold case as well (Windows does)
        assert_eq!(key(r"D:\Ärger"), key(r"d:\ärger"));
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
    fn records_and_looks_up_case_insensitively() {
        let mut views = FolderViews::default();
        assert_eq!(views.get(Path::new(r"C:\a")), None);
        views.insert(Path::new(r"C:\A\"), icons());
        assert_eq!(views.get(Path::new(r"c:\a")), Some(icons()));
        // Recording again replaces, doesn't add
        let size = fv(ViewMode::Details, SortColumn::Size, false);
        views.insert(Path::new(r"C:\a"), size);
        assert_eq!(views.len(), 1);
        assert_eq!(views.peek(Path::new(r"C:\A")), Some(size));
        views.clear();
        assert!(views.is_empty());
    }

    /// #2879: none is forgotten, and all come back from the file, the one used last at its top.
    #[test]
    fn every_folder_stays_however_many_there_are() {
        let p = |n: usize| PathBuf::from(format!("/f{n}"));
        let mut views = FolderViews::default();
        for n in 0..3000 {
            views.insert(&p(n), icons());
        }
        assert!(views.get(&p(0)).is_some());
        let file = views.to_file();
        assert_eq!(file.folders[0].path, p(0));
        assert_eq!(file.folders[1].path, p(2999));
        let back = FolderViews::from_folders(file.folders);
        assert_eq!(back.len(), 3000);
        for n in [0, 1, 1500, 2999] {
            assert!(back.peek(&p(n)).is_some(), "f{n}");
        }
    }

    /// The file lists folders most recent first, keeps the path as recorded, and comes back with
    /// the same order.
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
    fn file_round_trip_keeps_order_and_paths() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let dir = tmp_dir.path().to_path_buf();
        let path = dir.join("folder_views.json");
        let mut views = FolderViews::default();
        views.insert(Path::new(r"C:\Old"), icons());
        views.insert(
            Path::new(r"D:\Music"),
            fv(ViewMode::Columns, SortColumn::Modified, false),
        );
        json_store::write(&path, &views.to_file()).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        let music = text.find(r"D:\\Music").unwrap();
        let old = text.find(r"C:\\Old").unwrap();
        assert!(music < old, "most recent first:\n{text}");
        assert!(text.contains(r#""sort_by": "modified""#), "{text}");

        let mut back = peek_file(&path);
        assert_eq!(back.to_file(), views.to_file());
        assert_eq!(
            back.get(Path::new(r"d:\music\")),
            Some(fv(ViewMode::Columns, SortColumn::Modified, false))
        );

        // No file yet: empty
        std::fs::remove_file(&path).unwrap();
        assert!(peek_file(&path).is_empty());
    }

    /// Secondary sort keys survive the file; repeats and extras from a hand edit are dropped, and a
    /// view without them writes no `then_by` at all.
    #[test]
    fn secondary_sort_keys_round_trip() {
        let mut multi = fv(ViewMode::Details, SortColumn::Type, true);
        multi.then[0] = Some(SortKey {
            column: SortColumn::Size,
            ascending: false,
        });
        multi.then[1] = Some(SortKey {
            column: SortColumn::Attributes,
            ascending: true,
        });
        let mut views = FolderViews::default();
        views.insert(Path::new(r"C:\multi"), multi);
        views.insert(Path::new(r"C:\plain"), icons());
        let text = serde_json::to_string(&views.to_file()).unwrap();
        assert_eq!(text.matches("then_by").count(), 1, "{text}");
        assert!(text.contains(r#""sort_by":"attributes""#), "{text}");
        let mut back = FolderViews::from_folders(parse(text.as_bytes(), Path::new("x")).unwrap());
        assert_eq!(back.get(Path::new(r"C:\multi")), Some(multi));
        assert_eq!(back.get(Path::new(r"C:\plain")), Some(icons()));

        let edited = br#"{"folders": [{"path": "C:\\e", "view": "details", "sort_by": "name",
            "then_by": [{"sort_by": "name"}, {"sort_by": "size"}, {"sort_by": "size"},
                        {"sort_by": "type", "descending": true}, {"sort_by": "modified"}]}]}"#;
        let mut views = FolderViews::from_folders(parse(edited, Path::new("x")).unwrap());
        let view = views.get(Path::new(r"C:\e")).unwrap();
        assert_eq!(
            view.then,
            [
                Some(SortKey {
                    column: SortColumn::Size,
                    ascending: true
                }),
                Some(SortKey {
                    column: SortColumn::Type,
                    ascending: false
                }),
            ]
        );
    }

    /// A bad entry is skipped, a broken file is an error (logged by the caller), a BOM is fine,
    /// and a folder listed twice keeps its first (most recent) entry.
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
    fn tolerates_odd_files() {
        let path = Path::new("folder_views.json");
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(
            br#"{"version": 1, "folders": [
                {"path": "C:\\a", "view": "icons", "sort_by": "size", "descending": true},
                {"path": "C:\\b", "view": "hologram", "sort_by": "name"},
                {"path": "C:\\A", "view": "details", "sort_by": "name"},
                {"path": "C:\\c", "view": "columns", "sort_by": "type"}
            ]}"#,
        );
        let mut views = FolderViews::from_folders(parse(&bytes, path).unwrap());
        assert_eq!(views.len(), 2);
        assert_eq!(
            views.get(Path::new(r"C:\a")),
            Some(fv(ViewMode::Icons, SortColumn::Size, false))
        );
        assert_eq!(
            views.get(Path::new(r"C:\c")),
            Some(fv(ViewMode::Columns, SortColumn::Type, true)),
            "descending is optional"
        );
        let read = json_store::object(&bytes, path).unwrap();
        assert!(!FolderViewStore::parse(read).whole, "the one left out");
        assert!(parse(b"{not json", path).is_none());
        assert!(parse(b"{}", path).unwrap().is_empty());
    }

    /// The icon size round-trips; old files without it and unknown sizes get large icons.
    #[test]
    fn icon_sizes_are_kept_and_old_files_get_large() {
        let mut views = FolderViews::default();
        let small = FolderView {
            icons: IconSize::SMALL,
            ..icons()
        };
        views.insert(Path::new(r"C:\pics"), small);
        let json = serde_json::to_vec(&views.to_file()).unwrap();
        let path = Path::new("folder_views.json");
        let mut back = FolderViews::from_folders(parse(&json, path).unwrap());
        assert_eq!(back.get(Path::new(r"C:\pics")), Some(small));
        let old = br#"{"version": 1, "folders": [
            {"path": "C:\\a", "view": "icons", "sort_by": "name"},
            {"path": "C:\\b", "view": "icons", "icons": "gigantic", "sort_by": "name"},
            {"path": "C:\\c", "view": "icons", "icons": "extra_large", "sort_by": "name"},
            {"path": "C:\\d", "view": "icons", "icons": 132, "sort_by": "name"}
        ]}"#;
        let mut views = FolderViews::from_folders(parse(old, path).unwrap());
        assert_eq!(
            views.get(Path::new(r"C:\a")).map(|v| v.icons),
            Some(IconSize::LARGE)
        );
        assert_eq!(
            views.get(Path::new(r"C:\b")).map(|v| v.icons),
            Some(IconSize::LARGE)
        );
        assert_eq!(
            views.get(Path::new(r"C:\c")).map(|v| v.icons),
            Some(IconSize::EXTRA_LARGE)
        );
        assert_eq!(
            views.get(Path::new(r"C:\d")).map(|v| v.icons),
            Some(IconSize::from_px(132.)),
            "a slider size in between"
        );
        // A size in between round-trips too.
        let between = FolderView {
            icons: IconSize::from_px(132.),
            ..icons()
        };
        let mut views = FolderViews::default();
        views.insert(Path::new(r"C:\pics"), between);
        let json = serde_json::to_vec(&views.to_file()).unwrap();
        assert!(String::from_utf8_lossy(&json).contains(r#""icons":132"#));
        let mut back = FolderViews::from_folders(parse(&json, path).unwrap());
        assert_eq!(back.get(Path::new(r"C:\pics")), Some(between));
    }

    /// Recorded before the file finished loading: kept, and newer than what was on disk.
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
    fn records_made_while_loading_win() {
        let mut loaded = FolderViews::default();
        loaded.insert(Path::new(r"C:\a"), icons());
        loaded.insert(Path::new(r"C:\b"), icons());
        let mut early = FolderViews::default();
        let details = fv(ViewMode::Details, SortColumn::Name, false);
        early.insert(Path::new(r"C:\A"), details);
        loaded.merge_newer(&early);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.peek(Path::new(r"C:\a")), Some(details));
        assert_eq!(
            loaded.to_file().folders[0].path,
            PathBuf::from(r"C:\A"),
            "most recent first"
        );
    }

    fn grouped_by(by: Option<SortColumn>) -> Grouping {
        Grouping {
            on: true,
            by,
            folders_own: false,
        }
    }

    /// #2078, #2116: a folder's view is its own unless its box is checked; then every folder
    /// below without one of its own takes all of it. A folder in between with a view but no
    /// check is passed over, one that is checked takes over from there down.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_checked_folder_reaches_every_folder_below_it() {
        let mut views = FolderViews::default();
        let deep = Path::new(r"c:\a\b\c\d");
        assert_eq!(views.resolve(deep), None);
        let mut top = fv(ViewMode::Icons, SortColumn::Size, false);
        top.picked.folders = Some(FolderOrder::Mixed);
        top.picked.group = Some(grouped_by(None));
        views.insert(Path::new(r"C:\a"), top);
        assert_eq!(views.resolve(Path::new(r"C:\a")), Some(top));
        assert_eq!(views.resolve(deep), None, "unchecked: for itself only");

        views.set_for_subfolders(Path::new(r"C:\A\"), true);
        assert!(views.for_subfolders(Path::new(r"C:\a")));
        assert_eq!(views.resolve(deep), Some(top), "all of it, grouping too");

        // One in between has its own view: the others go on following the top.
        let middle = fv(ViewMode::Details, SortColumn::Modified, false);
        views.insert(Path::new(r"C:\a\b"), middle);
        assert_eq!(
            views.resolve(Path::new(r"C:\a\b")),
            Some(middle),
            "nothing of the top's is mixed in"
        );
        assert_eq!(views.resolve(deep), Some(top));
        views.set_for_subfolders(Path::new(r"C:\a\b"), true);
        assert_eq!(views.resolve(deep), Some(middle), "the nearest checked one");

        // Another view picked there keeps the check.
        views.insert(Path::new(r"C:\a\b"), icons());
        assert_eq!(views.resolve(deep), Some(icons()));
        views.set_for_subfolders(Path::new(r"C:\a\b"), false);
        views.set_for_subfolders(Path::new(r"C:\a"), false);
        assert_eq!(views.resolve(deep), None);
        // Elsewhere: nothing.
        views.set_for_subfolders(Path::new(r"C:\a"), true);
        assert_eq!(views.resolve(Path::new(r"D:\a\b")), None);
        assert_eq!(views.resolve(Path::new(r"C:\ab")), None);
    }

    /// The check is saved, left out where it isn't set, and unchecked in files from before it: no
    /// folder remembered by an older Arke reaches the ones inside it.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn the_check_for_subfolders_round_trips_and_old_files_have_none() {
        let path = Path::new("folder_views.json");
        let mut views = FolderViews::default();
        views.insert(Path::new(r"C:\tree"), icons());
        views.set_for_subfolders(Path::new(r"C:\tree"), true);
        views.insert(Path::new(r"C:\plain"), icons());
        let text = serde_json::to_string(&views.to_file()).unwrap();
        assert_eq!(text.matches(r#""subfolders":true"#).count(), 1, "{text}");
        assert_eq!(text.matches("subfolders").count(), 1, "{text}");
        let mut back = FolderViews::from_folders(parse(text.as_bytes(), path).unwrap());
        assert_eq!(back.resolve(Path::new(r"C:\tree\in")), Some(icons()));
        assert_eq!(back.resolve(Path::new(r"C:\plain\in")), None);

        let old = br#"{"version": 1, "folders": [
            {"path": "C:\\old", "view": "icons", "sort_by": "name"},
            {"path": "C:\\odd", "view": "icons", "sort_by": "name", "subfolders": "yes"}
        ]}"#;
        let mut views = FolderViews::from_folders(parse(old, path).unwrap());
        assert_eq!(
            views.len(),
            2,
            "one that can't be read drops only the check"
        );
        for dir in [r"C:\old", r"C:\odd"] {
            assert!(!views.for_subfolders(Path::new(dir)), "{dir}");
            assert_eq!(views.resolve(&Path::new(dir).join("in")), None, "{dir}");
        }

        // A view picked before the file was read keeps the check that was in it.
        let mut early = FolderViews::default();
        let details = fv(ViewMode::Details, SortColumn::Name, false);
        early.insert(Path::new(r"C:\tree"), details);
        back.merge_newer(&early);
        assert_eq!(back.resolve(Path::new(r"C:\tree\in")), Some(details));
    }

    /// A folder whose subfolders are opened counts as used, though it isn't opened itself.
    #[test]
    fn opening_a_subfolder_uses_the_folder_it_follows() {
        let mut views = FolderViews::default();
        let tree = Path::new("/tree");
        views.insert(tree, icons());
        views.set_for_subfolders(tree, true);
        views.insert(Path::new("/one"), icons());
        assert!(views.resolve(Path::new("/tree/in")).is_some());
        assert_eq!(views.to_file().folders[0].path, tree);
    }

    /// Grouping, folder order and columns survive the file, are left out when not set, and one
    /// that can't be read drops only itself.
    #[test]
    fn picked_settings_round_trip() {
        use crate::prefs::{Col, FolderColumns};
        let mut columns = FolderColumns::from_keys(&[], &[], &[]);
        columns.set_shown(Col::Size, true);
        columns.set_shown(Col::Dimensions, true);
        columns.set_width(Col::Size, Some(gpui::px(140.)));
        let mut set = fv(ViewMode::Details, SortColumn::Name, true);
        set.picked = Picked {
            group: Some(Grouping {
                on: true,
                by: Some(SortColumn::Modified),
                folders_own: true,
            }),
            folders: Some(FolderOrder::AlwaysFirst),
            columns: Some(columns),
        };
        let mut views = FolderViews::default();
        views.insert(Path::new(r"C:\set"), set);
        views.insert(Path::new(r"C:\plain"), icons());
        let text = serde_json::to_string(&views.to_file()).unwrap();
        assert_eq!(text.matches("\"group\"").count(), 1, "{text}");
        assert!(text.contains(r#""folders":"always_first""#), "{text}");
        let mut back = FolderViews::from_folders(parse(text.as_bytes(), Path::new("x")).unwrap());
        assert_eq!(back.get(Path::new(r"C:\set")), Some(set));
        assert_eq!(back.get(Path::new(r"C:\plain")), Some(icons()));
        let shown = back
            .get(Path::new(r"C:\set"))
            .and_then(|v| v.picked.columns)
            .unwrap();
        assert!(shown.shown(Col::Size) && shown.shown(Col::Dimensions));
        assert!(!shown.shown(Col::Modified));
        assert_eq!(shown.user_width(Col::Size), Some(gpui::px(140.)));

        let odd = br#"{"folders": [{"path": "C:\\o", "view": "details", "sort_by": "name",
            "group": {"on": true, "by": "hologram"}, "folders": "sideways",
            "columns": {"shown": ["size", "nonsense"], "widths": {"size": 90}}}]}"#;
        let mut views = FolderViews::from_folders(parse(odd, Path::new("x")).unwrap());
        let view = views.get(Path::new(r"C:\o")).unwrap();
        assert_eq!(
            view.picked.group, None,
            "an unknown column drops the grouping"
        );
        assert_eq!(view.picked.folders, None);
        let columns = view.picked.columns.unwrap();
        assert!(columns.shown(Col::Size) && !columns.shown(Col::Type));
        assert_eq!(columns.order(), Col::MOVABLE, "no order: the default one");
    }
}
