// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Home, Settings and Recycle Bin are pages owned by a single tab, so they can sit beside folder tabs
//! as in Files. A page survives tab switches and closes only when its tab navigates away or is closed.

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{App, Context, EntityId, Window, div};

use super::Workspace;
use crate::assets::Icon;
use crate::explorer::PageClosed;
use crate::theme;

/// The owning tab: its list view (which side in dual pane) and the folder it was on when the page opened.
#[derive(Clone, Debug)]
pub(super) struct Owner {
    pub(super) view: EntityId,
    path: Option<PathBuf>,
    /// The tab was opened just for this page, so closing the page closes the tab too.
    own_tab: bool,
    /// For an own tab: the tab it was opened from, shown again when the page closes (like a
    /// browser), instead of whichever tab happens to be next to it.
    opener: Option<EntityId>,
}

/// The pages open in the window's tabs, each with the tab that owns it: every tab may have its
/// own Home, and Settings, the Recycle Bin, What's new and the welcome page are open in one tab
/// at most. Each page's
/// module opens, draws and closes its own page; which page a tab shows, and the tab a page tab
/// was opened from, are this module's.
#[derive(Default)]
pub(super) struct Pages {
    /// Open Settings page (holds focus).
    pub(super) settings: Option<super::settings_panel::SettingsPage>,
    /// Open Recycle Bin page.
    pub(super) recycle: Option<super::recycle_page::RecyclePage>,
    /// A question about the whole Recycle Bin asked without its page (#1057).
    pub(super) recycle_ask: Option<(
        gpui::Entity<crate::recycle_bin::RecycleBin>,
        gpui::Subscription,
    )>,
    /// Open Home pages, one per tab at most.
    pub(super) homes: Vec<super::home_page::HomeView>,
    /// The favorite last moved on Home, while they are in groups.
    pub(super) home_move: Option<super::home_page::HomeMove>,
    /// Home was off when this window was last drawn (`Settings::home_on`).
    pub(super) home_off: bool,
    /// Open What's new page.
    pub(super) whats_new: Option<super::whats_new_page::WhatsNewView>,
    /// Open welcome page (`welcome.rs`).
    pub(super) welcome: Option<super::welcome::WelcomeView>,
    /// The note after a first run's Get started, saying where the welcome page is found again.
    pub(super) welcome_tip: bool,
    /// The notice in the corner after an update that didn't open What's new by itself.
    pub(super) updated_notice: Option<super::whats_new_page::UpdatedNotice>,
    /// The tab a page tab is being opened from, until the page takes it as its opener.
    opener: Option<EntityId>,
}

/// Which page a list view shows.
#[derive(Clone, Copy)]
pub(super) enum PageKind {
    Settings,
    Recycle,
    Home,
    WhatsNew,
    Welcome,
}

impl PageKind {
    fn title(self) -> String {
        let title = match self {
            Self::Settings => rust_i18n::t!("settings.title"),
            Self::Recycle => rust_i18n::t!("recycle.title"),
            Self::Home => rust_i18n::t!("home.title"),
            Self::WhatsNew => rust_i18n::t!("whats_new.title"),
            Self::Welcome => rust_i18n::t!("onboarding.welcome"),
        };
        title.into_owned()
    }

    const fn icon(self) -> Icon {
        match self {
            Self::Settings => Icon::Settings,
            Self::Recycle => Icon::Trash,
            Self::Home => Icon::KfHome,
            Self::WhatsNew => Icon::Bolt,
            Self::Welcome => Icon::Explorer,
        }
    }
}

impl Pages {
    /// The page the list view `view` shows, if one is open there.
    fn kind_of(&self, view: EntityId) -> Option<PageKind> {
        let owns = |owner: &Owner| owner.view == view;
        if self.settings.as_ref().is_some_and(|p| owns(&p.owner)) {
            return Some(PageKind::Settings);
        }
        if self.recycle.as_ref().is_some_and(|p| owns(&p.owner)) {
            return Some(PageKind::Recycle);
        }
        if self.homes.iter().any(|p| owns(&p.owner)) {
            return Some(PageKind::Home);
        }
        if self.whats_new.as_ref().is_some_and(|p| owns(&p.owner)) {
            return Some(PageKind::WhatsNew);
        }
        if self.welcome.as_ref().is_some_and(|p| owns(&p.owner)) {
            return Some(PageKind::Welcome);
        }
        None
    }

