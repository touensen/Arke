// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Recycle Bin page. Opened from its row in the sidebar's pinned list; replaces the panes, like Settings.
//! The page itself is in `recycle_bin.rs`; this handles open/close, the top bar, and yielding on navigation.

use gpui::{AnyElement, App, ClickEvent, Context, Entity, Subscription, Window, div, prelude::*};
use std::sync::Arc;

use super::Workspace;
use crate::assets::Icon;
use crate::explorer::Explorer;
use crate::page_filter::FilterPage as _;
use crate::recycle_bin::{RecycleBin, RecycleEvent};
use crate::settings::SettingsStore;
use crate::theme;

pub(super) struct RecyclePage {
    view: Entity<RecycleBin>,
    /// Tab that owns the page.
    pub(super) owner: super::pages::Owner,
    /// "Open folders in Arke" showed it after ending File Explorer's launcher (#285), with the
    /// mark's place in order: a File Explorer window on the Recycle Bin that comes anyway shows
    /// here once (`Workspace::merge_early`). Goes with the page.
    pub(super) early: Option<u64>,
    _events: Subscription,
}

impl Workspace {
    /// Whether the active tab is showing the Recycle Bin.
    pub(super) fn recycle_open(&self) -> bool {
        self.pages
            .recycle
            .as_ref()
            .is_some_and(|p| self.shows(&p.owner))
    }

    /// Switches to the tab that already has it open, otherwise opens it in a new or the current tab.
    pub(super) fn open_recycle(
        &mut self,
        new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = self.pages.recycle.as_ref().map(|p| p.owner.clone());
        if self.go_to_page(existing.as_ref(), window, cx) {
            return;
        }
        // A pinned tab keeps what it shows: the bin gets a tab of its own, as Home and a folder do
        // (#1558).
        let new_tab = self.needs_own_tab(new_tab, cx);
        if new_tab {
            self.open_page_tab(window, cx);
        } else {
            self.clear_pages_here();
        }
        self.show_recycle(new_tab, window, cx);
        let view = self.active_view().clone();
        if view.update(cx, |e, _| {
            e.enter_page(arke_core::NavPage::RecycleBin, new_tab)
        }) {
            self.note_navigation(view.entity_id(), cx);
        }
    }

    /// "Empty Recycle Bin" or "Restore all" from the sidebar row's menu (#679): asks as the page's
    /// own buttons do, once the whole bin is listed. The page asks when it is the one shown;
    /// otherwise the question comes over what is, which stays (#1057).
    pub(super) fn ask_recycle_whole(
        &mut self,
        job: crate::recycle_bin::Job,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(page) = self.pages.recycle.as_ref().filter(|p| self.shows(&p.owner)) {
            page.view.update(cx, |bin, cx| bin.ask_whole(job, cx));
            return;
        }
        // One at a time: the bin is being listed for it, or emptied.
        if self.pages.recycle_ask.is_some() {
            return;
        }
        let shell = Arc::clone(&self.services.shell);
        let back = self
            .page_focus(cx)
            .unwrap_or_else(|| gpui::Focusable::focus_handle(self.active_view().read(cx), cx));
        let view = cx.new(|cx| RecycleBin::ask_only(shell, job, back, window, cx));
        let events = cx.subscribe_in(&view, window, Self::on_recycle_event);
        self.pages.recycle_ask = Some((view, events));
        cx.notify();
    }

    /// The question asked without the Recycle Bin page, if one is open.
    pub(super) fn render_recycle_ask(&self) -> Option<AnyElement> {
        let (view, _) = self.pages.recycle_ask.as_ref()?;
        Some(view.clone().into_any_element())
    }

    /// Shows the Recycle Bin page over the active tab (`new_tab`: the tab was opened for it).
    /// The history is the caller's: this only draws the page.
    pub(super) fn show_recycle(
        &mut self,
        new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shell = Arc::clone(&self.services.shell);
        let fs = Arc::clone(&self.services.fs);
        let view = cx.new(|cx| RecycleBin::new(shell, Some(fs), window, cx));
        // The tab's list, which hears the drops of what is dragged out of the page (#739).
        let runner = self.active_view().downgrade();
        view.update(cx, |page, _| page.set_runner(runner));
        let events = cx.subscribe_in(&view, window, Self::on_recycle_event);
        self.pages.recycle = Some(RecyclePage {
            view,
            owner: self.owner_here(new_tab, cx),
            early: None,
            _events: events,
        });
        cx.notify();
    }

    pub(super) fn recycle_focus(&self, cx: &App) -> Option<gpui::FocusHandle> {
        use gpui::Focusable as _;
        self.pages.recycle.as_ref().map(|p| p.view.focus_handle(cx))
    }

    /// The list that draws the menu of the page's items.
    pub(super) fn recycle_menu_list(&self, cx: &App) -> Option<Entity<Explorer>> {
        self.pages.recycle.as_ref()?.view.read(cx).menu_list()
    }

    /// Whether the keyboard is in the command bar of the page the active tab shows (#1042).
    pub(super) fn recycle_bar_held(&self, window: &Window, cx: &App) -> bool {
        let page = self.pages.recycle.as_ref();
        page.is_some_and(|p| self.shows(&p.owner) && p.view.read(cx).bar_held(window))
    }

