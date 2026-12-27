// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Dual pane extras and saved workspaces, the parts of `Workspace` that look at more than one
//! pane or tab at a time:
//!
//! - **Synchronized browsing** (Ctrl+Shift+S): going into a subfolder or up in the active pane
//!   repeats the same relative move in the other pane, when that folder exists there.
//! - **Compare folders** (Ctrl+Shift+D): marks items that only one side has or that differ in size
//!   or modified time (`arke_core::compare`, run off the UI thread). Stops when either pane goes
//!   to another folder; refreshes when a listing changes.
//! - **Saved workspaces**: the open tabs, with their splits, folders and the folders expanded in
//!   their lists, saved under a name (`saved_workspaces.rs`). Opening one replaces the open tabs,
//!   which stay in the workspace they were in or, in none, are kept as the unsaved ones. A
//!   workspace keeps up with its window while that is on for it (#1064), else it is changed only
//!   when asked ("Update with current tabs", #445).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::NavKind;
use arke_core::path::{PathMove, apply_move, path_move};
use gpui::{App, ClickEvent, Context, Entity, Subscription, Task, Window, prelude::*};
use rust_i18n::t;

use super::Workspace;
use super::sides::Spot;
use super::tabs::ClosedTab;
use super::workspace_card::WorkspaceCard;
use crate::assets::Icon;
use crate::explorer::Explorer;
use crate::saved_workspaces::{SavedWorkspace, WorkspaceStore, Workspaces, clean_name, same_name};
use crate::settings::{Session, SessionTab, SessionWindow, SettingsStore};
use crate::theme;
use crate::workspace::TooltipBelowExt as _;

/// This window's saved workspaces: the card of one while it is open, and the saved workspace its
/// tabs came from. Only this module and `workspace_card.rs` change it; the session code reads what
/// the window shows with [`Saved::shown`] and puts it back with [`Saved::restore_shown`].
pub(super) struct Saved {
    /// The card a workspace is made or changed on, while it is open.
    card: Option<(Entity<WorkspaceCard>, Subscription)>,
    /// The card closed without a choice, fading out (it draws itself leaving).
    pub(super) card_closing: Option<crate::motion::Leaving<Entity<WorkspaceCard>>>,
    /// What had the keyboard before the card.
    pub(super) card_return: Option<gpui::FocusHandle>,
    /// Where the title row's button was drawn last.
    pub(super) title_button: super::sidebar::DrawnAt,
    /// The saved workspace this window was opened from or saved as last (#269).
    shown: Option<ShownWorkspace>,
    /// The last session brought `shown` back, without the folders expanded in its lists: they
    /// come from the saved workspace once it is read, and until then it isn't written over.
    expand: bool,
    /// The workspace to go to once the saved ones are read ("Open first when Arke starts").
    first: Option<First>,
    /// The tabs of the workspaces this window left, for where Back and Forward went in each. In
    /// memory only: what must not be lost is in the workspace.
    away: Vec<Away>,
}

/// The workspace opened first when Arke starts.
struct First {
    name: String,
    /// The window has the tabs of the last session, not one Arke opened to start with.
    replaces_session: bool,
    /// The pinned tabs of the last session, which the window doesn't have.
    pinned: Option<Session>,
}

/// The tabs of a workspace a window left.
struct Away {
    /// `None`: they were in none.
    name: Option<String>,
    tabs: Vec<ClosedTab>,
}

/// What became of the tabs a window leaves for others.
enum Left {
    /// The workspace of this name has them, or with `None` the unsaved ones do.
    Kept(Option<String>),
    /// Nothing keeps them: they close, and Ctrl+Shift+T brings them back.
    Closed,
    /// Arke opened them itself on its way to the workspace it opens first.
    Start,
}

impl Saved {
    /// No card open and no saved workspace shown. The window follows the saved workspaces itself
    /// (`redraw::Stores::WORKSPACES`).
    pub(super) fn new() -> Self {
        Self {
            card: None,
            card_closing: None,
            card_return: None,
            title_button: super::sidebar::DrawnAt::default(),
            shown: None,
            expand: false,
            first: None,
            away: Vec::new(),
        }
    }

    /// The saved workspace this window shows, if any.
    pub(super) const fn shown(&self) -> Option<&ShownWorkspace> {
        self.shown.as_ref()
    }

    /// The window shows `shown` again, as the last session left it.
    pub(super) fn restore_shown(&mut self, shown: ShownWorkspace) {
        self.shown = Some(shown);
        self.expand = true;
    }

