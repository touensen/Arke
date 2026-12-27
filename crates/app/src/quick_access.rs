// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Folders pinned to Quick Access in Windows' File Explorer also become Arke favorites (#45).
//!
//! One way only: Arke reads Explorer's pins and never changes them. A pin that appears in
//! Windows is added to the favorites once; unpinning in Windows leaves Arke's favorite alone, and
//! a favorite removed in Arke stays removed while the folder is still pinned in Windows (that is
//! what `Settings::quick_access_seen` remembers).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arke_core::path::key;
use gpui::{App, Global};

use crate::settings::{Settings, SettingsStore};
use crate::shell::{Place, Shell};

/// Reads are skipped when the last one ended less than this long ago.
const MIN_GAP: Duration = Duration::from_secs(2);

/// Windows' own folders as last read with the places (Desktop, Downloads, Documents, Pictures,
/// Music, Videos, where Windows has them), for the Favorites heading's "Add back default
/// folders" (#1081), whose menu is built without a window's places.
pub(crate) struct DefaultFolders(Vec<Place>);

impl Global for DefaultFolders {}

/// Notes Windows' own folders among `places`, just read.
pub(crate) fn note_default_folders(places: &[Place], cx: &mut App) {
    use crate::shell::{KnownFolder, PlaceKind};
    let folders: Vec<Place> = places
        .iter()
        .filter(|p| matches!(p.kind, PlaceKind::Folder(kf) if kf != KnownFolder::Profile))
        .cloned()
        .collect();
    if folders.is_empty()
        || cx
            .try_global::<DefaultFolders>()
            .is_some_and(|d| d.0 == folders)
    {
        return;
    }
    cx.set_global(DefaultFolders(folders));
}

/// The default folders that aren't favorites now, which "Add back default folders" lists: none
/// with the default tiles, which are those folders.
pub(crate) fn default_folders_missing(settings: &Settings, cx: &App) -> Vec<Place> {
    if settings.favorites.is_none() {
        return Vec::new();
    }
    cx.try_global::<DefaultFolders>()
        .map_or_else(Vec::new, |d| {
            d.0.iter()
                .filter(|p| !is_favorite(settings, &p.path, &d.0))
                .cloned()
                .collect()
        })
}

/// Whether the folder is already a favorite (on the tiles or in the list), ignoring case.
pub(crate) fn is_favorite(settings: &Settings, path: &std::path::Path, places: &[Place]) -> bool {
    let wanted = key(path);
    settings
        .tiles(places)
        .iter()
        .chain(&settings.pinned)
        .any(|p| key(p) == wanted)
}

/// Adds the folders newly pinned in Windows to the favorites, and remembers what Windows has
/// pinned. Returns whether the settings changed.
///
/// A folder is added when Windows has it pinned, the last sync did not know about it (all of them
/// on the first sync) and it is not a favorite yet. It goes to the end of the list under the
/// tiles, not onto them: a dozen pins from File Explorer filled the tiles with rows of folders the
/// user never chose for them (#486). Nothing is ever removed.
pub(crate) fn sync(settings: &mut Settings, windows_pinned: &[PathBuf], places: &[Place]) -> bool {
    // The first sync for someone who already arranged their favorites (upgrading from before
    // the sync): Windows' current pins are only noted, not added all at once; ones pinned later
    // still come in.
    let arranged = settings.favorites.is_some() || !settings.pinned.is_empty();
    if settings.quick_access_seen.is_none() && arranged {
        settings.quick_access_seen = Some(windows_pinned.to_vec());
        return true;
    }
    let seen: HashSet<String> = settings
        .quick_access_seen
        .iter()
        .flatten()
        .map(|p| key(p))
        .collect();
    let mut changed = false;
    for path in windows_pinned {
        if seen.contains(&key(path)) || is_favorite(settings, path, places) {
            continue;
        }
        settings.add_row(path);
        changed = true;
    }
    if settings.quick_access_seen.as_deref() != Some(windows_pinned) {
        settings.quick_access_seen = Some(windows_pinned.to_vec());
        changed = true;
    }
    changed
}

/// When the last read ended, and whether one is running.
#[derive(Default)]
struct State {
    running: bool,
    finished: Option<Instant>,
}

impl Global for State {}

/// Reads Explorer's Quick Access pins in the background and adds new ones to the favorites.
/// Cheap to call often (on startup and whenever a window is activated): it does nothing while a
/// read is running, within [`MIN_GAP`] of the last one, or before the settings file was read.
pub(crate) fn refresh(shell: &Arc<dyn Shell>, places: Vec<Place>, cx: &mut App) {
    if !SettingsStore::global(cx).read(cx).loaded {
        return;
    }
    // Before the places are read the default tiles (Desktop, Downloads...) aren't known, and
    // Windows' pins of them would be listed again under their tiles. The read that follows the
    // places (`explorer/events.rs`) does it.
    if places.is_empty() {
        return;
    }
    let state = cx.default_global::<State>();
    if state.running || state.finished.is_some_and(|t| t.elapsed() < MIN_GAP) {
        return;
    }
    state.running = true;
    // A change of the pins from here on is new to this read (`recent_watch.rs`).
    crate::recent_watch::pins_reading(cx);
    let (tx, rx) = flume::bounded::<Option<Vec<PathBuf>>>(1);
    let shell = Arc::clone(shell);
    crate::explorer::spawn_thread("quick-access", move || {
        let _ = tx.send(shell.quick_access_pinned());
    });
    cx.spawn(async move |cx| {
        let pinned = rx.recv_async().await.ok().flatten();
        cx.update(|cx| {
            let state = cx.default_global::<State>();
            state.running = false;
            state.finished = Some(Instant::now());
            let Some(pinned) = pinned else {
                return;
            };
            let store = SettingsStore::global(cx);
            store.update(cx, |store, cx| {
                store.update(
                    |settings| {
                        if sync(settings, &pinned, &places) {
                            log::info!("synced {} Quick Access pins", pinned.len());
                        }
                    },
                    cx,
                );
            });
        });
    })
    .detach();
}

