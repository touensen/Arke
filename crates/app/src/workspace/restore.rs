// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A window's start: the last session's tabs and the start location, once settings are read.

use std::path::Path;
use std::time::Instant;

use arke_core::NavKind;
use gpui::{App, Context, Entity, Window};

use super::{Startup, Tab, Workspace, saved};
use crate::explorer::{Explorer, StartClock};
use crate::settings::SettingsStore;

impl Workspace {
    /// Restores the last session. The first tab is already open on the first pane of `session.tabs[0]`.
    pub(super) fn restore_session(
        &mut self,
        session: &crate::settings::Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ids = self.restore_tabs(session, true, window, cx);
        self.restore_pages(session, &ids, window, cx);
        self.restore_shown_workspace(session.workspace.as_ref(), &ids, None);
        self.active = session.active.min(self.tabs.len() - 1);
        self.restore_sides(session.split.as_ref(), &ids, cx);
        self.sort_tabs();
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Restores the last session's tabs before the tabs open now, which stay in front: the
    /// window was opened on a folder before the settings were read.
    pub(crate) fn restore_session_before(
        &mut self,
        session: &crate::settings::Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kept = self.active_view().entity_id();
        let showing = self
            .active_view()
            .read(cx)
            .display_path()
            .map(Path::to_path_buf);
        let on_page = (
            self.tab_has_home(self.active),
            self.tab_page(self.active, cx),
        );
        // The folder or page asked for is open already: no second tab of it, except for one that
        // was left showing a search there. A page is the same over any folder, and a tab on a page
        // isn't one on the folder under it (#2604).
        let mut session = session.clone();
        // The tab open now, when it stands for a tab of the session's workspace.
        let mut kept_in_workspace = None;
        // The session's tab it stands for.
        let mut stands_for = None;
        if let Some(path) = showing
            && let Some(ix) = session.tabs.iter().position(|t| {
                t.panes.len() == 1
                    && (t.home, t.page) == on_page
                    && (on_page != (false, None) || t.panes[0] == path)
                    && t.searches.is_empty()
            })
        {
            let saved = session.tabs.remove(ix);
            stands_for = Some(ix);
            if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.pinned |= saved.pinned;
                if tab.pinned && tab.name.is_none() {
                    tab.name = saved.name;
                }
            }
            if let Some(shown) = session.workspace.as_mut() {
                if shown.tabs.contains(&ix) {
                    kept_in_workspace = self.tabs.get(self.active).map(|t| t.id);
                }
                shown.tabs.retain(|&t| t != ix);
                for t in &mut shown.tabs {
                    if *t > ix {
                        *t -= 1;
                    }
                }
            }
        }
        let mut ids = self.restore_tabs(&session, false, window, cx);
        self.restore_pages(&session, &ids, window, cx);
        self.restore_shown_workspace(session.workspace.as_ref(), &ids, kept_in_workspace);
        // Back in the session's order for its sides, which go by the tabs' places in it.
        if let Some(ix) = stands_for {
            let kept = self
                .tabs
                .iter()
                .find(|t| t.view().entity_id() == kept)
                .map(|t| t.id);
            ids.insert(ix.min(ids.len()), kept);
        }
        self.restore_sides(session.split.as_ref(), &ids, cx);
        self.sort_tabs();
        self.active = self
            .tabs
            .iter()
            .position(|t| t.panes.iter().any(|p| p.view.entity_id() == kept))
            .unwrap_or(0);
        self.focus_active(window, cx);
        cx.notify();
    }

    /// The workspace name the last session showed comes back with the tabs that came from it
    /// (#269). `ids` are the restored tabs, by session index; `kept` a tab open before that
    /// stands for one of them.
    pub(super) fn restore_shown_workspace(
        &mut self,
        shown: Option<&crate::settings::SessionWorkspace>,
        ids: &[Option<u64>],
        kept: Option<u64>,
    ) {
        let Some(shown) = shown else {
            return;
        };
        let tabs: Vec<u64> = shown
            .tabs
            .iter()
            .filter_map(|&ix| ids.get(ix).copied().flatten())
            .chain(kept)
            .collect();
        if !tabs.is_empty() {
            self.saved
                .restore_shown(saved::ShownWorkspace::new(shown.name.clone(), tabs));
        }
    }

