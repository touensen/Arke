// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Home page. Opened from the top of the sidebar and replaces the panes, like the Recycle Bin page.
//! The page itself is in `home.rs`; this handles open/close, the top bar, and yielding on navigation.

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, Subscription, Window, div, prelude::*, px,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::Workspace;
use super::tabdrag::PinSnapshot;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::home::{Favorite, HomeEvent, HomePage, MenuOf};
use crate::page_filter::FilterPage as _;
use crate::settings::SettingsStore;
use crate::theme;

pub(super) struct HomeView {
    view: Entity<HomePage>,
    /// Tab that owns the page.
    pub(super) owner: super::pages::Owner,
    _events: Subscription,
}

/// A favorite moved on Home, where its group isn't seen: each move of it starts over from how they
/// were before the first (`before`), so on its way back it leaves the group it only passed.
pub(super) struct HomeMove {
    path: PathBuf,
    before: PinSnapshot,
    after: PinSnapshot,
}

/// Whether there is a Home (`Settings::home_on`).
pub(crate) fn home_on(cx: &App) -> bool {
    SettingsStore::try_global(cx).is_none_or(|s| s.read(cx).settings.home_on())
}

/// The favorites as the sidebar's tiles show them (or would, shown as a list): same list and order,
/// a name of its own first (#259), otherwise the place's (mapped drives keep their custom name) or
/// the folder's; same icons.
/// None while Home doesn't show them (#1551): nothing is built, nor are their icons asked for.
fn sidebar_favorites(places: &[crate::shell::Place], cx: &mut App) -> Vec<Favorite> {
    let shown = SettingsStore::global(cx)
        .read(cx)
        .settings
        .home_shows(crate::settings::HomePart::Favorites);
    if !shown {
        return Vec::new();
    }
    super::sidebar::home_favorites(places, cx)
}