    /// The title and icon of the page the list view `view` shows, if one is open there.
    fn title_of(&self, view: EntityId) -> Option<(String, Icon)> {
        self.kind_of(view).map(|kind| (kind.title(), kind.icon()))
    }

    /// Closes every page the list view `view` owns.
    fn close_owned_by(&mut self, view: EntityId) {
        if self.settings.as_ref().is_some_and(|p| p.owner.view == view) {
            self.settings = None;
        }
        if self.recycle.as_ref().is_some_and(|p| p.owner.view == view) {
            self.recycle = None;
        }
        self.homes.retain(|p| p.owner.view != view);
        if self
            .whats_new
            .as_ref()
            .is_some_and(|p| p.owner.view == view)
        {
            self.whats_new = None;
        }
        if self.welcome.as_ref().is_some_and(|p| p.owner.view == view) {
            self.welcome = None;
        }
    }

    /// The pages `view` owns stay open over `path`, the folder it was moved to. Returns whether
    /// it owns one.
    fn keep_over(&mut self, view: EntityId, path: &std::path::Path) -> bool {
        let homes = self.homes.iter_mut().map(|p| &mut p.owner);
        let owners = [
            self.settings.as_mut().map(|p| &mut p.owner),
            self.recycle.as_mut().map(|p| &mut p.owner),
            self.whats_new.as_mut().map(|p| &mut p.owner),
            self.welcome.as_mut().map(|p| &mut p.owner),
        ];
        let mut covered = false;
        for owner in homes.chain(owners.into_iter().flatten()) {
            if owner.view == view {
                owner.path = Some(path.to_path_buf());
                covered = true;
            }
        }
        covered
    }
}

impl Workspace {
    /// Makes the active tab the owner.
    pub(super) fn owner_here(&mut self, own_tab: bool, cx: &App) -> Owner {
        let opener = self.pages.opener.take().filter(|_| own_tab);
        let view = self.active_view();
        Owner {
            view: view.entity_id(),
            path: view.read(cx).display_path().map(PathBuf::from),
            own_tab,
            opener,
        }
    }

    /// A folder key pressed on a page that covers the active tab (Ctrl+K, Ctrl+F, Ctrl+L,
    /// Alt+Up...): the page steps aside, the tab stays, and the key acts on the folder under it
    /// (#77).
    pub(super) fn page_key(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl FnOnce(
            &mut crate::explorer::Explorer,
            &mut Window,
            &mut Context<crate::explorer::Explorer>,
        ),
    ) {
        // A tab opened just for the page closes with it (unless it's the last), so the key acts
        // on the tab that was there before instead of leaving a stray one. That tab may show a
        // page too (What's new opened from Settings): step aside until a folder shows.
        let mut stepped = false;
        while let Some(owner) = self.take_shown_page() {
            self.dismiss_page(&owner, window, cx);
            stepped = true;
        }
        if !stepped {
            return;
        }
        let view = self.active_view().clone();
        view.update(cx, |e, cx| act(e, window, cx));
        cx.notify();
    }

