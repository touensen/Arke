//! Queries: narrowing from the previous query's matches, and visited items read from disk.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Weak};

use super::IndexService;
use crate::frecency::FrecencySnapshot;
use crate::index::{Index, IndexHit, Search, is_indexable};
use crate::index_query::{Clock, NameMatch, Query};
use crate::rank::Stat;

struct Narrow {
    /// Which index these belong to (invalid once the index is replaced).
    index: Weak<Index>,
    input: String,
    show_hidden: bool,
    ids: Arc<Vec<u32>>,
}

impl Narrow {
    /// The ids if `input` can be searched within them.
    fn for_input(
        &self,
        index: &Arc<Index>,
        show_hidden: bool,
        input: &str,
    ) -> Option<&Arc<Vec<u32>>> {
        (Weak::ptr_eq(&self.index, &Arc::downgrade(index))
            && self.show_hidden == show_hidden
            && refines(&self.input, input))
        .then_some(&self.ids)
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

    /// [`IndexService::search`] with the name matching `names`, that gives up once `cancel` is set
    /// (the user typed on and a newer query replaced this one): `None`, and the scan stops within
    /// one chunk.
    pub fn search_until(
        &self,
        input: &str,
        clock: Clock,
        names: NameMatch,
        limit: usize,
        show_hidden: bool,
        cancel: &AtomicBool,
    ) -> Option<Vec<IndexHit>> {
        // Before the first build ends: what it has walked so far.
        let index = self.shared.index.read().clone();
        let Some(index) = index.or_else(|| self.shared.progress.partial.lock().clone()) else {
            return Some(Vec::new());
        };
        let query = Query {
            names,
            ..Query::parse(input, clock)
        };
        let narrowable = can_narrow(input);
        let within = if narrowable {
            let narrows = self.shared.narrow.lock();
            let fuzzy = narrows
                .fuzzy
                .as_ref()
                .and_then(|n| n.for_input(&index, show_hidden, input));
            let exact = narrows
                .exact
                .as_ref()
                .filter(|_| names == NameMatch::Exact)
                .and_then(|n| n.for_input(&index, show_hidden, input));
            // The fewer to look through, the better.
            let within = match (exact, fuzzy) {
                (Some(e), Some(f)) if f.len() < e.len() => Some(Arc::clone(f)),
                (Some(e), _) => Some(Arc::clone(e)),
                (None, f) => f.map(Arc::clone),
            };
            drop(narrows);
            within
        } else {
            None
        };
        let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
        let result = index.search(&Search {
            query: &query,
            limit,
            show_hidden,
            threads,
            within: within.as_deref().map(Vec::as_slice),
            collect_matched: can_store(input),
            cancel: Some(cancel),
        });
        if result.cancelled {
            return None;
        }
        if let Some(ids) = result.matched {
            let kept = Some(Narrow {
                index: Arc::downgrade(&index),
                input: input.trim().to_string(),
                show_hidden,
                ids: Arc::new(ids),
            });
            let mut narrows = self.shared.narrow.lock();
            if names == NameMatch::Exact {
                narrows.exact = kept;
            } else {
                narrows.fuzzy = kept;
            }
        }
        Some(
            self.shared
                .overlay
                .lock()
                .apply(result.hits, &query, limit, show_hidden),
        )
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
