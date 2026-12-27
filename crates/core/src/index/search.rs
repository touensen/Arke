// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Queries: the first pass over the distinct names, the scan over the items on the scan threads,
//! and ranking and highlighting the winners.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use nucleo::pattern::{CaseMatching, Normalization, Pattern};
use nucleo::{Matcher, Utf32Str};

use super::storage::{NAME_CHUNK, PoolEntry, name_entry, node_entry, pool_entry};
use super::{
    Delta, FLAG_DIR, FLAG_HIDDEN, Index, IndexHit, NO_PARENT, is_cloud_file, to_system_time,
};
use crate::index_query::{BestBy, NameMatch, Query, exact_text, fuzzy_text};

/// Items taken per chunk when querying.
const CHUNK: usize = 16 * 1024;

/// Terms of at most this many chars are matched as substrings ([`fuzzy_text`]), the cheapest
/// match there is: for a query of only such terms the first pass may not pay
/// ([`Index::first_pass_pays`]).
const SHORT_TERM: usize = 2;
/// Distinct names the char mask is tried on to tell how broad a query of short terms is, spread
/// over the whole pool ([`Index::mask_share`]).
pub(super) const SAMPLE_NAMES: usize = 4096;
/// The share of sampled names (out of [`BROAD_OF`]) the char mask lets through from which a query
/// of short terms is matched item by item ([`Index::first_pass_pays`]).
const BROAD_SHARE: usize = 8;
const BROAD_OF: usize = 16;

/// One query.
pub struct Search<'a> {
    /// Parsed query.
    pub query: &'a Query,
    /// Maximum number of hits returned (best scores first).
    pub limit: usize,
    /// Include hidden items.
    pub show_hidden: bool,
    /// Maximum scanning threads (at least one is used).
    pub threads: usize,
    /// Search only these items (the previous matches, see [`SearchResult::matched`]).
    pub within: Option<&'a [u32]>,
    /// Return every match (for narrowing the next query).
    pub collect_matched: bool,
    /// Set by the caller to give up (a newer query replaced this one); checked between chunks.
    pub cancel: Option<&'a AtomicBool>,
}

/// Output of [`Index::search`].
pub struct SearchResult {
    /// Best hits, highest score first, at most `limit`.
    pub hits: Vec<IndexHit>,
    /// All matching ids, ascending; only with `collect_matched`.
    pub matched: Option<Vec<u32>>,
    /// How many items match, also past `limit`. `None` with a folder condition, which only the
    /// best candidates are held to.
    pub count: Option<usize>,
    /// Stopped early through [`Search::cancel`]: `hits` and `matched` are incomplete.
    pub cancelled: bool,
}

/// Threads that scan the index for queries, started on the first query and kept: starting a
/// thread per core for every keystroke cost more than scanning millions of names.
fn scan_pool() -> Option<&'static rayon_core::ThreadPool> {
    static POOL: std::sync::OnceLock<Option<rayon_core::ThreadPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
        rayon_core::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("index-scan-{i}"))
            .build()
            .inspect_err(|err| log::warn!("no search thread pool, scanning on one thread: {err}"))
            .ok()
    })
    .as_ref()
}

