// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! How Arke was last used, apart from the settings: the folders visited lately, every open
//! window's tabs and place, and where the Properties window was. Kept in `session.json` beside
//! `settings.json` (in neither a settings export nor a backup: it holds this computer's paths).
//!
//! It changes with every folder opened and every window moved or switched to, so it is never
//! written as it changes, only when Arke may not be used for a while or may end: no Arke window is
//! in front any more, a window closes, the last one goes (background mode), Arke quits (also when
//! Windows ends the session), the system goes to sleep, or a panic is about to end the process
//! ([`save_soon`], [`SessionKeeper::save_blocking`], [`SessionKeeper::save_after_panic`]). Each
//! time it is written only if it differs from what the file holds. What a hard crash or a power cut
//! takes is what changed since the last of those moments: a few folders and tabs, never a setting.
//!
//! Versions before 0.14.2 kept all this in `settings.json`, which every folder opened rewrote.
//! The first start of this version moves it out ([`read_at_start`]); an older version run since
//! puts its own back there, and the next start moves that out again.

use std::hash::Hasher as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use gpui::App;
use parking_lot::{Mutex, MutexGuard};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::json_store::{self, Parsed};
use crate::settings::{
    NET_PLACES_MAX, PropertiesPlace, RECENT_MAX, RESTORED_WINDOWS_MAX, Session, SessionTab,
    SessionWindow, SettingsStore, WindowPlace,
};

/// The keys versions before 0.14.2 kept this state under in `settings.json`. Dropped from the
/// settings when they are read (they are never kept as unknown keys), and moved here.
pub(crate) const OLD_KEYS: [&str; 6] = [
    "recent",
    "net_places",
    // The first window's tabs, which versions before 0.7 read as the whole last session.
    "session",
    "session_windows",
    "window",
    "properties_window",
];

/// Whether a `settings.json` (its contents) was written by a version before 0.14.2, which kept
/// this state in it. A look for the keys in quotes, which spares reading the file a second time.
pub(crate) fn in_old_settings(bytes: &[u8]) -> bool {
    OLD_KEYS.iter().any(|key| {
        let key = key.as_bytes();
        bytes
            .windows(key.len() + 2)
            .any(|w| w[0] == b'"' && w[w.len() - 1] == b'"' && &w[1..w.len() - 1] == key)
    })
}

/// How many times a drag is told of the shelf ([`SessionState::shelf_hints`]).
pub(crate) const SHELF_HINTS_MAX: u8 = 3;

/// What is kept of how Arke was last used.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub(crate) struct SessionState {
    /// Folders visited, newest first (the path bar's list, Ctrl+T, the palette, the jump list).
    pub(crate) recent: Vec<PathBuf>,
    /// Network shares opened (`\\server\share`), the one used last first, at most
    /// [`NET_PLACES_MAX`]: the sidebar's Network section, Home's network cards, and what global
    /// search's auto mode indexes. The ones the user took out of the list are a setting
    /// (`Settings::net_places_removed`).
    pub(crate) net_places: Vec<PathBuf>,
    /// Every window open when Arke last quit, the one used last first, for "New windows open to:
    /// Last tabs" (`session.rs`).
    pub(crate) session_windows: Vec<SessionWindow>,
    /// Where the last window was, and its size.
    pub(crate) window: Option<WindowPlace>,
    /// Where the last Properties window was, and its size.
    pub(crate) properties_window: Option<PropertiesPlace>,
    /// How often a drag was told of the shelf (`workspace/shelf_hint.rs`); at
    /// [`SHELF_HINTS_MAX`] it is told no more, which using the shelf makes it at once.
    pub(crate) shelf_hints: u8,
    /// Keys this version doesn't know, such as a later version's: kept and written back as they
    /// were.
    #[serde(flatten)]
    pub(crate) other: serde_json::Map<String, serde_json::Value>,
}

/// Puts `key`'s value into `slot`. A value that can't be read leaves the default and is logged:
/// one broken part doesn't lose the rest.
fn take<T: DeserializeOwned>(
    keys: &mut serde_json::Map<String, serde_json::Value>,
    key: &str,
    slot: &mut T,
) -> bool {
    let Some(value) = keys.remove(key) else {
        return false;
    };
    match serde_json::from_value(value) {
        Ok(value) => *slot = value,
        Err(err) => log::warn!("session: {key} can't be read, left out ({err})"),
    }
    true
}

impl SessionState {
    /// The state in a file's object.
    fn from_keys(mut keys: serde_json::Map<String, serde_json::Value>) -> Self {
        let mut state = Self::default();
        take(&mut keys, "recent", &mut state.recent);
        take(&mut keys, "net_places", &mut state.net_places);
        take(&mut keys, "session_windows", &mut state.session_windows);
        take(&mut keys, "window", &mut state.window);
        take(&mut keys, "properties_window", &mut state.properties_window);
        take(&mut keys, "shelf_hints", &mut state.shelf_hints);
        state.other = keys;
        state.drop_empty_places();
        state
    }