    /// Puts the keyboard in that command bar; whether the active tab shows the page.
    pub(super) fn focus_recycle_bar(&self, window: &mut Window, cx: &mut App) -> bool {
        let shown = self.pages.recycle.as_ref().filter(|p| self.shows(&p.owner));
        let Some(page) = shown else {
            return false;
        };
        page.view.update(cx, |bin, cx| bin.focus_bar(window, cx));
        true
    }

    /// Whether the page has notices of its own up.
    pub(super) fn recycle_has_toasts(&self, cx: &App) -> bool {
        let page = self.pages.recycle.as_ref();
        page.is_some_and(|p| p.view.read(cx).has_toasts(cx))
    }

    pub(super) fn close_recycle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = self.pages.recycle.take() {
            self.dismiss_page(&page.owner, window, cx);
        }
    }

    fn on_recycle_event(
        &mut self,
        _: &Entity<RecycleBin>,
        event: &RecycleEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            RecycleEvent::Close => self.close_recycle(window, cx),
            RecycleEvent::Changed => self.refresh_disk_space(cx),
            RecycleEvent::Asked(said) => {
                self.pages.recycle_ask = None;
                self.active_view().update(cx, |explorer, cx| {
                    match said {
                        Ok(Some(text)) => explorer.notice.text = Some(text.to_string()),
                        Ok(None) => {}
                        Err(why) => explorer.error = Some(why.to_string()),
                    }
                    cx.notify();
                });
                cx.notify();
            }
            RecycleEvent::OpenFolder(path) => {
                self.close_recycle(window, cx);
                let path = path.clone();
                self.active_view().update(cx, |explorer, cx| {
                    explorer.navigate(path, arke_core::NavKind::New, cx);
                });
            }
        }
    }

    /// Called before paint: closes the page once its tab is gone or has navigated elsewhere.
    pub(super) fn recycle_follow_navigation(&mut self, cx: &App) {
        let Some(page) = &self.pages.recycle else {
            return;
        };
        if !self.owner_alive(&page.owner, cx) {
            self.pages.recycle = None;
        }
    }

    /// Reloads on window activation; another program may have changed the bin. A listing still
    /// running goes on rather than starting over (#660).
    pub(super) fn recycle_refresh(&self, cx: &mut App) {
        if let Some(page) = &self.pages.recycle {
            page.view.update(cx, RecycleBin::refresh);
        }
    }

    /// Refresh (the button, F5, the menu) while the tab shows the page: lists the bin again, as the
    /// page's own F5 does, rather than the folder under it (#1881).
    pub(super) fn recycle_reload(&self, source: &Entity<crate::explorer::Explorer>, cx: &mut App) {
        let shown = self.pages.recycle.as_ref().filter(|p| {
            self.shows(&p.owner) && self.active_view().entity_id() == source.entity_id()
        });
        if let Some(page) = shown {
            page.view.update(cx, RecycleBin::reload);
        }
    }

    /// The Recycle Bin page as the search box's interface sees it, while the active tab shows
    /// it.
    pub(super) fn recycle_filter_page<'a>(
        &'a self,
        cx: &'a App,
    ) -> Option<&'a dyn crate::page_filter::FilterPage> {
        let page = self
            .pages
            .recycle
            .as_ref()
            .filter(|p| self.shows(&p.owner))?;
        Some(page.view.read(cx) as &dyn crate::page_filter::FilterPage)
    }

    #[cfg(test)]
    pub(crate) fn recycle_for_test(&self) -> Option<Entity<RecycleBin>> {
        self.pages.recycle.as_ref().map(|page| page.view.clone())
    }

    /// Settings changes repaint the workspace, so no notify is needed.
    pub(super) fn set_recycle_pinned(pinned: bool, cx: &mut App) {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.recycle_pinned = pinned, cx));
    }

    /// Recycle Bin page for the content area, or `None` when closed.
    pub(super) fn render_recycle_page(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let page = self
            .pages
            .recycle
            .as_ref()
            .filter(|p| self.shows(&p.owner))?;
        let pinned = SettingsStore::global(cx).read(cx).settings.recycle_pinned;
        // The search box, where a folder's is (#559).
        let search = page.view.read(cx).search_box();
        // Unpinned from the sidebar: offer to pin it back.
        let pin = || {
            crate::explorer::ghost_button(
                "recycle-pin",
                Icon::Pin,
                true,
                t!("sidebar.add_favorite"),
                |_: &ClickEvent, _: &mut Window, cx: &mut App| Self::set_recycle_pinned(true, cx),
            )
        };
        // Tabs in the title bar: no title row of the page's own (the window's has the tabs); the
        // search box is the paper's first row, where a folder tab's path box is.
        let in_title = Self::tabs_in_title(cx);
        let search_row = search.clone().filter(|_| in_title).map(|s| {
            crate::explorer::page_search_row(
                s.into_any_element(),
                (!pinned).then(|| pin().into_any_element()),
                cx,
            )
        });
        let top_bar = (!in_title).then(|| {
            let middle = Self::page_title_middle(
                t!("recycle.title").into_owned(),
                Icon::Trash,
                search.map(IntoElement::into_any_element),
                ["recycle-drag", "recycle-drag-end"],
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
                .when(!pinned, |d| d.child(pin()))
                .children(self.page_caption(window, cx))
        });
        Some(
            div()
                .id("recycle-page")
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .children(top_bar)
                .children(self.tab_strip_under_bar(window, cx))
                .child(
                    // Same paper surface as the file list.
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
                        .children(search_row)
                        .child(div().flex().flex_1().min_h_0().child(page.view.clone())),
                )
                .into_any_element(),
        )
    }
}