    /// The workspace `from` is called `to` now.
    fn renamed(&mut self, from: &str, to: &str) {
        if let Some(shown) = self.shown.as_mut().filter(|s| s.is(from)) {
            to.clone_into(&mut shown.name);
        }
        for away in &mut self.away {
            if away.name.as_deref().is_some_and(|n| same_name(n, from)) {
                away.name = Some(to.to_owned());
            }
        }
    }

    /// The tabs of `name` as this window left them, if it did.
    fn take_away(&mut self, name: Option<&str>) -> Vec<ClosedTab> {
        let ix = self.away.iter().position(|a| a.name.as_deref() == name);
        ix.map_or_else(Vec::new, |ix| self.away.swap_remove(ix).tabs)
    }

    /// The card that is open.
    pub(super) fn open_card(&self) -> Option<Entity<WorkspaceCard>> {
        self.card.as_ref().map(|(card, _)| card.clone())
    }

    /// `card` is open from now on, in place of another; `events`: what it asks for.
    pub(super) fn set_card(&mut self, card: Entity<WorkspaceCard>, events: Subscription) {
        self.card = Some((card, events));
        self.card_closing = None;
    }

    /// `card` is done with.
    pub(super) fn drop_card(&mut self, card: &Entity<WorkspaceCard>) {
        if self.card.as_ref().is_some_and(|(open, _)| open == card) {
            self.card = None;
        }
    }

    /// The card to draw: the open one, or one closed without a choice fading out.
    pub(super) fn card(&self) -> Option<Entity<WorkspaceCard>> {
        self.open_card()
            .or_else(|| self.card_closing.as_ref().map(|ghost| ghost.value.clone()))
    }
}

/// A running folder comparison of the two panes shown.
#[derive(Default)]
pub(super) struct CompareState {
    /// The panes compared, left and right, once the comparison ran.
    views: Option<[gpui::WeakEntity<Explorer>; 2]>,
    /// Listing (generation, version) of each pane the current marks belong to; when either
    /// changes (a refresh, a file copied over) the comparison runs again.
    seen: Option<[(u64, u64); 2]>,
    _task: Option<Task<()>>,
}

impl CompareState {
    /// The comparison is over: the panes lose their marks.
    pub(super) fn end(self, cx: &mut App) {
        for view in self.views.iter().flatten() {
            let _ = view.update(cx, |e, cx| e.set_compare(None, cx));
        }
    }

    /// Whether the marks are for these two panes, or for none yet.
    fn is_for(&self, now: &[Entity<Explorer>; 2]) -> bool {
        self.views.as_ref().is_none_or(|views| {
            views
                .iter()
                .zip(now)
                .all(|(then, now)| then.entity_id() == now.entity_id())
        })
    }
}

impl Workspace {
    // --- Synchronized browsing ---

    /// Turns synchronized browsing on or off. Not in a pinned tab: its panes keep their folders,
    /// so there would be nothing to repeat.
    pub(super) fn toggle_sync(&mut self, cx: &mut Context<Self>) {
        if !self.pair_syncable() {
            return;
        }
        let Some(pair) = self.pair_mut() else {
            return;
        };
        pair.synced = !pair.synced;
        // Start from where both panes are now.
        for spot in self.shown().spots() {
            let pane = &mut self.tabs[spot.tab].panes[spot.pane];
            pane.last = pane.view.read(cx).current_path().map(Path::to_path_buf);
        }
        cx.notify();
    }

    /// A pane finished opening `path`. Ends a comparison, and with synchronized browsing repeats
    /// the move in the other pane (only for moves the user made in the active pane, so the
    /// repeated move doesn't bounce back).
    pub(super) fn pane_navigated(
        &mut self,
        tab_ix: usize,
        pane_ix: usize,
        path: &Path,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get_mut(tab_ix) else {
            return;
        };
        let Some(pane) = tab.panes.get_mut(pane_ix) else {
            return;
        };
        // The mark of "Open folders in Arke" (#285) holds only while this side stays on its folder.
        if pane
            .early
            .as_ref()
            .is_some_and(|(early, _)| !crate::explorer::same_folder(early, path))
        {
            pane.early = None;
        }
        let old = pane.last.replace(path.to_path_buf());
        if old.as_deref() == Some(path) {
            // A refresh: the comparison picks the new listing up by itself.
            return;
        }
        let in_use = pane_ix == tab.active_pane;
        let spot = Spot {
            tab: tab_ix,
            pane: pane_ix,
        };
        let Some(beside) = self.beside(spot) else {
            return;
        };
        let pinned = [spot, beside].iter().any(|s| self.tabs[s.tab].pinned);
        // Of two sides, the one in use is the active tab's.
        let in_use = in_use && (beside.tab == tab_ix || tab_ix == self.active);
        let Some(pair) = self.pair_of(spot) else {
            return;
        };
        let synced = pair.synced;
        if let Some(compare) = pair.compare.take() {
            compare.end(cx);
            cx.notify();
        }
        if !synced || pinned || !in_use {
            return;
        }
        let Some(step) = old.and_then(|old| path_move(&old, path)) else {
            return;
        };
        let other = self.view_at(beside).clone();
        let Some(base) = other.read(cx).current_path().map(Path::to_path_buf) else {
            return;
        };
        // A parent always exists; a subfolder of the same name may not, which is looked up off
        // the UI thread (it may be a slow network folder).
        let fs = Arc::clone(&self.services.fs);
        let (tx, rx) = flume::bounded(1);
        let from = base.clone();
        crate::explorer::spawn_thread("sync-browse", move || {
            let target = match &step {
                PathMove::Down(names) => find_subfolder(fs.as_ref(), &from, names),
                PathMove::Up(_) => apply_move(&from, &step),
            };
            let _ = tx.send(target);
        });
        cx.spawn(async move |_, cx| {
            let Ok(Some(target)) = rx.recv_async().await else {
                return;
            };
            other.update(cx, |e, cx| {
                // Skip it if that pane went somewhere else in the meantime.
                if e.current_path() == Some(base.as_path()) {
                    e.navigate(target, NavKind::New, cx);
                }
            });
        })
        .detach();
    }