    /// Drops the places without a size that 0.14.2-rc.1 saved for a window closed from its title
    /// bar (#1754): such a window opens where one without a saved place does.
    fn drop_empty_places(&mut self) {
        let real = |place: &WindowPlace| place.width > 0. && place.height > 0.;
        self.window = self.window.take().filter(real);
        for window in &mut self.session_windows {
            window.place = window.place.take().filter(real);
        }
    }

    /// The state in `session.json`'s contents; `None` when they aren't a JSON object.
    fn parse(bytes: &[u8]) -> Option<Self> {
        let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        match serde_json::from_slice::<serde_json::Value>(bytes) {
            Ok(serde_json::Value::Object(keys)) => Some(Self::from_keys(keys)),
            Ok(_) => {
                log::warn!("session file is not an object, starting afresh");
                None
            }
            Err(err) => {
                log::warn!("session file can't be read, starting afresh ({err})");
                None
            }
        }
    }

    /// Takes what an older version's `settings.json` (its contents) holds of this state, each part
    /// it has in place of this one's: a file that still has any was written by a version before
    /// this one, so after this state was last saved. Returns whether it had any.
    fn take_from_old_settings(&mut self, bytes: &[u8]) -> bool {
        // Settings files of this version have none of the keys.
        if !in_old_settings(bytes) {
            return false;
        }
        let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        let Ok(serde_json::Value::Object(mut keys)) = serde_json::from_slice(bytes) else {
            return false;
        };
        let mut found = false;
        found |= take(&mut keys, "recent", &mut self.recent);
        if take(&mut keys, "net_places", &mut self.net_places) {
            found = true;
            // Versions before 0.11.1 also remembered WSL paths as network shares.
            self.net_places
                .retain(|p| arke_core::net::server_of(p).is_some());
        }
        found |= take(&mut keys, "window", &mut self.window);
        found |= take(&mut keys, "properties_window", &mut self.properties_window);
        let mut windows: Vec<SessionWindow> = Vec::new();
        if take(&mut keys, "session_windows", &mut windows) {
            found = true;
            self.session_windows = windows;
        }
        // Settings from before 0.7 kept one window's tabs and the last place: they become the one
        // window of the last session.
        let mut first = Session::default();
        if take(&mut keys, "session", &mut first) {
            found = true;
            if self.session_windows.is_empty() && !first.tabs.is_empty() {
                self.session_windows = vec![SessionWindow {
                    session: first,
                    place: self.window.clone(),
                    taskbar: None,
                }];
            }
        }
        found
    }

    /// Puts `path` first in the recent folders, unless remembering them is off (`on`, the
    /// setting). Returns whether that changed them.
    pub(crate) fn remember(&mut self, path: &Path, on: bool) -> bool {
        if !on || self.recent.first().map(PathBuf::as_path) == Some(path) {
            return false;
        }
        self.recent.retain(|p| p != path);
        self.recent.insert(0, path.to_path_buf());
        self.recent.truncate(RECENT_MAX);
        true
    }

    /// Arke renamed items: the recent folders that are one of them, or inside one, go on to the
    /// new path (#3045), once each. Returns whether that changed them.
    pub(crate) fn follow_renames(&mut self, renames: &crate::workspace::Renames) -> bool {
        let mut followed = false;
        for path in &mut self.recent {
            if let Some(new) = renames.rebased(path) {
                *path = new;
                followed = true;
            }
        }
        if followed {
            let mut seen = std::collections::HashSet::new();
            self.recent.retain(|p| seen.insert(arke_core::path::key(p)));
        }
        followed
    }

    /// Something was put on the shelf: whoever did it needs no telling of it. Returns whether that
    /// changed anything.
    pub(crate) fn shelf_used(&mut self) -> bool {
        std::mem::replace(&mut self.shelf_hints, SHELF_HINTS_MAX) != SHELF_HINTS_MAX
    }

    /// Puts the share root of a network location that was opened first in the network list,
    /// unless remembering folders is off (`on`) or the user took the share out of the list
    /// (`removed`). The one used least recently goes when the list is full. Only real SMB
    /// servers: WSL distros and localhost already have their own place under This PC. Returns
    /// whether that changed the list.
    pub(crate) fn remember_share(&mut self, path: &Path, on: bool, removed: &[PathBuf]) -> bool {
        if !on || arke_core::net::server_of(path).is_none() {
            return false;
        }
        let Some(share) = arke_core::net::share_root(path) else {
            return false;
        };
        if self.net_places.first() == Some(&share)
            || removed.iter().any(|p| arke_core::path::same(p, &share))
        {
            return false;
        }
        self.net_places
            .retain(|p| !arke_core::path::same(p, &share));
        self.net_places.insert(0, share);
        self.net_places.truncate(NET_PLACES_MAX);
        true
    }

    /// Takes a share out of the network list (the setting that keeps it out is
    /// `Settings::forget_share`). Returns whether it was in it.
    pub(crate) fn forget_share(&mut self, share: &Path) -> bool {
        let before = self.net_places.len();
        self.net_places.retain(|p| !arke_core::path::same(p, share));
        self.net_places.len() != before
    }

