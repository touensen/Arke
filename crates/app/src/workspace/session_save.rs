// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Saving a window: its tabs in the session whenever they change, beside every other open
//! window's (`session.rs`), and its place as it moves or is resized; both in memory, written at
//! the moments `session_state.rs` names. Restoring them is in `workspace.rs` (`restore_tabs`,
//! `start_from_settings`).

use std::path::{Path, PathBuf};

use gpui::{App, Context, Subscription, Window};

use super::{Startup, Workspace};
use crate::settings::{KeepsUnknownKeys, SettingsStore};

/// What a window saves of itself: its tabs in the session, again only when they change, and its
/// place as it changes.
pub(super) struct SessionSave {
    /// Last session saved to the session state; only saved again when it changes.
    saved: Option<crate::settings::Session>,
    /// The order the window opened in, which keeps its place in the taskbar when the session
    /// comes back (#1730).
    number: u64,
    /// Follows the window's moves and resizes.
    _bounds: Subscription,
}

impl SessionSave {
    /// For a window that is opening.
    pub(super) fn new(bounds: Subscription, cx: &mut App) -> Self {
        Self {
            saved: None,
            number: crate::session::number_window(cx),
            _bounds: bounds,
        }
    }
}

impl Workspace {
    /// The Settings or Recycle Bin page tab `ix` shows, which it comes back as (#598), or the
    /// shelf's list. One in a split tab isn't: that tab comes back with its folders.
    pub(super) fn tab_page(&self, ix: usize, cx: &App) -> Option<crate::settings::SessionPage> {
        use crate::settings::SessionPage;
        let here = |owner: &super::pages::Owner| self.tab_of(owner) == Some(ix);
        if self.pages.settings.as_ref().is_some_and(|p| here(&p.owner)) {
            Some(SessionPage::Settings)
        } else if self.pages.recycle.as_ref().is_some_and(|p| here(&p.owner)) {
            Some(SessionPage::Recycle)
        } else {
            self.tabs
                .get(ix)
                .filter(|tab| !tab.is_split() && tab.view().read(cx).shows_shelf())
                .map(|_| SessionPage::Shelf)
        }
    }

    /// Snapshot of this window's tabs for the last session. Panes without a path are skipped.
    pub(crate) fn session_snapshot(&self, cx: &App) -> crate::settings::Session {
        self.snapshot(false, cx)
    }

    /// [`Self::session_snapshot`] with the folders expanded in each pane's Details list, as a
    /// saved workspace keeps them (#760).
    pub(super) fn workspace_snapshot(&self, cx: &App) -> crate::settings::Session {
        self.snapshot(true, cx)
    }

    /// This window's tabs; `expanded`: with each pane's expanded folders.
    fn snapshot(&self, expanded: bool, cx: &App) -> crate::settings::Session {
        let shown = self.saved.shown();
        let mut tabs: Vec<crate::settings::SessionTab> = Vec::with_capacity(self.tabs.len());
        let mut shown_tabs = Vec::new();
        // The tabs saved, by id.
        let mut kept = Vec::with_capacity(self.tabs.len());
        for (ix, tab) in self.tabs.iter().enumerate() {
            let panes: Vec<PathBuf> = tab
                .panes
                .iter()
                .filter_map(|p| p.view.read(cx).kept_path().map(Path::to_path_buf))
                .collect();
            if panes.is_empty() {
                continue;
            }
            if shown.is_some_and(|s| s.has(tab.id)) {
                shown_tabs.push(tabs.len());
            }
            kept.push(tab.id);
            // One list per pane kept above (those with a path), none when nothing is expanded.
            let folds: Vec<Vec<String>> = if expanded {
                tab.panes
                    .iter()
                    .map(|p| p.view.read(cx))
                    .filter(|e| e.kept_path().is_some())
                    .map(crate::explorer::Explorer::expanded_folders)
                    .collect()
            } else {
                Vec::new()
            };
            let folds = if folds.iter().all(Vec::is_empty) {
                Vec::new()
            } else {
                folds
            };
            tabs.push(crate::settings::SessionTab {
                expanded: folds,
                searches: tab.searches(cx),
                active_pane: tab.active_pane.min(panes.len() - 1),
                ratio: tab.pair.ratio,
                pinned: tab.pinned,
                name: tab.name.clone().filter(|_| tab.pinned),
                synced: tab.pair.synced && panes.len() > 1,
                home: self.tab_has_home(ix),
                page: self.tab_page(ix, cx),
                panes,
                other: serde_json::Map::new(),
            });
        }
        let workspace =
            shown
                .filter(|_| !shown_tabs.is_empty())
                .map(|s| crate::settings::SessionWorkspace {
                    name: s.name().to_owned(),
                    tabs: shown_tabs,
                    other: serde_json::Map::new(),
                });
        crate::settings::Session {
            active: self.active.min(tabs.len().saturating_sub(1)),
            tabs,
            workspace,
            split: self.saved_sides(&kept),
            other: serde_json::Map::new(),
        }
    }