    /// Opens `session`'s tabs: from the first tab on when `reuse_first` (it is open already on
    /// the session's first folder), else as new tabs before the ones open now. Returns the id of
    /// the tab made for each of the session's tabs.
    pub(super) fn restore_tabs(
        &mut self,
        session: &crate::settings::Session,
        reuse_first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Option<u64>> {
        let mut next = 0;
        let mut ids = Vec::with_capacity(session.tabs.len());
        for (ix, saved) in session.tabs.iter().enumerate() {
            let Some(first) = saved.panes.first() else {
                ids.push(None);
                continue;
            };
            let tab_ix = if ix == 0 && reuse_first {
                0
            } else {
                let at = if reuse_first { self.tabs.len() } else { next };
                self.insert_tab(first.clone(), at, false, window, cx)
            };
            next = tab_ix + 1;
            if let Some(second) = saved.panes.get(1) {
                self.split_tab(tab_ix, second.clone(), window, cx);
                if let Some(tab) = self.tabs.get_mut(tab_ix) {
                    tab.active_pane = saved.active_pane.min(1);
                    tab.pair.ratio = saved.ratio.clamp(0.2, 0.8);
                }
            }
            if let Some(tab) = self.tabs.get_mut(tab_ix) {
                tab.pinned = saved.pinned;
                tab.name = saved.name.clone().filter(|_| saved.pinned);
                tab.pair.synced = saved.synced && tab.is_split();
                tab.keep_searches(&saved.searches, cx);
                // The folders that were expanded in each side's list open again once it is
                // listed (#760); only a saved workspace has them.
                for (pane, (path, names)) in tab
                    .panes
                    .iter()
                    .zip(saved.panes.iter().zip(&saved.expanded))
                {
                    if !names.is_empty() {
                        pane.view
                            .update(cx, |e, _| e.restore_expanded(path.clone(), names));
                    }
                }
            }
            ids.push(self.tabs.get(tab_ix).map(|t| t.id));
        }
        ids
    }

    /// The pages `session`'s tabs were on come back over them, once they are open: `ids` are the
    /// tabs made for them ([`Self::restore_tabs`]).
    pub(super) fn restore_pages(
        &mut self,
        session: &crate::settings::Session,
        ids: &[Option<u64>],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (saved, id) in session.tabs.iter().zip(ids) {
            if !saved.home && saved.page.is_none() {
                continue;
            }
            let Some(tab_ix) = id.and_then(|id| self.tabs.iter().position(|t| t.id == id)) else {
                continue;
            };
            // Drawn over it already, with the folders Back goes to (`switch_tabs`).
            if saved.home && !self.tab_has_home(tab_ix) {
                // Home over its folder, as it was left; back shows the folder.
                self.active = tab_ix;
                self.open_home_fresh(false, false, window, cx);
            }
            // Settings and the Recycle Bin were tabs of their own: they come back as such, in
            // their place (#598).
            match saved.page {
                Some(crate::settings::SessionPage::Settings) => {
                    self.active = tab_ix;
                    self.show_settings(window, cx);
                }
                Some(crate::settings::SessionPage::Recycle) => {
                    self.active = tab_ix;
                    self.show_recycle(true, window, cx);
                    let view = self.active_view().clone();
                    if view.update(cx, |e, _| {
                        e.enter_page(arke_core::NavPage::RecycleBin, true)
                    }) {
                        self.note_navigation(view.entity_id(), cx);
                    }
                }
                Some(crate::settings::SessionPage::Shelf) => {
                    if let Some(tab) = self.tabs.get(tab_ix) {
                        let view = tab.view().clone();
                        view.update(cx, crate::explorer::Explorer::show_shelf_items);
                    }
                }
                None => {}
            }
        }
    }

    /// Settings loaded: if no path was given and the start location is the last session, switch once.
    pub(super) fn start_from_settings(
        &mut self,
        store: &Entity<SettingsStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.startup == Startup::Done || !store.read(cx).loaded {
            return;
        }
        // Opened before the settings were read, the last session tells now whether the window
        // used last had two sides (`open_explorer_window`).
        let split = std::mem::take(&mut self.split_at_start)
            || (self.opened_before_settings
                && !other_explorer_windows(cx)
                && store.read(cx).state.get().last_window_split());
        let came_back = self.start_as_set(store, window, cx);
        if split && !came_back {
            self.start_split(window, cx);
        }
    }

    /// Goes where the settings say a window starts. `true` when it took the tabs of a window of
    /// the last session, which are as they were left.
    fn start_as_set(
        &mut self,
        store: &Entity<SettingsStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let store = store.read(cx);
        let startup = std::mem::replace(&mut self.startup, Startup::Done);
        let start = crate::update::start_location(store.settings.start_location);
        crate::update::start_handled();
        // The last session, as read with the settings: a copy, so nothing holds it while the tabs
        // open (they save themselves into it).
        let last = store.state.get().clone();
        if let Some(place) = self.place_from_settings(startup, start, &store.settings, &last, cx) {
            crate::window_place::move_to_place(window, place, cx);
        }
        if startup == Startup::AroundAsked {
            // Opened on a folder before the settings were read: the last session comes back
            // around it, as when they are read in time (`open_explorer_window`).
            if other_explorer_windows(cx) {
                return false;
            }
            let single_window = store.settings.single_window;
            if start != crate::settings::StartLocation::LastSession {
                // Only the pinned tabs come back, in front of the folder asked for.
                let pinned = last.last_pinned_tabs();
                if !pinned.tabs.is_empty() {
                    self.restore_session_before(&pinned, window, cx);
                }
                return false;
            }
            let others = last.last_windows();
            if others.is_empty() {
                return false;
            }
            // This window takes the one used last, with the folder in front.
            let took = single_window.then_some(0);
            if single_window {
                self.restore_session_before(&others[0].session, window, cx);
            }
            if others.len() > usize::from(single_window) {
                let services = self.services.clone();
                let handle = window.window_handle();
                cx.defer(move |cx| {
                    crate::app_windows::open_session_windows(cx, &services, others, took, handle);
                });
            }
            return single_window;
        }
        // Pinned tabs come back whatever the start location is; with the last tabs they are part
        // of the session, and another open window has them already.
        let mut pinned = None;
        if start != crate::settings::StartLocation::LastSession && !other_explorer_windows(cx) {
            pinned = Some(last.last_pinned_tabs()).filter(|s| !s.tabs.is_empty());
            pinned = self.go_to_start_workspace(&[], pinned, cx);
        }
        match start {
            crate::settings::StartLocation::Home => {}
            crate::settings::StartLocation::HomePage => self.open_home_as(false, true, window, cx),
            crate::settings::StartLocation::LastFolder | crate::settings::StartLocation::Folder => {
                let folder = store
                    .settings
                    .start_path(start, store.last_session_folder.as_ref());
                if let Some(folder) = folder {
                    self.active_view()
                        .update(cx, |v, cx| v.navigate(folder, NavKind::New, cx));
                }
            }
            crate::settings::StartLocation::LastSession => {
                // The last tabs are already open in another window (restoring them again would
                // duplicate them): a new window starts on Home instead (#178).
                if other_explorer_windows(cx) {
                    self.open_home_as(false, true, window, cx);
                    return false;
                }
                // This window takes the first in the taskbar; the others open beside it (#1730).
                let others = last.last_windows();
                let took = crate::settings::SessionWindow::first_in_taskbar(&others);
                self.go_to_start_workspace(&others, None, cx);
                let Some(first) = others.get(took).and_then(|w| w.first_folder()).cloned() else {
                    return false;
                };
                self.active_view()
                    .update(cx, |v, cx| v.navigate(first, NavKind::New, cx));
                self.restore_session(&others[took].session, window, cx);
                if others.len() > 1 {
                    let services = self.services.clone();
                    let handle = window.window_handle();
                    let took = Some(took);
                    cx.defer(move |cx| {
                        crate::app_windows::open_session_windows(
                            cx, &services, others, took, handle,
                        );
                    });
                }
                return true;
            }
        }
        // The start tab is in place (Home page, last folder...): the pinned tabs go in front of it
        // and it stays the active one.
        if let Some(pinned) = pinned {
            self.restore_session_before(&pinned, window, cx);
        }
        false
    }

    /// Where the only window goes once the settings are read: to the place of the session's window
    /// it takes the tabs of, or where the last window was when it opened before they said so.
    /// `None` leaves it: it opened there (`open_explorer_window`), or another one is open.
    fn place_from_settings(
        &self,
        startup: Startup,
        start: crate::settings::StartLocation,
        settings: &crate::settings::Settings,
        last: &crate::session_state::SessionState,
        cx: &App,
    ) -> Option<crate::settings::WindowPlace> {
        if other_explorer_windows(cx) {
            return None;
        }
        // Opened on a folder, it takes the window used last in single window mode only; else the
        // first in the taskbar (`start_from_settings`).
        let takes_tabs = start == crate::settings::StartLocation::LastSession
            && (startup == Startup::Default || settings.single_window);
        let windows = last.last_windows();
        let took = if startup == Startup::Default {
            crate::settings::SessionWindow::first_in_taskbar(&windows)
        } else {
            0
        };
        let front = windows.into_iter().nth(took).filter(|_| takes_tabs);
        front
            .and_then(|w| w.place)
            .or_else(|| last.window.clone().filter(|_| self.opened_before_settings))
    }

    /// [`Self::place_from_settings`] for a window opened on a folder (`asked`) or not.
    #[cfg(test)]
    pub(crate) fn place_on_reading(
        &self,
        asked: bool,
        start: crate::settings::StartLocation,
        settings: &crate::settings::Settings,
        last: &crate::session_state::SessionState,
        cx: &App,
    ) -> Option<crate::settings::WindowPlace> {
        let startup = if asked {
            Startup::AroundAsked
        } else {
            Startup::Default
        };
        self.place_from_settings(startup, start, settings, last, cx)
    }

    /// The first window, opened on a folder before the settings were read: once they are, the last
    /// session may come back around it.
    pub(crate) fn restore_session_when_read(&mut self) {
        if self.startup == Startup::Done {
            self.startup = Startup::AroundAsked;
        }
    }

    /// A window opened on a folder asked for (on the command line, by another program): a first
    /// run's welcome page goes beside it, not over it. Call before the window's first frame.
    pub(crate) const fn mark_opened_on_folder(&mut self) {
        self.opened_on_folder = true;
    }

    /// The window's first frame has the folder's list if that is in by now: it was started before
    /// the window was there (`explorer/ahead.rs`). Call before the window's first frame.
    pub(crate) fn list_in_first_frame(&self, cx: &mut Context<Self>) {
        self.active_view().update(cx, Explorer::list_in_first_frame);
    }

    /// A window the resident process opened on request: time its start from `received`, when
    /// the request arrived. Call before the window's first frame.
    pub(crate) const fn time_from_request(&mut self, received: Instant) {
        self.start_clock = StartClock::Request(received);
    }

    /// The window's first frame shows the active tab's panes: the active one takes the window's
    /// start timing. A page on top (Home, Settings) means no folder's start is timed.
    pub(super) fn hand_start_clock(&self, clock: StartClock, cx: &mut Context<Self>) {
        if clock == StartClock::Untimed {
            return;
        }
        if let Some(view) = self.tabs.get(self.active).map(Tab::view) {
            view.update(cx, |pane, _| pane.time_start(clock));
        }
    }
}

/// Whether another Arke window is open besides this one. Menus open in windows of their own
/// (`popup.rs`), so not every window counts.
fn other_explorer_windows(cx: &App) -> bool {
    cx.windows()
        .iter()
        .filter(|w| w.downcast::<Workspace>().is_some())
        .count()
        > 1
}
