//! A window's start: the last session's tabs and the start location, once settings are read.

use std::path::Path;
use std::time::Instant;

use arke_core::NavKind;
use gpui::{App, Context, Entity, Window};

use super::{Startup, Tab, Workspace, saved};
use crate::explorer::StartClock;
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
        self.restore_shown_workspace(session.workspace.as_ref(), &ids, None);
        self.active = session.active.min(self.tabs.len() - 1);
        self.keep_pins_first();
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
        // The folder asked for is open already: no second tab of it.
        let mut session = session.clone();
        // The tab open now, when it stands for a tab of the session's workspace.
        let mut kept_in_workspace = None;
        if let Some(path) = showing
            && let Some(ix) = session
                .tabs
                .iter()
                .position(|t| t.panes.len() == 1 && t.panes[0] == path)
        {
            let saved = session.tabs.remove(ix);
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
        let ids = self.restore_tabs(&session, false, window, cx);
        self.restore_shown_workspace(session.workspace.as_ref(), &ids, kept_in_workspace);
        self.keep_pins_first();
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
    fn restore_shown_workspace(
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
    fn restore_tabs(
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
                self.split(tab_ix, second.clone(), window, cx);
                if let Some(tab) = self.tabs.get_mut(tab_ix) {
                    tab.active_pane = saved.active_pane.min(1);
                    tab.ratio = saved.ratio.clamp(0.2, 0.8);
                }
            }
            if let Some(tab) = self.tabs.get_mut(tab_ix) {
                tab.pinned = saved.pinned;
                tab.name = saved.name.clone().filter(|_| saved.pinned);
                tab.synced = saved.synced && tab.is_split();
            }
            ids.push(self.tabs.get(tab_ix).map(|t| t.id));
            if saved.home {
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
                None => {}
            }
        }
        ids
    }

    /// Settings loaded: if no path was given and the start location is the last session, switch once.
    pub(super) fn start_from_settings(
        &mut self,
        store: &Entity<SettingsStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.startup == Startup::Done {
            return;
        }
        let store = store.read(cx);
        if !store.loaded {
            return;
        }
        let startup = std::mem::replace(&mut self.startup, Startup::Done);
        let start = crate::update::start_location(store.settings.start_location);
        crate::update::start_handled();
        if let Some(place) = self.place_from_settings(startup, start, &store.settings, cx) {
            crate::window_place::move_to_place(window, place, cx);
        }
        if startup == Startup::AroundAsked {
            // Opened on a folder before the settings were read: the last session comes back
            // around it, as when they are read in time (`open_explorer_window`).
            if other_explorer_windows(cx) {
                return;
            }
            if start != crate::settings::StartLocation::LastSession {
                // Only the pinned tabs come back, in front of the folder asked for.
                let pinned = store.settings.last_pinned_tabs();
                if !pinned.tabs.is_empty() {
                    self.restore_session_before(&pinned, window, cx);
                }
                return;
            }
            let mut others = store.settings.last_windows();
            let single_window = store.settings.single_window;
            if others.is_empty() {
                return;
            }
            if single_window {
                // This window takes the one used last, with the folder in front.
                let front = others.remove(0);
                self.restore_session_before(&front.session, window, cx);
            }
            if !others.is_empty() {
                let services = self.services.clone();
                let handle = window.window_handle();
                cx.defer(move |cx| {
                    crate::app_windows::open_session_windows(cx, &services, others, handle);
                });
            }
            return;
        }
        // Pinned tabs come back whatever the start location is; with the last tabs they are part
        // of the session, and another open window has them already.
        let mut pinned = None;
        if start != crate::settings::StartLocation::LastSession && !other_explorer_windows(cx) {
            pinned = Some(store.settings.last_pinned_tabs()).filter(|s| !s.tabs.is_empty());
        }
        match start {
            crate::settings::StartLocation::Home => {}
            crate::settings::StartLocation::HomePage => self.open_home_as(false, true, window, cx),
            crate::settings::StartLocation::LastFolder => {
                if let Some(last) = store.last_session_folder.clone() {
                    self.active_view()
                        .update(cx, |v, cx| v.navigate(last, NavKind::New, cx));
                }
            }
            crate::settings::StartLocation::LastSession => {
                // The last tabs are already open in another window (restoring them again would
                // duplicate them): a new window starts on Home instead (#178).
                if other_explorer_windows(cx) {
                    self.open_home_as(false, true, window, cx);
                    return;
                }
                // This window takes the one used last; the others open behind it.
                let mut others = store.settings.last_windows();
                if others.is_empty() {
                    return;
                }
                let front = others.remove(0);
                let Some(first) = front.first_folder().cloned() else {
                    return;
                };
                self.active_view()
                    .update(cx, |v, cx| v.navigate(first, NavKind::New, cx));
                self.restore_session(&front.session, window, cx);
                if !others.is_empty() {
                    let services = self.services.clone();
                    let handle = window.window_handle();
                    cx.defer(move |cx| {
                        crate::app_windows::open_session_windows(cx, &services, others, handle);
                    });
                }
            }
        }
        // The start tab is in place (Home page, last folder...): the pinned tabs go in front of it
        // and it stays the active one.
        if let Some(pinned) = pinned {
            self.restore_session_before(&pinned, window, cx);
        }
    }

    /// Where the only window goes once the settings are read: to the place of the window used last
    /// when it takes that one's tabs, or where the last window was when it opened before they said
    /// so. `None` leaves it: it opened there (`open_explorer_window`), or another one is open.
    fn place_from_settings(
        &self,
        startup: Startup,
        start: crate::settings::StartLocation,
        settings: &crate::settings::Settings,
        cx: &App,
    ) -> Option<crate::settings::WindowPlace> {
        if other_explorer_windows(cx) {
            return None;
        }
        // Opened on a folder, it takes the window used last in single window mode only.
        let takes_tabs = start == crate::settings::StartLocation::LastSession
            && (startup == Startup::Default || settings.single_window);
        let front = settings
            .last_windows()
            .into_iter()
            .next()
            .filter(|_| takes_tabs);
        front.and_then(|w| w.place).or_else(|| {
            settings
                .window
                .clone()
                .filter(|_| self.opened_before_settings)
        })
    }

    /// [`Self::place_from_settings`] for a window opened on a folder (`asked`) or not.
    #[cfg(test)]
    pub(crate) fn place_on_reading(
        &self,
        asked: bool,
        start: crate::settings::StartLocation,
        settings: &crate::settings::Settings,
        cx: &App,
    ) -> Option<crate::settings::WindowPlace> {
        let startup = if asked {
            Startup::AroundAsked
        } else {
            Startup::Default
        };
        self.place_from_settings(startup, start, settings, cx)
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
