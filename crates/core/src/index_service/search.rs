// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Queries: narrowing from the previous query's matches, and visited items read from disk.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Weak};

use super::IndexService;
use crate::frecency::FrecencySnapshot;
use crate::index::{Delta, Index, IndexHit, Search, is_indexable, merge_hits};
use crate::index_query::{Clock, NameMatch, Query, Wanted};
use crate::rank::Stat;

/// The matches of a query kept to search within for the next one.
struct Narrow {
    /// Which index these belong to (invalid once the index is replaced).
    index: Weak<Index>,
    input: String,
    show_hidden: bool,
    /// The main index's matching ids.
    ids: Arc<Vec<u32>>,
    /// The delta's matching ids (local), which delta and how often its items had changed in
    /// place then ([`Delta::version`]), and how many items it had: the ones after those are
    /// searched as well, as they came since.
    fresh: Arc<Vec<u32>>,
    delta_version: (u64, u64),
    delta_len: usize,
}

impl Narrow {
    /// This narrow if `input` can be searched within it.
    fn for_input(&self, index: &Arc<Index>, show_hidden: bool, input: &str) -> Option<&Self> {
        (Weak::ptr_eq(&self.index, &Arc::downgrade(index))
            && self.show_hidden == show_hidden
            && refines(&self.input, input))
        .then_some(self)
    }

    /// What to search within `delta` for a query that narrows this one: the earlier matches and
    /// the items added since; `None` (all of it) when the delta is another, or items in it
    /// changed in place since (they may match now).
    fn within_delta(&self, delta: &Delta) -> Option<Vec<u32>> {
        if delta.version() != self.delta_version {
            return None;
        }
        let len = u32::try_from(delta.len()).ok()?;
        let since = u32::try_from(self.delta_len).ok()?;
        let mut ids = Vec::with_capacity(self.fresh.len() + len.saturating_sub(since) as usize);
        ids.extend_from_slice(&self.fresh);
        ids.extend(since..len);
        Some(ids)
    }
}

/// Matches kept for narrowing, one set per kind of search (#396): the last exact search's, and
/// the last fuzzy one's ([`NameMatch::Any`] or [`NameMatch::Similar`], exact names included).
/// An exact search can search within either (an exact match is a fuzzy match too), a fuzzy one
/// only within fuzzy matches. Kept apart, typing on narrows both kinds when nothing matches as
/// typed and each keystroke runs both.
#[derive(Default)]
pub(super) struct Narrows {
    exact: Option<Narrow>,
    fuzzy: Option<Narrow>,
}

/// Plain name query (no filters, folders, exclusions or other syntax): can search within the
/// previous results.
pub(super) fn can_narrow(input: &str) -> bool {
    !input.trim().is_empty()
        && !input.contains(['!', '^', '$', '\'', '\\', '/', ':', '*', '?', '|'])
}

/// Whether results can be kept for narrowing: every alphanumeric term has at least 3 chars
/// (CJK terms are always fuzzy).
///
/// Terms of 1-2 chars match as substrings, 3+ fuzzily; `re` (substring) -> `rep` (fuzzy) can
/// match things `re` didn't, so it can't narrow. With all terms fuzzy, typing more only
/// tightens. It also skips short queries with millions of matches, where storing is slower.
pub(super) fn can_store(input: &str) -> bool {
    can_narrow(input)
        && input
            .split_whitespace()
            .all(|w| !w.is_ascii() || w.len() >= 3)
}

/// `next` extends `prev`: anything matching `next` also matches `prev` (fuzzy is subsequence
/// matching, so more input only tightens).
pub(super) fn refines(prev: &str, next: &str) -> bool {
    let prev = prev.trim();
    !prev.is_empty() && next.trim_start().starts_with(prev)
}

impl IndexService {
    /// Runs a query (on a background thread), fuzzy with exact matches included
    /// ([`NameMatch::Any`]). `clock` is for date filters like `dm:today`.
    pub fn search(
        &self,
        input: &str,
        clock: Clock,
        limit: usize,
        show_hidden: bool,
    ) -> Vec<IndexHit> {
        self.search_until(
            input,
            clock,
            NameMatch::Any,
            limit,
            show_hidden,
            &AtomicBool::new(false),
        )
        .unwrap_or_default()
    }

    /// What a query of `input` can search within, from the matches kept of an earlier one it
    /// narrows: the main index's ids and the delta's. Of the exact and the fuzzy matches kept,
    /// the fewer.
    fn narrowed(
        &self,
        index: &Arc<Index>,
        delta: Option<&Delta>,
        names: NameMatch,
        show_hidden: bool,
        input: &str,
    ) -> (Option<Arc<Vec<u32>>>, Option<Vec<u32>>) {
        let narrows = self.shared.narrow.lock();
        let fuzzy = narrows
            .fuzzy
            .as_ref()
            .and_then(|n| n.for_input(index, show_hidden, input));
        let exact = narrows
            .exact
            .as_ref()
            .filter(|_| names == NameMatch::Exact)
            .and_then(|n| n.for_input(index, show_hidden, input));
        let narrow = match (exact, fuzzy) {
            (Some(e), Some(f)) if f.ids.len() < e.ids.len() => Some(f),
            (Some(e), _) => Some(e),
            (None, f) => f,
        };
        let within = narrow.map(|n| Arc::clone(&n.ids));
        let within_delta = narrow
            .zip(delta)
            .and_then(|(n, delta)| n.within_delta(delta));
        drop(narrows);
        (within, within_delta)
    }