    /// Drops the copies of a share a file saved by 0.11.1 holds (the same share in another letter
    /// case or with a trailing separator), keeping the newest, and the ones the user removed
    /// (`removed`). Returns whether any went.
    pub(crate) fn tidy_shares(&mut self, removed: &[PathBuf]) -> bool {
        let before = self.net_places.len();
        let mut seen = std::collections::HashSet::new();
        self.net_places.retain(|p| {
            let key = arke_core::path::key(p);
            !removed.iter().any(|r| arke_core::path::key(r) == key) && seen.insert(key)
        });
        self.net_places.len() != before
    }

    /// The windows of the last session that have something to restore, the one used last first;
    /// at most [`RESTORED_WINDOWS_MAX`].
    pub(crate) fn last_windows(&self) -> Vec<SessionWindow> {
        self.session_windows
            .iter()
            .filter(|w| w.first_folder().is_some())
            .take(RESTORED_WINDOWS_MAX)
            .cloned()
            .collect()
    }

    /// Whether the window used last showed two folders beside each other when it was saved.
    pub(crate) fn last_window_split(&self) -> bool {
        let last = self
            .session_windows
            .iter()
            .find(|w| w.first_folder().is_some());
        last.is_some_and(|w| w.session.shows_two())
    }

    /// The pinned tabs of the last session's windows, in order: they come back at every start,
    /// whatever the start location is, as in a browser (#298). A tab pinned in two windows on the
    /// same folders comes back once. One on Home or another page comes back on it: that is what was
    /// pinned (#2604), as going elsewhere from a pinned tab opens a tab of its own. Settings, the
    /// Recycle Bin and the shelf are open once in a window, whatever folder is under them.
    pub(crate) fn last_pinned_tabs(&self) -> Session {
        let mut tabs: Vec<SessionTab> = Vec::new();
        for tab in self
            .last_windows()
            .iter()
            .flat_map(|w| w.session.tabs.iter())
            .filter(|t| t.pinned)
        {
            if !tabs.iter().any(|t| t.same_pin(tab)) {
                tabs.push(tab.clone());
            }
        }
        Session {
            tabs,
            active: 0,
            workspace: None,
            split: None,
            other: serde_json::Map::new(),
        }
    }

    /// What the file holds for this state, as this version writes it.
    fn encode(&self) -> serde_json::Result<Vec<u8>> {
        serde_json::to_vec_pretty(self)
    }
}

/// Tells two versions of the file apart without keeping a copy of the last one written.
fn hash_of(bytes: &[u8]) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    hasher.write(bytes);
    hasher.finish()
}

/// `session.json` beside the settings file at `settings`.
pub(crate) fn path_beside(settings: &Path) -> PathBuf {
    settings.with_file_name("session.json")
}

/// The state read at startup ([`read_at_start`]).
pub(crate) struct Loaded {
    pub(crate) state: SessionState,
    /// What the file holds, as [`hash_of`] says of this version's writing of it; `None` without a
    /// file.
    written: Option<u64>,
    /// The file holds a session that couldn't be read, nor copied aside: it is left as it is, and
    /// this run's session isn't written.
    leave_file: bool,
    /// The settings file had the state of a version before this one, which is in the session file
    /// now: the settings file is to be written again without it.
    pub(crate) moved_out_of_settings: bool,
}

/// Reads the state at startup, off the UI thread: `session.json` at `path`, with what the settings
/// file's contents (`settings`, when it could be read) still hold of it in place of its own (see
/// [`SessionState::take_from_old_settings`]). That is written to `session.json` at once, so the
/// settings file can be written without it: the folders and tabs are in one file or the other at
/// every moment, whatever stops Arke in between.
pub(crate) fn read_at_start(path: &Path, settings: Option<&[u8]>) -> Loaded {
    from_contents(path, json_store::bytes(path), settings)
}

/// [`read_at_start`] with what reading `session.json` gave ([`json_store::bytes`]): `None` without
/// a file, an error for one that can't be read now. A broken one is copied aside
/// (`json_store.rs`).
pub(crate) fn from_contents(
    path: &Path,
    contents: std::io::Result<Option<Vec<u8>>>,
    settings: Option<&[u8]>,
) -> Loaded {
    let (read, leave_file) = match contents {
        Ok(bytes) => {
            let read = json_store::understood(path, bytes.as_deref(), |bytes| {
                SessionState::parse(bytes).map(|state| Parsed {
                    value: Some(state),
                    whole: true,
                })
            });
            (read.value, read.uncopied)
        }
        Err(err) => {
            log::warn!(
                "the last session {} can't be read, and this one won't be saved: {err}",
                path.display()
            );
            (None, true)
        }
    };
    // What the file holds counts as this version would write it: a file only laid out another way
    // isn't written again for that.
    let mut written = read
        .as_ref()
        .and_then(|state| state.encode().ok())
        .map(|bytes| hash_of(&bytes));
    let mut state = read.unwrap_or_default();
    let taken = settings.is_some_and(|bytes| state.take_from_old_settings(bytes));
    let mut moved = false;
    if taken && !leave_file {
        match state
            .encode()
            .map(|bytes| (json_store::write_bytes(path, &bytes), bytes))
        {
            Ok((Ok(()), bytes)) => {
                written = Some(hash_of(&bytes));
                moved = true;
                log::info!("moved the recent folders and the last session out of the settings");
            }
            Ok((Err(err), _)) => log::warn!(
                "the last session stays in the settings, {} can't be written: {err}",
                path.display()
            ),
            Err(err) => log::warn!("the last session stays in the settings: {err}"),
        }
    }
    Loaded {
        state,
        written,
        leave_file,
        moved_out_of_settings: moved,
    }
}