thread_local! {
    /// Scan scratch kept per pool thread (the matcher allocates on creation).
    static WORK: std::cell::RefCell<Option<Work>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// Tests and benchmarks force the first pass on (`Some(true)`) or off instead of letting
    /// [`Index::first_pass_pays`] decide; set on the thread that calls [`Index::search`].
    pub(super) static FORCE_FIRST_PASS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

impl Index {
    /// Convenience query (no narrowing).
    pub fn find(
        &self,
        query: &Query,
        limit: usize,
        show_hidden: bool,
        threads: usize,
    ) -> Vec<IndexHit> {
        self.search(&Search {
            query,
            limit,
            show_hidden,
            threads,
            within: None,
            collect_matched: false,
            cancel: None,
        })
        .hits
    }

    /// Query: apply filters, fuzzy-match names, return the top `limit` by score. With `\` in the
    /// name, the last segment matches the name and the rest the containing folder. Filters only,
    /// no name: newest first.
    pub fn search(&self, s: &Search) -> SearchResult {
        self.search_with(s, None)
    }

    /// [`Self::search`] with the paths as `delta` (this index's, or the one this is the items
    /// of) says they are now: a folder renamed or moved since takes what is below it along
    /// ([`Delta::path_of`]). Only the hits' paths and the folder part of a query are made so,
    /// never the scan.
    pub fn search_with(&self, s: &Search, delta: Option<&Delta>) -> SearchResult {
        let empty = SearchResult {
            hits: Vec::new(),
            matched: None,
            count: Some(0),
            cancelled: false,
        };
        let query = s.query;
        if query.is_empty() || self.nodes.is_empty() {
            return empty;
        }
        let (dir_part, name_part) = split_query(query.text.trim());
        if name_part.is_empty() && (!query.has_filters() || query.names == NameMatch::Similar) {
            return empty;
        }
        let pattern = (!name_part.is_empty()).then(|| name_pattern(name_part, query.names));
        let exact = ExactMatch::of(dir_part, name_part, query.names);
        // With a folder condition, keep more candidates and filter by path afterwards.
        let keep = if dir_part.is_some() {
            s.limit * 20
        } else {
            s.limit
        };
        let total = s.within.map_or(self.nodes.len(), <[u32]>::len);
        let threads = s.threads.max(1).min(total.div_ceil(CHUNK).max(1));
        let matching = Matching {
            pattern: pattern.as_ref(),
            // Exact names are left out while scanning, so they don't take the places of similar
            // ones; with a folder part that waits for the folder's path (`finish`).
            exclude: exact.as_ref().filter(|e| e.dir.is_none()).map(|e| &e.name),
            needle: (!name_part.is_empty()).then(|| Needle::new(name_part)),
            keep,
            names: None,
        };
        let cancelled = || s.cancel.is_some_and(|c| c.load(Ordering::Relaxed));
        // First pass over the distinct names; not when narrowing (`within` holds far fewer), nor
        // for a query so broad that it doesn't pay.
        let first = match (matching.pattern, s.within) {
            (Some(_), None) if self.first_pass_pays(name_part, matching.needle) => {
                match self.match_names(&matching, s.threads.max(1), &cancelled) {
                    Some(first) => Some(first),
                    None => {
                        return SearchResult {
                            cancelled: true,
                            ..empty
                        };
                    }
                }
            }
            _ => None,
        };
        let matching = Matching {
            names: first.as_ref(),
            ..matching
        };
        let results = self.scan_nodes(s, &matching, total, threads, &cancelled);
        if cancelled() {
            return SearchResult {
                cancelled: true,
                ..empty
            };
        }
        let mut candidates = Vec::new();
        let mut matched = s.collect_matched.then(Vec::new);
        let mut count = 0;
        for chunk in results {
            count += chunk.count;
            candidates.extend(chunk.top);
            if let Some(m) = matched.as_mut() {
                m.extend(chunk.ids);
            }
        }
        if let Some(m) = matched.as_mut() {
            // Threads finish chunks in any order; sort back to ascending.
            m.sort_unstable();
        }
        candidates.sort_unstable_by(|a, b| b.cmp(a));
        let hits = self.finish(
            candidates,
            pattern.as_ref(),
            dir_part.map(|d| (d, query.names)),
            exact.as_ref().filter(|e| e.dir.is_some()),
            s.limit,
            delta.filter(|d| d.has_moves()),
        );
        SearchResult {
            hits,
            matched,
            count: dir_part.is_none().then_some(count),
            cancelled: false,
        }
    }

    /// The pass over the nodes (`total` ids, or positions in `within`), split over `threads`:
    /// each thread's best ranks, and its matched ids when collected.
    fn scan_nodes(
        &self,
        s: &Search,
        m: &Matching,
        total: usize,
        threads: usize,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Vec<Chunk> {
        // Small chunks: faster (performance) cores naturally do more, nobody waits on the slowest
        // thread.
        let next = AtomicUsize::new(0);
        let worker = || {
            WORK.with_borrow_mut(|slot| {
                let work = slot.get_or_insert_with(Work::new);
                work.top.clear();
                let mut out = Chunk::default();
                loop {
                    let start = next.fetch_add(CHUNK, Ordering::Relaxed);
                    if start >= total || cancelled() {
                        break;
                    }
                    let range = start..(start + CHUNK).min(total);
                    self.scan(s, range, m, work, &mut out);
                }
                out.top = work.top.drain().map(|Reverse(x)| x).collect();
                out
            })
        };
        let results: parking_lot::Mutex<Vec<Chunk>> = parking_lot::Mutex::new(Vec::new());
        match scan_pool() {
            Some(pool) => pool.scope(|scope| {
                for _ in 0..threads {
                    scope.spawn(|_| {
                        let chunk = worker();
                        results.lock().push(chunk);
                    });
                }
            }),
            None => results.lock().push(worker()),
        }
        results.into_inner()
    }

    /// Scans one chunk: `range` is a span of ids (positions in `within` when set). With the first
    /// pass done ([`Matching::names`]) a node's name is only looked up there.
    fn scan(
        &self,
        s: &Search,
        range: std::ops::Range<usize>,
        m: &Matching,
        work: &mut Work,
        out: &mut Chunk,
    ) {
        let query = s.query;
        // Each column (owned or mapped) resolved to a plain slice once per chunk, not per item.
        let (nodes, mtimes, sizes) = (&*self.nodes, &*self.mtimes, self.sizes());
        let names: &str = &self.names;
        // Items taken out since the build are skipped here, so they don't take the places of
        // others among the results; one bit test each, and none when nothing was taken out.
        let gone = self.any_gone();
        for k in range {
            let id = match s.within {
                Some(within) => within[k],
                None => match u32::try_from(k) {
                    Ok(id) => id,
                    Err(_) => break,
                },
            };
            let Some(node) = nodes.get(id as usize) else {
                continue;
            };
            if gone && self.is_gone(id) {
                continue;
            }
            if !s.show_hidden && node.flags() & FLAG_HIDDEN != 0 {
                continue;
            }
            let mtime = mtimes[id as usize];
            let is_dir = node.flags() & FLAG_DIR != 0;
            let accepts = |name: &str| {
                !query.has_filters()
                    || query.accepts(name, is_dir, sizes.get(id as usize), i64::from(mtime))
            };
            let (score, len, excluded) = if let Some(first) = m.names {
                let Some(hit) = first.get(node.name) else {
                    continue;
                };
                if query.has_filters() && !accepts(name_entry(names, node.name).unwrap_or("")) {
                    continue;
                }
                (hit.score, hit.len, hit.excluded)
            } else {
                let Some(entry) = node_entry(names, node.name) else {
                    continue;
                };
                // Char mask: a name (and its spellings) missing a letter the query needs can't
                // match.
                if m.needle.is_some_and(|needle| {
                    !needle.may_match(entry.mask) && !entry.spelled.may_match(Some(needle))
                }) || !accepts(entry.name)
                {
                    continue;
                }
                let score = match m.pattern {
                    Some(pattern) => {
                        let Some(score) = entry_score(m.needle, pattern, &entry, work) else {
                            continue;
                        };
                        score
                    }
                    // Filters only: newest first.
                    None => mtime,
                };
                let excluded = m
                    .exclude
                    .is_some_and(|exact| entry_score(m.needle, exact, &entry, work).is_some());
                // Names are at most NAME_MAX bytes, so this fits.
                (score, entry.name.len() as u16, excluded)
            };
            // Before leaving exact names out: narrowing needs every fuzzy match.
            if s.collect_matched {
                out.ids.push(id);
            }
            if excluded {
                continue;
            }
            out.count += 1;
            // Listed by date or size: that is what the places go by, not how well the name matches.
            let score = match query.best {
                BestBy::Match => score,
                best => best.place(mtime, sizes.get(id as usize)).unwrap_or(score),
            };
            let rank = Rank::new(score, len, id);
            // Heap full and worse than the last: leave the heap alone (most matches stop here).
            if work.top.len() >= m.keep {
                match work.top.peek() {
                    Some(Reverse(last)) if rank > *last => {
                        work.top.pop();
                    }
                    _ => continue,
                }
            }
            work.top.push(Reverse(rank));
        }
    }

    /// Whether a query's first pass over the distinct names pays off. It matches each name once
    /// instead of once per item, but then every item looks its name up again, and the matches are
    /// gathered on one thread. When most names match a query of short terms (`a`), the matching
    /// saved is cheap (a substring) and that extra work is not: matching item by item is faster.
    /// Only such a query costs anything here: [`SAMPLE_NAMES`] masks read, about 20 µs.
    pub(super) fn first_pass_pays(&self, name_part: &str, needle: Option<Needle>) -> bool {
        #[cfg(test)]
        if let Some(forced) = FORCE_FIRST_PASS.get() {
            return forced;
        }
        let short = name_part.split_whitespace().all(|term| {
            term.trim_start_matches(['!', '^', '\''])
                .trim_end_matches('$')
                .chars()
                .count()
                <= SHORT_TERM
        });
        let Some(needle) = needle.filter(|_| short) else {
            return true;
        };
        let (passed, sampled) = self.mask_share(needle);
        passed * BROAD_OF < sampled * BROAD_SHARE
    }

    /// Of a sample of the distinct names (a few from each piece of the pool, so not only the
    /// first folders walked), how many the char mask lets through for `needle`, and how many were
    /// looked at.
    pub(super) fn mask_share(&self, needle: Needle) -> (usize, usize) {
        let pool: &str = &self.names;
        let marks: &[u32] = &self.name_marks;
        let per_piece = (SAMPLE_NAMES / marks.len().max(1)).clamp(1, NAME_CHUNK);
        let (mut passed, mut sampled) = (0, 0);
        for (k, &from) in marks.iter().enumerate() {
            let end = marks.get(k + 1).map_or(pool.len(), |&at| at as usize);
            let mut at = from as usize;
            for _ in 0..per_piece {
                if at >= end {
                    break;
                }
                let Some(entry) = pool_entry(pool, at) else {
                    break;
                };
                sampled += 1;
                if needle.may_match(entry.mask) || entry.spelled.may_match(Some(needle)) {
                    passed += 1;
                }
                at = entry.next;
            }
        }
        (passed, sampled)
    }

    /// A query's first pass: matches every distinct name once, in pool order, split at the
    /// name marks over `threads` (identical names on many items are matched once, not once
    /// per item). `None` if cancelled. Only for a name pattern over the whole index.
    fn match_names(
        &self,
        m: &Matching,
        threads: usize,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Option<NameMatches> {
        let pattern = m.pattern?;
        let pool: &str = &self.names;
        let pool_len = pool.len();
        let marks: &[u32] = &self.name_marks;
        // A bit per 4-byte slot of the pool, set by the threads as they go (a word at a time).
        let bits: Vec<AtomicU64> = (0..(pool_len / 4 + 1).div_ceil(64))
            .map(|_| AtomicU64::new(0))
            .collect();
        let next = AtomicUsize::new(0);
        let found: parking_lot::Mutex<Vec<(usize, Vec<NameHit>)>> =
            parking_lot::Mutex::new(Vec::new());
        let worker = || {
            WORK.with_borrow_mut(|slot| {
                let work = slot.get_or_insert_with(Work::new);
                let mut mine = Vec::new();
                loop {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    if k >= marks.len() || cancelled() {
                        break;
                    }
                    let end = marks.get(k + 1).map_or(pool_len, |&at| at as usize);
                    let piece = Piece {
                        pool,
                        from: marks[k] as usize,
                        end,
                    };
                    mine.push((k, piece.matches(m, pattern, work, &bits)));
                }
                found.lock().extend(mine);
            });
        };
        match scan_pool() {
            Some(scan) => scan.scope(|scope| {
                for _ in 0..threads.clamp(1, marks.len().max(1)) {
                    scope.spawn(|_| worker());
                }
            }),
            None => worker(),
        }
        if cancelled() {
            return None;
        }
        let mut found = found.into_inner();
        found.sort_unstable_by_key(|(k, _)| *k);
        let bits = bits.into_iter().map(AtomicU64::into_inner).collect();
        Some(NameMatches::new(bits, found))
    }

    /// Path of item `id` of this index (of a delta's items, a local id) as `moved` says it is now
    /// (a delta with folders moved), else as built.
    fn path_now(&self, id: u32, moved: Option<&Delta>) -> PathBuf {
        match moved {
            Some(delta) if self.base.is_some() => delta.path_of(delta.global(id)),
            Some(delta) => delta.path_of(id),
            None => self.path_of(id),
        }
    }

    /// Path of folder `parent`, a node's parent, as [`Self::path_now`].
    fn parent_path_now(&self, parent: u32, moved: Option<&Delta>) -> PathBuf {
        match moved {
            // A node's parent is a global id in a delta's items, and a main id in the main index:
            // what the delta's paths go by either way.
            Some(delta) => delta.path_of(parent),
            None => self.parent_path(parent),
        }
    }

    /// Builds paths for the selected candidates, applies the folder condition (`dir`: the folder
    /// part and how it matches), leaves out `exact` matches, computes highlights. `moved`: the
    /// delta when folders moved since the build, whose paths count.
    fn finish(
        &self,
        candidates: Vec<Rank>,
        pattern: Option<&Pattern>,
        dir: Option<(&str, NameMatch)>,
        exact: Option<&ExactMatch>,
        limit: usize,
        moved: Option<&Delta>,
    ) -> Vec<IndexHit> {
        let dir_pattern = dir.map(|(d, names)| dir_pattern(d, names));
        let mut matcher = Matcher::new(nucleo::Config::DEFAULT.match_paths());
        let mut buf = Vec::new();
        let mut indices = Vec::new();
        let mut hits = Vec::new();
        // Check each folder once (candidates often cluster in one folder).
        let mut dir_ok: HashMap<u32, bool> = HashMap::new();
        let mut dir_exact: HashMap<u32, bool> = HashMap::new();
        for rank in candidates {
            let (score, id) = (rank.0, rank.id());
            if hits.len() >= limit {
                break;
            }
            let node = &self.nodes[id as usize];
            if let Some(dp) = &dir_pattern {
                let parent = node.parent();
                let ok = *dir_ok.entry(parent).or_insert_with(|| {
                    parent != NO_PARENT && {
                        let dir = self
                            .parent_path_now(parent, moved)
                            .to_string_lossy()
                            .into_owned();
                        dp.score(Utf32Str::new(&dir, &mut buf), &mut matcher)
                            .is_some()
                    }
                });
                if !ok {
                    continue;
                }
            }
            if let Some(exact) = exact {
                let parent = node.parent();
                let is_exact = exact.name_matches(self.name(node), &mut matcher, &mut buf)
                    && *dir_exact.entry(parent).or_insert_with(|| {
                        parent != NO_PARENT && {
                            let dir = self
                                .parent_path_now(parent, moved)
                                .to_string_lossy()
                                .into_owned();
                            exact.dir_matches(&dir, &mut matcher, &mut buf)
                        }
                    });
                if is_exact {
                    continue;
                }
            }
            let path = self.path_now(id, moved);
            let name = self.name(node);
            indices.clear();
            if let Some(pattern) = pattern {
                // A name that matched by its pinyin highlights the characters spelled.
                crate::pinyin::name_indices(pattern, name, &mut matcher, &mut buf, &mut indices);
            }
            hits.push(IndexHit {
                highlights: crate::filter::char_ranges_to_bytes(name, &mut indices),
                is_dir: node.flags() & FLAG_DIR != 0,
                size: self.size(id as usize),
                modified: to_system_time(self.mtimes[id as usize]),
                path,
                score,
                cloud: is_cloud_file(node.flags()),
                attrs: self.attrs[id as usize],
            });
        }
        hits
    }
}

/// Matching state shared by a query.
#[derive(Clone, Copy)]
struct Matching<'a> {
    pattern: Option<&'a Pattern>,
    /// Names that match this are left out ([`NameMatch::Similar`] without a folder part).
    exclude: Option<&'a Pattern>,
    needle: Option<Needle>,
    /// Results kept per thread.
    keep: usize,
    /// The first pass's result, when there was one ([`Index::match_names`]).
    names: Option<&'a NameMatches>,
}

/// How a distinct name matched in a query's first pass.
#[derive(Clone, Copy)]
struct NameHit {
    score: u32,
    /// Bytes in the name.
    len: u16,
    /// Left out as an exact match ([`Matching::exclude`]).
    excluded: bool,
}

/// `pattern`'s score on a pooled name or, when the name doesn't match, on its pinyin spellings
/// (lower, [`crate::pinyin::spelled_score`]). The char masks skip what can't match first: a
/// name without Han characters costs what it did before.
fn entry_score(
    needle: Option<Needle>,
    pattern: &Pattern,
    entry: &PoolEntry,
    work: &mut Work,
) -> Option<u32> {
    if needle.is_none_or(|n| n.may_match(entry.mask))
        && let Some(score) =
            pattern.score(Utf32Str::new(entry.name, &mut work.buf), &mut work.matcher)
    {
        return Some(score);
    }
    if !entry.spelled.may_match(needle) {
        return None;
    }
    crate::pinyin::best_spelled(
        pattern,
        entry.spelled.texts(),
        &mut work.matcher,
        &mut work.buf,
    )
}

/// One piece of the name pool for a query's first pass: entries from `from` up to `end`.
struct Piece<'a> {
    pool: &'a str,
    from: usize,
    end: usize,
}

impl Piece<'_> {
    /// The piece's matching names, in pool order, each with its bit set in `seen` (OR-ed in
    /// once per 64 slots: pieces next to each other can share a word).
    fn matches(
        &self,
        m: &Matching,
        pattern: &Pattern,
        work: &mut Work,
        seen: &[AtomicU64],
    ) -> Vec<NameHit> {
        let flush = |(index, set): (usize, u64)| {
            if set != 0
                && let Some(cell) = seen.get(index)
            {
                cell.fetch_or(set, Ordering::Relaxed);
            }
        };
        let mut out = Vec::new();
        // The word of `seen` being filled and its bits so far.
        let mut pending = (usize::MAX, 0u64);
        let mut at = self.from;
        while at < self.end {
            let Some(entry) = pool_entry(self.pool, at) else {
                break;
            };
            if let Some(score) = entry_score(m.needle, pattern, &entry, work) {
                let excluded = m
                    .exclude
                    .is_some_and(|exact| entry_score(m.needle, exact, &entry, work).is_some());
                let slot = at / 4;
                if slot / 64 != pending.0 {
                    flush(pending);
                    pending = (slot / 64, 0);
                }
                pending.1 |= 1 << (slot % 64);
                // Names are at most NAME_MAX bytes, so this fits.
                let len = entry.name.len() as u16;
                out.push(NameHit {
                    score,
                    len,
                    excluded,
                });
            }
            at = entry.next;
        }
        flush(pending);
        out
    }
}

