// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The searches of a tab's panes, stored with the tab and given back to it (#1174). What a search
//! is made of, and how a pane takes it back, is in `explorer/kept_search.rs`.

use gpui::{App, Context};

use super::{Tab, Workspace};
use crate::explorer::Explorer;
use crate::settings::SessionSearch;

impl Tab {
    /// The panes a saved tab keeps (`Workspace::session_snapshot`).
    fn folder_panes<'a>(&'a self, cx: &'a App) -> impl Iterator<Item = &'a Explorer> {
        self.panes
            .iter()
            .map(move |pane| pane.view.read(cx))
            .filter(|explorer| explorer.kept_path().is_some())
    }

    /// What each saved pane is searched for, as `SessionTab::searches` keeps it: empty when none
    /// is.
    pub(super) fn searches(&self, cx: &App) -> Vec<Option<SessionSearch>> {
        let searches: Vec<Option<SessionSearch>> =
            self.folder_panes(cx).map(Explorer::stored_search).collect();
        if searches.iter().all(Option::is_none) {
            Vec::new()
        } else {
            searches
        }
    }

    /// Whether [`Self::searches`] would be `saved`, without building it: asked on every frame.
    pub(super) fn searches_match(&self, saved: &[Option<SessionSearch>], cx: &App) -> bool {
        let mut panes = 0;
        let mut any = false;
        for (n, explorer) in self.folder_panes(cx).enumerate() {
            let search = saved.get(n).and_then(Option::as_ref);
            if !explorer.search_matches(search) {
                return false;
            }
            any |= search.is_some();
            panes = n + 1;
        }
        saved.len() == if any { panes } else { 0 }
    }

    /// Gives the panes back what they were searched for. Nothing runs until a pane is shown
    /// ([`Workspace::run_kept_searches`]).
    pub(super) fn keep_searches(&self, saved: &[Option<SessionSearch>], cx: &mut App) {
        for (pane, search) in self.panes.iter().zip(saved) {
            if let Some(search) = search {
                pane.view
                    .update(cx, |e, cx| e.keep_search(search.clone(), cx));
            }
        }
    }
}

impl Workspace {
    /// The panes on screen run the searches they were given back, each once its folder is listed.
    /// One under a page (Home) waits until the page is left, and one in a tab behind the others
    /// until that tab is shown.
    pub(super) fn run_kept_searches(&self, cx: &mut Context<Self>) {
        for spot in self.drawn().spots() {
            let view = self.view_at(spot);
            if view.read(cx).kept_search_ready() && self.page_icon(view.entity_id()).is_none() {
                view.update(cx, Explorer::run_kept_search);
            }
        }
    }
}