/// The Home row at the top of the sidebar.
impl super::sidebar::Sidebar {
    /// Sidebar Home button. Shows as selected while open; clicking again closes it. `None` while
    /// Home is hidden (#323): a right click on it offers that. `in_list`: drawn among the places,
    /// where the sections were arranged to put it (R-10), rather than above them.
    pub(super) fn render_home_button(
        &self,
        in_list: bool,
        cx: &App,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        use crate::settings::SidebarSection;
        if super::sidebar::section_hidden(SidebarSection::Home, cx) {
            return None;
        }
        let open = self.props.home_open;
        // Lined up with the first row beside it, under the title row both share (#574): the tab
        // strip with tabs on top in their own row, the pane's row of buttons with tabs in the
        // sidebar or in the title bar. Centered on that row, so its text sits on the same line
        // as the tabs' or the path bar's.
        let beside = if Workspace::strip_own_row(cx) {
            theme::h_bar()
        } else {
            theme::h_ctx()
        };
        let lead = ((beside - theme::h_row_side()) / 2.).max(px(0.));
        let row = div()
            .id("open-home")
            .debug_selector(|| "open-home".to_owned())
            .a11y(gpui::Role::Link, t!("home.title"))
            // Where the layout editor finds Home's section (`layout/marks.rs`).
            .map(|d| {
                use crate::layout::marks::{Mark, mark};
                mark(d, Mark::Item(crate::layout::Item::Home))
            })
            .relative()
            .flex_none()
            .h(theme::h_row_side())
            // Among the places it is one of their rows, inside their padding.
            .when(!in_list, |d| {
                d.mt(lead)
                    // The places and tabs' left edge, so its icon and text line up with theirs
                    // (#686).
                    .ml(theme::s_12())
                    .mr(theme::s_8())
                    .mb(theme::s_4())
            })
            .flex()
            .items_center()
            .rounded(theme::r_8())
            .cursor_pointer()
            .when(open, |d| d.bg(theme::selection()))
            .when(!open, |d| d.hover(|s| s.bg(theme::wash())))
            // The look of the sections' headings under it.
            .child(super::sidebar::section_label(
                "open-home",
                Icon::KfHome,
                t!("home.title").into_owned(),
            ))
            .on_click(self.on_window(move |this, e: &ClickEvent, window, cx| {
                // Home while it is shown stays: closing it would close the tab that was
                // opened for it (#581), and File Explorer's Home doesn't toggle either.
                if !this.ctrl_clicked_page(super::pages::PageKind::Home, e.modifiers(), window, cx) {
                    this.open_home(false, window, cx);
                }
            }))
            // Middle click opens it in a new tab behind.
            .on_mouse_down(
                gpui::MouseButton::Middle,
                self.on_window(|this, e: &gpui::MouseDownEvent, window, cx| {
                    this.open_page_in_background(super::pages::PageKind::Home, e.modifiers.control, window, cx);
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Right,
                self.on_window(|this, e: &gpui::MouseDownEvent, _, cx| {
                    let items = super::sidebar::section_menu(SidebarSection::Home, cx);
                    this.open_sidebar_menu(e.position, items, cx);
                }),
            );
        Some(row)
    }
}

impl Workspace {
    /// The Home page the active tab shows. Each tab that shows Home has its own page (#530).
    fn home_here(&self) -> Option<&HomeView> {
        self.pages.homes.iter().find(|p| self.shows(&p.owner))
    }

    /// Whether the active tab is showing Home.
    pub(super) fn home_open(&self) -> bool {
        self.home_here().is_some()
    }

    /// Removes the Home page the active tab shows and returns it.
    pub(super) fn take_home_here(&mut self) -> Option<HomeView> {
        let ix = self.pages.homes.iter().position(|p| self.shows(&p.owner))?;
        Some(self.pages.homes.remove(ix))
    }

    /// Whether tab `ix` shows Home (one of its panes owns a Home page).
    pub(super) fn tab_has_home(&self, ix: usize) -> bool {
        self.pages
            .homes
            .iter()
            .any(|p| self.tab_of(&p.owner) == Some(ix))
    }

    /// A new window opened for a folder another program (File Explorer) was asked to show: the
    /// folder is already loading; select what it was asked to select, or show Home / the Recycle Bin.
    pub(crate) fn show_taken_over(
        &mut self,
        target: arke_core::takeover::Target,
        select: Vec<std::sync::Arc<str>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use arke_core::takeover::Target;
        match target {
            // With nothing to select the folder may be in already (`Self::list_in_first_frame`);
            // with something it is still on its way.
            Target::Folder(_) => {
                self.active_view()
                    .update(cx, |explorer, _| explorer.select_on_arrival(select));
            }
            Target::Home => self.open_home_as(false, true, window, cx),
            Target::RecycleBin => self.open_recycle(false, window, cx),
        }
    }

    /// Tab or Shift+Tab inside the Home page: on to its next or previous section. `false` when
    /// the page has none left, so the keyboard goes on to the rest of the window.
    pub(super) fn home_tab_section(&self, forward: bool, cx: &mut Context<Self>) -> bool {
        self.home_here()
            .is_some_and(|p| p.view.update(cx, |home, cx| home.tab_section(forward, cx)))
    }

    /// Tab or Shift+Tab brings the keyboard to the Home page: its first or last section.
    pub(super) fn home_enter(&self, forward: bool, cx: &mut Context<Self>) {
        if let Some(p) = self.home_here() {
            p.view.update(cx, |home, cx| home.enter(forward, cx));
        }
    }

    /// The Home page the active tab shows, as the search box's interface sees it.
    pub(super) fn home_filter_page<'a>(
        &'a self,
        cx: &'a App,
    ) -> Option<&'a dyn crate::page_filter::FilterPage> {
        let page = self.home_here()?;
        Some(page.view.read(cx) as &dyn crate::page_filter::FilterPage)
    }