/// The names that matched in a query's first pass, found by where their pool entry starts.
struct NameMatches {
    /// A bit per 4-byte slot of the pool, set where a matching name's entry starts.
    bits: Vec<u64>,
    /// Set bits before each word of `bits`.
    before: Vec<u32>,
    /// One per set bit, in pool order.
    hits: Vec<NameHit>,
}

impl NameMatches {
    /// From the first pass's bits and its pieces' hits (by piece number, so in pool order).
    fn new(bits: Vec<u64>, pieces: Vec<(usize, Vec<NameHit>)>) -> Self {
        let mut all = Vec::with_capacity(pieces.iter().map(|(_, h)| h.len()).sum());
        for (_, piece) in &pieces {
            all.extend_from_slice(piece);
        }
        let mut before = Vec::with_capacity(bits.len());
        let mut set = 0u32;
        for word in &bits {
            before.push(set);
            set += word.count_ones();
        }
        Self {
            bits,
            before,
            hits: all,
        }
    }

    /// How the name whose entry starts at byte `at` matched, if it did.
    fn get(&self, at: u32) -> Option<NameHit> {
        let slot = (at / 4) as usize;
        let word = *self.bits.get(slot / 64)?;
        let bit = 1u64 << (slot % 64);
        if word & bit == 0 {
            return None;
        }
        let k = self.before[slot / 64] as usize + (word & (bit - 1)).count_ones() as usize;
        self.hits.get(k).copied()
    }
}