/// Reads the pins again now, after a command of Windows' own menu ran (it may have pinned a
/// folder, #1735): the pause after the last read doesn't apply, as the user just did something.
pub(crate) fn refresh_after_command(shell: &Arc<dyn Shell>, places: Vec<Place>, cx: &mut App) {
    // A read that is running started before the command ended: the one asked for here would be
    // dropped, so the caller asks again a little later ([`AFTER_COMMAND_AGAIN`]).
    cx.default_global::<State>().finished = None;
    refresh(shell, places, cx);
}

/// Windows may write a pin a moment after its command returned: the pins are read once more this
/// long after the command.
pub(crate) const AFTER_COMMAND_AGAIN: Duration = Duration::from_millis(1500);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::FAVORITES_MAX;
    use crate::shell::{KnownFolder, PlaceKind};

    fn p(name: &str) -> PathBuf {
        PathBuf::from(r"C:\w").join(name)
    }

    fn places() -> Vec<Place> {
        [
            ("Desktop", KnownFolder::Desktop),
            ("Downloads", KnownFolder::Downloads),
        ]
        .into_iter()
        .map(|(label, kind)| Place {
            label: label.into(),
            path: PathBuf::from(r"C:\Users\me").join(label),
            kind: PlaceKind::Folder(kind),
        })
        .collect()
    }

    /// What Arke lacks comes in, into the list under the tiles, which stay as they were (#486).
    #[test]
    fn first_sync_imports_what_arke_lacks() {
        let mut st = Settings::default();
        assert!(sync(&mut st, &[p("a"), p("b")], &places()));
        assert_eq!(st.pinned, vec![p("a"), p("b")]);
        assert_eq!(st.favorites, None, "the default tiles stay the defaults");
        assert_eq!(st.quick_access_seen, Some(vec![p("a"), p("b")]));
    }

    #[test]
    fn default_tiles_and_existing_pins_are_not_doubled() {
        let mut st = Settings {
            pinned: vec![p("listed")],
            ..Settings::default()
        };
        let desktop = PathBuf::from(r"c:\USERS\me\desktop\");
        assert!(sync(&mut st, &[desktop, p("LISTED")], &places()));
        assert_eq!(st.favorites, None, "default tiles stay the defaults");
        assert_eq!(st.pinned, vec![p("listed")]);
    }

    /// Upgrading with favorites already arranged: Windows' pins at that time are noted, not
    /// poured into the favorites; one pinned later still comes in.
    #[test]
    fn arranged_favorites_only_take_pins_made_later() {
        let mut st = Settings {
            pinned: vec![p("mine")],
            ..Settings::default()
        };
        assert!(sync(&mut st, &[p("a"), p("b")], &places()));
        assert!(!st.is_pinned(&p("a"), &places()) && !st.is_pinned(&p("b"), &places()));
        assert_eq!(st.quick_access_seen, Some(vec![p("a"), p("b")]));
        assert!(sync(&mut st, &[p("a"), p("b"), p("c")], &places()));
        assert!(st.is_pinned(&p("c"), &places()));
        assert!(!st.is_pinned(&p("a"), &places()));
    }

    #[test]
    fn a_favorite_removed_in_arke_stays_removed() {
        let mut st = Settings::default();
        sync(&mut st, &[p("a")], &places());
        st.unpin(&p("a"), &places());
        assert!(!sync(&mut st, &[p("a")], &places()));
        assert!(!st.is_pinned(&p("a"), &places()));
    }

    #[test]
    fn a_pin_added_later_is_imported() {
        let mut st = Settings::default();
        sync(&mut st, &[p("a")], &places());
        assert!(sync(&mut st, &[p("a"), p("b")], &places()));
        assert!(st.is_pinned(&p("b"), &places()));
    }

    #[test]
    fn unpinning_in_windows_keeps_the_favorite() {
        let mut st = Settings::default();
        sync(&mut st, &[p("a")], &places());
        assert!(sync(&mut st, &[], &places()));
        assert!(st.is_pinned(&p("a"), &places()));
        assert_eq!(st.quick_access_seen, Some(Vec::new()));
        // Pinned again in Windows later: it is new again, so it comes back after being removed.
        st.unpin(&p("a"), &places());
        assert!(sync(&mut st, &[p("a")], &places()));
        assert!(st.is_pinned(&p("a"), &places()));
    }

    #[test]
    fn nothing_changes_when_nothing_is_new() {
        let mut st = Settings::default();
        sync(&mut st, &[p("a")], &places());
        assert!(!sync(&mut st, &[p("a")], &places()));
    }

    #[test]
    fn it_goes_to_the_list_with_full_tiles_too() {
        let mut st = Settings {
            favorites: Some((0..FAVORITES_MAX).map(|i| p(&format!("t{i}"))).collect()),
            // Synced before, with nothing pinned in Windows then: "extra" is new.
            quick_access_seen: Some(Vec::new()),
            ..Settings::default()
        };
        assert!(sync(&mut st, &[p("extra")], &places()));
        assert_eq!(st.pinned, vec![p("extra")]);
        assert_eq!(st.tiles(&places()).len(), FAVORITES_MAX);
    }
}