/// The app's [`SessionState`] and its file. Cheap to clone: every clone is the same state.
#[derive(Clone)]
pub(crate) struct SessionKeeper(Arc<Shared>);

struct Shared {
    /// `None` keeps it in memory only (tests, benchmarks).
    path: Option<PathBuf>,
    state: Mutex<SessionState>,
    /// Changed since it was last put into the file, or found the same as what the file holds.
    changed: AtomicBool,
    /// The file has been read: a write before then would replace the user's last session with
    /// what this start has seen of one. Stays off when it never could be
    /// ([`Loaded::leave_file`]).
    loaded: AtomicBool,
    /// What the file holds ([`hash_of`]); `None` when unknown. Held for each write, so writes go
    /// one after another and a newer state is never overwritten by an older one.
    written: Mutex<Option<u64>>,
    /// Files written so far (the tests count them).
    writes: AtomicU64,
}

impl SessionKeeper {
    /// The state on `path` (`None`: memory only), empty until [`Self::set_loaded`].
    pub(crate) fn new(path: Option<PathBuf>) -> Self {
        Self(Arc::new(Shared {
            path,
            state: Mutex::new(SessionState::default()),
            changed: AtomicBool::new(false),
            loaded: AtomicBool::new(false),
            written: Mutex::new(None),
            writes: AtomicU64::new(0),
        }))
    }

    /// The state, to read. Held only for the statement that reads it: a second lock in the same
    /// one (such as [`Self::change`]) would wait forever.
    pub(crate) fn get(&self) -> MutexGuard<'_, SessionState> {
        self.0.state.lock()
    }

    /// Changes the state. It is written at the next moment that saves it ([`save_soon`]), never
    /// now.
    pub(crate) fn change<R>(&self, f: impl FnOnce(&mut SessionState) -> R) -> R {
        let out = f(&mut self.0.state.lock());
        self.0.changed.store(true, Ordering::Release);
        out
    }

    /// Changes the state with `f`, which says whether it changed anything; returns that. Like
    /// [`Self::change`], it is written at the next moment that saves it.
    pub(crate) fn change_if(&self, f: impl FnOnce(&mut SessionState) -> bool) -> bool {
        let changed = f(&mut self.0.state.lock());
        if changed {
            self.0.changed.store(true, Ordering::Release);
        }
        changed
    }

    /// Puts a folder that was opened first in the recent folders ([`SessionState::remember`]).
    pub(crate) fn remember(&self, path: &Path, on: bool) {
        self.change_if(|st| st.remember(path, on));
    }

    /// The file was read: `loaded` is the state from now on, with the folders visited since the
    /// start (`remember_on`: whether they are remembered) put back in front.
    pub(crate) fn set_loaded(&self, loaded: Loaded, remember_on: bool) {
        let Loaded {
            mut state,
            written,
            leave_file,
            ..
        } = loaded;
        let mut current = self.0.state.lock();
        let mut changed = false;
        for path in current.recent.iter().rev() {
            changed |= state.remember(path, remember_on);
        }
        *current = state;
        drop(current);
        *self.0.written.lock() = written;
        // Only what this start added is new: what was read is in the file already.
        self.0.changed.store(changed, Ordering::Release);
        self.0.loaded.store(!leave_file, Ordering::Release);
    }

    /// Pretends the file was read, keeping the state as it is (tests use memory-only settings).
    #[cfg(test)]
    pub(crate) fn mark_loaded(&self) {
        self.0.loaded.store(true, Ordering::Release);
    }

    /// Whether a save now would have anything to do.
    fn wants_saving(&self) -> bool {
        self.0.path.is_some()
            && self.0.loaded.load(Ordering::Acquire)
            && self.0.changed.load(Ordering::Acquire)
    }

    /// Writes what changed on a thread of its own; nothing (not even a thread) when nothing did.
    pub(crate) fn save_in_background(&self) {
        if !self.wants_saving() {
            return;
        }
        let shared = Arc::clone(&self.0);
        let _ = std::thread::Builder::new()
            .name("session-save".into())
            .spawn(move || shared.write(true));
    }

    /// Writes what changed, waiting for a write already under way. Not for the UI thread.
    pub(crate) fn save_blocking(&self) {
        if self.wants_saving() {
            self.0.write(true);
        }
    }

    /// Writes what changed from a panic about to end the process, whatever thread it is on. Gives
    /// up rather than wait: the panic may have struck while the state or the file was in use.
    pub(crate) fn save_after_panic(&self) {
        if self.wants_saving() {
            self.0.write(false);
        }
    }

    /// Files written so far.
    #[cfg(test)]
    pub(crate) fn writes(&self) -> u64 {
        self.0.writes.load(Ordering::Acquire)
    }
}