/// Ranking: higher score first; ties prefer shorter names (more likely the one wanted), then
/// walk order (shallower folders). Independent of how threads split work, so results are stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Rank(u32, u16, u32);

impl Rank {
    const fn new(score: u32, name_len: u16, id: u32) -> Self {
        Self(score, u16::MAX - name_len, u32::MAX - id)
    }

    const fn id(self) -> u32 {
        u32::MAX - self.2
    }
}

/// Per-thread scratch.
struct Work {
    matcher: Matcher,
    buf: Vec<char>,
    top: BinaryHeap<Reverse<Rank>>,
}

/// Scratch spaces created so far (tests check they are reused across queries).
#[cfg(test)]
pub(super) static WORK_CREATED: AtomicUsize = AtomicUsize::new(0);

impl Work {
    fn new() -> Self {
        #[cfg(test)]
        WORK_CREATED.fetch_add(1, Ordering::Relaxed);
        Self {
            matcher: Matcher::new(nucleo::Config::DEFAULT.match_paths()),
            buf: Vec::new(),
            top: BinaryHeap::new(),
        }
    }
}

/// One thread's result: top (score, id) pairs and all matching ids.
#[derive(Default)]
struct Chunk {
    top: Vec<Rank>,
    ids: Vec<u32>,
    /// Items that matched ([`SearchResult::count`]).
    count: usize,
}