    // --- Compare folders ---

    pub(super) fn toggle_compare(&mut self, cx: &mut Context<Self>) {
        let Some(pair) = self.pair_mut() else {
            return;
        };
        match pair.compare.take() {
            Some(compare) => compare.end(cx),
            None => pair.compare = Some(CompareState::default()),
        }
        cx.notify();
    }

    pub(super) fn select_differences(&self, cx: &mut Context<Self>) {
        if self.pair().is_none_or(|pair| pair.compare.is_none()) {
            return;
        }
        for spot in self.shown().spots() {
            self.view_at(spot).update(cx, Explorer::select_compared);
        }
    }

    /// Before paint: (re)runs the comparison of the two panes shown once both listings are
    /// complete and whenever either changes. The work happens on a background thread. Another
    /// tab shown on one of the window's sides ends it, as another folder does.
    pub(super) fn refresh_compare(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown();
        let (Some(left), Some(right)) = (shown.get(0), shown.get(1)) else {
            return;
        };
        let views = [left, right].map(|spot| self.view_at(spot).clone());
        let Some(pair) = self.pair_mut() else {
            return;
        };
        let Some(compare) = &pair.compare else {
            return;
        };
        if !compare.is_for(&views) {
            if let Some(compare) = pair.compare.take() {
                compare.end(cx);
                cx.notify();
            }
            return;
        }
        let seen = compare.seen;
        let listing = |ix: usize| {
            views[ix]
                .read(cx)
                .model
                .as_ref()
                .filter(|m| m.complete)
                .map(|m| ((m.generation, m.version), Arc::clone(&m.entries)))
        };
        let (Some((left_key, left)), Some((right_key, right))) = (listing(0), listing(1)) else {
            return;
        };
        let key = [left_key, right_key];
        if seen == Some(key) {
            return;
        }
        let marked = [views[0].downgrade(), views[1].downgrade()];
        let work = cx
            .background_executor()
            .spawn(async move { arke_core::compare::compare(&left, &right) });
        let task = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                // Still comparing the same listings?
                let [left, right] = views;
                let current = this
                    .locate(&left)
                    .and_then(|(tab, pane)| this.pair_of(Spot { tab, pane }))
                    .and_then(|pair| pair.compare.as_ref())
                    .is_some_and(|c| c.seen == Some(key));
                if !current {
                    return;
                }
                left.update(cx, |e, cx| e.set_compare(Some(Arc::new(result.left)), cx));
                right.update(cx, |e, cx| e.set_compare(Some(Arc::new(result.right)), cx));
            });
        });
        if let Some(pair) = self.pair_mut() {
            pair.compare = Some(CompareState {
                views: Some(marked),
                seen: Some(key),
                _task: Some(task),
            });
        }
    }

    // --- Saved workspaces ---

    /// The workspace `from` is called `to` now: every window that shows it or left it says so, and
    /// it stays the one opened first.
    pub(super) fn workspace_renamed(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        let was_first = is_start_workspace(from, cx);
        self.saved.renamed(from, to);
        let names = (from.to_owned(), to.to_owned());
        in_other_windows(cx, move |ws| ws.saved.renamed(&names.0, &names.1));
        if was_first {
            Self::set_start_workspace(Some(to.to_owned()), cx);
        }
        cx.notify();
    }

    /// The name a new workspace is offered under (#829): the title of the first tab that isn't
    /// pinned (pinned tabs are often the same ones, so they don't tell one apart), and how many
    /// tabs come with it, as in "Downloads + 2". `count` is the number of tabs saved. "Workspace"
    /// when no tab has a title.
    pub(super) fn name_from_tabs(&self, count: usize, cx: &App) -> String {
        let tab = self
            .tabs
            .iter()
            .find(|t| !t.pinned)
            .or_else(|| self.tabs.first());
        let title = tab.map(|tab| {
            let view = tab.view();
            tab.name
                .clone()
                .filter(|_| tab.pinned)
                .or_else(|| self.page_title(view.entity_id()).map(|(title, _)| title))
                .unwrap_or_else(|| view.read(cx).folder_title().to_string())
        });
        match title.as_deref().map(clean_name).filter(|t| !t.is_empty()) {
            Some(title) if count > 1 => t!(
                "workspaces.name_more",
                name = title,
                count = arke_core::format::format_count(count - 1)
            )
            .into_owned(),
            Some(title) => title,
            None => t!("workspaces.default_name").into_owned(),
        }
    }

    /// Opens the saved workspace `name`: its tabs replace the open ones, which stay in the
    /// workspace they were in, or are kept as the unsaved tabs. One that keeps up with its window
    /// is open in one window only: asked for again, that window comes forward.
    pub(crate) fn open_saved_workspace(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved: Option<SavedWorkspace> = WorkspaceStore::global(cx)
            .read(cx)
            .workspaces()
            .get(name)
            .cloned();
        let Some(saved) = saved.filter(|w| !w.tabs.is_empty()) else {
            return;
        };
        if saved.auto {
            if self.shown_workspace_name(cx).as_ref() == Some(&saved.name) {
                self.focus_active(window, cx);
                return;
            }
            if let Some(other) = window_showing(&saved.name, Some(window.window_handle()), cx) {
                come_forward(other, cx);
                return;
            }
        }
        let left = self.leave_tabs(cx);
        self.switch_tabs(left, &saved.session(), window, cx);
    }

    /// Opens the kept tabs that are in no workspace: they are this window's again, no longer kept.
    pub(crate) fn open_unsaved_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let kept = WorkspaceStore::global(cx)
            .update(cx, |store, cx| store.update(Workspaces::take_unsaved, cx));
        if let Some(kept) = kept {
            let left = self.leave_tabs(cx);
            self.switch_tabs(left, &kept, window, cx);
            // They leave one file for the other, the last session's, which is written first: one
            // of the two has them whatever stops Arke in between.
            self.save_session_if_changed(window, cx);
            let session = SettingsStore::global(cx).read(cx).state.clone();
            WorkspaceStore::global(cx).update(cx, |store, _| {
                store.write_after(move || session.save_blocking());
            });
        }
    }

    /// Replaces the window's tabs with those of `to`, and has it show `to`'s workspace. What
    /// became of the ones it had is `left` ([`Self::leave_tabs`]).
    fn switch_tabs(
        &mut self,
        left: Left,
        to: &Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let replaced: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let name = to.workspace.as_ref().map(|w| w.name.as_str());
        let mut back = self.saved.take_away(name);
        let ids = self.restore_tabs(to, false, window, cx);
        // Behind the ones they replace, which come back in the places they had; the pinned ones
        // among those kept the new ones from their order.
        let front = self.tabs.get(self.active).map(|t| t.id);
        let order = |t: &super::Tab| ids.iter().position(|id| *id == Some(t.id));
        self.tabs.sort_by_key(order);
        self.active = (self.tabs.iter().position(|t| Some(t.id) == front)).unwrap_or(0);
        // Closed before the new ones' pages open: Settings and the Recycle Bin are open once.
        match left {
            Left::Kept(name) => {
                let tabs = self.put_away(&replaced, cx);
                self.saved.away.retain(|a| a.name != name);
                self.saved.away.push(Away { name, tabs });
            }
            Left::Closed => self.close_replaced(&replaced, cx),
            Left::Start => drop(self.put_away(&replaced, cx)),
        }
        // Back and Forward go where they did when this window left these tabs.
        let mut with_steps = Vec::new();
        for (saved, id) in to.tabs.iter().zip(&ids) {
            let Some(ix) = id.and_then(|id| self.tabs.iter().position(|t| t.id == id)) else {
                continue;
            };
            if let Some(panes) = ClosedTab::take_panes(&mut back, saved) {
                self.restore_panes(ix, panes, true, window, cx);
                self.activate_pane(ix, saved.active_pane, window, cx);
                with_steps.extend(*id);
            }
        }
        self.restore_pages(to, &ids, window, cx);
        self.saved.shown = None;
        self.restore_shown_workspace(to.workspace.as_ref(), &ids, None);
        self.saved.expand = false;
        self.restore_sides(to.split.as_ref(), &ids, cx);
        self.sort_tabs();
        let active = ids.get(to.active).copied().flatten();
        let active = active.or_else(|| ids.iter().copied().flatten().next());
        self.active = self
            .tabs
            .iter()
            .position(|t| Some(t.id) == active)
            .unwrap_or(0);
        self.note_kept_histories(&with_steps, cx);
        self.focus_active(window, cx);
        cx.notify();
    }

    /// The window is about to show other tabs: the ones it has go into the workspace it shows, or
    /// in none become the unsaved ones. A workspace that doesn't keep up stays as it was saved;
    /// only the tabs pinned since are kept, as unsaved ones.
    fn leave_tabs(&self, cx: &mut Context<Self>) -> Left {
        let now = self.workspace_snapshot(cx);
        let shown = self.shown_workspace(cx);
        let store = WorkspaceStore::global(cx);
        match shown {
            Some(shown) if shown.auto => {
                store.update(cx, |store, _| store.follow(&shown.name, &now));
                Left::Kept(Some(shown.name))
            }
            Some(shown) => {
                let pinned = Session {
                    tabs: (now.tabs.into_iter())
                        .filter(|tab| tab.pinned && !shown.has_pinned(tab))
                        .collect(),
                    ..Session::default()
                };
                store.update(cx, |store, cx| {
                    store.update(|w| w.keep_unsaved(&pinned), cx);
                });
                Left::Closed
            }
            None if self.is_just_opened(cx) => Left::Closed,
            None => {
                store.update(cx, |store, cx| {
                    store.update(|w| w.keep_unsaved(&now), cx);
                });
                Left::Kept(None)
            }
        }
    }

    /// The window has nothing to keep: one tab, not pinned, on Home or the user's folder.
    fn is_just_opened(&self, cx: &App) -> bool {
        let [tab] = self.tabs.as_slice() else {
            return false;
        };
        !tab.pinned
            && !tab.is_split()
            && (self.tab_has_home(0)
                || self.tab_page(0, cx).is_none()
                    && (tab.view().read(cx).display_path())
                        .is_some_and(|path| path == super::home()))
    }

    /// Before each frame: the tabs of a workspace that keeps up with this window are all of the
    /// window's. Once the saved workspaces are read, what waited for them is done after the frame.
    pub(super) fn sync_shown_workspace(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.saved.shown.is_none() && self.saved.first.is_none() {
            return;
        }
        let Some(store) = WorkspaceStore::try_global(cx).filter(|s| s.read(cx).loaded()) else {
            return;
        };
        if self.saved.expand || self.saved.first.is_some() {
            cx.defer_in(window, |this, window, cx| {
                this.expand_as_saved(cx);
                this.go_to_first(window, cx);
            });
        }
        let Some(shown) = self.saved.shown.as_mut() else {
            return;
        };
        let auto = (store.read(cx).workspaces())
            .get(&shown.name)
            .is_some_and(|w| w.auto);
        if auto && !(self.tabs.iter().map(|t| t.id)).eq(shown.tabs.iter().copied()) {
            shown.tabs = self.tabs.iter().map(|t| t.id).collect();
        }
    }

    /// The last session brought back the tabs of a workspace that keeps up with its window; the
    /// folders expanded in their lists are only in the workspace.
    fn expand_as_saved(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.saved.expand) {
            return;
        }
        let Some(saved) = self.shown_workspace(cx).filter(|w| w.auto) else {
            return;
        };
        for (ix, tab) in self.tabs.iter().enumerate() {
            let page = self.tab_page(ix, cx);
            let on = |saved: &&SessionTab| {
                saved.page == page
                    && (tab.panes.iter().map(|p| p.view.read(cx).kept_path()))
                        .eq(saved.panes.iter().map(|path| Some(path.as_path())))
            };
            let Some(saved) = saved.tabs.iter().find(on) else {
                continue;
            };
            for (pane, (path, names)) in
                (tab.panes.iter()).zip(saved.panes.iter().zip(&saved.expanded))
            {
                if !names.is_empty() {
                    pane.view
                        .update(cx, |e, _| e.restore_expanded(path.clone(), names));
                }
            }
        }
    }

    /// Arke starts with this window: it goes to the workspace chosen to open first (#1759), once
    /// the saved ones are read. `session` are the windows of the last session coming back, this
    /// one among them; one of them may show the workspace already. Returns the `pinned` tabs of
    /// the last session when they are to be opened as usual.
    pub(crate) fn go_to_start_workspace(
        &mut self,
        session: &[SessionWindow],
        pinned: Option<Session>,
        cx: &App,
    ) -> Option<Session> {
        let chosen = SettingsStore::try_global(cx)
            .and_then(|store| store.read(cx).settings.start_workspace.clone());
        let Some(name) = chosen else {
            return pinned;
        };
        let shows = |w: &SessionWindow| {
            (w.session.workspace.as_ref()).is_some_and(|shown| same_name(&shown.name, &name))
        };
        if session.iter().any(shows) {
            return pinned;
        }
        self.saved.first = Some(First {
            name,
            replaces_session: !session.is_empty(),
            pinned,
        });
        None
    }

    /// On to the workspace of [`Self::go_to_start_workspace`].
    fn go_to_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(first) = self.saved.first.take() else {
            return;
        };
        let store = WorkspaceStore::global(cx);
        let saved = store.read(cx).workspaces();
        let to = (saved.get(&first.name))
            .filter(|w| !w.tabs.is_empty())
            .map(SavedWorkspace::session);
        let Some(to) = to else {
            // Gone with its file: a start as usual.
            if let Some(pinned) = &first.pinned {
                self.restore_session_before(pinned, window, cx);
            }
            return;
        };
        // Those pinned in no workspace stay in none.
        if let Some(mut pinned) = first.pinned {
            let known = |tab: &SessionTab| saved.list().iter().any(|w| w.has_pinned(tab));
            pinned.tabs.retain(|tab| !known(tab));
            store.update(cx, |store, cx| {
                store.update(|w| w.keep_unsaved(&pinned), cx);
            });
        }
        let left = if first.replaces_session {
            self.leave_tabs(cx)
        } else {
            Left::Start
        };
        self.switch_tabs(left, &to, window, cx);
    }

    /// The name of the workspace that keeps up with this window, with its tabs as they are to be
    /// kept in it. `None` when there is none, or it wasn't read yet.
    pub(super) fn followed(&self, cx: &App) -> Option<(String, Session)> {
        let shown = self.saved.shown.as_ref().filter(|_| !self.saved.expand)?;
        let store = WorkspaceStore::try_global(cx)?;
        let auto = (store.read(cx).workspaces())
            .get(&shown.name)
            .is_some_and(|w| w.auto);
        auto.then(|| (shown.name.clone(), self.workspace_snapshot(cx)))
    }

    /// Opens the workspace `name` in a window of its own, unless it keeps up with one already:
    /// that comes forward.
    pub(super) fn open_workspace_window(&self, name: &str, cx: &mut Context<Self>) {
        let saved = (WorkspaceStore::global(cx).read(cx).workspaces())
            .get(name)
            .cloned();
        let Some(saved) = saved.filter(|w| !w.tabs.is_empty()) else {
            return;
        };
        let services = self.services.clone();
        cx.defer(move |cx| {
            // A second window on it would keep other tabs in it.
            let there = saved.auto.then(|| window_showing(&saved.name, None, cx));
            if let Some(there) = there.flatten() {
                come_forward(there, cx);
            } else {
                crate::app_windows::open_saved_window(cx, &services, saved.session());
            }
        });
    }

    /// Whether the workspace `name` keeps up with the window that shows it (#1064). Turned on, it
    /// takes the tabs of this window if this one shows it, and other windows showing it go on
    /// with their tabs in none.
    pub(super) fn set_workspace_auto(&mut self, name: &str, auto: bool, cx: &mut Context<Self>) {
        let here = self.saved.shown.as_ref().is_some_and(|s| s.is(name));
        let now = here.then(|| self.workspace_snapshot(cx));
        WorkspaceStore::global(cx).update(cx, |store, cx| {
            store.update(
                |w| {
                    w.change(name, |saved| saved.auto = auto);
                    if let Some(now) = &now {
                        w.follow(name, now);
                    }
                },
                cx,
            );
        });
        self.saved.expand &= !here;
        Self::only_window_showing(name, here, cx);
        cx.notify();
    }

    /// The workspace `name` keeps up with one window: this one if it is shown `here`, else the
    /// first that shows it. The others show none from now on.
    pub(super) fn only_window_showing(name: &str, here: bool, cx: &mut Context<Self>) {
        let auto = (WorkspaceStore::global(cx).read(cx).workspaces())
            .get(name)
            .is_some_and(|w| w.auto);
        if !auto {
            return;
        }
        let (mut taken, name) = (here, name.to_owned());
        in_other_windows(cx, move |ws| {
            if ws.saved.shown.as_ref().is_some_and(|s| s.is(&name))
                && std::mem::replace(&mut taken, true)
            {
                ws.saved.shown = None;
            }
        });
    }

    /// Puts this window's tabs in the workspace `name`, in place of those it had (#445), with
    /// Undo on the toast. The window shows it from now on.
    pub(super) fn update_workspace(&mut self, name: &str, cx: &mut Context<Self>) {
        let now = self.workspace_snapshot(cx);
        let before = WorkspaceStore::global(cx).update(cx, |store, cx| {
            let before = store.workspaces().get(name).cloned()?;
            let saved = store.update(|w| w.save_window(&before.name, &now), cx);
            saved.ok().map(|_| before)
        });
        if let Some(before) = before {
            self.show_as(before.name.clone());
            Self::only_window_showing(name, true, cx);
            let text = t!("workspaces.updated", name = before.name.as_str()).into_owned();
            self.offer_undo(text, cx, move |cx| {
                WorkspaceStore::global(cx).update(cx, |store, cx| {
                    store.update(|w| w.put_back(before.clone()), cx);
                });
            });
            cx.notify();
        }
    }

    /// Deletes the workspace `name`; the toast offers Undo for a while, which puts it back in its
    /// place. A window that shows it keeps its tabs.
    pub(super) fn delete_workspace(&self, name: &str, cx: &mut Context<Self>) {
        let taken =
            WorkspaceStore::global(cx).update(cx, |store, cx| store.update(|w| w.take(name), cx));
        let Some((ix, saved)) = taken else {
            return;
        };
        let was_first = is_start_workspace(name, cx);
        if was_first {
            Self::set_start_workspace(None, cx);
        }
        let text = t!("workspaces.deleted", name = saved.name.as_str()).into_owned();
        self.offer_undo(text, cx, move |cx| {
            WorkspaceStore::global(cx).update(cx, |store, cx| {
                store.update(|w| w.restore(ix, saved.clone()), cx);
            });
            if was_first {
                Self::set_start_workspace(Some(saved.name.clone()), cx);
            }
        });
    }

    /// Deletes the kept tabs that are in no workspace; the toast offers Undo.
    pub(super) fn delete_unsaved_tabs(&self, cx: &mut Context<Self>) {
        let kept = WorkspaceStore::global(cx)
            .update(cx, |store, cx| store.update(Workspaces::take_unsaved, cx));
        if let Some(kept) = kept {
            let text = t!("workspaces.unsaved_deleted").into_owned();
            self.offer_undo(text, cx, move |cx| {
                WorkspaceStore::global(cx).update(cx, |store, cx| {
                    store.update(|w| w.put_back_unsaved(kept.clone()), cx);
                });
            });
        }
    }

    /// The workspace `name` opens first when Arke starts, or no longer (#1759).
    pub(super) fn set_start_workspace(name: Option<String>, cx: &mut App) {
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|st| st.start_workspace = name, cx);
        });
    }

    /// The window's tabs are the workspace `name` from now on.
    pub(super) fn show_as(&mut self, name: String) {
        self.saved.shown = Some(ShownWorkspace {
            name,
            tabs: self.tabs.iter().map(|t| t.id).collect(),
        });
        self.saved.expand = false;
    }

    /// A notice saying `text`, with Undo for a while.
    pub(super) fn offer_undo(
        &self,
        text: String,
        cx: &mut Context<Self>,
        undo: impl Fn(&mut App) + 'static,
    ) {
        self.active_view().update(cx, |view, cx| {
            view.notice.text = Some(text.clone());
            view.notice.actions = vec![crate::explorer::NoticeAction {
                text,
                label: t!("toast.undo").into_owned().into(),
                run: std::rc::Rc::new(undo),
            }];
            cx.notify();
        });
    }
}