impl Shared {
    /// Writes the state if it changed and differs from what the file holds. `wait`: wait for the
    /// state and for a write under way, else give up when either is in use.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "`written` is held for the whole write so writes go one at a time; the state is \
                  let go as soon as it is encoded"
    )]
    fn write(&self, wait: bool) {
        let Some(path) = &self.path else {
            return;
        };
        let written = if wait {
            Some(self.written.lock())
        } else {
            self.written.try_lock()
        };
        let Some(mut written) = written else {
            return;
        };
        if !self.changed.swap(false, Ordering::AcqRel) {
            return;
        }
        let state = if wait {
            Some(self.state.lock())
        } else {
            self.state.try_lock()
        };
        let Some(state) = state else {
            self.changed.store(true, Ordering::Release);
            return;
        };
        let bytes = state.encode();
        drop(state);
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(err) => {
                log::warn!("the session can't be written: {err}");
                return;
            }
        };
        let hash = hash_of(&bytes);
        if *written == Some(hash) {
            return;
        }
        match json_store::write_bytes(path, &bytes) {
            Ok(()) => {
                *written = Some(hash);
                self.writes.fetch_add(1, Ordering::AcqRel);
            }
            Err(err) => {
                log::warn!("failed to write the session {}: {err}", path.display());
                // Tried again at the next moment that saves it.
                self.changed.store(true, Ordering::Release);
            }
        }
    }
}

/// Arke may not be used for a while, or may end without warning (no Arke window in front any
/// more, a window closed, the system going to sleep): what changed of the last session and of
/// everything else with a file of its own (`json_store.rs`: the workspaces that keep up with their
/// windows, the search history and the rest) goes into their files, in the background, and the
/// jump list gets the recent folders. The one place that saves them all; nothing is written when
/// nothing changed.
pub(crate) fn save_soon(cx: &mut App) {
    if let Some(store) = SettingsStore::try_global(cx) {
        let store = store.read(cx);
        store.state.save_in_background();
        store.read_again();
    }
    json_store::save_all(cx);
    crate::follow_settings::update_jump_list(cx);
}

