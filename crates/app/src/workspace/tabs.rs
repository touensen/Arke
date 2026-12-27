// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tabs: opening, switching, closing and reopening them (Ctrl+Shift+T), pinning and reordering
//! them, and opening the folders clicked in the sidebar.

use std::path::{Path, PathBuf};
use std::time::Instant;

use arke_core::{History, NavKind, NavPage};
use gpui::{App, Context, Entity, Focusable, KeyDownEvent, Window};

use super::sides::{Pair, Slot};
use super::{CloseTab, NewTab, NewWindow, NextTab, PrevTab, ReopenClosedTab, Tab, Workspace, home};
use crate::explorer::{Explorer, Printers};
use crate::settings::{SessionPage, SessionSearch, SessionTab, SettingsStore};

/// Closed tabs remembered for Ctrl+Shift+T. Tabs closed together count as one.
const CLOSED_TABS_MAX: usize = 20;

/// What a pane takes with it when its tab comes back, reopened or in another window.
pub(super) struct KeptPane {
    pub(super) path: PathBuf,
    /// Where Back and Forward go from it.
    history: History,
    /// The page it was on, over `path`.
    page: Option<NavPage>,
    /// It listed the shelf in place of `path`.
    shelf: bool,
    /// What it was searched for, which runs again once it is shown (#1174).
    search: Option<SessionSearch>,
}

impl KeptPane {
    /// `None` for a pane that is on no folder.
    pub(super) fn of(view: &Explorer) -> Option<Self> {
        Some(Self {
            path: view.kept_path()?.to_path_buf(),
            history: view.history.clone(),
            page: view.page(),
            shelf: view.shows_shelf(),
            search: view.stored_search(),
        })
    }
}

/// A closed tab: its panes, its index, and which pane was active.
pub(super) struct ClosedTab {
    panes: Vec<KeptPane>,
    at: usize,
    active_pane: usize,
    /// What its two folders shared, without the comparison.
    pair: Pair,
    pinned: bool,
    /// The name a pinned tab was given.
    name: Option<String>,
    /// It was on the right side of the window.
    right: bool,
    /// The page the tab showed, which it comes back showing (#660).
    page: Option<ClosedPage>,
    together: Together,
    /// It was the tab shown.
    shown: bool,
}

impl ClosedTab {
    /// What its panes kept, taken out of `tabs` (the last tab first, as they are put away), for
    /// the one `saved` is: on the same folders, listing the shelf and searched as it was.
    pub(super) fn take_panes(tabs: &mut Vec<Self>, saved: &SessionTab) -> Option<Vec<KeptPane>> {
        let shelf = saved.page == Some(SessionPage::Shelf);
        let ix = tabs.iter().rposition(|tab| {
            let searches = (0..).map(|n| saved.searches.get(n).and_then(Option::as_ref));
            tab.panes.iter().map(|p| &p.path).eq(&saved.panes)
                && (tab.panes.len() > 1 || tab.panes.iter().all(|p| p.shelf == shelf))
                && (tab.panes.iter().zip(searches)).all(|(p, search)| p.search.as_ref() == search)
        })?;
        Some(tabs.remove(ix).panes)
    }
}

/// Whether a closed tab comes back on its own. Opening a saved workspace replaces all tabs, which
/// come back at once when nothing else keeps them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Together {
    /// On its own, or the last of those closed with it to come back.
    Last,
    /// With the one closed just before it.
    WithPrevious,
}

/// A page a closed tab was showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClosedPage {
    Home,
    Settings,
    Recycle,
}

/// Where the item at `ix` ends up after moving an item from `from` to `to`.
const fn index_after_move(ix: usize, from: usize, to: usize) -> usize {
    if ix == from {
        to
    } else if from < ix && ix <= to {
        ix - 1
    } else if to <= ix && ix < from {
        ix + 1
    } else {
        ix
    }
}

impl Workspace {
    /// Inserts a new tab at `at`. Background tabs do not take focus.
    pub(crate) fn open_tab(
        &mut self,
        path: PathBuf,
        at: usize,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.insert_tab(path, at, activate, window, cx);
    }

    /// "Open in new tab" and the like: with one tab per folder (a setting, on by default), a tab
    /// already showing `path` comes forward instead of a second one opening. Asked for in the
    /// background (middle click), that tab stays where it is: a run of middle clicks isn't
    /// interrupted. Duplicate tab and New tab here always open one ([`Self::open_tab`]). Of the
    /// window's two sides only the one it opens on counts: they are for seeing two folders.
    pub(crate) fn open_folder_tab(
        &mut self,
        path: PathBuf,
        at: usize,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if Self::one_tab_per_folder(cx)
            && let Some((tab, pane)) = self.tab_showing(&path, self.slot_at(at).right, cx)
        {
            if activate {
                self.activate_pane(tab, pane, window, cx);
            } else {
                // In the background nothing would seem to happen: the tab on it flashes.
                self.flash_tab(tab, cx);
            }
            return;
        }
        let at = self.insert_tab(path, at, activate, window, cx);
        let view = self.tabs[at].view().clone();
        view.update(cx, |e, _| e.printers = Printers::HandOver);
    }