    /// The page the active tab shows, as its search box sees it (`None`: a folder shows, or a
    /// page without a box: Settings has its own search, What's new none).
    pub(super) fn shown_filter_page<'a>(
        &'a self,
        cx: &'a App,
    ) -> Option<&'a dyn crate::page_filter::FilterPage> {
        self.recycle_filter_page(cx)
            .or_else(|| self.home_filter_page(cx))
    }

    /// The search box of the page the active tab shows, while the page can be searched.
    pub(super) fn shown_page_search(
        &self,
        cx: &App,
    ) -> Option<gpui::Entity<crate::page_filter::SearchBox>> {
        let page = self.shown_filter_page(cx)?;
        page.filter_target()?;
        page.search_box()
    }

    /// Ctrl+F on a page: the page's own search box takes it (#559), whatever the page; returns
    /// `false` when the page has none, so the key goes to the folder under it as before (#77).
    pub(super) fn focus_page_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(search) = self.shown_page_search(cx) else {
            return false;
        };
        search.update(cx, |search, cx| search.focus(window, cx));
        true
    }

    /// History stepped to `page` in `view`: shows it over the tab. Every tab has its own Home
    /// page; only one Recycle Bin page exists, so one open in another tab moves here.
    pub(super) fn show_history_page(
        &mut self,
        view: &gpui::Entity<crate::explorer::Explorer>,
        page: arke_core::NavPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A page only shows over the active pane: the pane whose button was used comes first.
        if let Some((tab, pane)) = self.locate(view)
            && self.active_view().entity_id() != view.entity_id()
        {
            self.activate_pane(tab, pane, window, cx);
        }
        self.clear_pages_here();
        match page {
            arke_core::NavPage::Home => {
                self.show_home(false, window, cx);
                self.focus_active(window, cx);
            }
            arke_core::NavPage::RecycleBin => {
                self.pages.recycle = None;
                self.show_recycle(false, window, cx);
            }
        }
        cx.notify();
    }

    /// History stepped from a page to the folder under it in `view`: the page closes, the tab
    /// stays.
    pub(super) fn hide_pages_of(
        &mut self,
        view: &gpui::Entity<crate::explorer::Explorer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = view.entity_id();
        self.pages.homes.retain(|p| p.owner.view != id);
        if self
            .pages
            .recycle
            .as_ref()
            .is_some_and(|p| p.owner.view == id)
        {
            self.pages.recycle = None;
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// A pane the history has on a page that the workspace no longer shows (the page was closed
    /// without going anywhere) is on the folder under it, as a folder opened from the page.
    pub(super) fn sync_history_pages(&mut self, cx: &mut Context<Self>) {
        let shown = |owner: Option<&Owner>| owner.map(|o| o.view);
        let recycle = shown(self.pages.recycle.as_ref().map(|p| &p.owner));
        let views: Vec<_> = self
            .tabs
            .iter()
            .flat_map(|t| t.panes.iter().map(|p| p.view.clone()))
            .collect();
        for view in views {
            let id = view.entity_id();
            let covered = match view.read(cx).page() {
                None => continue,
                Some(arke_core::NavPage::Home) => {
                    self.pages.homes.iter().any(|p| p.owner.view == id)
                }
                Some(arke_core::NavPage::RecycleBin) => recycle == Some(id),
            };
            if covered {
                continue;
            }
            match view.update(cx, |e, _| e.page_closed()) {
                PageClosed::Nothing => {}
                PageClosed::Stepped => self.note_navigation(id, cx),
                PageClosed::Undone => self.undo_nav_step(id, cx),
            }
        }
    }

    /// Closes the page the active tab shows, keeping the tab.
    pub(super) fn drop_shown_page(&mut self) {
        let _ = self.take_shown_page();
    }

    /// Removes the page the active tab shows and returns its owner (`None` when a folder shows).
    fn take_shown_page(&mut self) -> Option<Owner> {
        if self.home_open() {
            self.take_home_here().map(|p| p.owner)
        } else if self.settings_open() {
            self.pages.settings.take().map(|p| p.owner)
        } else if self.recycle_open() {
            self.pages.recycle.take().map(|p| p.owner)
        } else if self.whats_new_open() {
            self.pages.whats_new.take().map(|p| p.owner)
        } else if self.welcome_open() {
            self.pages.welcome.take().map(|p| p.owner)
        } else {
            None
        }
    }

    /// Whether a page covers the active tab.
    pub(super) fn page_shown(&self) -> bool {
        self.home_open()
            || self.settings_open()
            || self.recycle_open()
            || self.whats_new_open()
            || self.welcome_open()
    }

    /// Whether the page is visible, i.e. the active tab owns it.
    pub(super) fn shows(&self, owner: &Owner) -> bool {
        self.active_view().entity_id() == owner.view
    }

    /// Index of the owning tab, or `None` once it is closed.
    pub(super) fn tab_of(&self, owner: &Owner) -> Option<usize> {
        self.tabs
            .iter()
            .position(|t| t.panes.iter().any(|p| p.view.entity_id() == owner.view))
    }

    /// The tab `view` was moved to `path` without the user going anywhere (its drive was removed):
    /// the pages it shows stay open over the new folder instead of closing as on a navigation.
    /// Returns whether a page covers the tab.
    pub(super) fn keep_pages_over(&mut self, view: EntityId, path: &std::path::Path) -> bool {
        self.pages.keep_over(view, path)
    }

    /// The owner still exists and is still on the original folder.
    pub(super) fn owner_alive(&self, owner: &Owner, cx: &App) -> bool {
        self.tabs
            .iter()
            .flat_map(|t| t.panes.iter())
            .find(|p| p.view.entity_id() == owner.view)
            .is_some_and(|p| p.view.read(cx).display_path() == owner.path.as_deref())
    }

    /// Focus handle of the page the active tab shows, if one covers its list.
    pub(super) fn page_focus(&self, cx: &App) -> Option<gpui::FocusHandle> {
        if self.settings_open() {
            return self.pages.settings.as_ref().map(|p| p.focus.clone());
        }
        if self.recycle_open() {
            return self.recycle_focus(cx);
        }
        if self.home_open() {
            return self.home_focus(cx);
        }
        if self.whats_new_open() {
            return self.whats_new_focus(cx);
        }
        if self.welcome_open() {
            return self.welcome_focus(cx);
        }
        None
    }

    /// The questions of the pane the page shown covers (whether to delete a folder of the tree),
    /// over the page. Once one is answered the keyboard goes to the page, not to the list, which
    /// isn't drawn.
    pub(super) fn render_covered_questions(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let Some(page) = self.page_focus(cx) else {
            return Vec::new();
        };
        let view = self.active_view().clone();
        let questions = view.update(cx, |e, cx| e.render_questions(window, cx));
        if questions.is_empty() && gpui::Focusable::focus_handle(&view, cx).is_focused(window) {
            window.focus(&page, cx);
        }
        questions
    }

    /// `page` (Settings, the Recycle Bin, What's new) with the notices of the pane it covers: what
    /// Ctrl+Z or the sidebar's menu did, or couldn't do, shows there too. Home draws them itself.
    pub(super) fn over_covered_pane(
        &self,
        page: gpui::AnyElement,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        // The bin has notices of its own in the same place.
        let taken = self.recycle_open() && self.recycle_has_toasts(cx);
        let view = self.active_view().clone();
        let toasts = view
            .update(cx, |e, cx| e.render_toast_stack(cx))
            .filter(|_| !taken);
        div()
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(page)
            .children(toasts.map(|toasts| {
                // The paper's edges, as in a pane.
                div()
                    .absolute()
                    .inset_0()
                    .mr(theme::paper_gap())
                    .mb(theme::paper_gap())
                    .child(toasts)
            }))
            .into_any_element()
    }

    /// Page shown in this list view, used for the tab title.
    pub(super) fn page_title(&self, view: EntityId) -> Option<(String, Icon)> {
        self.pages.title_of(view)
    }

    /// The icon of the page shown in this list view: [`Self::page_title`] without translating
    /// its name, for what asks on every frame only which page it is, or whether there is one.
    pub(super) fn page_icon(&self, view: EntityId) -> Option<Icon> {
        self.pages.kind_of(view).map(PageKind::icon)
    }

    /// One page per tab: closes whatever page this tab already has before opening another.
    pub(super) fn clear_pages_here(&mut self) {
        let here = self.active_view().entity_id();
        self.pages.close_owned_by(here);
    }

    /// If the page is already open in another tab, switches there and returns true.
    pub(super) fn go_to_page(
        &mut self,
        owner: Option<&Owner>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(ix) = owner.and_then(|o| self.tab_of(o)) else {
            return false;
        };
        if ix != self.active {
            self.activate(ix, window, cx);
        }
        true
    }

    /// The tab What's new was opened from, while it still shows a folder.
    pub(super) fn folder_before_whats_new(&self) -> Option<usize> {
        let opener = self.pages.whats_new.as_ref()?.owner.opener?;
        let ix = self
            .tabs
            .iter()
            .position(|t| t.panes.iter().any(|p| p.view.entity_id() == opener))?;
        let shown = self.tabs[ix].view().entity_id();
        self.pages.kind_of(shown).is_none().then_some(ix)
    }

    /// A middle click on a page's entry (Home, Settings, the Recycle Bin): the page opens in a
    /// new tab behind the active one, which stays shown. A page that exists once and is open
    /// already isn't opened again: its tab flashes instead, as a folder's does (#599). With
    /// `activate` (Ctrl+middle click, as for a folder, #591) the new tab, or the one already
    /// showing the page, comes to the front instead.
    pub(super) fn open_page_in_background(
        &mut self,
        kind: PageKind,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if activate {
            match kind {
                PageKind::Home => self.open_home_fresh(true, true, window, cx),
                PageKind::Settings => self.open_settings(&super::OpenSettings, window, cx),
                PageKind::Recycle => self.open_recycle(true, window, cx),
                PageKind::WhatsNew | PageKind::Welcome => {}
            }
            return;
        }
        let existing = match kind {
            PageKind::Settings => self.pages.settings.as_ref().map(|p| &p.owner),
            PageKind::Recycle => self.pages.recycle.as_ref().map(|p| &p.owner),
            PageKind::Home | PageKind::WhatsNew | PageKind::Welcome => None,
        };
        if let Some(ix) = existing.and_then(|owner| self.tab_of(owner)) {
            self.flash_tab(ix, cx);
            return;
        }
        let Some(back) = self.tabs.get(self.active).map(|t| t.id) else {
            return;
        };
        match kind {
            PageKind::Home => self.open_home_fresh(true, true, window, cx),
            PageKind::Settings => self.open_settings(&super::OpenSettings, window, cx),
            PageKind::Recycle => self.open_recycle(true, window, cx),
            PageKind::WhatsNew | PageKind::Welcome => return,
        }
        // The page took the tab it opened as the active one: the tab that was shown comes back.
        if let Some(ix) = self.tabs.iter().position(|t| t.id == back) {
            self.activate(ix, window, cx);
        }
    }

    /// A click with Ctrl on a page's entry: a new tab behind, in front with Shift too, as for a
    /// folder (#291, #591). Returns false without Ctrl, for the caller's own click.
    pub(super) fn ctrl_clicked_page(
        &mut self,
        kind: PageKind,
        modifiers: gpui::Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !modifiers.control {
            return false;
        }
        self.open_page_in_background(kind, modifiers.shift, window, cx);
        true
    }

    /// Opens a tab for a page, at the current folder, at the end of the tabs.
    pub(super) fn open_page_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.current_dir(cx);
        let at = self.end_of_tabs();
        self.pages.opener = Some(self.active_view().entity_id());
        self.open_tab(path, at, true, window, cx);
    }

    /// Closes the page, along with its tab if the tab was opened for it.
    pub(super) fn dismiss_page(
        &mut self,
        owner: &Owner,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if owner.own_tab
            && let Some(ix) = self.tab_of(owner)
            && self.tabs.len() > 1
        {
            let opener = owner.opener.and_then(|view| {
                self.tabs
                    .iter()
                    .position(|t| t.panes.iter().any(|p| p.view.entity_id() == view))
            });
            self.close_tab(ix, window, cx);
            if let Some(opener) = opener.map(|o| if o > ix { o - 1 } else { o })
                && opener != self.active
            {
                self.activate(opener, window, cx);
            }
        } else {
            self.focus_active(window, cx);
        }
        cx.notify();
    }

    /// The window's title: the active tab's folder or page, as the taskbar and tools that read
    /// window titles (Listary, AutoHotkey) see it.
    pub(crate) fn window_title(&self, cx: &App) -> String {
        let view = self.active_view();
        let page = self
            .page_title(view.entity_id())
            .filter(|_| {
                self.home_open()
                    || self.settings_open()
                    || self.recycle_open()
                    || self.whats_new_open()
                    || self.welcome_open()
            })
            .map(|(title, _)| title);
        if let Some(page) = page {
            return format!("{page} - Arke");
        }
        let explorer = view.read(cx);
        if explorer.display_path().is_some() || explorer.shows_shelf() {
            format!("{} - Arke", explorer.tab_title())
        } else {
            "Arke".into()
        }
    }

    pub(super) fn sync_window_title(&mut self, window: &mut Window, cx: &App) {
        let title = self.window_title(cx);
        if title != self.window_title {
            window.set_window_title(&title);
            self.window_title = title;
        }
    }
}
