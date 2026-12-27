// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A pane's search, kept with its tab (#1174): what the box holds, its scope and the folder
//! "Search in this folder" searched. The session, a saved workspace and a closed tab store it;
//! what it found is never stored.
//!
//! A pane given a search back only holds it ([`Explorer::keep_search`]), so a tab in the
//! background starts nothing. The window runs it once the pane is on screen with its folder listed
//! (`workspace/kept_search.rs`).

use std::path::Path;

use arke_core::{NavKind, index_query as iq};
use gpui::Context;

use super::Explorer;
use super::scope::Scope;
use crate::settings::SessionSearch;

/// The conditions of a search, borrowed: the window compares them with the saved ones on every
/// frame.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Conditions<'a> {
    text: &'a str,
    scope: Scope,
    within: Option<&'a Path>,
}

impl<'a> From<&'a SessionSearch> for Conditions<'a> {
    fn from(search: &'a SessionSearch) -> Self {
        Self {
            text: &search.text,
            scope: search.scope,
            within: search.within.as_deref(),
        }
    }
}

impl From<Conditions<'_>> for SessionSearch {
    fn from(search: Conditions<'_>) -> Self {
        Self {
            text: search.text.to_owned(),
            scope: search.scope,
            within: search.within.map(Path::to_path_buf),
        }
    }
}

impl Explorer {
    /// What this pane is searched for: the search it was given back while that waits, else what
    /// the box holds. A scope chosen with nothing typed is no search yet, and what narrows the
    /// shelf's list isn't one.
    fn conditions(&self) -> Option<Conditions<'_>> {
        if let Some(kept) = &self.search.kept {
            return Some(kept.into());
        }
        let text = self.query.trim();
        if text.is_empty() || self.shows_shelf() {
            return None;
        }
        let scope = self.scope();
        Some(Conditions {
            text,
            scope,
            within: self
                .search
                .within
                .as_deref()
                .filter(|_| scope == Scope::Subfolders),
        })
    }

    /// This pane's search as it is stored.
    pub(crate) fn stored_search(&self) -> Option<SessionSearch> {
        self.conditions().map(SessionSearch::from)
    }

    /// Whether [`Self::stored_search`] would be `saved`, without building it.
    pub(crate) fn search_matches(&self, saved: Option<&SessionSearch>) -> bool {
        self.conditions() == saved.map(Conditions::from)
    }

    /// Gives this pane a stored search back. It waits until the pane is shown
    /// ([`Self::run_kept_search`]).
    pub(crate) fn keep_search(&mut self, search: SessionSearch, cx: &mut Context<Self>) {
        self.search.kept = Some(search);
        cx.notify();
    }

    /// A search given back can run: its folder is listed. One across the PC doesn't need the
    /// folder, which may be on a drive that takes long to answer.
    pub(crate) fn kept_search_ready(&self) -> bool {
        let Some(kept) = &self.search.kept else {
            return false;
        };
        let listed = self.model.is_some()
            && self
                .pending
                .as_ref()
                .is_none_or(|p| p.kind == NavKind::Refresh);
        listed || kept.scope == Scope::Computer
    }

    /// Runs the search given back, as if it had been typed, but the keyboard stays where it is.
    pub(crate) fn run_kept_search(&mut self, cx: &mut Context<Self>) {
        let Some(kept) = self.search.kept.take() else {
            return;
        };
        let (terms, rest) = iq::take_conditions(&kept.text, false);
        self.query = iq::join_conditions(&terms, &rest);
        self.filter_terms = terms;
        self.filter_input
            .update(cx, |input, cx| input.set_text(rest, cx));
        self.search.within = kept.within;
        self.set_scope(kept.scope, cx);
        if kept.scope == Scope::Here {
            // The folder's own filter: no scope to change to starts it.
            self.on_query_changed(cx);
        }
        cx.notify();
    }
}
