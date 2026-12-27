// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What other programs ask of this window: folders opened here, with the marks "Open folders in
//! Arke" leaves on them (#285), the integration API (`api.rs`), and searches from the command
//! line or the global hotkey.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::NavKind;
use gpui::{App, Context, Window};

use super::{Pane, Workspace};
use crate::explorer::{Explorer, Printers};
use crate::shell::WindowRef;

/// Orders the marks "Open folders in Arke" leaves on the tabs it opens early (#285), across windows:
/// a late File Explorer window uses the newest. A count, not a clock.
static EARLY_MARKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The next (newest) early-takeover mark.
fn next_early_mark() -> u64 {
    EARLY_MARKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

impl Workspace {
    /// A folder or the Recycle Bin another program asked Arke to show, in this window (#11). With
    /// one tab per folder, a tab already showing the folder is reused (repeated "Show in folder"
    /// from a browser's downloads shouldn't pile up tabs); otherwise a new tab opens at the end,
    /// as for any other way of opening a folder in a tab ([`Self::open_folder_tab`], #1891).
    /// `select` is selected there.
    pub(crate) fn open_external(
        &mut self,
        target: arke_core::takeover::Target,
        select: Vec<std::sync::Arc<str>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use arke_core::takeover::Target;
        match target {
            Target::Folder(path) => {
                let before = self.tabs.len();
                self.open_folder_tab(path.clone(), self.end_of_tabs(), true, window, cx);
                if self.tabs.len() == before {
                    // The tab showing it came forward.
                    self.active_view()
                        .update(cx, |e, cx| e.select_in_folder(&path, select, cx));
                } else {
                    self.active_view().update(cx, |e, _| {
                        e.select_on_arrival(select);
                        // Handed over where the request came in (#2142): once is enough.
                        e.printers = Printers::Stay;
                    });
                }
            }
            Target::RecycleBin => self.open_recycle(true, window, cx),
            Target::Home => self.open_home(true, window, cx),
        }
    }

    /// "Open folders in Arke" just showed `target` here after ending File Explorer's launcher
    /// (#285; [`Self::open_external`] or [`Self::show_taken_over`]): marks the side of the active
    /// tab showing it, or the Recycle Bin page. The mark lives with that tab: it goes when the tab
    /// closes or moves elsewhere, or the page closes, or a late window used it. Marked again, it
    /// becomes the newest.
    pub(crate) fn mark_early(&mut self, target: &arke_core::takeover::Target, cx: &App) {
        use arke_core::takeover::Target;
        let mark = next_early_mark();
        match target {
            Target::Folder(path) => {
                let active = self.active;
                let Some(tab) = self.tabs.get_mut(active) else {
                    return;
                };
                let Some(pane) = tab.panes.get_mut(tab.active_pane) else {
                    return;
                };
                if pane
                    .view
                    .read(cx)
                    .display_path()
                    .is_some_and(|p| crate::explorer::same_folder(p, path))
                {
                    pane.early = Some((path.clone(), mark));
                }
            }
            Target::RecycleBin => {
                if let Some(page) = &mut self.pages.recycle {
                    page.early = Some(mark);
                }
            }
            Target::Home => {}
        }
    }

    /// The newest mark here ([`Self::mark_early`]) a File Explorer window on `target` would use,
    /// to compare windows: the newest of all of them wins (`merge_into_early_tab` in
    /// `open_request.rs`).
    pub(crate) fn early_mark(&self, target: &arke_core::takeover::Target, cx: &App) -> Option<u64> {
        use arke_core::takeover::Target;
        match target {
            Target::Folder(path) => self.early_pane(path, cx).map(|(_, _, mark)| mark),
            Target::RecycleBin => self
                .pages
                .recycle
                .as_ref()
                .filter(|page| self.tab_of(&page.owner).is_some())
                .and_then(|page| page.early),
            Target::Home => None,
        }
    }

    /// A File Explorer window on `target` came although "Open folders in Arke" ended its launcher
    /// (#285: the launcher had handed it over already), or some other program opened it then: if a
    /// tab marked by [`Self::mark_early`] still shows it, the newest such tab comes forward with
    /// `select` selected there, and nothing else opens. The mark is used up: one launch merges at
    /// most once. False when no tab here holds such a mark.
    pub(crate) fn merge_early(
        &mut self,
        target: &arke_core::takeover::Target,
        select: Vec<Arc<str>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use arke_core::takeover::Target;
        match target {
            Target::Folder(path) => {
                let Some((tab, pane, _)) = self.early_pane(path, cx) else {
                    return false;
                };
                self.tabs[tab].panes[pane].early = None;
                self.activate_pane(tab, pane, window, cx);
                // No selection read from the window: what the tab has selected stays.
                if !select.is_empty() {
                    self.active_view()
                        .update(cx, |e, cx| e.select_in_folder(path, select, cx));
                }
                true
            }
            Target::RecycleBin => {
                if self.early_mark(target, cx).is_none() {
                    return false;
                }
                let Some(page) = self.pages.recycle.as_mut() else {
                    return false;
                };
                page.early = None;
                let owner = page.owner.clone();
                self.go_to_page(Some(&owner), window, cx)
            }
            Target::Home => false,
        }
    }

    /// The tab side with the newest [`Self::mark_early`] mark for `path` that still shows it with
    /// no page over it, and that mark.
    fn early_pane(&self, path: &Path, cx: &App) -> Option<(usize, usize, u64)> {
        let mark = |pane: &Pane| {
            let (early, mark) = pane.early.as_ref()?;
            let shows = crate::explorer::same_folder(early, path)
                && self.page_title(pane.view.entity_id()).is_none()
                && pane
                    .view
                    .read(cx)
                    .display_path()
                    .is_some_and(|p| crate::explorer::same_folder(p, path));
            shows.then_some(*mark)
        };
        let mut newest: Option<(usize, usize, u64)> = None;
        for (t, tab) in self.tabs.iter().enumerate() {
            for (p, pane) in tab.panes.iter().enumerate() {
                if let Some(m) = mark(pane)
                    && newest.is_none_or(|(_, _, n)| m > n)
                {
                    newest = Some((t, p, m));
                }
            }
        }
        newest
    }

    /// Keeps the integration API's picture of this window fresh (`api.rs`). Runs every frame; only
    /// what each pane shows is compared, and selections are listed again only when it changed.
    pub(super) fn publish_api_state(&self, window: &Window, cx: &App) {
        let hwnd = Explorer::owner_from(window).map_or(0, WindowRef::raw);
        crate::api::publish(
            window.window_handle().window_id().as_u64(),
            hwnd,
            self.active,
            &self.api_tabs(cx),
        );
    }

    /// Tests: the integration API's picture of this window.
    #[cfg(test)]
    pub(crate) fn api_state_for_test(&self, cx: &App) -> crate::api::WindowState {
        crate::api::window_state(0, self.active, &self.api_tabs(cx))
    }

    /// Tests: publishes this window's state as window `id` with HWND `hwnd`; whether it was
    /// built again (see [`crate::api::publish`]).
    #[cfg(test)]
    pub(crate) fn api_publish_for_test(&self, id: u64, hwnd: isize, cx: &App) -> bool {
        crate::api::publish(id, hwnd, self.active, &self.api_tabs(cx))
    }

    /// What the integration API reads from each tab and pane.
    fn api_tabs<'a>(&'a self, cx: &'a App) -> Vec<crate::api::TabInput<'a>> {
        use crate::api::{Page, PaneInput, TabInput};
        use crate::assets::Icon;
        let beside = self.beside_tab();
        self.tabs
            .iter()
            .enumerate()
            .map(|(ix, tab)| TabInput {
                active_pane: tab.active_pane,
                beside: beside == Some(ix),
                panes: tab
                    .panes
                    .iter()
                    .map(|pane| {
                        let explorer = pane.view.read(cx);
                        PaneInput {
                            explorer,
                            // Every frame, every pane: which page, not its translated name.
                            page: self
                                .page_icon(pane.view.entity_id())
                                .map(|icon| match icon {
                                    Icon::KfHome => Page::Home,
                                    Icon::Trash => Page::RecycleBin,
                                    _ => Page::Other,
                                }),
                            rename: explorer
                                .renaming
                                .as_ref()
                                .map(|r| (r.input.read(cx), r.hidden_ext.as_str())),
                        }
                    })
                    .collect(),
            })
            .collect()
    }

    /// The integration API's `open` (`api.rs`): `path` in the active pane, or in a new tab, with
    /// the items named in `select` selected once it is listed.
    pub(crate) fn api_open(
        &mut self,
        path: PathBuf,
        new_tab: bool,
        select: Vec<Arc<str>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if new_tab || self.active_pinned_elsewhere(&path, cx) {
            let at = self.end_of_tabs();
            // A new tab, or with a pinned one in front (which keeps its folder) one beside it:
            // the tab already on the folder comes forward instead with one tab per folder.
            self.open_folder_tab(path.clone(), at, true, window, cx);
            if !select.is_empty() {
                self.active_view()
                    .update(cx, |e, cx| e.select_in_folder(&path, select, cx));
            }
            cx.notify();
            return;
        }
        // A page over the tab gives way, as when a folder is picked in the sidebar.
        self.drop_shown_page();
        let view = self.active_view().clone();
        let here = view
            .read(cx)
            .display_path()
            .is_some_and(|p| crate::explorer::same_folder(p, &path));
        if here {
            if !select.is_empty() {
                view.update(cx, |e, cx| e.select_in_folder(&path, select, cx));
            }
        } else {
            view.update(cx, |e, cx| {
                e.navigate_selecting_all(path, NavKind::New, select, cx);
            });
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// The integration API's `run` (`api.rs`): `command` in the active pane, dispatched as the
    /// command palette does, without counting as a recently run command.
    pub(crate) fn api_run(
        &mut self,
        command: &crate::commands::Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_active(window, cx);
        let action = command.action();
        window.defer(cx, move |window, cx| window.dispatch_action(action, cx));
    }

    /// The integration API's `rename_text` (`api.rs`): what the active pane's rename box holds,
    /// if it is still open.
    pub(crate) fn api_rename_text(&self, text: String, caret: usize, cx: &mut App) {
        self.active_view()
            .update(cx, |e, cx| e.set_rename_text(text, caret, cx));
    }

    /// `arke.exe --search <text>`: the active pane searches the whole computer for `text`.
    pub(crate) fn search_computer(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.search_asked();
        self.drop_shown_page();
        let view = self.active_view().clone();
        view.update(cx, |e, cx| e.search_computer(text, window, cx));
        cx.notify();
    }

    /// The global hotkey (#293): the active pane's search box, set to "Search this PC", with the
    /// text it has.
    pub(crate) fn focus_computer_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_asked();
        self.drop_shown_page();
        let view = self.active_view().clone();
        view.update(cx, |e, cx| {
            e.focus_computer_search(&crate::explorer::FocusComputerSearch, window, cx);
        });
        cx.notify();
    }

    /// A window opened for a search is one opened for what was asked, like a folder: "New windows
    /// open to" no longer applies, so Home doesn't open over the search and take the cursor from
    /// its box once the window is up (#708). Pinned and last tabs still come back around it.
    fn search_asked(&mut self) {
        if self.startup == super::Startup::Default {
            self.startup = super::Startup::AroundAsked;
        }
    }
}