/// Whether the workspace `name` is the one opened first when Arke starts.
pub(super) fn is_start_workspace(name: &str, cx: &App) -> bool {
    SettingsStore::try_global(cx).is_some_and(|store| {
        (store.read(cx).settings.start_workspace.as_deref()).is_some_and(|s| same_name(s, name))
    })
}

/// Runs `f` on every other file window and draws it anew, once this one is done: until then it
/// can't be told from them.
fn in_other_windows(cx: &mut Context<Workspace>, mut f: impl FnMut(&mut Workspace) + 'static) {
    let own = cx.entity_id();
    cx.defer(move |cx| {
        for window in cx.windows() {
            let Some(window) = window.downcast::<Workspace>() else {
                continue;
            };
            let _ = window.update(cx, |ws, _, cx| {
                if cx.entity_id() != own {
                    f(ws);
                    cx.notify();
                }
            });
        }
    });
}

/// The window that shows the workspace `name`, but for `besides`.
fn window_showing(
    name: &str,
    besides: Option<gpui::AnyWindowHandle>,
    cx: &App,
) -> Option<gpui::WindowHandle<Workspace>> {
    cx.windows()
        .into_iter()
        .filter(|w| Some(*w) != besides)
        .filter_map(|w| w.downcast::<Workspace>())
        .find(|w| {
            w.read(cx)
                .is_ok_and(|ws| ws.saved.shown.as_ref().is_some_and(|s| s.is(name)))
        })
}