    /// Whether [`Self::session_snapshot`] would be `saved`, found by walking the tabs instead of
    /// building it: the window asks on every frame, and nearly always nothing changed. Mirrors
    /// the snapshot field by field; a `false` only costs building it.
    pub(super) fn session_matches(&self, saved: &crate::settings::Session, cx: &App) -> bool {
        let shown = self.saved.shown();
        // How many tabs the snapshot keeps (those with a path), and which came from the shown
        // workspace.
        let mut kept = 0;
        let mut shown_tabs = Vec::new();
        // With two sides, the tabs kept, by id: where each side starts and what it shows.
        let mut ids = Vec::new();
        for (ix, tab) in self.tabs.iter().enumerate() {
            let saved_tab = saved.tabs.get(kept);
            let mut panes = 0;
            for (n, path) in tab
                .panes
                .iter()
                .filter_map(|p| p.view.read(cx).kept_path())
                .enumerate()
            {
                if saved_tab.and_then(|t| t.panes.get(n)).map(PathBuf::as_path) != Some(path) {
                    return false;
                }
                panes = n + 1;
            }
            if panes == 0 {
                continue;
            }
            let Some(saved_tab) = saved_tab else {
                return false;
            };
            // Compared exactly, as the derived `PartialEq` of `SessionTab` does (the ratio too).
            let want = (
                tab.active_pane.min(panes - 1),
                tab.pair.ratio,
                tab.pinned,
                tab.pair.synced && panes > 1,
                self.tab_has_home(ix),
                self.tab_page(ix, cx),
            );
            let have = (
                saved_tab.active_pane,
                saved_tab.ratio,
                saved_tab.pinned,
                saved_tab.synced,
                saved_tab.home,
                saved_tab.page,
            );
            let own_name = tab.name.as_deref().filter(|_| tab.pinned);
            if saved_tab.panes.len() != panes
                || have != want
                || saved_tab.name.as_deref() != own_name
                || !tab.searches_match(&saved_tab.searches, cx)
            {
                return false;
            }
            if shown.is_some_and(|s| s.has(tab.id)) {
                shown_tabs.push(kept);
            }
            if self.sides.is_some() {
                ids.push(tab.id);
            }
            kept += 1;
        }
        let workspace = shown
            .filter(|_| !shown_tabs.is_empty())
            .map(|s| (s.name(), shown_tabs.as_slice()));
        kept == saved.tabs.len()
            && saved.active == self.active.min(kept.saturating_sub(1))
            && saved
                .workspace
                .as_ref()
                .map(|w| (w.name.as_str(), w.tabs.as_slice()))
                == workspace
            && saved.split == self.saved_sides(&ids)
    }

    /// Saves this window's tabs in the session whenever they change (open, close, reorder,
    /// navigate), beside every other open window's (`session.rs`). Skipped until settings are
    /// loaded and the startup switch is done, so the previous session is not overwritten.
    pub(super) fn save_session_if_changed(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.startup != Startup::Done || !SettingsStore::global(cx).read(cx).loaded {
            return;
        }
        // Nothing changed (the usual frame): no snapshot is built. A saved session is never
        // empty, so this returns only where the comparison below would.
        if let Some(saved) = &self.session.saved
            && self.session_matches(saved, cx)
        {
            // Tests run with debug assertions: they check the two agree.
            debug_assert!(
                self.session_snapshot(cx) == *saved,
                "session_matches disagrees with session_snapshot"
            );
            return;
        }
        let snapshot = self.session_snapshot(cx);
        if snapshot.tabs.is_empty() || self.session.saved.as_ref() == Some(&snapshot) {
            return;
        }
        // Where the window is, the first time; moving it saves it again (`remember_bounds`).
        let place = self.session.saved.is_none().then(|| window_place(window));
        self.session.saved = Some(snapshot.clone());
        let id = window.window_handle().window_id();
        let number = self.session.number;
        // Do not update other entities during paint; defer to the end of this cycle.
        // The workspace that keeps up with this window gets the same tabs (#1064).
        let followed = self.followed(cx);
        cx.defer(move |cx| {
            crate::session::save_tabs(id, number, snapshot, place, cx);
            if let Some((name, tabs)) = followed {
                crate::saved_workspaces::WorkspaceStore::global(cx)
                    .update(cx, |store, _| store.follow(&name, &tabs));
            }
        });
    }

    /// Keeps the window's position and size as it moves or is resized: in memory only, written
    /// with the session (`session_state.rs`). It notifies no view, so nothing waits for the move
    /// to settle.
    pub(super) fn remember_bounds(window: &Window, cx: &mut App) {
        let mut place = window_place(window);
        let id = window.window_handle().window_id();
        SettingsStore::global(cx).read(cx).state.change(|st| {
            place.keep_unknown_keys_of(st.window.as_ref());
            st.window = Some(place.clone());
        });
        crate::session::save_place(id, place, cx);
    }
}

/// Where `window` is, in logical pixels; when maximized, the size it restores to.
fn window_place(window: &Window) -> crate::settings::WindowPlace {
    let (bounds, maximized) = match window.window_bounds() {
        gpui::WindowBounds::Windowed(b) => (b, false),
        gpui::WindowBounds::Maximized(b) | gpui::WindowBounds::Fullscreen(b) => (b, true),
    };
    crate::settings::WindowPlace {
        x: f32::from(bounds.origin.x),
        y: f32::from(bounds.origin.y),
        width: f32::from(bounds.size.width),
        height: f32::from(bounds.size.height),
        maximized,
        other: serde_json::Map::new(),
    }
}