    /// Opens `path` in a new tab from the content of tab `opener`: it goes right after that tab,
    /// and later ones opened in the background from it go after the earlier ones, in the order
    /// they were opened. Anything not opened from a tab's content goes at the end instead.
    pub(crate) fn open_child_tab(
        &mut self,
        opener: usize,
        path: PathBuf,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(opener_id) = self.tabs.get(opener).map(|t| t.id) else {
            return;
        };
        let at = self.child_slot(opener, opener_id);
        let before: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        self.open_folder_tab(path, at, activate, window, cx);
        if let Some(new) = self.tabs.iter().find(|t| !before.contains(&t.id)) {
            self.opener_run = (!activate).then_some((opener_id, new.id));
        }
    }

    /// Several selected folders opened in tabs from tab `opener` (no names to select then), or
    /// "Open file location in new tab" on search results there (#487, #695): each of
    /// `folders` opens in a tab after the opener (in the order given, a folder some tab already
    /// shows comes forward instead, as with any new tab), with its names selected. The first
    /// folder's tab ends up in front. The folder the results were searched in (`source` shows it
    /// under the results) leaves the search in place instead: a tab on it beside the search
    /// would show nothing new.
    pub(super) fn open_locations(
        &mut self,
        source: &Entity<Explorer>,
        opener: usize,
        folders: &[(PathBuf, Vec<std::sync::Arc<str>>)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let right = self.is_right(opener);
        for (dir, names) in folders {
            let searched = source
                .read(cx)
                .display_path()
                .is_some_and(|here| crate::explorer::same_folder(here, dir));
            if searched {
                source.update(cx, |explorer, cx| {
                    explorer.navigate_selecting_all(dir.clone(), NavKind::New, names.clone(), cx);
                });
                continue;
            }
            // In the background, so each lands after the one before it.
            self.open_child_tab(opener, dir.clone(), false, window, cx);
            if let Some((tab, pane)) = self.tab_showing(dir, right, cx) {
                let view = self.tabs[tab].panes[pane].view.clone();
                view.update(cx, |explorer, cx| {
                    explorer.select_in_folder(dir, names.clone(), cx);
                });
            }
        }
        if let Some((dir, _)) = folders.first()
            && let Some((tab, pane)) = self.tab_showing(dir, right, cx)
        {
            self.activate_pane(tab, pane, window, cx);
        }
    }

    /// Where the next tab opened from tab `opener` goes: after the last one of its run.
    fn child_slot(&self, opener: usize, opener_id: u64) -> usize {
        if opener == self.active
            && let Some((run_opener, last)) = self.opener_run
            && run_opener == opener_id
            && let Some(last_ix) = self.tabs.iter().position(|t| t.id == last)
            && last_ix > opener
        {
            return last_ix + 1;
        }
        opener + 1
    }

    pub(super) fn flash_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(id) = self.tabs.get(ix).map(|t| t.id) else {
            return;
        };
        let serial = self.tab_flash.map_or(0, |(_, s)| s.wrapping_add(1));
        self.tab_flash = Some((id, serial));
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn tab_flash_for_test(&self, ix: usize) -> Option<u32> {
        self.tab_flash(ix)
    }

    /// The flash serial of tab `ix`, if it is flashing.
    pub(super) fn tab_flash(&self, ix: usize) -> Option<u32> {
        let id = self.tabs.get(ix)?.id;
        self.tab_flash
            .filter(|&(flashing, _)| flashing == id)
            .map(|(_, serial)| serial)
    }

    pub(super) fn one_tab_per_folder(cx: &App) -> bool {
        cx.try_global::<crate::settings::GlobalSettings>()
            .is_some_and(|g| g.0.read(cx).settings.one_tab_per_folder)
    }

    fn double_click_closes_tab(cx: &App) -> bool {
        cx.try_global::<crate::settings::GlobalSettings>()
            .is_some_and(|g| g.0.read(cx).settings.double_click_closes_tab)
    }

    /// A click on tab `ix` (on side `pane` of a split tab): it comes to the front. The second
    /// click of a double click closes it instead with "Double-click closes a tab" on (#471),
    /// when both clicks were on this tab, the first not on its close button, and it isn't pinned.
    pub(super) fn tab_clicked(
        &mut self,
        ix: usize,
        pane: Option<usize>,
        clicks: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(ix) else {
            return;
        };
        let (id, pinned) = (tab.id, tab.pinned);
        let first = self.tab_drag.clicked.take();
        if clicks == 1 {
            self.tab_drag.clicked = Some(id);
        }
        if clicks == 2 && first == Some(id) && !pinned && Self::double_click_closes_tab(cx) {
            self.close_tab_with_mouse(ix, window, cx);
            return;
        }
        match pane {
            Some(pane) => self.activate_pane(ix, pane, window, cx),
            None => self.activate(ix, window, cx),
        }
    }

    /// The tab (and pane of it) showing `path`, with no page over it, among those on side
    /// `right` of the window (all of them without sides).
    pub(crate) fn tab_showing(&self, path: &Path, right: bool, cx: &App) -> Option<(usize, usize)> {
        let side = self.side_range(right);
        let tabs = self.tabs.iter().enumerate();
        tabs.filter(|(t, _)| side.contains(t)).find_map(|(t, tab)| {
            tab.panes
                .iter()
                .position(|pane| {
                    self.page_title(pane.view.entity_id()).is_none() && {
                        let view = pane.view.read(cx);
                        view.display_path()
                            .is_some_and(|p| crate::explorer::same_folder(p, path))
                            // A folder shortcut asked for again (#1891): the tab that went
                            // through it shows its target.
                            || view.reached_through(path)
                    }
                })
                .map(|pane| (t, pane))
        })
    }

    /// [`Self::open_tab`], returning where the tab went: new tabs never go among the pinned ones.
    /// It joins the side of the tab before it.
    pub(super) fn insert_tab(
        &mut self,
        path: PathBuf,
        at: usize,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        self.insert_tab_at(path, self.slot_at(at), activate, window, cx)
    }

    /// [`Self::insert_tab`] at a place on a given side.
    pub(super) fn insert_tab_at(
        &mut self,
        path: PathBuf,
        slot: Slot,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let pane = self.make_pane(path, None, Instant::now(), window, cx);
        let at = self.put_tab(Tab::new(pane), slot);
        if activate {
            self.activate(at, window, cx);
        } else {
            // Explorer::new focuses its own list; give focus back to the active tab.
            self.focus_active(window, cx);
        }
        cx.notify();
        at
    }

    /// A drag rested on the tab `id` (`spring.rs`), or ended without a drop after one did: it
    /// comes to the front. Returns the tab that was in front, if it changed.
    pub(crate) fn spring_activate(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let ix = self.tabs.iter().position(|t| t.id == id)?;
        if ix == self.active {
            return None;
        }
        let was = self.tabs.get(self.active).map(|t| t.id);
        self.activate(ix, window, cx);
        was
    }

    pub(crate) fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix < self.tabs.len() {
            if ix != self.active {
                self.opener_run = None;
            }
            self.active = ix;
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    pub(super) fn activate_pane(
        &mut self,
        tab_ix: usize,
        pane_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get_mut(tab_ix) else {
            return;
        };
        if pane_ix < tab.panes.len() {
            tab.active_pane = pane_ix;
            self.active = tab_ix;
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    /// Focuses what the active tab shows: its page (Home, Settings, the Recycle Bin) when one
    /// covers the list, otherwise the list. A hidden list can't take keys, so with the list focused
    /// under a page, shortcuts such as Ctrl+W did nothing.
    /// The active tab's content changed (Back or Forward between a folder and Home, a folder
    /// opened from the Recycle Bin) with the keyboard on what was there: the keyboard goes to
    /// what is shown now, or it would be left on something no longer drawn (#795).
    pub(super) fn keys_follow_content(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = self
            .page_focus(cx)
            .unwrap_or_else(|| self.active_view().read(cx).focus_handle(cx));
        if let Some(before) = self.content_keys.replace(now.clone())
            && before != now
            && before.is_focused(window)
        {
            window.focus(&now, cx);
        }
    }

    pub(super) fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.note_active(cx);
        let focus = self
            .page_focus(cx)
            .unwrap_or_else(|| self.active_view().read(cx).focus_handle(cx));
        window.focus(&focus, cx);
    }

    /// A tab closed with the mouse (its close button, a middle click). On the horizontal strip
    /// the tabs left keep their widths until the pointer leaves the strip (#488), so the next
    /// tab's close button comes under the pointer.
    pub(crate) fn close_tab_with_mouse(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if Self::horizontal_tabs(cx) && self.tabs.len() > 1 {
            self.hold_tab_widths(ix);
        }
        self.close_tab(ix, window, cx);
    }

    /// Closes a tab (both panes in dual pane). Closing the last tab closes the window.
    pub(crate) fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        if self.tabs.len() == 1 {
            // By default the last tab closes the window, like File Explorer and browsers (#98).
            // The session keeps it, Home included, for the next start. The setting can keep the
            // window and show Home instead (#253, #255).
            if SettingsStore::global(cx).read(cx).settings.last_tab
                == crate::settings::LastTabAction::Home
            {
                // Already on Home: there is nothing left to close.
                if !self.home_open() {
                    self.remember_closed(ix, cx);
                    self.open_home_fresh(false, true, window, cx);
                }
                return;
            }
            window.remove_window();
            return;
        }
        self.remember_closed(ix, cx);
        // Dropping the tab stops its directory service, watchers and searches.
        self.take_tab(ix, cx);
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Records a tab about to close, for Ctrl+Shift+T.
    pub(super) fn remember_closed(&mut self, ix: usize, cx: &App) {
        if let Some(closed) = self.closed_tab(ix, cx) {
            self.push_closed(closed);
        }
    }

    /// Tab `ix` as Ctrl+Shift+T reopens it.
    fn closed_tab(&self, ix: usize, cx: &App) -> Option<ClosedTab> {
        let tab = self.tabs.get(ix)?;
        let panes: Vec<KeptPane> = tab
            .panes
            .iter()
            .filter_map(|p| KeptPane::of(p.view.read(cx)))
            .collect();
        if panes.is_empty() {
            return None;
        }
        let page = match self.tab_page(ix, cx) {
            Some(crate::settings::SessionPage::Settings) => Some(ClosedPage::Settings),
            Some(crate::settings::SessionPage::Recycle) => Some(ClosedPage::Recycle),
            // The shelf's list is kept by the pane that shows it.
            Some(crate::settings::SessionPage::Shelf) | None => {
                self.tab_has_home(ix).then_some(ClosedPage::Home)
            }
        };
        Some(ClosedTab {
            page,
            active_pane: tab.active_pane.min(panes.len() - 1),
            pair: Pair {
                ratio: tab.pair.ratio,
                synced: tab.pair.synced,
                compare: None,
            },
            pinned: tab.pinned,
            name: tab.name.clone().filter(|_| tab.pinned),
            right: self.is_right(ix),
            panes,
            at: ix,
            together: Together::Last,
            shown: ix == self.active,
        })
    }

    /// Adds a closed tab as the newest, letting the oldest go past [`CLOSED_TABS_MAX`], with the
    /// ones closed together with it.
    fn push_closed(&mut self, closed: ClosedTab) {
        let last = |c: &ClosedTab| c.together == Together::Last;
        let sets = self.closed.iter().filter(|c| last(c)).count();
        if last(&closed) && sets >= CLOSED_TABS_MAX {
            let rest = self.closed.iter().skip(1);
            let oldest = 1 + rest.take_while(|c| !last(c)).count();
            self.closed.drain(..oldest);
        }
        self.closed.push(closed);
    }

    /// Closes the tabs `ids`, replaced by others: one Ctrl+Shift+T brings them all back. The
    /// caller says which tab is shown then.
    pub(super) fn close_replaced(&mut self, ids: &[u64], cx: &mut Context<Self>) {
        let mut together = Together::Last;
        let front = self.tabs.get(self.active).map(|t| t.id);
        // From the back, so indices stay valid; the first closed is restored last.
        for ix in (0..self.tabs.len()).rev() {
            let id = self.tabs[ix].id;
            if !ids.contains(&id) {
                continue;
            }
            if let Some(closed) = self.closed_tab(ix, cx) {
                self.push_closed(ClosedTab {
                    together,
                    shown: Some(id) == front,
                    ..closed
                });
                together = Together::WithPrevious;
            }
            self.take_tab(ix, cx);
        }
    }

    /// Closes the tabs `ids`, which their workspace keeps: they come back with it, not with
    /// Ctrl+Shift+T. Returns them, for where Back and Forward went in each.
    pub(super) fn put_away(&mut self, ids: &[u64], cx: &mut Context<Self>) -> Vec<ClosedTab> {
        let mut away = Vec::with_capacity(ids.len());
        for ix in (0..self.tabs.len()).rev() {
            if ids.contains(&self.tabs[ix].id) {
                away.extend(self.closed_tab(ix, cx));
                self.take_tab(ix, cx);
            }
        }
        away
    }

    /// Ctrl+Shift+T: reopens the most recently closed tab, or the ones closed together with it,
    /// with the one of them that was shown in front.
    pub(super) fn reopen_closed_tab(
        &mut self,
        _: &ReopenClosedTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut shown = None;
        let mut reopened = Vec::new();
        while let Some(closed) = self.closed.pop() {
            let (together, was_shown) = (closed.together, closed.shown);
            reopened.extend(self.reopen(closed, window, cx));
            if was_shown {
                shown = self.tabs.get(self.active).map(|t| t.id);
            }
            if together == Together::Last {
                break;
            }
        }
        let shown = shown.and_then(|id| self.tabs.iter().position(|t| t.id == id));
        if let Some(ix) = shown.filter(|&ix| ix != self.active) {
            self.activate(ix, window, cx);
        }
        // After the switches to them, so that Back goes through their folders first.
        self.note_kept_histories(&reopened, cx);
    }

    /// Gives the panes of tab `ix` what `panes` kept, and with `show_homes` draws Home again
    /// over those that were on it. The caller says which pane is active afterwards.
    pub(super) fn restore_panes(
        &mut self,
        ix: usize,
        panes: Vec<KeptPane>,
        show_homes: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let home_on = super::home_on(cx);
        let Some(tab) = self.tabs.get(ix) else {
            return;
        };
        let mut homes = Vec::new();
        for (side, (pane, mut kept)) in tab.panes.iter().zip(panes).enumerate() {
            if !home_on {
                // Turned off since: no step leads to it, as in the panes that were open then.
                kept.history.forget(NavPage::Home, Some(&kept.path));
                kept.page = kept.page.filter(|&page| page != NavPage::Home);
            }
            if kept.page == Some(NavPage::Home) {
                homes.push(side);
            }
            pane.view.update(cx, |e, cx| {
                e.history = kept.history;
                e.set_page(kept.page);
                if kept.shelf {
                    e.show_shelf_items(cx);
                } else if let Some(search) = kept.search {
                    e.keep_search(search, cx);
                }
                cx.notify();
            });
        }
        if show_homes {
            for side in homes {
                self.activate_pane(ix, side, window, cx);
                // The pane is on Home already, so this draws it and adds no step.
                self.open_home_fresh(false, false, window, cx);
            }
        }
    }

    /// A window has one tab that lists the shelf: when one is open, it comes forward instead of a
    /// tab with `panes` that only lists the shelf too (`true`). With a folder beside the list, that
    /// tab opens on its folders.
    pub(super) fn shelf_is_there(
        &mut self,
        panes: &mut [KeptPane],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !panes.iter().any(|pane| pane.shelf) || self.shelf_tab(cx).is_none() {
            return false;
        }
        for pane in &mut *panes {
            pane.shelf = false;
        }
        panes.len() == 1 && self.go_to_shelf_tab(window, cx)
    }

    /// Reopens `closed` at its old index, with both panes if it was split, and shows it. Returns
    /// the tab it made, none when a page open elsewhere came forward instead.
    fn reopen(
        &mut self,
        mut closed: ClosedTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        // Settings and the Recycle Bin exist once: when one is open in another tab, that tab
        // comes forward instead of a second copy.
        let existing = match closed.page {
            Some(ClosedPage::Settings) => self.pages.settings.as_ref().map(|p| p.owner.clone()),
            Some(ClosedPage::Recycle) => self.pages.recycle.as_ref().map(|p| p.owner.clone()),
            _ => None,
        };
        if self.go_to_page(existing.as_ref(), window, cx) {
            return None;
        }
        if self.shelf_is_there(&mut closed.panes, window, cx) {
            return None;
        }
        let mut paths = closed.panes.iter().map(|pane| pane.path.clone());
        let first = paths.next()?;
        let second = paths.next();
        let had_home = closed.panes.iter().any(|p| p.page == Some(NavPage::Home));
        let bin_side = closed
            .panes
            .iter()
            .position(|p| p.page == Some(NavPage::RecycleBin));
        let slot = Slot {
            at: closed.at,
            right: closed.right,
        };
        let mut at = self.insert_tab_at(first, slot, true, window, cx);
        if closed.pinned {
            // Back among the pinned tabs, where it was.
            self.tabs[at].pinned = true;
            self.tabs[at].name = closed.name;
            at = self.move_tab(at, closed.at, cx);
            self.active = at;
        }
        if let Some(second) = second {
            self.split_tab(at, second, window, cx);
            if let Some(tab) = self.tabs.get_mut(at) {
                tab.pair = closed.pair;
            }
        }
        let id = self.tabs.get(at)?.id;
        // A page tab comes back as that page (#660), in its place.
        self.restore_panes(at, closed.panes, closed.page.is_some(), window, cx);
        self.activate_pane(at, closed.active_pane, window, cx);
        match closed.page {
            // Unless a pane said so itself, and has it back already.
            Some(ClosedPage::Home) if !had_home => self.open_home_fresh(false, false, window, cx),
            Some(ClosedPage::Home) | None => {}
            Some(ClosedPage::Settings) => self.show_settings(window, cx),
            Some(ClosedPage::Recycle) => {
                if let Some(side) = bin_side {
                    self.activate_pane(at, side, window, cx);
                }
                self.show_recycle(true, window, cx);
                let view = self.active_view().clone();
                if view.update(cx, |e, _| {
                    e.enter_page(arke_core::NavPage::RecycleBin, true)
                }) {
                    self.note_navigation(view.entity_id(), cx);
                }
            }
        }
        Some(id)
    }

    /// Tab context menu "Duplicate": opens a tab on the same folder next to it.
    pub(crate) fn duplicate_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self
            .tabs
            .get(ix)
            .and_then(|t| t.view().read(cx).display_path().map(Path::to_path_buf))
        else {
            return;
        };
        self.open_tab(path, ix + 1, true, window, cx);
    }

    /// Tab context menu "Close other tabs": keeps only `keep`. Closed tabs can be restored with Ctrl+Shift+T.
    pub(crate) fn close_other_tabs(
        &mut self,
        keep: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.tabs.get(keep).map(|t| t.id) else {
            return;
        };
        // On its side of the window: the others on the same strip.
        let doomed: Vec<u64> = self.tabs[self.side_range(self.is_right(keep))]
            .iter()
            .map(|t| t.id)
            .filter(|other| *other != id)
            .collect();
        self.close_tabs_by_id(&doomed, Some(id), window, cx);
    }

    /// Tab context menu "Close all tabs": closes every tab that isn't pinned. With nothing
    /// pinned, one tab on the home folder stays so the window doesn't close.
    pub(crate) fn close_all_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let kept = if self.tabs.iter().any(|t| t.pinned) {
            None
        } else {
            let at = self.end_of_tabs();
            let at = self.insert_tab(home(), at, false, window, cx);
            Some(self.tabs[at].id)
        };
        self.close_unpinned_except(kept, window, cx);
    }

    /// Tab context menu "Close tabs to the right" ("below" in the vertical list, #457): closes
    /// the tabs after `from` that aren't pinned. Closed tabs can be restored with Ctrl+Shift+T.
    pub(crate) fn close_tabs_after(
        &mut self,
        from: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(keep) = self.tabs.get(from).map(|t| t.id) else {
            return;
        };
        // On its side of the window: those after it on the same strip.
        let end = self.side_range(self.is_right(from)).end;
        let doomed: Vec<u64> = self.tabs[from + 1..end]
            .iter()
            .filter(|t| !t.pinned)
            .map(|t| t.id)
            .collect();
        self.close_tabs_by_id(&doomed, Some(keep), window, cx);
    }

    /// The tabs "Close duplicate tabs" closes (#440): those showing a folder another tab before
    /// them shows. Of the tabs on one folder the first stays; but a pinned one, and the active
    /// tab, always stay (and then the ones that are not either go). The same folder spelled
    /// differently (`C:\Work`, `c:\work\`) counts as one. A split tab, and a tab with a page
    /// over its folder, neither count nor close. The window's two sides count apart.
    pub(crate) fn duplicate_tabs(&self, cx: &App) -> Vec<u64> {
        let keys: Vec<Option<(bool, String)>> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(ix, tab)| {
                if tab.is_split()
                    || self.page_title(tab.view().entity_id()).is_some()
                    || self.tab_has_home(ix)
                {
                    return None;
                }
                let key = tab
                    .view()
                    .read(cx)
                    .display_path()
                    .map(arke_core::path::key)?;
                Some((self.is_right(ix), key))
            })
            .collect();
        let beside = self.beside_tab();
        let stays = |ix: usize, tab: &Tab| tab.pinned || ix == self.active || Some(ix) == beside;
        let mut held: std::collections::HashSet<&(bool, String)> = std::collections::HashSet::new();
        for (ix, tab) in self.tabs.iter().enumerate() {
            if let Some(key) = &keys[ix]
                && stays(ix, tab)
            {
                held.insert(key);
            }
        }
        let mut doomed = Vec::new();
        for (ix, tab) in self.tabs.iter().enumerate() {
            let Some(key) = &keys[ix] else {
                continue;
            };
            if stays(ix, tab) {
                continue;
            }
            if held.contains(key) || !held.insert(key) {
                doomed.push(tab.id);
            }
        }
        doomed
    }