const MASK_DIGIT: u32 = 1 << 26;
pub(super) const MASK_NON_ASCII: u32 = 1 << 27;

const fn char_bit(b: u8) -> u32 {
    match b.to_ascii_lowercase() {
        c @ b'a'..=b'z' => 1 << (c - b'a'),
        b'0'..=b'9' => MASK_DIGIT,
        b'.' => 1 << 28,
        b'_' => 1 << 29,
        b'-' => 1 << 30,
        b' ' => 1 << 31,
        0x80..=0xFF => MASK_NON_ASCII,
        _ => 0,
    }
}

/// Char mask of a name: one bit each for a-z (case-insensitive), digits, `.` `_` `-` space, and
/// non-ASCII.
pub(super) fn char_mask(name: &str) -> u32 {
    name.bytes().fold(0, |m, b| m | char_bit(b))
}

/// Chars the query requires. May let extra names through, never rejects a real match:
/// - Names with non-ASCII chars always pass (nucleo folds é to e, so a letter may come from there).
/// - Non-ASCII query chars with case (Greek, Cyrillic...) aren't checked; caseless ones (CJK) only
///   require the name to have non-ASCII.
/// - `!` exclusion terms aren't checked.
#[derive(Clone, Copy)]
pub(super) struct Needle {
    need: u32,
    non_ascii: bool,
}