    /// Something was typed in Home's search box: Home gives way in this tab, even one opened for
    /// it (results show where the search began, as on File Explorer's Home), and the folder under
    /// it searches `scope` with the keyboard in its box to go on typing (#559). Back returns to
    /// Home.
    fn search_from_home(
        &mut self,
        scope: crate::explorer::scope::Scope,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.take_home_here().is_none() {
            return;
        }
        self.focus_active(window, cx);
        let view = self.active_view().clone();
        view.update(cx, |e, cx| e.search_from_page(scope, text, window, cx));
        cx.notify();
    }

    pub(super) fn home_focus(&self, cx: &App) -> Option<gpui::FocusHandle> {
        use gpui::Focusable as _;
        self.home_here().map(|p| p.view.focus_handle(cx))
    }

    /// Switches to the tab that already has it open, otherwise opens it in a new or the current tab.
    pub(super) fn open_home(&mut self, new_tab: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.open_home_as(new_tab, new_tab, window, cx);
    }

    /// Up from the root of `drive` (#878): Home opens in this tab, as the path bar's Home item
    /// opens it, with the keyboard on the card of the drive that was left, so a screen reader
    /// says where it landed.
    pub(super) fn open_home_from_drive(
        &mut self,
        drive: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !home_on(cx) {
            return;
        }
        self.open_home(false, window, cx);
        if let Some(page) = self.home_here() {
            page.view.update(cx, |home, cx| home.pick_drive(drive, cx));
        }
    }