/// "Clear history" (the path bar's list and its menu): the recent folders are forgotten, and
/// written so at once, as any choice the user makes, the jump list's too.
pub(crate) fn clear_recent_folders(cx: &mut App) {
    SettingsStore::global(cx)
        .read(cx)
        .state
        .change(|st| st.recent.clear());
    save_soon(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(path: &str) -> PathBuf {
        PathBuf::from(path)
    }

    fn tab(path: &str, pinned: bool) -> SessionTab {
        SessionTab {
            panes: vec![p(path)],
            active_pane: 0,
            ratio: 0.5,
            pinned,
            name: None,
            synced: false,
            home: false,
            page: None,
            expanded: Vec::new(),
            searches: Vec::new(),
            other: serde_json::Map::new(),
        }
    }

    fn window(paths: &[&str]) -> SessionWindow {
        SessionWindow {
            session: Session {
                tabs: paths.iter().map(|path| tab(path, false)).collect(),
                ..Session::default()
            },
            place: None,
            taskbar: None,
        }
    }

    fn place(x: f32) -> WindowPlace {
        WindowPlace {
            x,
            y: 2.,
            width: 800.,
            height: 600.,
            maximized: false,
            other: serde_json::Map::new(),
        }
    }

    fn dir() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        let session = path_beside(&settings);
        (dir, settings, session)
    }

    #[test]
    fn a_saved_place_without_a_size_is_dropped() {
        let read = |width: f32, height: f32| {
            let saved = WindowPlace {
                width,
                height,
                ..place(8.)
            };
            let state = SessionState {
                window: Some(saved.clone()),
                session_windows: vec![SessionWindow {
                    place: Some(saved),
                    ..window(&["C:\\a"])
                }],
                ..SessionState::default()
            };
            SessionState::parse(&serde_json::to_vec(&state).unwrap()).unwrap()
        };
        // What 0.14.2-rc.1 wrote: an empty rectangle less the window's borders.
        let broken = read(-16., -8.);
        assert_eq!(broken.window, None);
        assert_eq!(broken.session_windows[0].place, None);
        assert_eq!(broken.session_windows[0].session.tabs.len(), 1);

        let good = read(800., 600.);
        assert!(good.window.is_some());
        assert!(good.session_windows[0].place.is_some());
    }

    /// A keeper on `path`, read as a start reads it.
    fn start(path: &Path, settings: Option<&[u8]>) -> (SessionKeeper, bool) {
        let keeper = SessionKeeper::new(Some(path.to_path_buf()));
        let loaded = read_at_start(path, settings);
        let moved = loaded.moved_out_of_settings;
        keeper.set_loaded(loaded, true);
        (keeper, moved)
    }

    #[test]
    fn recent_folders_are_newest_first_once_each_and_only_while_remembered() {
        let mut s = SessionState::default();
        assert!(s.remember(Path::new(r"C:\a"), true));
        assert!(s.remember(Path::new(r"C:\b"), true));
        assert!(!s.remember(Path::new(r"C:\b"), true), "already first");
        assert!(s.remember(Path::new(r"C:\a"), true));
        assert_eq!(s.recent, [p(r"C:\a"), p(r"C:\b")]);
        assert!(!s.remember(Path::new(r"C:\c"), false), "off");
        for i in 0..RECENT_MAX + 5 {
            s.remember(&p(&format!(r"C:\{i}")), true);
        }
        assert_eq!(s.recent.len(), RECENT_MAX);
    }

    /// Opening folders and moving windows only changes memory: nothing is written until a moment
    /// that saves it, which writes once, and not again while nothing changed.
    #[test]
    fn changes_are_written_only_when_saved_and_only_when_they_differ() {
        let (_dir, _, path) = dir();
        let (keeper, _) = start(&path, None);
        // A first start with nothing done yet: nothing to write.
        keeper.save_blocking();
        assert_eq!(keeper.writes(), 0);
        for i in 0..50u8 {
            keeper.remember(&p(&format!(r"C:\f{}", i % 7)), true);
            keeper.change(|st| st.window = Some(place(f32::from(i))));
        }
        assert_eq!(keeper.writes(), 0, "nothing written while browsing");
        assert!(!path.exists());
        keeper.save_blocking();
        assert_eq!(keeper.writes(), 1, "written once");
        keeper.save_blocking();
        keeper.save_after_panic();
        assert_eq!(keeper.writes(), 1, "nothing changed since");
        // Back and forth to where it was: changed, but the same as the file.
        let before = keeper.get().recent.clone();
        keeper.remember(Path::new(r"C:\other"), true);
        keeper.change(|st| st.recent.clone_from(&before));
        keeper.save_blocking();
        assert_eq!(keeper.writes(), 1, "the same as the file");
        keeper.remember(Path::new(r"C:\other"), true);
        keeper.save_after_panic();
        assert_eq!(keeper.writes(), 2, "a panic writes what changed");
        let back = read_at_start(&path, None).state;
        assert_eq!(back.recent[0], p(r"C:\other"));
        assert_eq!(back, *keeper.get());
    }

    /// A file read at the start that this version would write the same isn't written again.
    #[test]
    fn a_start_that_changes_nothing_writes_nothing() {
        let (_dir, _, path) = dir();
        let (keeper, _) = start(&path, None);
        keeper.remember(Path::new(r"C:\a"), true);
        keeper.save_blocking();
        assert_eq!(keeper.writes(), 1);
        let (again, _) = start(&path, None);
        again.save_blocking();
        assert_eq!(again.writes(), 0);
    }

    /// Nothing is written before the file was read: that would replace the last session with
    /// what this start has seen.
    #[test]
    fn nothing_is_written_before_the_file_is_read() {
        let (_dir, _, path) = dir();
        std::fs::write(&path, br#"{"recent": ["C:\\old"]}"#).unwrap();
        let keeper = SessionKeeper::new(Some(path.clone()));
        keeper.remember(Path::new(r"C:\new"), true);
        keeper.save_blocking();
        keeper.save_after_panic();
        assert_eq!(keeper.writes(), 0);
        // Read at last: the folder visited meanwhile goes in front of the file's.
        keeper.set_loaded(read_at_start(&path, None), true);
        assert_eq!(keeper.get().recent, [p(r"C:\new"), p(r"C:\old")]);
        keeper.save_blocking();
        assert_eq!(
            read_at_start(&path, None).state.recent,
            [p(r"C:\new"), p(r"C:\old")]
        );
    }

    /// A last session that is broken is copied aside before this one is written over it, and one
    /// that can't be read at all is left alone: this session isn't written then.
    #[test]
    fn a_last_session_that_cant_be_read_is_never_lost() {
        let (dir, _, path) = dir();
        std::fs::write(&path, b"{ broken").unwrap();
        let (keeper, _) = start(&path, None);
        keeper.remember(Path::new(r"C:\new"), true);
        keeper.save_blocking();
        assert_eq!(keeper.writes(), 1);
        let copies: Vec<PathBuf> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|p| p.to_string_lossy().contains("session.json.unreadable-"))
            .collect();
        assert_eq!(copies.len(), 1);
        assert_eq!(std::fs::read(&copies[0]).unwrap(), b"{ broken");

        std::fs::write(&path, br#"{"recent": ["C:\\old"]}"#).unwrap();
        let keeper = SessionKeeper::new(Some(path.clone()));
        let held = Err(std::io::ErrorKind::PermissionDenied.into());
        let old_settings = br#"{"recent": ["C:\\older"]}"#;
        let loaded = from_contents(&path, held, Some(old_settings));
        assert!(!loaded.moved_out_of_settings, "they stay where they are");
        keeper.set_loaded(loaded, true);
        keeper.remember(Path::new(r"C:\new"), true);
        keeper.save_blocking();
        assert_eq!(keeper.writes(), 0);
        assert_eq!(
            read_at_start(&path, None).state.recent,
            [p(r"C:\old")],
            "the file is as it was"
        );
    }

    /// An older version's settings file: its recent folders, windows and places move to the
    /// session file at the first start, before the settings file loses them.
    #[test]
    fn an_older_versions_settings_move_out_whole() {
        let (_dir, _, path) = dir();
        let old = serde_json::json!({
            "show_hidden": true,
            "recent": [r"C:\a", r"C:\b"],
            "session": {"tabs": [{"panes": [r"C:\a"]}], "active": 0},
            "session_windows": [
                {"tabs": [{"panes": [r"C:\a"], "pinned": true, "tab_color": "red"}], "active": 0,
                 "place": {"x": 1.0, "y": 2.0, "width": 800.0, "height": 600.0}},
                {"tabs": [{"panes": [r"C:\c"]}], "active": 0, "place": null}
            ],
            "window": {"x": 1.0, "y": 2.0, "width": 800.0, "height": 600.0},
            "properties_window": {"x": 5.0, "y": 6.0, "width": 700.0}
        });
        let bytes = serde_json::to_vec(&old).unwrap();
        let (keeper, moved) = start(&path, Some(&bytes));
        assert!(moved, "written to the session file");
        let state = keeper.get().clone();
        assert_eq!(state.recent, [p(r"C:\a"), p(r"C:\b")]);
        assert_eq!(state.session_windows.len(), 2);
        assert_eq!(
            state.session_windows[0].session.tabs[0].other["tab_color"],
            "red"
        );
        assert_eq!(state.window.as_ref().map(|w| w.x), Some(1.));
        assert_eq!(
            state.properties_window.as_ref().map(|w| w.width),
            Some(700.)
        );
        assert_eq!(state.last_pinned_tabs().tabs.len(), 1);
        // In the file already, before anything else is saved.
        assert_eq!(read_at_start(&path, None).state, state);
        keeper.save_blocking();
        assert_eq!(keeper.writes(), 0, "nothing more to write");
    }

    /// Settings from before 0.7: one window's tabs and the last place become the one window of
    /// the last session.
    #[test]
    fn a_session_from_before_windows_becomes_one_window() {
        let mut s = SessionState::default();
        let old = br#"{"session": {"tabs": [{"panes": ["C:\\a"]}], "active": 0},
            "window": {"x": 7.0, "y": 2.0, "width": 800.0, "height": 600.0}}"#;
        assert!(s.take_from_old_settings(old));
        assert_eq!(s.session_windows.len(), 1);
        assert_eq!(s.session_windows[0].place.as_ref().map(|p| p.x), Some(7.));
        assert_eq!(s.last_windows()[0].first_folder(), Some(&p(r"C:\a")));
    }

    /// An older version run after this one put its own last session back in the settings file:
    /// it is newer than the session file's, and wins, part by part.
    #[test]
    fn an_older_version_run_since_wins_for_what_it_wrote() {
        let (_dir, _, path) = dir();
        let (keeper, _) = start(&path, None);
        keeper.change(|st| {
            st.recent = vec![p(r"C:\mine")];
            st.properties_window = Some(PropertiesPlace {
                x: 1.,
                y: 1.,
                width: 700.,
                height: None,
                scale: None,
                other: serde_json::Map::new(),
            });
        });
        keeper.save_blocking();
        let older: &[u8] = br#"{"recent": ["C:\\older"], "session_windows": []}"#;
        let (again, moved) = start(&path, Some(older));
        assert!(moved);
        let state = again.get().clone();
        assert_eq!(state.recent, [p(r"C:\older")]);
        assert!(
            state.properties_window.is_some(),
            "what it didn't write stays"
        );
    }

    /// Settings files of this version hold none of it: nothing is moved, nothing written.
    #[test]
    fn settings_of_this_version_have_nothing_to_move() {
        let (_dir, _, path) = dir();
        let settings: &[u8] = br#"{"show_hidden": true, "single_window": true}"#;
        let (keeper, moved) = start(&path, Some(settings));
        assert!(!moved);
        assert!(!path.exists());
        assert!(keeper.get().recent.is_empty());
    }

    /// A broken part of the file is left out; the rest is read, and keys of a later version are
    /// kept and written back.
    #[test]
    fn a_broken_part_loses_only_itself_and_later_keys_are_kept() {
        let (_dir, _, path) = dir();
        std::fs::write(
            &path,
            br#"{"recent": ["C:\\a"], "window": "broken", "tab_groups": [1, 2]}"#,
        )
        .unwrap();
        let (keeper, _) = start(&path, None);
        assert_eq!(keeper.get().recent, [p(r"C:\a")]);
        assert_eq!(keeper.get().window, None);
        keeper.remember(Path::new(r"C:\b"), true);
        keeper.save_blocking();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("tab_groups"), "{text}");
        assert!(SessionState::parse(b"not json").is_none());
    }

    /// A later version's keys inside the session's objects (a tab, a window, its saved workspace
    /// and its place, the window place, the Properties window's place) are kept and written back
    /// when something else changes, and a file this version wrote reads and writes byte for byte
    /// as it was.
    #[test]
    fn later_keys_inside_are_kept_and_a_current_file_saves_as_it_was() {
        let (_dir, _, path) = dir();
        let future = serde_json::json!({
            "recent": [r"C:\a"],
            "session_windows": [{
                "tabs": [{"panes": [r"C:\b"], "tab_color": "blue"}],
                "active": 0,
                "workspace": {"name": "Work", "tabs": [0], "workspace_icon": "star"},
                "place": {"x": 10.0, "y": 20.0, "width": 900.0, "height": 700.0, "monitor": "DISPLAY2"},
                "window_mark": {"a": [1, 2]}
            }],
            "window": {"x": 10.0, "y": 20.0, "width": 900.0, "height": 700.0, "snapped": "left"},
            "properties_window": {"x": 5.0, "y": 6.0, "width": 500.0, "pane": "details"}
        });
        std::fs::write(&path, serde_json::to_vec(&future).unwrap()).unwrap();
        let (keeper, _) = start(&path, None);
        keeper.remember(Path::new(r"C:\new"), true);
        keeper.save_blocking();
        let first = std::fs::read(&path).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&first).unwrap();
        for pointer in [
            "/session_windows/0/tabs/0/tab_color",
            "/session_windows/0/workspace/workspace_icon",
            "/session_windows/0/place/monitor",
            "/session_windows/0/window_mark",
            "/window/snapped",
            "/properties_window/pane",
        ] {
            assert!(saved.pointer(pointer).is_some(), "{pointer} is lost");
            assert_eq!(saved.pointer(pointer), future.pointer(pointer), "{pointer}");
        }
        let (again, _) = start(&path, None);
        again.change(|_| {});
        again.save_blocking();
        assert_eq!(again.writes(), 0, "the same as the file: not written");
        let state = SessionState::parse(&first).unwrap();
        assert_eq!(state.encode().unwrap(), first, "byte for byte");
    }

    /// The Network list of an older version's settings moves with the rest, without the WSL
    /// paths versions before 0.11.1 kept in it; at load the copies of one share (0.11.1) and the
    /// shares the user removed (a setting) are left out.
    #[test]
    #[cfg_attr(not(windows), ignore = "UNC paths")]
    fn an_older_versions_network_list_moves_out() {
        let (_dir, _, path) = dir();
        let old: &[u8] =
            br#"{"net_places": ["\\\\nas\\docs", "\\\\wsl$\\Ubuntu", "\\\\NAS\\Docs\\",
            "\\\\nas\\gone", "\\\\nas\\media"], "net_places_removed": ["\\\\NAS\\GONE"]}"#;
        let (keeper, moved) = start(&path, Some(old));
        assert!(moved);
        let removed = [p(r"\\NAS\GONE")];
        assert!(keeper.change_if(|st| st.tidy_shares(&removed)));
        assert_eq!(
            keeper.get().net_places,
            [p(r"\\nas\docs"), p(r"\\nas\media")]
        );
        assert!(!keeper.change_if(|st| st.tidy_shares(&removed)), "once");
    }

    /// Opening a share puts it first; one opened again moves to the front, and when the list is
    /// full the one used least recently goes. Local and WSL paths aren't remembered, nor a share
    /// the user removed, nor anything while remembering folders is off.
    #[test]
    #[cfg_attr(not(windows), ignore = "UNC paths")]
    fn the_network_list_is_most_recently_used_first() {
        let mut s = SessionState::default();
        let none: [PathBuf; 0] = [];
        for local in [
            r"C:\Users",
            r"\\?\C:\x",
            r"\\wsl.localhost\Ubuntu\home",
            r"\\wsl$\Ubuntu",
        ] {
            assert!(!s.remember_share(Path::new(local), true, &none), "{local}");
        }
        assert!(s.net_places.is_empty());
        assert!(s.remember_share(Path::new(r"\\nas\docs\2026\report"), true, &none));
        assert!(s.remember_share(Path::new(r"\\nas\media"), true, &none));
        assert!(
            !s.remember_share(Path::new(r"\\nas\media\x"), true, &none),
            "first already"
        );
        assert!(s.remember_share(Path::new(r"\\NAS\DOCS\other"), true, &none));
        assert_eq!(
            s.net_places,
            [p(r"\\NAS\DOCS"), p(r"\\nas\media")],
            "the share itself, case-insensitive, used last first"
        );
        for i in 0..NET_PLACES_MAX {
            s.remember_share(&p(&format!(r"\\server{i}\share")), true, &none);
        }
        s.remember_share(Path::new(r"\\server0\share"), true, &none);
        s.remember_share(Path::new(r"\\extra\share"), true, &none);
        assert_eq!(s.net_places.len(), NET_PLACES_MAX);
        assert_eq!(s.net_places[0], p(r"\\extra\share"));
        assert!(
            s.net_places.contains(&p(r"\\server0\share")),
            "used again, so kept"
        );
        assert!(
            !s.net_places.contains(&p(r"\\server1\share")),
            "used least recently, so gone"
        );
        assert!(s.forget_share(Path::new(r"\\EXTRA\share")));
        assert!(!s.net_places.contains(&p(r"\\extra\share")));
        let removed = [p(r"\\nas\docs")];
        assert!(
            !s.remember_share(Path::new(r"\\NAS\Docs\b"), true, &removed),
            "removed"
        );
        assert!(
            !s.remember_share(Path::new(r"\\other\x"), false, &none),
            "off"
        );
    }

    #[test]
    fn the_last_windows_skip_empty_ones_and_stop_at_the_most() {
        let mut s = SessionState {
            session_windows: vec![window(&[]), window(&[r"C:\a"])],
            ..SessionState::default()
        };
        assert_eq!(s.last_windows().len(), 1);
        s.session_windows = (0..RESTORED_WINDOWS_MAX + 3)
            .map(|_| window(&[r"C:\a"]))
            .collect();
        assert_eq!(s.last_windows().len(), RESTORED_WINDOWS_MAX);
    }
}