impl Needle {
    pub(super) fn new(name_part: &str) -> Self {
        let mut need = 0;
        let mut non_ascii = false;
        for atom in name_part.split_whitespace().filter(|a| !a.starts_with('!')) {
            let atom = atom.trim_start_matches(['^', '\'']).trim_end_matches('$');
            for c in atom.chars() {
                if c.is_ascii() {
                    need |= char_bit(c as u8);
                } else if !c.is_lowercase() && !c.is_uppercase() {
                    non_ascii = true;
                }
            }
        }
        Self { need, non_ascii }
    }

    pub(super) const fn may_match(self, mask: u32) -> bool {
        if mask & MASK_NON_ASCII != 0 {
            return true;
        }
        !self.non_ascii && mask & self.need == self.need
    }
}

/// Name pattern. As typed for [`NameMatch::Exact`]; otherwise fuzzy from 3 chars, with shorter
/// terms as substrings ([`crate::index_query::fuzzy_text`]).
pub(super) fn name_pattern(name_part: &str, names: NameMatch) -> Pattern {
    let text = match names {
        NameMatch::Exact => exact_text(name_part),
        NameMatch::Any | NameMatch::Similar => fuzzy_text(name_part),
    };
    Pattern::parse(&text, CaseMatching::Ignore, Normalization::Smart)
}

