//! Home page. Opened from the top of the sidebar and replaces the panes, like the Recycle Bin page.
//! The page itself is in `home.rs`; this handles open/close, the top bar, and yielding on navigation.

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, Subscription, Window, div, prelude::*, px,
};
use rust_i18n::t;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use super::Workspace;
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

/// The favorites as the sidebar's tiles show them (or would, shown as a list): same list and order,
/// a name of its own first (#259), otherwise the place's (mapped drives keep their custom name) or
/// the folder's; same icons.
fn sidebar_favorites(places: &[crate::shell::Place], cx: &mut App) -> Vec<Favorite> {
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
            .pl(theme::s_8())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .rounded(theme::r_8())
            .cursor_pointer()
            .when(open, |d| d.bg(theme::selection()).text_color(theme::text()))
            .when(!open, |d| {
                d.text_color(theme::text_muted())
                    .hover(|s| s.bg(theme::wash()).text_color(theme::text()))
            })
            .child(crate::assets::tinted(Icon::KfHome, theme::icon(), theme::text()))
            .child(t!("home.title").into_owned())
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
        let existing = self
            .home_here()
            .or_else(|| self.pages.homes.first())
            .map(|p| p.owner.clone());
        if self.go_to_page(existing.as_ref(), window, cx) {
            return;
        }
        self.open_home_fresh(new_tab, start, window, cx);
    }

    /// Shows Home in a new tab or the active one, whether or not another tab shows it.
    pub(super) fn open_home_fresh(
        &mut self,
        new_tab: bool,
        start: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        let places = Arc::clone(&self.active_view().read(cx).places);
        let shares = SettingsStore::global(cx)
            .read(cx)
            .settings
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
        _: &Entity<HomePage>,
        event: &HomeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
                        super::sidebar::file_menu(path, false, settings)
                    }
                };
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
                let slot = SettingsStore::global(cx).read(cx).settings.home_slot(*to);
                self.move_pin(path, slot, cx);
                return;
            }
            HomeEvent::Search { scope, text } => {
                self.search_from_home(*scope, text.clone(), window, cx);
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
            | HomeEvent::RenameFavorite(_)
            | HomeEvent::MoveFavorite { .. }
            | HomeEvent::Search { .. } => {}
            HomeEvent::Reveal(path) => {
                let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                    return;
                };
                let (parent, name) = (parent.to_path_buf(), name.to_string_lossy().into());
                view.update(cx, |e, cx| {
                    e.navigate_selecting(parent, arke_core::NavKind::New, Some(name), cx);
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
    /// opens in a new tab; on Home in a tab of its own (Ctrl+T), a tab already showing it comes
    /// forward and the Home tab closes (one tab per folder). Returns whether it was handled.
    fn home_opens_elsewhere(
        &mut self,
        event: &HomeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (folder, select) = match event {
            HomeEvent::OpenFolder(path) => (path.clone(), Vec::new()),
            HomeEvent::Reveal(path) => match (path.parent(), path.file_name()) {
                (Some(parent), Some(name)) => (
                    parent.to_path_buf(),
                    vec![std::sync::Arc::from(name.to_string_lossy().as_ref())],
                ),
                _ => return false,
            },
            HomeEvent::OpenRecycle
            | HomeEvent::OpenInNewTab { .. }
            | HomeEvent::Menu { .. }
            | HomeEvent::RenameFavorite(_)
            | HomeEvent::MoveFavorite { .. }
            | HomeEvent::Search { .. } => {
                return false;
            }
        };
        if self.active_pinned_elsewhere(&folder, cx) {
            self.open_child_tab(self.active, folder.clone(), true, window, cx);
        } else {
            let own_tab = self.home_here().is_some_and(|p| p.owner.own_tab());
            let Some(view) = self
                .tab_showing(&folder, cx)
                .filter(|&(tab, _)| own_tab && tab != self.active && Self::one_tab_per_folder(cx))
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

    /// Called before paint: closes each Home once its tab is gone or has navigated elsewhere.
    /// Also follows drive changes of the one shown (the others catch up when their tab shows).
    pub(super) fn home_follow_navigation(&mut self, cx: &mut App) {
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
            let settings = &SettingsStore::global(cx).read(cx).settings;
            home.set_locations(places, &settings.net_places);
            home.set_favorites(favorites);
            home.set_names(&settings.place_names, rename);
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
        use crate::media::MediaKey;
        if favorites.is_empty()
            || super::sidebar::section_hidden(crate::settings::SidebarSection::Favorites, cx)
        {
            return HashMap::new();
        }
        let media = self.active_view().read(cx).media.clone();
        let px = crate::media::icon_source_px(f32::from(crate::home::card_icon()), scale);
        let keys: Vec<(PathBuf, MediaKey)> = media.update(cx, |m, _| {
            favorites
                .iter()
                // Drive roots have no desktop.ini of their own to show.
                .filter(|(path, ..)| path.parent().is_some() && m.media_allowed(path))
                .map(|(path, ..)| (path.clone(), MediaKey::favorite_icon(path.clone(), px)))
                .collect()
        });
        let workspace = cx.entity_id();
        let wanted: Vec<MediaKey> = keys.iter().map(|(_, key)| key.clone()).collect();
        media.update(cx, |m, cx| m.want(workspace, wanted, cx));
        let store = media.read(cx);
        keys.into_iter()
            .filter_map(|(path, key)| Some((path, store.get(&key)?)))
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

    /// Reloads on window activation; recent files may have changed.
    pub(super) fn home_refresh(&self, cx: &mut App) {
        for page in &self.pages.homes {
            page.view.update(cx, HomePage::reload);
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

    /// Home page for the content area, or `None` when closed.
    pub(super) fn render_home_page(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let page = self.home_here()?;
        // The search box, where a folder's is (#559).
        let search = page.view.read(cx).search_box();
        // The path bar, where a folder's is (#479): the pane under Home draws it, and gives the
        // keyboard back to the page when done.
        let focus = self.home_focus(cx)?;
        let view = self.active_view().clone();
        // Tabs in the title bar: no title row of the page's own (the window's has the tabs); the
        // search box ends the path row, after the path box, as in File Explorer.
        let in_title = Self::tabs_in_title(cx);
        let in_row = search
            .clone()
            .filter(|_| in_title)
            .map(IntoElement::into_any_element);
        let path_row = view.update(cx, |e, cx| {
            e.render_home_path_row(focus, in_row, window, cx)
        });
        // The pane's notices, which Home covers: one about a drive ejected from its card, a
        // favorite taken off, or anything else done from here shows on Home too.
        let toasts = view.update(cx, |e, cx| e.render_toast_stack(cx));
        let top_bar = (!in_title).then(|| {
            let middle = Self::page_title_middle(
                t!("home.title").into_owned(),
                Icon::KfHome,
                search.map(IntoElement::into_any_element),
                ["home-drag", "home-drag-end"],
                &cx.entity().downgrade(),
                window,
                cx,
            );
            div()
                .h(theme::h_bar())
                .flex_none()
                .flex()
                .items_center()
                .gap(theme::s_2())
                .pr(theme::s_8())
                .children(Self::page_lead(cx))
                .children(middle)
                .children(Self::page_caption(window, cx))
        });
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
                .child(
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
                        .children(toasts),
                )
                .into_any_element(),
        )
    }
}