    /// Ctrl+T (and the New tab buttons) set to Home: always a new tab with Home, even when Home
    /// is already open somewhere. Every tab has its own Home page, so the others stay as they are.
    pub(super) fn open_home_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_home_fresh(true, true, window, cx);
    }

    /// [`Self::open_home`]; `start`: Home is where the tab starts (a new window or tab, or Home
    /// at startup), so nothing comes before it in the history.
    pub(super) fn open_home_as(
        &mut self,
        new_tab: bool,
        start: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !home_on(cx) {
            self.open_user_folder(new_tab, window, cx);
            return;
        }
        // Home in another tab is gone to; Home in the other side of this split tab isn't: going
        // there changed nothing, and this side is the one Home was asked for (#1031).
        let existing = self
            .home_here()
            .or_else(|| {
                // On the side in use: Home on the other one stays there, beside it.
                let side = self.side_range(self.right_in_use());
                self.pages.homes.iter().find(|p| {
                    let tab = self.tab_of(&p.owner);
                    tab != Some(self.active) && tab.is_none_or(|tab| side.contains(&tab))
                })
            })
            .map(|p| p.owner.clone());
        if self.go_to_page(existing.as_ref(), window, cx) {
            return;
        }
        // A pinned tab keeps its folder: Home gets a tab of its own, as a folder does (#1558).
        let new_tab = self.needs_own_tab(new_tab, cx);
        self.open_home_fresh(new_tab, start || new_tab, window, cx);
    }

    /// What opens instead of Home while it is off (`Settings::home_on`): the user folder, in a new
    /// tab or the active one.
    fn open_user_folder(&mut self, new_tab: bool, window: &mut Window, cx: &mut Context<Self>) {
        let folder = crate::app_windows::home_folder();
        if new_tab {
            self.open_tab(folder, self.end_of_tabs(), true, window, cx);
            return;
        }
        self.clear_pages_here();
        let view = self.active_view().clone();
        view.update(cx, |e, cx| {
            let there = e.display_path();
            if !there.is_some_and(|p| crate::explorer::same_folder(p, &folder)) {
                e.navigate(folder, arke_core::NavKind::New, cx);
            }
        });
        self.focus_active(window, cx);
        cx.notify();
    }

    /// Shows Home in a new tab or the active one, whether or not another tab shows it. While Home
    /// is off, a tab that starts on it starts in the user folder, and one that had it over its
    /// folder (a tab that comes back) shows the folder.
    pub(super) fn open_home_fresh(
        &mut self,
        new_tab: bool,
        start: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !home_on(cx) {
            if new_tab || start {
                self.open_user_folder(new_tab, window, cx);
            }
            return;
        }
        if new_tab {
            self.open_page_tab(window, cx);
        } else {
            self.clear_pages_here();
        }
        self.show_home(new_tab, window, cx);
        let view = self.active_view().clone();
        if view.update(cx, |e, _| e.enter_page(arke_core::NavPage::Home, start)) {
            self.note_navigation(view.entity_id(), cx);
        }
    }

    /// Moves the favorite at `path` to place `to` of Home's.
    fn move_favorite_on_home(&mut self, path: &Path, to: usize, cx: &mut Context<Self>) {
        let store = SettingsStore::global(cx);
        let settings = &store.read(cx).settings;
        if settings.favorite_groups.is_empty() || !settings.favorites_in_list() {
            let slot = settings.home_slot(path, to);
            self.move_pin(path, slot, cx);
            return;
        }
        let now = PinSnapshot::of(settings);
        let last = self.pages.home_move.take();
        let before = last
            .filter(|last| last.path == path && last.after == now)
            .map_or(now, |last| last.before);
        store.update(cx, |s, cx| {
            s.update(|st| before.clone().restore(st), cx);
        });
        let slot = store.read(cx).settings.home_slot(path, to);
        self.move_pin(path, slot, cx);
        self.pages.home_move = Some(HomeMove {
            path: path.to_path_buf(),
            before,
            after: PinSnapshot::of(&store.read(cx).settings),
        });
    }

    /// Esc during a drag: a favorite card being dragged on a Home page goes back with the others
    /// to where they were.
    pub(super) fn cancel_home_card_drags(&self, cx: &mut Context<Self>) {
        for home in &self.pages.homes {
            home.view
                .update(cx, super::super::home::HomePage::cancel_card_drag);
        }
    }

    /// Shows the Home page over the active tab (`new_tab`: the tab was opened for it). The
    /// history is the caller's: this only draws the page.
    pub(super) fn show_home(&mut self, new_tab: bool, window: &mut Window, cx: &mut Context<Self>) {
        let shell = Arc::clone(&self.services.shell);
        // Its drives are those read last: one may have gone since without a notice (#1782).
        crate::drive_check::check(&shell, cx);
        let active = self.active_view().read(cx);
        // Or a server went away: its drive stays, marked as such (#3029).
        active.refresh_network_space();
        let places = Arc::clone(&active.places);
        let shares = SettingsStore::global(cx)
            .read(cx)
            .state
            .get()
            .net_places
            .clone();
        let favorites = sidebar_favorites(&places, cx);
        let under = crate::spring::Target::Explorer(self.active_view().downgrade());
        let view = cx.new(|cx| {
            let mut page = HomePage::new(shell, places, favorites, shares, window, cx);
            page.set_drop_tab(under);
            page
        });
        let events = cx.subscribe_in(&view, window, Self::on_home_event);
        let owner = self.owner_here(new_tab, cx);
        // One page per tab: a page this tab already has is replaced.
        self.pages.homes.retain(|p| p.owner.view != owner.view);
        self.pages.homes.push(HomeView {
            view,
            owner,
            _events: events,
        });
        self.focus_active(window, cx);
        cx.notify();
    }

    pub(super) fn close_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = self.take_home_here() {
            self.dismiss_page(&page.owner, window, cx);
        }
    }

    fn on_home_event(
        &mut self,
        home: &Entity<HomePage>,
        event: &HomeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_home_side(home, window, cx);
        // Right click on a card or a recent file: its menu, Home stays.
        match event {
            HomeEvent::Menu {
                of,
                path,
                position,
                by_key,
            } => {
                use super::sidebar::MenuFor;
                let items = match of {
                    MenuOf::Place => self.tree_menu(path, 0, cx),
                    MenuOf::Favorite => self.folder_menu(path, MenuFor::HomeFavorite, cx),
                    MenuOf::File => {
                        let settings = &SettingsStore::global(cx).read(cx).settings;
                        super::sidebar::file_menu(path, None, settings)
                    }
                };
                self.open_folder_menu(*position, items, *by_key, window, cx);
                return;
            }
            HomeEvent::PartMenu {
                part,
                position,
                by_key,
            } => {
                let items = super::sidebar::home_part_menu(*part);
                self.open_folder_menu(*position, items, *by_key, window, cx);
                return;
            }
            HomeEvent::RenameFavorite(path) => {
                let action = super::sidebar::SidebarAction::RenameFavorite(path.clone());
                self.run_sidebar_action(action, window, cx);
                return;
            }
            // Home's favorites are the sidebar's: reordering them on Home saves the same order.
            HomeEvent::MoveFavorite { path, to } => {
                self.move_favorite_on_home(path, *to, cx);
                return;
            }
            HomeEvent::Search { scope, text } => {
                self.search_from_home(*scope, text.clone(), window, cx);
                return;
            }
            HomeEvent::OpenSettings => {
                self.open_settings_for_home(window, cx);
                return;
            }
            // A disc drive does what File Explorer's This PC does on a double-click: runs the
            // program its `autorun.inf` names, or else opens it (#2316). Asked in the background:
            // it reads the disc.
            HomeEvent::OpenFolder(root)
                if root.parent().is_none() && self.services.shell.is_optical(root) =>
            {
                let shell = Arc::clone(&self.services.shell);
                let disc = root.clone();
                let ran =
                    crate::ask::on_thread("disc-default", move || shell.run_disc_default(&disc));
                let event = event.clone();
                cx.spawn_in(window, async move |this, cx| {
                    match ran.await {
                        Some(Ok(true)) => return,
                        Some(Err(e)) => log::warn!("disc's default command: {e}"),
                        Some(Ok(false)) | None => {}
                    }
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.run_home_event(&event, window, cx);
                    });
                })
                .detach();
                return;
            }
            _ => {}
        }
        self.run_home_event(event, window, cx);
    }

    /// What a pick on Home does (also from a recent file's menu): opens the folder, here or
    /// elsewhere, or goes to the file.
    pub(super) fn run_home_event(
        &mut self,
        event: &HomeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Middle or Ctrl+click: a new tab, in the background (Home stays) or in front.
        if let HomeEvent::OpenInNewTab { path, activate } = event {
            self.open_child_tab(self.active, path.clone(), *activate, window, cx);
            return;
        }
        if self.home_opens_elsewhere(event, window, cx) {
            return;
        }
        // Home yields and the folder opens in the same tab, even if the tab was created for Home.
        // Back from that folder brings Home back: the history has Home as the place it came from.
        self.take_home_here();
        self.focus_active(window, cx);
        let view = self.active_view().clone();
        match event {
            HomeEvent::OpenFolder(path) => {
                let path = path.clone();
                view.update(cx, |e, cx| e.navigate(path, arke_core::NavKind::New, cx));
            }
            HomeEvent::OpenRecycle => self.open_recycle(false, window, cx),
            HomeEvent::OpenInNewTab { .. }
            | HomeEvent::Menu { .. }
            | HomeEvent::PartMenu { .. }
            | HomeEvent::RenameFavorite(_)
            | HomeEvent::MoveFavorite { .. }
            | HomeEvent::OpenSettings
            | HomeEvent::Search { .. } => {}
            HomeEvent::Reveal(path) => {
                let Some((parent, name)) = arke_core::path::folder_and_name(path) else {
                    return;
                };
                view.update(cx, |e, cx| {
                    e.navigate_selecting(parent, arke_core::NavKind::New, Some(name.into()), cx);
                });
            }
        }
    }

    /// A folder typed or picked in Home's path bar (#479): it opens as a folder picked on Home
    /// does (in this tab, or beside a pinned one). Home already gone: the pane just goes there.
    pub(super) fn path_from_home(
        &mut self,
        source: &Entity<crate::explorer::Explorer>,
        path: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.home_open() && self.active_view().entity_id() == source.entity_id() {
            self.run_home_event(&HomeEvent::OpenFolder(path.to_path_buf()), window, cx);
        } else {
            let path = path.to_path_buf();
            source.update(cx, |e, cx| e.navigate(path, arke_core::NavKind::New, cx));
        }
    }

    /// A folder picked on Home that doesn't open under it: in a pinned tab, which keeps Home, it
    /// opens in a new tab; with one tab per folder, a tab already showing it comes forward and
    /// Home gives way (a Home tab of its own, from Ctrl+T or "+", closes). Returns whether it was
    /// handled.
    fn home_opens_elsewhere(
        &mut self,
        event: &HomeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (folder, select) = match event {
            HomeEvent::OpenFolder(path) => (path.clone(), Vec::new()),
            HomeEvent::Reveal(path) => match arke_core::path::folder_and_name(path) {
                Some((parent, name)) => (parent, vec![std::sync::Arc::from(name)]),
                None => return false,
            },
            HomeEvent::OpenRecycle
            | HomeEvent::OpenInNewTab { .. }
            | HomeEvent::Menu { .. }
            | HomeEvent::PartMenu { .. }
            | HomeEvent::RenameFavorite(_)
            | HomeEvent::MoveFavorite { .. }
            | HomeEvent::OpenSettings
            | HomeEvent::Search { .. } => {
                return false;
            }
        };
        if self.active_pinned_elsewhere(&folder, cx) {
            self.open_child_tab(self.active, folder.clone(), true, window, cx);
        } else {
            // Home in a tab of its own closes with it; Home over a folder's tab just gives way
            // ([`Self::dismiss_page`]), so the tab keeps its folder.
            let Some(view) = self
                .tab_showing(&folder, self.right_in_use(), cx)
                .filter(|&(tab, _)| tab != self.active && Self::one_tab_per_folder(cx))
                .map(|(tab, pane)| self.tabs[tab].panes[pane].view.clone())
            else {
                return false;
            };
            if let Some(page) = self.take_home_here() {
                self.dismiss_page(&page.owner, window, cx);
            }
            if let Some((tab, pane)) = self.locate(&view) {
                self.activate_pane(tab, pane, window, cx);
            }
        }
        if !select.is_empty() {
            self.active_view()
                .update(cx, |e, cx| e.select_in_folder(&folder, select, cx));
        }
        true
    }

    /// Home was turned off: the tabs that show it show the folder under it, and Back and Forward
    /// don't lead to it any more.
    fn drop_home(&mut self, cx: &mut App) {
        self.pages.homes.clear();
        for pane in self.tabs.iter().flat_map(|t| &t.panes) {
            pane.view
                .update(cx, |e, _| e.forget_page(arke_core::NavPage::Home));
        }
    }

    /// Called before paint: closes each Home once its tab is gone or has navigated elsewhere.
    /// Also follows drive changes of the one shown (the others catch up when their tab shows).
    pub(super) fn home_follow_navigation(&mut self, cx: &mut App) {
        let off = !home_on(cx);
        if off != std::mem::replace(&mut self.pages.home_off, off) && off {
            self.drop_home(cx);
        }
        if self.pages.homes.is_empty() {
            return;
        }
        if self
            .pages
            .homes
            .iter()
            .any(|p| !self.owner_alive(&p.owner, cx))
        {
            let pages = std::mem::take(&mut self.pages.homes);
            self.pages.homes = pages
                .into_iter()
                .filter(|p| self.owner_alive(&p.owner, cx))
                .collect();
        }
        let Some(page) = self.home_here() else {
            return;
        };
        let places = Arc::clone(&self.active_view().read(cx).places);
        let rename = self
            .sidebar
            .read(cx)
            .place_rename
            .as_ref()
            .map(|r| (r.path.clone(), r.input.clone()));
        let favorites = sidebar_favorites(&places, cx);
        // This runs on every frame Home is shown: the settings are lent, not copied.
        page.view.update(cx, |home, cx| {
            let store = SettingsStore::global(cx).read(cx);
            home.set_locations(places, &store.state.get().net_places);
            home.set_favorites(favorites);
            home.set_names(&store.settings.place_names, rename);
        });
    }

    /// Gives the Home page shown the custom icons of the favorites that have one (#274), at the
    /// size its cards draw them, asked of the media cache each frame it is drawn (so it keeps
    /// them) as the sidebar's tiles ask for theirs. None while the favorites are hidden.
    pub(super) fn home_sync_favorite_images(&self, window: &Window, cx: &mut Context<Self>) {
        let Some(page) = self.home_here() else {
            return;
        };
        let places = Arc::clone(&self.active_view().read(cx).places);
        let favorites = sidebar_favorites(&places, cx);
        let images = self.home_favorite_images(&favorites, window.scale_factor(), cx);
        page.view
            .update(cx, |home, cx| home.set_favorite_images(images, cx));
    }

    fn home_favorite_images(
        &self,
        favorites: &[Favorite],
        scale: f32,
        cx: &mut Context<Self>,
    ) -> HashMap<PathBuf, Arc<gpui::RenderImage>> {
        if favorites.is_empty()
            || super::sidebar::section_hidden(crate::settings::SidebarSection::Favorites, cx)
        {
            return HashMap::new();
        }
        let media = self.active_view().read(cx).media.clone();
        let px = crate::media::icon_source_px(f32::from(crate::home::card_icon()), scale);
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let items: Vec<_> = favorites
            .iter()
            .map(|(path, ..)| settings.favorite_look(path))
            .collect();
        let workspace = cx.entity_id();
        let icons = media.update(cx, |m, cx| m.own_icons(workspace, &items, px, cx));
        favorites
            .iter()
            .zip(icons)
            .filter_map(|((path, ..), icon)| Some((path.clone(), icon?)))
            .collect()
    }

    /// "Remove from recent files" (#696): the row goes at once, the shortcut after it.
    pub(in crate::workspace) fn remove_recent_on_home(
        &self,
        path: &std::path::Path,
        cx: &mut Context<Self>,
    ) {
        if let Some(page) = self.home_here() {
            page.view
                .update(cx, |home, cx| home.remove_recent(path, cx));
        }
    }

    /// On window activation: the recent files are read again where they changed since the page
    /// read them (`recent_watch.rs`).
    pub(super) fn home_refresh(&self, cx: &mut App) {
        for page in &self.pages.homes {
            page.view.update(cx, HomePage::reload_if_changed);
        }
    }

    /// Home's favorite card `path` during a drag: whether it is the one lifted, and where it
    /// slides in from (`None` while closed).
    #[cfg(test)]
    pub(crate) fn home_card_drag_for_test(
        &self,
        path: &std::path::Path,
        cx: &App,
    ) -> Option<(bool, Option<(f32, f32)>)> {
        Some(self.home_here()?.view.read(cx).card_drag_for_test(path))
    }

    /// Home page for the content area, or `None` when closed. Beside another folder Home takes
    /// only the side it was opened in, which the panes draw (`render_home_side`, #1031).
    pub(super) fn render_home_page(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.drawn().is_two() {
            return None;
        }
        let page = self.home_here()?;
        let view = self.active_view().clone();
        let paper = Self::home_paper(page, &view, window, cx);
        let top_bar = self.home_title_row(window, cx);
        Some(
            div()
                .id("home-page")
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .children(top_bar)
                .children(self.tab_strip_under_bar(window, cx))
                .child(paper)
                .into_any_element(),
        )
    }

    /// The pane `spot`, drawn on the left (`side` 0) or the right, when it shows Home: Home's
    /// paper in its place (#1031). A press there makes it the active side, as a press in a
    /// folder does.
    pub(super) fn render_home_side(
        &self,
        side: usize,
        spot: super::sides::Spot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let view = self.view_at(spot).clone();
        let home = self.home_of(view.entity_id())?;
        let paper = Self::home_paper(home, &view, window, cx);
        let activate = cx.listener(move |this, _: &gpui::MouseDownEvent, window, cx| {
            if this.shown().position(spot).is_some() && this.spot_in_use() != spot {
                this.activate_spot(spot, window, cx);
            }
        });
        Some(
            div()
                // Each side's own: with Home in both, their elements would share IDs, and a
                // screen reader would get only one of them.
                .id(("home-side", side))
                .size_full()
                .flex()
                .flex_col()
                .capture_any_mouse_down(activate)
                .child(paper)
                .into_any_element(),
        )
    }

    /// What `home` asks acts on the side it shows in (#1031), which becomes the
    /// active one: a screen reader's click comes without the press that would have made it so.
    fn activate_home_side(
        &mut self,
        home: &Entity<HomePage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = self
            .pages
            .homes
            .iter()
            .find(|p| p.view == *home)
            .map(|p| p.owner.view)
        else {
            return;
        };
        let spot = self
            .shown()
            .spots()
            .find(|&spot| self.view_at(spot).entity_id() == owner);
        if let Some(spot) = spot.filter(|&spot| spot != self.spot_in_use()) {
            self.activate_spot(spot, window, cx);
        }
    }

    /// The Home page the pane `view` shows, in any tab.
    pub(super) fn home_of(&self, view: gpui::EntityId) -> Option<&HomeView> {
        self.pages.homes.iter().find(|p| p.owner.view == view)
    }

    /// Home's own title row while the active side shows it and the tabs aren't in the title bar
    /// (which has them then): Home's name, its search box where a folder's is (#559), and the
    /// window's buttons.
    pub(super) fn home_title_row(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if Self::tabs_in_title(cx) {
            return None;
        }
        let search = self.home_here()?.view.read(cx).search_box();
        let middle = Self::page_title_middle(
            t!("home.title").into_owned(),
            Icon::KfHome,
            search.map(IntoElement::into_any_element),
            ["home-drag", "home-drag-end"],
            &cx.entity().downgrade(),
            window,
            cx,
        );
        Some(
            div()
                .h(theme::h_bar())
                .flex_none()
                .flex()
                .items_center()
                .gap(theme::s_2())
                .pr(theme::s_8())
                .children(Self::page_lead(cx))
                .children(middle)
                .children(self.page_caption(window, cx))
                .into_any_element(),
        )
    }

    /// Home's paper over the pane `view`: the pane's path row, the page, and the pane's notices.
    fn home_paper(
        page: &HomeView,
        view: &Entity<crate::explorer::Explorer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        use gpui::Focusable as _;
        // Tabs in the title bar: no title row of the page's own (the window's has the tabs); the
        // search box ends the path row, after the path box, as in File Explorer.
        let in_title = Self::tabs_in_title(cx);
        let in_row = page
            .view
            .read(cx)
            .search_box()
            .filter(|_| in_title)
            .map(IntoElement::into_any_element);
        // The path bar, where a folder's is (#479): the pane under Home draws it, and gives the
        // keyboard back to the page when done.
        let focus = page.view.focus_handle(cx);
        let path_row = view.update(cx, |e, cx| {
            e.render_home_path_row(focus, in_row, window, cx)
        });
        // The pane's notices, which Home covers: one about a drive ejected from its card, a
        // favorite taken off, or anything else done from here shows on Home too.
        let toasts = view.update(cx, |e, cx| e.render_toast_stack(cx));
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .mr(theme::paper_gap())
            .mb(theme::paper_gap())
            .rounded(theme::r_paper())
            .bg(theme::paper())
            .shadow(theme::elev_2())
            .overflow_hidden()
            .child(path_row)
            .child(div().flex().flex_1().min_h_0().child(page.view.clone()))
            .children(toasts)
    }
}