/// Pattern for the folder part of a query (`docs` in `docs\report`), matched against the full
/// path of the containing folder: as typed for [`NameMatch::Exact`], fuzzy otherwise.
pub(super) fn dir_pattern(dir_part: &str, names: NameMatch) -> Pattern {
    match names {
        NameMatch::Exact => Pattern::parse(
            &exact_text(dir_part),
            CaseMatching::Ignore,
            Normalization::Smart,
        ),
        NameMatch::Any | NameMatch::Similar => {
            Pattern::parse(dir_part, CaseMatching::Ignore, Normalization::Smart)
        }
    }
}

/// What [`NameMatch::Similar`] leaves out: the paths an exact search finds (name and folder part
/// both as typed), which are listed above the similar ones.
pub(super) struct ExactMatch {
    name: Pattern,
    dir: Option<Pattern>,
}

impl ExactMatch {
    /// `None` unless the query asks for similar matches of a name.
    pub(super) fn of(dir_part: Option<&str>, name_part: &str, names: NameMatch) -> Option<Self> {
        (names == NameMatch::Similar && !name_part.is_empty()).then(|| Self {
            name: name_pattern(name_part, NameMatch::Exact),
            dir: dir_part.map(|d| dir_pattern(d, NameMatch::Exact)),
        })
    }