/// Brings `window` to the front, once this one is done.
fn come_forward(window: gpui::WindowHandle<Workspace>, cx: &mut App) {
    cx.defer(move |cx| {
        let _ = window.update(cx, |_, window, _| window.activate_window());
    });
}

/// `base` followed by `names`, each matched case-insensitively against the folders actually
/// there (so the path keeps the other side's own spelling). `None` if one is missing.
fn find_subfolder(
    fs: &dyn arke_core::Fs,
    base: &Path,
    names: &[std::ffi::OsString],
) -> Option<PathBuf> {
    let mut dir = base.to_path_buf();
    for name in names {
        let want = name.to_string_lossy().to_lowercase();
        let found = fs
            .read_dir(&dir)
            .ok()?
            .filter_map(Result::ok)
            .find(|e| e.is_dir_like() && *e.sort_key == *want.as_str())?;
        dir.push(&*found.name);
    }
    Some(dir)
}

/// The saved workspace a window shows (#269): opened from it, or saved as it last.
pub(super) struct ShownWorkspace {
    name: String,
    /// The tabs that came from it (or were saved in it): once they are all closed, the window
    /// no longer shows it.
    tabs: Vec<u64>,
}

impl ShownWorkspace {
    /// The workspace `name` shown by the tabs `tabs` (ids), as the last session left it.
    pub(super) const fn new(name: String, tabs: Vec<u64>) -> Self {
        Self { name, tabs }
    }