    /// [`IndexService::search`] with the names matching and the hits picked as `wanted` says, that
    /// gives up once `cancel` is set (the user typed on and a newer query replaced this one):
    /// `None`, and the scan stops within one chunk.
    pub fn search_until(
        &self,
        input: &str,
        clock: Clock,
        wanted: impl Into<Wanted>,
        limit: usize,
        show_hidden: bool,
        cancel: &AtomicBool,
    ) -> Option<Vec<IndexHit>> {
        let Wanted { names, best } = wanted.into();
        // Merges wait for a quiet moment: not while someone is searching.
        *self.shared.last_query.lock() = Some(std::time::Instant::now());
        // The delta and the index it is over, taken together; before the first build ends,
        // what it has walked so far.
        let delta = self.shared.delta.read().clone();
        let index = delta.as_ref().map(|d| Arc::clone(d.main()));
        let Some(index) = index.or_else(|| self.shared.progress.partial.lock().clone()) else {
            return Some(Vec::new());
        };
        let query = Query {
            names,
            best,
            ..Query::parse(input, clock)
        };
        // The kept matches to search within, the main index's and the delta's.
        let (within, within_delta) = if can_narrow(input) {
            self.narrowed(&index, delta.as_deref(), names, show_hidden, input)
        } else {
            (None, None)
        };
        let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
        let collect = can_store(input);
        // Paths as the delta says (a folder moved since takes what is below it along).
        let result = index.search_with(
            &Search {
                query: &query,
                limit,
                show_hidden,
                threads,
                within: within.as_deref().map(Vec::as_slice),
                collect_matched: collect,
                cancel: Some(cancel),
            },
            delta.as_deref(),
        );
        if result.cancelled {
            return None;
        }
        // The delta by the same scan: its new items, and the main items changed since as they
        // are now (their main copies are taken out, so each is found once).
        let mut fresh = match delta.as_deref().filter(|d| !d.is_empty()) {
            Some(delta) => {
                let found = delta.search(&Search {
                    query: &query,
                    limit,
                    show_hidden,
                    threads,
                    within: within_delta.as_deref(),
                    collect_matched: collect,
                    cancel: Some(cancel),
                });
                if found.cancelled {
                    return None;
                }
                Some(found)
            }
            None => None,
        };
        if let Some(ids) = result.matched {
            let fresh_ids = fresh
                .as_mut()
                .and_then(|found| found.matched.take())
                .unwrap_or_default();
            // With no delta (a first build's partial index) nothing narrows the next one's.
            let (delta_version, delta_len) = delta
                .as_deref()
                .map_or(((0, 0), 0), |d| (d.version(), d.len()));
            let kept = Some(Narrow {
                index: Arc::downgrade(&index),
                input: input.trim().to_string(),
                show_hidden,
                ids: Arc::new(ids),
                fresh: Arc::new(fresh_ids),
                delta_version,
                delta_len,
            });
            let mut narrows = self.shared.narrow.lock();
            if names == NameMatch::Exact {
                narrows.exact = kept;
            } else {
                narrows.fuzzy = kept;
            }
        }
        Some(match fresh {
            Some(found) => merge_hits(result.hits, found.hits, limit),
            None => result.hits,
        })
    }

    /// How many items [`Self::search_until`] would find without a limit; `None` once `cancel` is
    /// set, and for a query with a folder condition, which isn't counted
    /// ([`crate::index::SearchResult::count`]).
    pub fn count_until(
        &self,
        input: &str,
        clock: Clock,
        names: NameMatch,
        show_hidden: bool,
        cancel: &AtomicBool,
    ) -> Option<usize> {
        let delta = self.shared.delta.read().clone();
        let index = delta.as_ref().map(|d| Arc::clone(d.main()));
        let Some(index) = index.or_else(|| self.shared.progress.partial.lock().clone()) else {
            return Some(0);
        };
        let query = Query {
            names,
            ..Query::parse(input, clock)
        };
        let search = Search {
            query: &query,
            limit: 1,
            show_hidden,
            threads: std::thread::available_parallelism().map_or(4, std::num::NonZero::get),
            within: None,
            collect_matched: false,
            cancel: Some(cancel),
        };
        let mut count = 0;
        let main = index.search_with(&search, delta.as_deref());
        let fresh = delta
            .as_deref()
            .filter(|d| !d.is_empty())
            .map(|delta| delta.search(&search));
        for result in std::iter::once(main).chain(fresh) {
            count += result.count.filter(|_| !result.cancelled)?;
        }
        Some(count)
    }

    /// Visited items matching `input` that this index covers, read from disk: the index's top hits
    /// may not include the copy the user opens (see [`crate::rank::frecent_hits`]). Background
    /// threads only.
    pub fn frecent_hits(
        &self,
        input: &str,
        clock: Clock,
        names: NameMatch,
        show_hidden: bool,
        snapshot: &FrecencySnapshot,
        max: usize,
    ) -> Vec<IndexHit> {
        let query = Query {
            names,
            ..Query::parse(input, clock)
        };
        let shared = &self.shared;
        let rules = shared.rules();
        crate::rank::frecent_hits(
            snapshot,
            &query,
            show_hidden,
            max,
            |path| is_indexable(&shared.opts.roots, path) && !rules.is_inside_excluded(path),
            |path| {
                shared.fs.stat(path).ok().map(|e| Stat {
                    is_dir: e.is_dir_like(),
                    size: e.size,
                    modified: e.modified,
                    hidden: e.is_hidden(),
                })
            },
        )
    }
}