    /// Whether the name has every term as typed, itself or in its pinyin.
    fn name_matches(&self, name: &str, matcher: &mut Matcher, buf: &mut Vec<char>) -> bool {
        crate::pinyin::name_score(&self.name, name, matcher, buf).is_some()
    }

    /// Whether the containing folder's path has the folder part as typed (always, without one).
    fn dir_matches(&self, dir: &str, matcher: &mut Matcher, buf: &mut Vec<char>) -> bool {
        self.dir
            .as_ref()
            .is_none_or(|d| d.score(Utf32Str::new(dir, buf), matcher).is_some())
    }

    /// Whether `name` in the folder `dir` (built only when the query has a folder part) is an
    /// exact match.
    pub(super) fn matches(
        &self,
        name: &str,
        dir: impl FnOnce() -> String,
        matcher: &mut Matcher,
        buf: &mut Vec<char>,
    ) -> bool {
        self.name_matches(name, matcher, buf)
            && (self.dir.is_none() || self.dir_matches(&dir(), matcher, buf))
    }
}

/// `docs\report` -> (Some("docs"), "report"); without a separator the whole string is the name.
pub(crate) fn split_query(query: &str) -> (Option<&str>, &str) {
    match query.rfind(['\\', '/']) {
        Some(at) => {
            let dir = query[..at].trim();
            ((!dir.is_empty()).then_some(dir), query[at + 1..].trim())
        }
        None => (None, query),
    }
}

/// Matches paths against the name part (and folder part, `docs\report`) of a query the way the
/// index does. Built once per query and reused: a matcher is too costly to create per path.
pub(crate) struct PathMatcher {
    name: Pattern,
    dir: Option<Pattern>,
    /// Left out ([`NameMatch::Similar`]).
    exact: Option<ExactMatch>,
    matcher: Matcher,
    buf: Vec<char>,
    indices: Vec<u32>,
}

impl PathMatcher {
    /// `None` when the query has no name part.
    pub(crate) fn new(query: &Query) -> Option<Self> {
        let (dir_part, name_part) = split_query(query.text.trim());
        if name_part.is_empty() {
            return None;
        }
        Some(Self {
            name: name_pattern(name_part, query.names),
            dir: dir_part.map(|d| dir_pattern(d, query.names)),
            exact: ExactMatch::of(dir_part, name_part, query.names),
            matcher: Matcher::new(nucleo::Config::DEFAULT.match_paths()),
            buf: Vec::new(),
            indices: Vec::new(),
        })
    }

    /// The score and the highlighted byte ranges in the name; `None` when it doesn't match.
    pub(crate) fn matches(&mut self, path: &Path) -> Option<(u32, Vec<std::ops::Range<usize>>)> {
        let name = path.file_name()?.to_string_lossy();
        self.indices.clear();
        let score = crate::pinyin::name_indices(
            &self.name,
            &name,
            &mut self.matcher,
            &mut self.buf,
            &mut self.indices,
        )?;
        if let Some(dir) = &self.dir {
            let parent = path.parent()?.to_string_lossy();
            dir.score(Utf32Str::new(&parent, &mut self.buf), &mut self.matcher)?;
        }
        if let Some(exact) = &self.exact
            && exact.matches(
                &name,
                || {
                    path.parent()
                        .map_or_default(|p| p.to_string_lossy().into_owned())
                },
                &mut self.matcher,
                &mut self.buf,
            )
        {
            return None;
        }
        Some((
            score,
            crate::filter::char_ranges_to_bytes(&name, &mut self.indices),
        ))
    }
}