    pub(super) fn name(&self) -> &str {
        &self.name
    }

    /// Whether the tab `id` came from the workspace.
    pub(super) fn has(&self, id: u64) -> bool {
        self.tabs.contains(&id)
    }

    /// Whether it is the workspace `name`.
    fn is(&self, name: &str) -> bool {
        same_name(&self.name, name)
    }
}

impl Workspace {
    /// The name of the saved workspace this window shows, while one of its tabs is open and it
    /// is still saved.
    pub(crate) fn shown_workspace_name(&self, cx: &App) -> Option<String> {
        self.shown_workspace_in(cx).map(|w| w.name.clone())
    }

    /// The saved workspace this window shows, as it is saved now.
    fn shown_workspace(&self, cx: &App) -> Option<SavedWorkspace> {
        self.shown_workspace_in(cx).cloned()
    }

    fn shown_workspace_in<'a>(&self, cx: &'a App) -> Option<&'a SavedWorkspace> {
        let shown = self.saved.shown.as_ref()?;
        let saved = (WorkspaceStore::try_global(cx)?.read(cx).workspaces()).get(&shown.name)?;
        // One that keeps up is shown whichever tabs are open.
        (saved.auto || self.tabs.iter().any(|t| shown.has(t.id))).then_some(saved)
    }

    /// The tab list's name for screen readers: "Tabs", then the workspace's name.
    pub(super) fn tabs_label(&self, cx: &mut App) -> String {
        tabs_label_of(self.shown_workspace_name(cx))
    }

    /// Lists the workspaces of window `ws`, from the title row while the sidebar, whose bottom row
    /// has them, isn't drawn.
    pub(super) fn workspaces_button(ws: gpui::WeakEntity<Self>) -> gpui::Stateful<gpui::Div> {
        let drawn_in = ws.clone();
        crate::components::IconButton::new(
            "open-workspaces",
            Icon::Workspaces,
            t!("workspaces.title").into_owned(),
        )
        .size(crate::components::IconButtonSize::Compact)
        .icon_color(theme::text_subtle())
        .into_div()
        .relative()
        .child(super::sidebar::noting(move |bounds, cx| {
            let _ = drawn_in.update(cx, |this, _| this.saved.title_button.set(bounds));
        }))
        .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            let _ = ws.update(cx, |this, cx| this.open_workspaces(window, cx));
        })
        .tooltip_below(t!("workspaces.title").into_owned())
    }
}

/// The tab list's name for screen readers: "Tabs", then the name of the saved workspace shown.
pub(super) fn tabs_label_of(name: Option<String>) -> String {
    let tabs = t!("sidebar.tabs");
    match name {
        Some(name) => crate::a11y::item_label(&tabs, &[name]),
        None => tabs.into_owned(),
    }
}