    /// Tab context menu "Close duplicate tabs" (#440).
    pub(crate) fn close_duplicate_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let doomed = self.duplicate_tabs(cx);
        self.close_tabs_by_id(&doomed, None, window, cx);
    }

    /// Closes every unpinned tab except the one with id `keep`. They can be restored with
    /// Ctrl+Shift+T. The active tab stays active if it's still open, else the kept one is.
    fn close_unpinned_except(
        &mut self,
        keep: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let doomed: Vec<u64> = self
            .tabs
            .iter()
            .filter(|t| Some(t.id) != keep)
            .map(|t| t.id)
            .collect();
        self.close_tabs_by_id(&doomed, keep, window, cx);
    }

    /// Closes the unpinned tabs among `doomed` (ids). The active tab stays active if it's still
    /// open, else the tab `fallback` is (or the first). Closed tabs can be restored with
    /// Ctrl+Shift+T.
    fn close_tabs_by_id(
        &mut self,
        doomed: &[u64],
        fallback: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .tabs
            .iter()
            .any(|t| !t.pinned && doomed.contains(&t.id))
        {
            return;
        }
        let active_id = self.tabs[self.active].id;
        // Close from the back so indices stay valid; the first closed is restored last.
        for ix in (0..self.tabs.len()).rev() {
            let tab = &self.tabs[ix];
            if !tab.pinned && doomed.contains(&tab.id) {
                self.remember_closed(ix, cx);
                self.take_tab(ix, cx);
            }
        }
        self.active = self
            .tabs
            .iter()
            .position(|t| t.id == active_id)
            .or_else(|| self.tabs.iter().position(|t| Some(t.id) == fallback))
            .unwrap_or(0);
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Pins or unpins a tab. Pinning moves it to the end of the pinned tabs of its side,
    /// unpinning to just after them.
    pub(crate) fn toggle_pin(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(ix) else {
            return;
        };
        tab.pinned = !tab.pinned;
        tab.hold_all();
        // The name goes with the pin.
        tab.name = None;
        if let Some(merged) = &mut tab.merged {
            merged.repinned();
        }
        // The flag is already flipped: the count now includes (or leaves out) this tab.
        let side = self.side_range(self.is_right(ix));
        let pinned = self.tabs[side.clone()].iter().filter(|t| t.pinned).count();
        let to = side.start
            + if self.tabs[ix].pinned {
                pinned - 1
            } else {
                pinned
            };
        self.move_tab(ix, to, cx);
        self.sync_locks(cx);
        cx.notify();
    }

    /// Pinned tabs keep their folder: their panes send moves elsewhere to a new tab. Run on
    /// pinning and before every paint (sessions, workspaces and Ctrl+Shift+T bring pins back).
    /// A pane that lists the shelf does the same: a folder opens beside it.
    pub(super) fn sync_locks(&self, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            for (ix, pane) in tab.panes.iter().enumerate() {
                let view = pane.view.read(cx);
                let keeps = tab.keeps(ix) || view.shows_shelf();
                if view.locked != keeps {
                    pane.view.update(cx, |e, cx| {
                        e.locked = keeps;
                        cx.notify();
                    });
                }
            }
        }
    }

    /// Opens a new tab on the current folder without going through Ctrl+T.
    pub(super) fn new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.current_dir(cx);
        let at = self.end_of_tabs();
        self.open_tab(path, at, true, window, cx);
    }

    /// Ctrl+N: opens another window on this tab's folder. On a page (Home, Settings...) there is
    /// no folder to show, and none on a server or in an archive (the menu offers no new window
    /// for one there), so the new window starts where any new window does.
    pub(super) fn new_window(&mut self, _: &NewWindow, _: &mut Window, cx: &mut Context<Self>) {
        crate::instance::open_new_window(self.new_window_folder(cx));
    }

    fn new_window_folder(&self, cx: &App) -> Option<PathBuf> {
        if self.page_shown() {
            return None;
        }
        self.active_view()
            .read(cx)
            .display_path()
            .filter(|path| !arke_core::site::off_disk(path))
            .map(Path::to_path_buf)
    }

    pub(super) fn current_dir(&self, cx: &App) -> PathBuf {
        self.active_view()
            .read(cx)
            .display_path()
            .map_or_else(home, Path::to_path_buf)
    }

    /// Ctrl+W: in split view closes only the active side, the other staying on as the tab's
    /// one pane; otherwise closes the tab.
    pub(super) fn close_active(
        &mut self,
        _: &CloseTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_side(self.active, window, cx);
    }

    /// Closes the active side of a split tab (Ctrl+Shift+T brings it back as a tab of its own),
    /// or the tab itself when it isn't split.
    pub(crate) fn close_side(
        &mut self,
        tab_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(tab_ix) else {
            return;
        };
        if !tab.is_split() {
            self.close_tab(tab_ix, window, cx);
            return;
        }
        let side = tab.active_pane.min(1);
        self.close_pane(tab_ix, side, window, cx);
    }

    /// Closes side `side` of split tab `tab_ix`, remembered for Ctrl+Shift+T, which brings it
    /// back as a tab of its own. The other side is left as the tab's only pane.
    pub(super) fn close_pane(
        &mut self,
        tab_ix: usize,
        side: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(tab_ix).filter(|t| t.is_split()) else {
            return;
        };
        let side = side.min(1);
        if let Some(kept) = KeptPane::of(tab.panes[side].view.read(cx)) {
            // Reopens next to the tab, on the side it was on.
            self.push_closed(ClosedTab {
                panes: vec![kept],
                at: tab_ix + side,
                active_pane: 0,
                pair: Pair::default(),
                pinned: false,
                name: None,
                right: false,
                page: None,
                together: Together::Last,
                shown: false,
            });
        }
        let tab = &mut self.tabs[tab_ix];
        // Dropping the pane stops its directory service, watchers and searches.
        let closed = tab.panes.remove(side);
        tab.active_pane = 0;
        tab.merged = None;
        if let Some(compare) = std::mem::take(&mut tab.pair).compare {
            compare.end(cx);
        }
        drop(closed);
        self.active = tab_ix;
        self.focus_active(window, cx);
        cx.notify();
    }

    pub(super) fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        self.step_tab(true, window, cx);
    }

    pub(super) fn prev_tab(&mut self, _: &PrevTab, window: &mut Window, cx: &mut Context<Self>) {
        self.step_tab(false, window, cx);
    }

    /// The next or previous tab, around the ends, of the strip in use.
    fn step_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let lane = self.lane();
        let step = if forward { 1 } else { lane.len() - 1 };
        let ix = lane.start + (self.active - lane.start + step) % lane.len();
        self.activate(ix, window, cx);
    }

    /// Ctrl+1..8 switches to tab N of the strip in use, Ctrl+9 to its last tab, as in browsers.
    pub(super) fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        if !ks.modifiers.control || ks.modifiers.alt || ks.modifiers.shift {
            return;
        }
        let Ok(n) = ks.key.parse::<usize>() else {
            return;
        };
        let mut lane = self.lane();
        let ix = match n {
            1..=8 => lane.nth(n - 1),
            9 => lane.last(),
            _ => return,
        };
        if let Some(ix) = ix {
            self.activate(ix, window, cx);
        }
        cx.stop_propagation();
    }

    pub(super) fn navigate_active(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A pinned tab keeps what it shows, a page over it included: another folder opens beside it.
        if self.active_pinned_elsewhere(&path, cx) {
            self.open_child_tab(self.active, path, true, window, cx);
            return;
        }
        // A page over the tab gives way, even when the folder clicked is the one under it (#98);
        // the tab stays.
        self.drop_shown_page();
        let view = self.active_view().clone();
        view.update(cx, |e, cx| e.navigate(path, NavKind::New, cx));
        self.focus_active(window, cx);
    }

    /// The active tab is pinned and `path` isn't its folder (a pinned tab whose folder failed to
    /// open can go elsewhere in place, see
    /// [`Explorer::keeps_folder`](crate::explorer::Explorer::keeps_folder)).
    pub(super) fn active_pinned_elsewhere(&self, path: &Path, cx: &App) -> bool {
        self.active_keeps_folder(cx)
            && (self.active_shows_page()
                || self
                    .active_view()
                    .read(cx)
                    .display_path()
                    .is_none_or(|here| !crate::explorer::same_folder(here, path)))
    }

    /// Whether a place (a page such as Home or the Recycle Bin) opens in a tab of its own: asked
    /// for, or because the active tab is pinned. Every page opener goes through this, so a
    /// pinned tab is never navigated away by a new entry point (#1558).
    pub(super) fn needs_own_tab(&self, asked: bool, cx: &App) -> bool {
        asked || self.active_keeps_folder(cx)
    }

    /// The active side shows a page (Home, the Recycle Bin, Settings...) over its folder.
    pub(super) fn active_shows_page(&self) -> bool {
        self.page_icon(self.active_view().entity_id()).is_some()
    }

    /// The active side of the active tab keeps its folder (a pinned tab) or lists the shelf: any
    /// other place, Home too (#1558), opens in a new tab. A pinned tab that shows a page keeps the
    /// page the same way, whether or not a folder is under it.
    pub(super) fn active_keeps_folder(&self, cx: &App) -> bool {
        let view = self.active_view().read(cx);
        if view.shows_shelf() {
            return true;
        }
        let released = view.locked && !view.keeps_folder() && !self.active_shows_page();
        let tab = &self.tabs[self.active];
        tab.keeps(tab.active_pane) && !released
    }

    /// Middle click on a folder in the sidebar: a new tab in the background, in front with Ctrl
    /// (#591).
    pub(super) fn open_middle_clicked(
        &mut self,
        path: PathBuf,
        modifiers: gpui::Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_favorite_file(&path, cx) {
            return;
        }
        let at = self.end_of_tabs();
        self.open_folder_tab(path, at, modifiers.control, window, cx);
    }

    /// A favorite that is a file (#348): opened with its program, as a double-click in the list
    /// opens it, from its row, the column of icons or the keyboard. Returns whether `path` was
    /// one.
    pub(super) fn open_favorite_file(
        &self,
        path: &std::path::Path,
        cx: &mut Context<Self>,
    ) -> bool {
        if !crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .is_favorite_file(path)
        {
            return false;
        }
        self.open_with_shell(path.to_path_buf(), cx);
        true
    }

    /// A click on a folder in the sidebar: opens it here, or with Ctrl in a new tab, in the
    /// background or with Shift too in front, as a link in a browser (#291).
    pub(super) fn open_clicked(
        &mut self,
        path: PathBuf,
        modifiers: gpui::Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_favorite_file(&path, cx) {
            return;
        }
        if modifiers.control {
            let at = self.end_of_tabs();
            self.open_folder_tab(path, at, modifiers.shift, window, cx);
        } else {
            let keep_sidebar = self.sidebar.read(cx).focus.is_focused(window);
            self.navigate_active(path, window, cx);
            if keep_sidebar {
                let focus = self.sidebar.read(cx).focus.clone();
                window.focus(&focus, cx);
            }
        }
    }

    /// Where tab `from` may go on its side when asked to move to `to`: pinned tabs stay among the
    /// pinned ones and the others below them.
    pub(super) fn clamp_move(&self, from: usize, to: usize) -> usize {
        let side = self.side_range(self.is_right(from));
        let pinned = self.tabs[side.clone()].iter().filter(|t| t.pinned).count();
        let pins_end = side.start + pinned;
        let to = to.clamp(side.start, side.end.saturating_sub(1).max(side.start));
        if self.tabs.get(from).is_some_and(|t| t.pinned) {
            to.min(pins_end.saturating_sub(1))
        } else {
            to.max(pins_end)
        }
    }

    /// Moves tab `from` to position `to` (after it when dragging down, before it when dragging up),
    /// kept on its side of the pinned tabs. Returns where it went. The active tab stays the same
    /// tab regardless of reordering.
    pub(super) fn move_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) -> usize {
        if from >= self.tabs.len() {
            return from;
        }
        let to = self.clamp_move(from, to);
        if from == to {
            return from;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = index_after_move(self.active, from, to);
        cx.notify();
        to
    }
}

#[cfg(test)]
mod tab_order_tests {
    use super::index_after_move;

    // Check against an actual move: every item's computed index must match.
    #[test]
    fn indices_follow_the_moved_tab() {
        for len in 1..6 {
            for from in 0..len {
                for to in 0..len {
                    let mut order: Vec<usize> = (0..len).collect();
                    let moved = order.remove(from);
                    order.insert(to, moved);
                    for ix in 0..len {
                        assert_eq!(
                            order[index_after_move(ix, from, to)],
                            ix,
                            "len {len} from {from} to {to} ix {ix}"
                        );
                    }
                }
            }
        }
    }
}
