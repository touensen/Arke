// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Fuzzy search in subfolders.
//!
//! - Walker thread: breadth-first `Fs::read_dir` from the root, feeding items to nucleo as
//!   it goes. Does not enter symlinks or junctions (cycles), nor a NAS's snapshots and recycle
//!   bin ([`crate::index::is_skipped_dir`]); skips hidden items by default. On a file server
//!   several folders are listed (and files read) at once, since each waits on a round trip.
//! - Coordinator thread: owns `nucleo::Nucleo`, takes queries, calls `tick` and sends the top
//!   [`MAX_HITS`] as a snapshot to the UI. `tick` may briefly wait on workers when the query
//!   changes, so it never runs on the UI thread.
//! - Every `start` / `set_query` bumps the generation; the UI only accepts the latest one.
//! - The query uses the search box syntax ([`crate::index_query`]): filters are applied while
//!   walking (changing them rewalks), the name text goes to nucleo. With `content:`, files that
//!   pass the filters are read by a few worker threads ([`crate::content`]) and only matches are
//!   added, each with its first matching line.
//! - The name text matches as [`Query::names`] says (#396): exact searches use substring terms;
//!   [`NameMatch::Similar`] matches fuzzily and lists the exact matches first, the others after
//!   them ([`SearchResults::similar`]). Switching between them only reparses, no rewalk.
//! - Chinese names also match by their pinyin (#217): a name with Han characters goes to nucleo
//!   once more per spelling (`push_hit`), and a hit matched several ways is listed once.
//! - Where an index covers the root and is current ([`TreeSource`]), it stands in for the walk
//!   (#563): it goes over just the root's subtree and its items stream to nucleo as they are
//!   found; only the folders it doesn't enter are walked. Its items know which files are cloud
//!   placeholders, so a content search reads the same files either way. An index that can't
//!   stand in (not current, its children table not built yet) leaves the search to the walk.
//! - A search may be given the root's own items as its pane lists them ([`RootListing`], #1216):
//!   they are the first level, so a file just made there is found even before the index has it.
//!   Only a shared reference is passed, and it is let go once the items are handed over.
//! - Every item below the root is kept, however many (#1912), and kept small (`found.rs`): an
//!   item the index has is its id there, 4 bytes, the index kept while the results are; any other
//!   is a small record with its name in one shared text. Nucleo gets that 4-byte handle and the
//!   text to match; the hits sent to the UI are made from the handles, [`MAX_HITS`] at most.
//! - When the search ends ([`SearchService::stop`]) all of it goes, nucleo's threads too; the next
//!   search makes them again.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use nucleo::pattern::{CaseMatching, Normalization};
use nucleo::{Config, Injector, Nucleo, Utf32String};

use crate::content::{ContentReader, Outcome};
use crate::entry::{Entry, EntryKind};
use crate::filter::entry_accepted;
use crate::fs::Fs;
use crate::index::{IndexedTree, ItemSink, TreeItem};
use crate::index_query::{Clock, NameMatch, Query, exact_text, fuzzy_text};
use crate::service::Gen;
use found::{Found, Kept};

mod found;

/// Maximum hits sent to the UI (top by score).
pub const MAX_HITS: usize = 5_000;
/// Minimum interval between result sends.
const SEND_INTERVAL: Duration = Duration::from_millis(60);
/// Threads reading files for a content search (disk bound; more mostly adds seeking).
const CONTENT_THREADS: usize = 8;
/// Folders listed, and files read for a content search, at once on a file server: each waits on
/// a round trip, not on a disk here. Enough to hide the latency without crowding the server.
const NET_THREADS: usize = 8;

/// One fuzzy search match.
#[derive(Debug)]
pub struct SearchHit {
    /// Path relative to the search root, e.g. `src\main.rs`.
    pub rel: Arc<str>,
    /// The matched entry as listed.
    pub entry: Entry,
    /// First matching line, for a content search.
    pub snippet: Option<Arc<str>>,
}

/// Snapshot of the current matches, sent to the [`SearchSink`] whenever they change.
#[derive(Debug, Clone)]
pub struct SearchResults {
    /// Generation of the `start` / `set_query` call this belongs to.
    pub generation: Gen,
    /// Folder the search walks.
    pub root: PathBuf,
    /// Top matches by score, at most [`MAX_HITS`].
    pub hits: Arc<Vec<Arc<SearchHit>>>,
    /// Total matches (may exceed `hits.len()`).
    pub matched: u32,
    /// Items walked so far.
    pub scanned: u64,
    /// Folders that could not be read (access denied etc.).
    pub errors: u32,
    /// Still walking or matching; false means this is the final result for the query.
    pub searching: bool,
    /// The walk stopped early: the search couldn't keep more items (over two billion of a kind,
    /// or four gigabytes of names). Every item is kept otherwise.
    pub truncated: bool,
    /// Searching file contents (`content:` with text).
    pub contents: bool,
    /// Files whose contents were read so far.
    pub read: u64,
    /// Those of them that couldn't be searched ([`ContentReader::unread`]).
    pub unread: u64,
    /// Items of a list Arke keeps (those tagged) that the search could be for and that weren't
    /// where they are listed: deleted, or on a drive or a server that isn't there now. Told with
    /// the final results.
    pub missing: usize,
    /// Hits at the end of `hits` that only match fuzzily, after the exact ones (with
    /// [`NameMatch::Similar`]; 0 otherwise).
    pub similar: usize,
}

/// Receives result snapshots on the coordinator thread.
pub type SearchSink = Arc<dyn Fn(SearchResults) + Send + Sync>;

/// Everything below a folder (any depth) from an index, handed to the sink as found: `(folder,
/// show hidden, cancel, sink)`. `None` when no index covers the folder, before anything is
/// handed over; also when cancelled or when the sink breaks (see
/// [`crate::index_service::IndexService::items_under`]).
pub type TreeSource =
    Arc<dyn Fn(&Path, bool, &AtomicBool, &mut ItemSink<'_>) -> Option<IndexedTree> + Send + Sync>;

/// The root folder's own items as its pane lists them: what a search takes for the first level
/// instead of reading it from the index or the disk again. Shared, never copied.
pub type RootListing = Arc<Vec<Entry>>;

enum Cmd {
    Start {
        generation: Gen,
        root: PathBuf,
        show_hidden: bool,
        query: Query,
        root_items: Option<RootListing>,
    },
    Query {
        generation: Gen,
        query: Query,
        /// For a walk started again because the folder changed.
        root_items: Option<RootListing>,
    },
    Stop,
    Wake,
}

/// What a search holds now: the items it keeps, and about how many bytes they take with nucleo's
/// copy of their text. Read for the problem report; counted as items are kept and taken back when
/// the search walks again or ends, so reading it costs two loads.
#[derive(Debug, Default)]
pub struct Footprint {
    items: AtomicU64,
    bytes: AtomicU64,
}

impl Footprint {
    /// Items kept.
    pub fn items(&self) -> u64 {
        self.items.load(Ordering::Relaxed)
    }

    /// About how many bytes they take.
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    fn add(&self, items: u64, bytes: u64) {
        self.items.fetch_add(items, Ordering::Relaxed);
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    fn take(&self, items: u64, bytes: u64) {
        self.items.fetch_sub(items, Ordering::Relaxed);
        self.bytes.fetch_sub(bytes, Ordering::Relaxed);
    }
}

/// Background fuzzy search. Dropping it stops all background work.
pub struct SearchService {
    cmd: flume::Sender<Cmd>,
    generation: AtomicU64,
    /// What the coordinator thread takes, until the first search starts it: each tab has a
    /// search, and most tabs never search.
    unstarted: parking_lot::Mutex<Option<Unstarted>>,
    footprint: Arc<Footprint>,
}

struct Unstarted {
    fs: Arc<dyn Fs>,
    sink: SearchSink,
    index: Option<TreeSource>,
    media_meta_cache: Option<Arc<crate::media_meta_cache::MediaMetaCache>>,
    rx: flume::Receiver<Cmd>,
}

impl SearchService {
    /// A search with no thread yet; the first [`Self::start`] starts it.
    pub fn new(fs: Arc<dyn Fs>, sink: SearchSink) -> Self {
        Self::with_index(fs, sink, None)
    }

    /// Like [`Self::new`], but a search below a folder that `index` covers takes the folder's
    /// items from it instead of walking all of it.
    pub fn with_index(fs: Arc<dyn Fs>, sink: SearchSink, index: Option<TreeSource>) -> Self {
        let (cmd, rx) = flume::unbounded();
        Self {
            cmd,
            generation: AtomicU64::new(0),
            unstarted: parking_lot::Mutex::new(Some(Unstarted {
                fs,
                sink,
                index,
                media_meta_cache: None,
                rx,
            })),
            footprint: Arc::default(),
        }
    }

    /// Attaches an on-disk PNG/MP4 metadata cache so repeated content searches skip reopening
    /// unchanged media files. Must be called before the first search starts.
    #[must_use]
    pub fn with_media_meta_cache(
        self,
        cache: Option<Arc<crate::media_meta_cache::MediaMetaCache>>,
    ) -> Self {
        if let Some(unstarted) = self.unstarted.lock().as_mut() {
            unstarted.media_meta_cache = cache;
        }
        self
    }

    /// What the search holds now (see [`Footprint`]).
    pub fn footprint(&self) -> &Footprint {
        &self.footprint
    }

    /// Starts the coordinator thread, the first time. Commands sent before wait in its channel.
    fn run(&self) {
        let Some(Unstarted {
            fs,
            sink,
            index,
            media_meta_cache,
            rx,
        }) = self.unstarted.lock().take()
        else {
            return;
        };
        let wake_tx = self.cmd.downgrade();
        let footprint = Arc::clone(&self.footprint);
        let spawned = std::thread::Builder::new()
            .name("search".into())
            .spawn(move || {
                coordinator(&fs, index, media_meta_cache, footprint, &sink, &rx, &wake_tx)
            });
        if let Err(err) = spawned {
            log::error!("failed to spawn search thread: {err}");
        }
    }

    fn next_gen(&self) -> Gen {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Generation of the latest `start` / `set_query` / `stop`; older results are stale.
    pub fn current_gen(&self) -> Gen {
        self.generation.load(Ordering::SeqCst)
    }

    /// Starts a new search from `root` (fresh walk). `clock` is for date filters. Returns
    /// immediately.
    pub fn start(&self, root: PathBuf, show_hidden: bool, query: &str, clock: Clock) -> Gen {
        self.start_parsed(root, show_hidden, Query::parse(query, clock))
    }

    /// [`Self::start`] with a parsed query (to choose how names match, [`Query::names`]).
    pub fn start_parsed(&self, root: PathBuf, show_hidden: bool, query: Query) -> Gen {
        self.start_listed(root, show_hidden, query, None)
    }

    /// [`Self::start_parsed`] with the root's own items as its pane lists them (`root_items`,
    /// hidden ones as the pane shows them). They are the first level of the search, so it doesn't
    /// take them from the index (which may not have a change yet, #1216) or read the folder
    /// again; deeper folders come from the index or the walk as before.
    pub fn start_listed(
        &self,
        root: PathBuf,
        show_hidden: bool,
        query: Query,
        root_items: Option<RootListing>,
    ) -> Gen {
        self.run();
        let generation = self.next_gen();
        let _ = self.cmd.send(Cmd::Start {
            generation,
            root,
            show_hidden,
            query,
            root_items,
        });
        generation
    }

    /// Changes the query. Reuses walked items when only the name text changed; new filters
    /// rewalk. Returns immediately.
    pub fn set_query(&self, query: &str, clock: Clock) -> Gen {
        self.set_parsed(Query::parse(query, clock))
    }

    /// [`Self::set_query`] with a parsed query. A new [`Query::names`] alone only reparses.
    pub fn set_parsed(&self, query: Query) -> Gen {
        self.set_listed(query, None)
    }

    /// [`Self::set_parsed`] with the root's items as the pane lists them now, for when the folder
    /// changed and the search walks it again ([`Self::start_listed`]). Only a shared reference
    /// is handed over; it is let go at once when the walk is reused.
    pub fn set_listed(&self, query: Query, root_items: Option<RootListing>) -> Gen {
        let generation = self.next_gen();
        if self.unstarted.lock().is_some() {
            // No search ran yet: nothing to change.
            return generation;
        }
        let _ = self.cmd.send(Cmd::Query {
            generation,
            query,
            root_items,
        });
        generation
    }

    /// Stops walking and matching; results already sent become stale.
    pub fn stop(&self) {
        self.next_gen();
        if self.unstarted.lock().is_some() {
            // No search ran yet: nothing to stop.
            return;
        }
        let _ = self.cmd.send(Cmd::Stop);
    }
}

struct Walk {
    cancel: Arc<AtomicBool>,
    progress: Arc<Progress>,
    /// Something below the root changed (or the watch lost track) since the walk ended: its items
    /// are out of date, so the next query walks again instead of reusing them (#1216).
    changed: Arc<AtomicBool>,
    /// The watch on the root, opened once the walk is done; closed with the walk.
    watch: Arc<parking_lot::Mutex<Option<Box<dyn Send>>>>,
}

impl Drop for Walk {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        drop(self.watch.lock().take());
    }
}

#[derive(Default)]
struct Progress {
    scanned: AtomicU64,
    read: AtomicU64,
    unread: AtomicU64,
    errors: AtomicU32,
    done: AtomicBool,
    truncated: AtomicBool,
    /// Items given to nucleo for pinyin spellings, besides each hit's own ([`push_hit`]).
    spelled: AtomicU64,
}

struct Active {
    generation: Gen,
    root: PathBuf,
    show_hidden: bool,
    query: Query,
    walk: Walk,
    /// What the walk kept; nucleo's items are handles into it.
    found: Arc<Found>,
}

type Notify = Arc<dyn Fn() + Send + Sync>;

/// Coordinator thread state.
struct Coordinator {
    fs: Arc<dyn Fs>,
    index: Option<TreeSource>,
    media_meta_cache: Option<Arc<crate::media_meta_cache::MediaMetaCache>>,
    notify: Notify,
    wake_pending: Arc<AtomicBool>,
    /// Made by the first search after one ended, dropped (threads and all) when it ends.
    nucleo: Option<Nucleo<Kept>>,
    active: Option<Active>,
    /// The hits made for the last results, reused by the next ones that have them.
    made: HashMap<Kept, Arc<SearchHit>>,
    /// The tab's count of what its search holds ([`SearchService::footprint`]).
    footprint: Arc<Footprint>,
    /// Changed but not sent yet.
    dirty: bool,
    last_sent: Option<Instant>,
    /// Walk and match done and final result sent: block for the next command.
    idle: bool,
}

fn coordinator(
    fs: &Arc<dyn Fs>,
    index: Option<TreeSource>,
    media_meta_cache: Option<Arc<crate::media_meta_cache::MediaMetaCache>>,
    footprint: Arc<Footprint>,
    sink: &SearchSink,
    rx: &flume::Receiver<Cmd>,
    wake_tx: &flume::WeakSender<Cmd>,
) {
    // nucleo calls notify for every pushed item; a flag coalesces them into at most one pending
    // Wake.
    let wake_pending = Arc::new(AtomicBool::new(false));
    let notify: Notify = {
        let wake_tx = wake_tx.clone();
        let pending = Arc::clone(&wake_pending);
        Arc::new(move || {
            if !pending.swap(true, Ordering::AcqRel)
                && let Some(tx) = wake_tx.upgrade()
            {
                let _ = tx.send(Cmd::Wake);
            }
        })
    };
    let mut c = Coordinator {
        fs: Arc::clone(fs),
        index,
        media_meta_cache,
        notify,
        wake_pending,
        nucleo: None,
        active: None,
        made: HashMap::new(),
        footprint,
        dirty: false,
        last_sent: None,
        idle: true,
    };
    loop {
        let cmd = if c.active.is_some() && !c.idle {
            match rx.recv_timeout(Duration::from_millis(30)) {
                Ok(cmd) => Some(cmd),
                Err(flume::RecvTimeoutError::Timeout) => None,
                Err(flume::RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => return,
            }
        };
        // Drain all queued commands so fast typing only matches the last query.
        let mut next = cmd;
        while let Some(cmd) = next.take() {
            c.handle(cmd);
            next = rx.try_recv().ok();
        }
        c.tick(sink);
    }
}

impl Coordinator {
    fn handle(&mut self, cmd: Cmd) {
        self.idle = false;
        match cmd {
            Cmd::Start {
                generation,
                root,
                show_hidden,
                query,
                root_items,
            } => self.restart(generation, root, show_hidden, query, root_items),
            Cmd::Query {
                generation,
                query,
                root_items,
            } => {
                let Some(a) = self.active.as_mut() else {
                    return;
                };
                // Something below the root changed since the walk: its items are out of date
                // (#1216). Walked again when a new search starts in the box (it was blank), not
                // on every key while one is typed: a busy tree (a drive's root) always changes.
                let stale = a.walk.changed.load(Ordering::Relaxed)
                    && a.query.is_empty()
                    && !query.is_empty();
                if stale || !a.query.same_filters(&query) {
                    // Filters decide what the walk adds: walk again.
                    let (root, show_hidden) = (a.root.clone(), a.show_hidden);
                    self.restart(generation, root, show_hidden, query, root_items);
                    return;
                }
                if let Some(nucleo) = self.nucleo.as_mut() {
                    // Only appended to the previous text: nucleo can refine the last results.
                    {
                        let (old, new) = (pattern_text(&a.query), pattern_text(&query));
                        let append = !old.is_empty()
                            && a.query.names == query.names
                            && new.starts_with(&*old)
                            && is_path_query(&new) == is_path_query(&old);
                        reparse(nucleo, &new, append);
                    }
                    a.query = query;
                    a.generation = generation;
                    self.dirty = true;
                    self.last_sent = None;
                }
            }
            Cmd::Stop => {
                // The search ended: what it kept goes, and nucleo with its items and threads
                // (one per core), so a tab that searched once holds nothing of it. The next
                // search makes them again.
                self.active = None;
                self.made = HashMap::new();
                self.nucleo = None;
            }
            Cmd::Wake => {
                self.wake_pending.store(false, Ordering::Release);
                self.dirty = true;
            }
        }
    }

    /// Fresh walk of `root` for `query`.
    fn restart(
        &mut self,
        generation: Gen,
        root: PathBuf,
        show_hidden: bool,
        query: Query,
        root_items: Option<RootListing>,
    ) {
        // Stop the old walk first (dropping Walk cancels it), then clear nucleo.
        drop(self.active.take());
        self.made.clear();
        let notify = Arc::clone(&self.notify);
        let nucleo = self.nucleo.get_or_insert_with(|| {
            Nucleo::new(Config::DEFAULT.match_paths(), notify, None, COLUMNS)
        });
        nucleo.restart(true);
        reparse(nucleo, &pattern_text(&query), false);
        let found = Arc::new(Found::new(Arc::clone(&self.footprint)));
        let walk = spawn_walk(
            Arc::clone(&self.fs),
            WalkSpec {
                root: root.clone(),
                show_hidden,
                query: query.clone(),
                index: self.index.clone(),
                media_meta_cache: self.media_meta_cache.as_ref().map(Arc::clone),
                root_items: parking_lot::Mutex::new(root_items),
            },
            Sink {
                injector: nucleo.injector(),
                found: Arc::clone(&found),
            },
            Arc::clone(&self.notify),
        );
        self.active = Some(Active {
            generation,
            root,
            show_hidden,
            query,
            walk,
            found,
        });
        self.dirty = true;
        self.last_sent = None;
    }

    fn tick(&mut self, sink: &SearchSink) {
        let (Some(a), Some(nucleo)) = (self.active.as_ref(), self.nucleo.as_mut()) else {
            return;
        };
        let status = nucleo.tick(10);
        let walking = !a.walk.progress.done.load(Ordering::Acquire);
        self.dirty |= status.changed || walking;
        let settled = !walking && !status.running;
        let due = self.last_sent.is_none_or(|t| t.elapsed() >= SEND_INTERVAL);
        if self.dirty && (due || settled) {
            sink(snapshot(nucleo, a, &mut self.made, !settled));
            self.last_sent = Some(Instant::now());
            self.dirty = false;
        }
        if settled && !self.dirty {
            // Keep nucleo's items (a new query needn't rewalk) and wait for the next command.
            self.idle = true;
        }
    }
}

/// Match columns: 0 = file name, 1 = relative path.
const COL_NAME: usize = 0;
const COL_PATH: usize = 1;
const COLUMNS: u32 = 2;

/// A query with a path separator (e.g. `src\main`) matches the relative path, otherwise only the
/// file name. Name-only matching keeps out deep files whose path happens to contain the letters in
/// order.
fn is_path_query(query: &str) -> bool {
    query.contains(['\\', '/'])
}

/// What nucleo matches for the query's name text, as [`Query::names`] says.
fn pattern_text(query: &Query) -> Cow<'_, str> {
    match query.names {
        NameMatch::Any => Cow::Borrowed(&query.text),
        NameMatch::Exact => Cow::Owned(exact_text(&query.text)),
        NameMatch::Similar => Cow::Owned(fuzzy_text(&query.text)),
    }
}

/// `hits` (in score order) with the exact matches of `text` first, then the others, and how many
/// the others are.
fn exact_first(hits: Vec<Arc<SearchHit>>, text: &str) -> (Vec<Arc<SearchHit>>, usize) {
    let path = is_path_query(text);
    let pattern = nucleo::pattern::Pattern::parse(
        &exact_text(text),
        CaseMatching::Ignore,
        Normalization::Smart,
    );
    let mut matcher = nucleo::Matcher::new(Config::DEFAULT.match_paths());
    let mut buf = Vec::new();
    let (mut exact, similar): (Vec<_>, Vec<_>) = hits.into_iter().partition(|hit| {
        if path {
            pattern
                .score(nucleo::Utf32Str::new(&hit.rel, &mut buf), &mut matcher)
                .is_some()
        } else {
            // A name with every term in its pinyin is an exact match too (#217).
            crate::pinyin::name_score(&pattern, &hit.entry.name, &mut matcher, &mut buf).is_some()
        }
    });
    let count = similar.len();
    exact.extend(similar);
    (exact, count)
}

fn reparse(nucleo: &mut Nucleo<Kept>, query: &str, append: bool) {
    let (active, inactive) = if is_path_query(query) {
        (COL_PATH, COL_NAME)
    } else {
        (COL_NAME, COL_PATH)
    };
    let pattern = &mut nucleo.pattern;
    pattern.reparse(
        active,
        query,
        CaseMatching::Ignore,
        Normalization::Smart,
        append,
    );
    pattern.reparse(
        inactive,
        "",
        CaseMatching::Ignore,
        Normalization::Smart,
        false,
    );
}

/// The results now: nucleo's best matches, made into hits from what the walk kept (`made`: the
/// hits made for the last results, reused where the same).
fn snapshot(
    nucleo: &Nucleo<Kept>,
    a: &Active,
    made: &mut HashMap<Kept, Arc<SearchHit>>,
    searching: bool,
) -> SearchResults {
    let snap = nucleo.snapshot();
    // Blank query: nucleo would match everything; show nothing instead. Filters alone list what
    // passed them.
    let (hits, matched) = if a.query.is_empty() {
        made.clear();
        (Vec::new(), 0)
    } else {
        let mut matched = snap.matched_item_count();
        let spelled = a.walk.progress.spelled.load(Ordering::Relaxed);
        let kept: Vec<Kept> = if spelled > 0 {
            // A hit can match through its own item and its spellings' (`push_hit`): the best
            // one stays, in the same order. A window twice as wide leaves room for those.
            let take = matched.min(2 * MAX_HITS as u32);
            let mut seen: std::collections::HashSet<Kept> = std::collections::HashSet::new();
            let mut kept = Vec::new();
            for item in snap.matched_items(0..take) {
                if seen.insert(*item.data) && kept.len() < MAX_HITS {
                    kept.push(*item.data);
                }
            }
            matched = if a.query.text.trim().is_empty() {
                // No name text: every item matches, each spelling's with its hit's.
                matched.saturating_sub(u32::try_from(spelled).unwrap_or(u32::MAX))
            } else {
                // The items seen twice don't count again (an estimate past the window).
                matched - (take - u32::try_from(seen.len()).unwrap_or(take))
            };
            kept
        } else {
            let take = matched.min(MAX_HITS as u32);
            snap.matched_items(0..take).map(|item| *item.data).collect()
        };
        let mut hits = a.found.hits(&kept, made);
        // No name to rank by: newest first, like "This PC". Content hits stay in the order
        // found so the list doesn't jump while files are read.
        if a.query.text.trim().is_empty() && a.query.content_needle().is_none() {
            hits.sort_by_key(|h| std::cmp::Reverse(h.entry.modified));
        }
        (hits, matched)
    };
    let similar_wanted = a.query.names == NameMatch::Similar && !a.query.text.trim().is_empty();
    let (hits, similar) = if similar_wanted {
        exact_first(hits, &a.query.text)
    } else {
        (hits, 0)
    };
    let p = &a.walk.progress;
    SearchResults {
        generation: a.generation,
        root: a.root.clone(),
        hits: Arc::new(hits),
        matched,
        scanned: p.scanned.load(Ordering::Relaxed),
        errors: p.errors.load(Ordering::Relaxed),
        searching,
        truncated: p.truncated.load(Ordering::Relaxed),
        contents: a.query.content_needle().is_some(),
        read: p.read.load(Ordering::Relaxed),
        unread: p.unread.load(Ordering::Relaxed),
        missing: 0,
        similar,
    }
}

/// What one walk looks for.
struct WalkSpec {
    root: PathBuf,
    show_hidden: bool,
    query: Query,
    /// Takes the place of the walk where it covers the root.
    index: Option<TreeSource>,
    media_meta_cache: Option<Arc<crate::media_meta_cache::MediaMetaCache>>,
    /// The root's own items as its pane lists them, taken (and so let go) by [`gather`] as soon
    /// as it has handed them over: the pane's list stays free to change in place meanwhile.
    root_items: parking_lot::Mutex<Option<RootListing>>,
}

/// Where a walk puts what it finds: kept in `found`, handed to nucleo by its handle.
struct Sink {
    injector: Injector<Kept>,
    found: Arc<Found>,
}

fn spawn_walk(fs: Arc<dyn Fs>, spec: WalkSpec, sink: Sink, notify: Notify) -> Walk {
    let cancel = Arc::new(AtomicBool::new(false));
    let progress = Arc::new(Progress::default());
    let changed = Arc::new(AtomicBool::new(false));
    let watch = Arc::new(parking_lot::Mutex::new(None));
    let walk = Walk {
        cancel: Arc::clone(&cancel),
        progress: Arc::clone(&progress),
        changed: Arc::clone(&changed),
        watch: Arc::clone(&watch),
    };
    let spawned = std::thread::Builder::new()
        .name("search-walk".into())
        .spawn(move || {
            walk_tree(&fs, &spec, &sink, &cancel, &progress);
            sink.found.settle();
            progress.done.store(true, Ordering::Release);
            notify();
            // Watched only once the results are out, so opening the watch (a round trip on a
            // file server) delays nothing. Through the watch registry, so it is closed while Arke
            // moves the folder or one above it (#1131). Where no watch opens, the items are
            // reused as before.
            if !cancel.load(Ordering::Relaxed) {
                let seen = Arc::clone(&changed);
                match fs.watch_tree(
                    &spec.root,
                    Box::new(move |_| seen.store(true, Ordering::Relaxed)),
                ) {
                    Ok(guard) if !cancel.load(Ordering::Relaxed) => *watch.lock() = Some(guard),
                    Ok(_) => {}
                    Err(err) => log::debug!("search: cannot watch {}: {err}", spec.root.display()),
                }
            }
        });
    if let Err(err) = spawned {
        log::error!("failed to spawn search walker thread: {err}");
        walk.progress.done.store(true, Ordering::Release);
    }
    walk
}

/// An item a search came across.
#[derive(Clone, Copy)]
enum Came<'a> {
    /// Listed from the disk, or in the pane's listing: in the folder `prefix` (its path below the
    /// root with the separator after it; empty for the root).
    Listed { prefix: &'a str, entry: &'a Entry },
    /// Handed over by the index.
    Indexed(&'a TreeItem<'a>),
}

impl Came<'_> {
    fn name(&self) -> &str {
        match self {
            Self::Listed { entry, .. } => &entry.name,
            Self::Indexed(item) => item.name,
        }
    }

    /// Its entry: borrowed when listed, made when from the index (only filters and content
    /// searches ask).
    fn entry(&self) -> Cow<'_, Entry> {
        match self {
            Self::Listed { entry, .. } => Cow::Borrowed(*entry),
            Self::Indexed(item) => Cow::Owned(item.entry()),
        }
    }

    /// Its path below the root: the index's, or made in `buf`.
    fn rel<'b>(&'b self, buf: &'b mut String) -> &'b str {
        match self {
            Self::Listed { prefix, entry } => {
                buf.clear();
                buf.push_str(prefix);
                buf.push_str(&entry.name);
                buf.as_str()
            }
            Self::Indexed(item) => item.rel,
        }
    }
}

/// Keeps what the search came across and hands it to nucleo. `buf` is for the path, made in it
/// for a listed item. Breaks when nothing more can be kept.
fn keep(sink: &Sink, progress: &Progress, came: Came<'_>, buf: &mut String) -> ControlFlow<()> {
    let kept = match came {
        Came::Listed { prefix, entry } => sink.found.keep_listed(prefix, entry, None),
        Came::Indexed(item) => sink.found.keep_indexed(item),
    };
    let Some(kept) = kept else {
        return ControlFlow::Break(());
    };
    push_hit(sink, progress, kept, came.name(), came.rel(buf));
    ControlFlow::Continue(())
}

/// Bytes nucleo takes for one item whose columns hold `texts`: its slot (the handle, a flag, a
/// string per column), each text (a char takes 4 bytes unless all are ASCII), and its place among
/// the matches. For [`Footprint`].
fn matcher_bytes(texts: &[&str]) -> usize {
    let text: usize = texts
        .iter()
        .map(|t| {
            if t.is_ascii() {
                t.len()
            } else {
                t.chars().count() * size_of::<char>()
            }
        })
        .sum();
    size_of::<u64>()
        + COLUMNS as usize * size_of::<Utf32String>()
        + size_of::<nucleo::Match>()
        + text
}

/// Hands a kept item to nucleo: its name and its path below the root (`rel`) to match. A name
/// with Han characters goes in once more per pinyin spelling (#217), each such item with the
/// spelling as its name and no path (a path query matches the hit's own item), all with the same
/// handle: [`snapshot`] keeps one per hit. Counted in [`Progress::spelled`]; other names cost one
/// check of their bytes.
fn push_hit(sink: &Sink, progress: &Progress, kept: Kept, name: &str, rel: &str) {
    let spellings = crate::pinyin::spellings(name);
    let extra = spellings.len() as u64;
    let mut bytes = matcher_bytes(&[name, rel]);
    for text in spellings {
        bytes += matcher_bytes(&[text.as_str()]);
        sink.injector.push(kept, move |_, cols| {
            cols[COL_NAME] = text.into();
        });
    }
    if extra > 0 {
        // After the items are in, so the count never runs ahead of them.
        progress.spelled.fetch_add(extra, Ordering::Relaxed);
    }
    sink.injector.push(kept, |_, cols| {
        cols[COL_NAME] = name.into();
        cols[COL_PATH] = rel.into();
    });
    sink.found.count_bytes(bytes);
}

/// A file a content search reads: its path below the root, where its name starts in it, and the
/// entry.
type ToRead = (String, usize, Entry);

/// Counts a file a content search is done with, and adds it if it has the text.
fn take_read(
    reader: &ContentReader<ToRead>,
    outcome: Outcome<ToRead>,
    sink: &Sink,
    progress: &Progress,
) {
    if matches!(outcome, Outcome::Later) {
        return;
    }
    // Other threads count too: never back to an older number.
    progress
        .unread
        .fetch_max(reader.unread(), Ordering::Relaxed);
    progress.read.fetch_add(1, Ordering::Relaxed);
    let Outcome::Match((rel, name_at, entry), line) = outcome else {
        return;
    };
    let prefix = &rel[..name_at];
    // A full store keeps the matches so far; nothing more can be kept.
    match sink
        .found
        .keep_listed(prefix, &entry, Some(Arc::from(line)))
    {
        Some(kept) => push_hit(sink, progress, kept, &entry.name, &rel),
        None => progress.truncated.store(true, Ordering::Relaxed),
    }
}

/// Walks the tree; plain searches add every item passing the filters, content searches hand
/// those files to reader threads, which add the matches.
fn walk_tree(
    fs: &Arc<dyn Fs>,
    spec: &WalkSpec,
    sink: &Sink,
    cancel: &Arc<AtomicBool>,
    progress: &Progress,
) {
    // Reading file contents on an SFTP or WebDAV server would download every file, and in an
    // archive unpack every one.
    if spec.query.content_needle().is_some() && crate::site::off_disk(&spec.root) {
        return;
    }
    // On a file server each listing and each file waits on a round trip: ask for several at once.
    let network = crate::fs::is_network_path(&spec.root);
    let (list_threads, read_threads) = if network {
        (NET_THREADS, NET_THREADS)
    } else if spec.query.content_needle().is_some() {
        (4, CONTENT_THREADS)
    } else {
        (1, CONTENT_THREADS)
    };
    // An index that covers the folder stands in for the walk, for a content search too: its items
    // know which files are cloud placeholders, which the walk never reads (reading one downloads
    // it), and nothing else decides what's read.
    let index = spec.index.as_ref();
    let Some(reader) = spec.query.content_needle().and_then(ContentReader::new) else {
        let mut buf = String::new();
        gather(
            fs,
            spec,
            index,
            list_threads,
            cancel,
            progress,
            &mut |came| keep(sink, progress, came, &mut buf),
        );
        return;
    };
    // Name text with a content search: only open files whose name matches too.
    let name_pattern = (!spec.query.text.trim().is_empty() && !is_path_query(&spec.query.text))
        .then(|| {
            nucleo::pattern::Pattern::parse(
                &spec.query.text,
                CaseMatching::Ignore,
                Normalization::Smart,
            )
        });
    let mut name_matcher = nucleo::Matcher::default();
    let mut buf = Vec::new();
    std::thread::scope(|scope| {
        let (tx, rx) = flume::bounded::<ToRead>(4096);
        for _ in 0..read_threads {
            let (rx, reader) = (rx.clone(), &reader);
            let meta_cache = spec.media_meta_cache.as_ref();
            scope.spawn(move || {
                let mut cache_worker =
                    meta_cache.map(crate::media_meta_cache::MediaMetaCache::worker);
                while let Ok(file) = rx.recv() {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let path = spec.root.join(&file.0);
                    let outcome = if let Some(kind) =
                        crate::media_meta_text::media_meta_kind(&file.2.name)
                        && let Some(worker) = cache_worker.as_mut()
                    {
                        match worker.search_file(
                            &**fs,
                            &path,
                            &file.2,
                            kind,
                            reader.matcher(),
                            cancel,
                        ) {
                            Some(line) => Outcome::Match(file, line),
                            None => Outcome::Done,
                        }
                    } else {
                        let size = file.2.size;
                        reader.read(&**fs, path, size, file, cancel)
                    };
                    take_read(reader, outcome, sink, progress);
                }
                while let Some(outcome) = reader.read_later(&**fs, cancel) {
                    take_read(reader, outcome, sink, progress);
                }
            });
        }
        drop(rx);
        let mut path = String::new();
        gather(
            fs,
            spec,
            index,
            list_threads,
            cancel,
            progress,
            &mut |came| {
                let entry = came.entry();
                if !crate::content::worth_reading(&entry) {
                    return ControlFlow::Continue(());
                }
                if let Some(p) = &name_pattern
                    && crate::pinyin::name_score(p, came.name(), &mut name_matcher, &mut buf)
                        .is_none()
                {
                    return ControlFlow::Continue(());
                }
                let rel = came.rel(&mut path).to_owned();
                let name_at = rel.len() - came.name().len();
                let _ = tx.send((rel, name_at, entry.into_owned()));
                ControlFlow::Continue(())
            },
        );
    });
    if let Some(cache) = &spec.media_meta_cache {
        cache.maybe_compact();
    }
}

/// Takes each item a search comes across (that passes its filters); breaks when it can keep no
/// more, which stops the search there.
type Take<'a> = dyn FnMut(Came<'_>) -> ControlFlow<()> + 'a;

/// Hands every item below the root to `found`: from `index` (its items, plus a walk of the folders
/// it doesn't enter) where it covers the root, otherwise by walking. The root's own items come
/// from its pane's listing when the search has one (`spec.root_items`): then neither the index
/// nor the walk is asked for them, and the walk starts in the folders that listing has.
fn gather(
    fs: &Arc<dyn Fs>,
    spec: &WalkSpec,
    index: Option<&TreeSource>,
    threads: usize,
    cancel: &Arc<AtomicBool>,
    progress: &Progress,
    found: &mut Take<'_>,
) {
    // Taken out of the spec and let go once handed over, so the pane's list isn't shared for the
    // whole walk.
    let listing = spec.root_items.lock().take();
    let listed = listing.is_some();
    let mut root = vec![PathBuf::new()];
    if let Some(items) = listing {
        let Some(dirs) = hand_root_items(spec, &items, cancel, progress, found) else {
            return;
        };
        root = dirs;
    }
    let Some(source) = index else {
        if !root.is_empty() {
            walk_items(fs, spec, root, threads, cancel, progress, found);
        }
        return;
    };
    match from_index(source, spec, listed, cancel, progress, found) {
        FromIndex::Covered(tree) => {
            let rest: Vec<PathBuf> = tree
                .unindexed
                .iter()
                .map(String::as_str)
                .map(rel_path)
                .collect();
            if !rest.is_empty() {
                walk_items(fs, spec, rest, threads, cancel, progress, found);
            }
        }
        FromIndex::Stopped => {}
        FromIndex::Uncovered => {
            if !root.is_empty() {
                walk_items(fs, spec, root, threads, cancel, progress, found);
            }
        }
    }
}

/// Whether the walk leaves a NAS's snapshots and recycle bin alone: it does, unless the search
/// is inside one.
fn skips_snapshots(spec: &WalkSpec) -> bool {
    !spec
        .root
        .components()
        .any(|c| crate::index::is_skipped_dir(&c.as_os_str().to_string_lossy().to_lowercase()))
}

/// Hands the root's own `items` (as its pane lists them) to `found`, filtered like a walk
/// filters them, and returns the folders among them that a walk goes on in (relative to the
/// root). `None` when cancelled or when nothing more can be kept: nothing more is to be searched.
fn hand_root_items(
    spec: &WalkSpec,
    items: &[Entry],
    cancel: &AtomicBool,
    progress: &Progress,
    found: &mut Take<'_>,
) -> Option<Vec<PathBuf>> {
    let filtered = spec.query.has_filters() || spec.query.content.is_some();
    let skip_snapshots = skips_snapshots(spec);
    let mut dirs = Vec::new();
    for entry in items {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if !spec.show_hidden && entry.is_hidden() {
            continue;
        }
        // The same folders a walk enters (real folders only; links can form cycles).
        if entry.kind == EntryKind::Dir
            && !(skip_snapshots && crate::index::is_skipped_dir(&entry.sort_key))
        {
            dirs.push(PathBuf::from(&*entry.name));
        }
        progress.scanned.fetch_add(1, Ordering::Relaxed);
        if (!filtered || entry_accepted(&spec.query, entry))
            && found(Came::Listed { prefix: "", entry }).is_break()
        {
            progress.truncated.store(true, Ordering::Relaxed);
            return None;
        }
    }
    Some(dirs)
}

/// An index's relative `a\b` as a path relative to the root.
fn rel_path(key: &str) -> PathBuf {
    key.split('\\').filter(|part| !part.is_empty()).collect()
}

/// What the index made of a search's root.
enum FromIndex {
    /// It handed over what it has there; it doesn't enter these folders.
    Covered(IndexedTree),
    /// It doesn't cover the root (or can't stand in for a walk): nothing was handed over.
    Uncovered,
    /// Cancelled, or nothing more could be kept, partway.
    Stopped,
}

/// Hands the index's items below the root to `found`, as they are found, filtered like a walk
/// filters them. With `skip_first_level` the root's own items are left out: the caller has them
/// from the folder's pane.
fn from_index(
    source: &TreeSource,
    spec: &WalkSpec,
    skip_first_level: bool,
    cancel: &AtomicBool,
    progress: &Progress,
    found: &mut Take<'_>,
) -> FromIndex {
    let filtered = spec.query.has_filters() || spec.query.content.is_some();
    let mut handed = false;
    let mut stopped = false;
    let tree = source(&spec.root, spec.show_hidden, cancel, &mut |item| {
        handed = true;
        if cancel.load(Ordering::Relaxed) {
            stopped = true;
            return ControlFlow::Break(());
        }
        if skip_first_level && !item.rel.contains('\\') {
            return ControlFlow::Continue(());
        }
        progress.scanned.fetch_add(1, Ordering::Relaxed);
        // Only a filter needs the item's entry made.
        if (!filtered || entry_accepted(&spec.query, &item.entry()))
            && found(Came::Indexed(item)).is_break()
        {
            progress.truncated.store(true, Ordering::Relaxed);
            stopped = true;
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    });
    match tree {
        Some(tree) => FromIndex::Covered(tree),
        None if handed || stopped || cancel.load(Ordering::Relaxed) => FromIndex::Stopped,
        None => FromIndex::Uncovered,
    }
}

/// How long the walk waits for a listing before looking whether it was cancelled.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// Walks breadth first from the folders `start` (relative to the root; their contents, not
/// them): `threads` list folders (one keeps the order folders were found in), this thread takes
/// their contents in turn and calls `found`. The listers aren't waited for: once cancelled or
/// done, this returns even while one is stuck on a folder that never answers (a dead share);
/// it ends when that listing does.
fn walk_items(
    fs: &Arc<dyn Fs>,
    spec: &WalkSpec,
    start: Vec<PathBuf>,
    threads: usize,
    cancel: &Arc<AtomicBool>,
    progress: &Progress,
    found: &mut Take<'_>,
) {
    let filtered = spec.query.has_filters() || spec.query.content.is_some();
    // A NAS's snapshots and recycle bin aren't entered, unless the search is inside one.
    let skip_snapshots = skips_snapshots(spec);
    // Set when this walk ends (nothing more can be kept, cancelled): queued folders aren't listed.
    let stop = Arc::new(AtomicBool::new(false));
    let (work_tx, done_rx) = spawn_listers(fs, &spec.root, threads, &stop, cancel);
    let mut pending = start.len();
    for dir in start {
        let _ = work_tx.send(dir);
    }
    'walk: while pending > 0 {
        let (rel_dir, listed) = match done_rx.recv_timeout(CANCEL_POLL) {
            Ok(done) => done,
            Err(flume::RecvTimeoutError::Timeout) if !cancel.load(Ordering::Relaxed) => continue,
            Err(_) => break,
        };
        pending -= 1;
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Some(listed) = listed else {
            progress.errors.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        // The folder's path below the root with the separator after it, made once for all its
        // items.
        let prefix = if rel_dir.as_os_str().is_empty() {
            String::new()
        } else {
            let mut prefix = rel_dir.to_string_lossy().into_owned();
            prefix.push(std::path::MAIN_SEPARATOR);
            prefix
        };
        for item in listed {
            if cancel.load(Ordering::Relaxed) {
                break 'walk;
            }
            let Ok(entry) = item else {
                progress.errors.fetch_add(1, Ordering::Relaxed);
                continue;
            };
            if !spec.show_hidden && entry.is_hidden() {
                continue;
            }
            // Only enter real folders (links and junctions can form cycles), and not a NAS's
            // snapshots or recycle bin: each snapshot is a whole copy of the share.
            if entry.kind == EntryKind::Dir
                && !(skip_snapshots && crate::index::is_skipped_dir(&entry.sort_key))
            {
                pending += 1;
                let _ = work_tx.send(rel_dir.join(&*entry.name));
            }
            progress.scanned.fetch_add(1, Ordering::Relaxed);
            if (!filtered || entry_accepted(&spec.query, &entry))
                && found(Came::Listed {
                    prefix: &prefix,
                    entry: &entry,
                })
                .is_break()
            {
                progress.truncated.store(true, Ordering::Relaxed);
                break 'walk;
            }
        }
    }
    stop.store(true, Ordering::Relaxed);
}

/// What [`spawn_listers`] gives: where folders to list go, and where their listings come back.
type Listers = (
    flume::Sender<PathBuf>,
    flume::Receiver<(PathBuf, Option<Vec<io::Result<Entry>>>)>,
);

/// Starts `threads` threads listing the folders (relative to `root`) sent to them. Once `stop` or
/// `cancel` is set, they answer what's left with empty listings.
fn spawn_listers(
    fs: &Arc<dyn Fs>,
    root: &Path,
    threads: usize,
    stop: &Arc<AtomicBool>,
    cancel: &Arc<AtomicBool>,
) -> Listers {
    let (work_tx, work_rx) = flume::unbounded::<PathBuf>();
    let (done_tx, done_rx) = flume::unbounded::<(PathBuf, Option<Vec<io::Result<Entry>>>)>();
    for _ in 0..threads.max(1) {
        let (work_rx, done_tx) = (work_rx.clone(), done_tx.clone());
        let (fs, root, stop, cancel) = (
            Arc::clone(fs),
            root.to_path_buf(),
            Arc::clone(stop),
            Arc::clone(cancel),
        );
        let spawned = std::thread::Builder::new()
            .name("search-list".into())
            .spawn(move || {
                while let Ok(rel_dir) = work_rx.recv() {
                    let listed = if stop.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed) {
                        Some(Vec::new())
                    } else {
                        fs.read_dir(&root.join(&rel_dir))
                            .ok()
                            .map(Iterator::collect)
                    };
                    if done_tx.send((rel_dir, listed)).is_err() {
                        return;
                    }
                }
            });
        if let Err(err) = spawned {
            log::error!("failed to spawn search lister thread: {err}");
        }
    }
    drop((work_rx, done_tx));
    (work_tx, done_rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeFs;

    fn file(name: &str) -> Entry {
        Entry::new(name, EntryKind::File, 1, None, 0)
    }

    fn dir(name: &str) -> Entry {
        Entry::new(name, EntryKind::Dir, 0, None, 0)
    }

    /// `entry` at `rel` below the folder asked about, as an index hands it over (not kept by an
    /// id: an item changed since the build).
    fn tree_item<'a>(rel: &'a str, entry: &'a Entry) -> TreeItem<'a> {
        TreeItem {
            rel,
            name: &rel[rel.len() - entry.name.len()..],
            kind: entry.kind,
            size: entry.size,
            modified: entry.modified,
            attributes: entry.attributes,
            kept: None,
        }
    }

    /// An index that covers `at`: hands over `items` in that order and names `unindexed` as the
    /// folders it doesn't enter. `asked` counts the times it was asked about any folder.
    fn indexed(
        at: &str,
        items: Vec<(&str, Entry)>,
        unindexed: &[&str],
        asked: &Arc<AtomicU32>,
    ) -> TreeSource {
        let at = PathBuf::from(at);
        let items: Vec<(String, Entry)> = items
            .into_iter()
            .map(|(rel, entry)| (rel.to_owned(), entry))
            .collect();
        let unindexed: Vec<String> = unindexed.iter().map(|s| (*s).to_owned()).collect();
        let asked = Arc::clone(asked);
        Arc::new(
            move |root: &Path, _: bool, _: &AtomicBool, found: &mut ItemSink<'_>| {
                asked.fetch_add(1, Ordering::SeqCst);
                if root != at {
                    return None;
                }
                for (rel, entry) in &items {
                    if found(&tree_item(rel, entry)).is_break() {
                        return None;
                    }
                }
                Some(IndexedTree {
                    unindexed: unindexed.clone(),
                })
            },
        )
    }

    /// A real index of what `fs` holds below `root` (no changes since, children table built as
    /// the index service builds it), as a search source.
    fn index_of(fs: &FakeFs, root: &str, skip_build_dirs: bool) -> TreeSource {
        let mut index = crate::index::Index::build(
            fs,
            &[PathBuf::from(root)],
            2,
            &AtomicBool::new(false),
            &crate::index::BuildProgress::default(),
            &|| {},
            skip_build_dirs,
        );
        index.index_children();
        // Kept by their ids, as the index service hands them over.
        let index = Arc::new(index);
        Arc::new(
            move |dir: &Path, show_hidden: bool, cancel: &AtomicBool, found: &mut ItemSink<'_>| {
                index.items_under_kept(dir, None, show_hidden, cancel, found)
            },
        )
    }

    fn sorted(r: &SearchResults) -> Vec<String> {
        let mut found = rels(r);
        found.sort();
        found
    }

    fn collect() -> (SearchSink, flume::Receiver<SearchResults>) {
        let (tx, rx) = flume::unbounded();
        (
            Arc::new(move |r| {
                let _ = tx.send(r);
            }),
            rx,
        )
    }

    /// Waits for the final result (walk finished) of the given generation.
    fn settle(rx: &flume::Receiver<SearchResults>, generation: Gen) -> SearchResults {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let r = rx.recv_timeout(left).expect("no search result");
            if r.generation == generation && !r.searching {
                return r;
            }
        }
    }

    fn rels(r: &SearchResults) -> Vec<String> {
        r.hits.iter().map(|h| h.rel.to_string()).collect()
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn walks_subfolders_and_ranks_by_fuzzy_score() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\p", vec![dir("src"), dir("docs"), file("Cargo.toml")]);
        fs.insert_dir(
            r"C:\p\src",
            vec![file("main.rs"), file("explorer.rs"), dir("deep")],
        );
        fs.insert_dir(r"C:\p\src\deep", vec![file("explorer_test.rs")]);
        fs.insert_dir(r"C:\p\docs", vec![file("notes.md")]);
        let (sink, rx) = collect();
        let svc = SearchService::new(fs, sink);

        let g = svc.start(PathBuf::from(r"C:\p"), false, "explorer", Clock::default());
        let r = settle(&rx, g);
        assert_eq!(r.scanned, 8);
        assert_eq!(rels(&r).len(), 2);
        // Exact file name matches come first.
        assert!(rels(&r)[0].ends_with("explorer.rs"), "{:?}", rels(&r));

        // A new query does not rewalk.
        let g = svc.set_query("notes", Clock::default());
        let r = settle(&rx, g);
        assert_eq!(rels(&r), [r"docs\notes.md"]);

        // Name only: a file whose path happens to contain s-r-c does not count.
        let g = svc.set_query("src", Clock::default());
        assert_eq!(rels(&settle(&rx, g)), ["src"]);
        // Path matching only with a separator.
        let g = svc.set_query(r"src\exp", Clock::default());
        let mut found = rels(&settle(&rx, g));
        found.sort();
        assert_eq!(found, [r"src\deep\explorer_test.rs", r"src\explorer.rs"]);

        // Blank query shows nothing.
        let g = svc.set_query("", Clock::default());
        assert!(settle(&rx, g).hits.is_empty());
    }

    /// #1254: Explorer wildcards in subfolders; they filter during the walk, like `ext:`.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn wildcards_search_subfolders() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\p", vec![dir("src"), file("Cargo.toml")]);
        fs.insert_dir(r"C:\p\src", vec![file("main.rs"), file("explorer.rs")]);
        let (sink, rx) = collect();
        let svc = SearchService::new(fs, sink);
        let g = svc.start(PathBuf::from(r"C:\p"), false, "*.*", Clock::default());
        assert_eq!(settle(&rx, g).matched, 4);
        let g = svc.set_query("ex*.RS", Clock::default());
        assert_eq!(rels(&settle(&rx, g)), [r"src\explorer.rs"]);
        let g = svc.set_query("m?in.rs", Clock::default());
        assert_eq!(rels(&settle(&rx, g)), [r"src\main.rs"]);
        let g = svc.set_query("s*c", Clock::default());
        assert_eq!(rels(&settle(&rx, g)), ["src"]);
    }

    /// #1216: what appears below the root after the walk (here and in a subfolder) is found by
    /// the next search started in the box; with nothing changed, or while one search is typed,
    /// the walk is reused.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_new_search_walks_again_once_the_folder_changed() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\p", vec![dir("sub"), file("a.png")]);
        fs.insert_dir(r"C:\p\sub", vec![file("b.png")]);
        let (sink, rx) = collect();
        let svc = SearchService::new(Arc::clone(&fs) as Arc<dyn Fs>, sink);
        let root = Path::new(r"C:\p");
        let g = svc.start(root.to_path_buf(), false, "png", Clock::default());
        assert_eq!(sorted(&settle(&rx, g)), ["a.png", r"sub\b.png"]);
        let deadline = Instant::now() + Duration::from_secs(10);
        while fs.watcher_count(root) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(fs.watcher_count(root), 1, "the root is watched once walked");

        // Nothing changed: a new search reuses the walk.
        let listed = fs.read_dir_calls();
        settle(&rx, svc.set_query("", Clock::default()));
        let g = svc.set_query("png", Clock::default());
        assert_eq!(sorted(&settle(&rx, g)), ["a.png", r"sub\b.png"]);
        assert_eq!(fs.read_dir_calls(), listed, "no rewalk");

        // Added to what each folder holds.
        fs.insert_dir(r"C:\p", vec![file("new.png")]);
        fs.insert_dir(r"C:\p\sub", vec![file("c.png")]);
        fs.emit_changed(root, &["new.png"]);
        // Still typing the same search: no rewalk on each key.
        let g = svc.set_query("pn", Clock::default());
        assert_eq!(sorted(&settle(&rx, g)), ["a.png", r"sub\b.png"]);
        assert_eq!(fs.read_dir_calls(), listed, "no rewalk while typing");
        // A new search: walked again, the new items found.
        settle(&rx, svc.set_query("", Clock::default()));
        let g = svc.set_query("png", Clock::default());
        assert_eq!(
            sorted(&settle(&rx, g)),
            ["a.png", "new.png", r"sub\b.png", r"sub\c.png"]
        );
    }

    /// #217: Chinese names are found by their pinyin, full or initials, Simplified and
    /// Traditional; a hit matched through several spellings is listed and counted once.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn chinese_names_are_found_by_pinyin() {
        let fs = FakeFs::new();
        fs.insert_dir(
            r"C:\p",
            vec![dir("文档"), file("bg.png"), file("银行流水.xlsx")],
        );
        fs.insert_dir(r"C:\p\文档", vec![file("报告.docx"), file("報告.pdf")]);
        let (sink, rx) = collect();
        let svc = SearchService::new(fs, sink);
        let g = svc.start(PathBuf::from(r"C:\p"), false, "bg", Clock::default());
        let r = settle(&rx, g);
        assert_eq!(sorted(&r), ["bg.png", r"文档\報告.pdf", r"文档\报告.docx"]);
        assert_eq!(r.matched, 3, "each hit once");
        let g = svc.set_query("yinhang", Clock::default());
        assert_eq!(rels(&settle(&rx, g)), ["银行流水.xlsx"]);
        let g = svc.set_query("wendang", Clock::default());
        assert_eq!(rels(&settle(&rx, g)), ["文档"]);
        let g = svc.set_query("报告", Clock::default());
        assert_eq!(rels(&settle(&rx, g)), [r"文档\报告.docx"]);
        // Filters alone match every item, spellings' too: still counted once.
        let g = svc.set_query("ext:pdf", Clock::default());
        let r = settle(&rx, g);
        assert_eq!(rels(&r), [r"文档\報告.pdf"]);
        assert_eq!(r.matched, 1);
    }

    /// #396: an exact search lists the names as typed; a similar one lists them first and the
    /// fuzzy matches after them, counted in `similar`. Switching only reparses, no rewalk.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn exact_search_then_similar_ones_after_it() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\v", vec![dir("tools"), file("vacation_list_drive.txt")]);
        fs.insert_dir(
            r"C:\v\tools",
            vec![file("validrive.exe"), file("other.txt")],
        );
        let (sink, rx) = collect();
        let svc = SearchService::new(Arc::clone(&fs) as Arc<dyn Fs>, sink);
        let query = |text: &str, names: NameMatch| Query {
            names,
            ..Query::parse(text, Clock::default())
        };
        let g = svc.start_parsed(
            PathBuf::from(r"C:\v"),
            false,
            query("validrive", NameMatch::Exact),
        );
        let r = settle(&rx, g);
        assert_eq!(rels(&r), [r"tools\validrive.exe"]);
        assert_eq!((r.similar, r.matched), (0, 1));
        let listed = fs.read_dir_calls();

        let g = svc.set_parsed(query("validrive", NameMatch::Similar));
        let r = settle(&rx, g);
        assert_eq!(
            rels(&r),
            [r"tools\validrive.exe", "vacation_list_drive.txt"]
        );
        assert_eq!(r.similar, 1);
        // Back to exact.
        let g = svc.set_parsed(query("validrive", NameMatch::Exact));
        assert_eq!(rels(&settle(&rx, g)), [r"tools\validrive.exe"]);
        assert_eq!(fs.read_dir_calls(), listed, "no rewalk");

        // Short terms are substrings for both: nothing similar. A path query matches the path.
        let g = svc.set_parsed(query("va", NameMatch::Similar));
        let r = settle(&rx, g);
        assert_eq!(r.similar, 0, "{:?}", rels(&r));
        let g = svc.set_parsed(query(r"tls\valid", NameMatch::Exact));
        assert!(settle(&rx, g).hits.is_empty());
        let g = svc.set_parsed(query(r"tls\valid", NameMatch::Similar));
        let r = settle(&rx, g);
        assert_eq!(
            (rels(&r), r.similar),
            (vec![r"tools\validrive.exe".to_owned()], 1)
        );
    }

    /// #1648: names with a full-width mark or an emoji that end with the text typed are exact
    /// matches, not similar ones.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn non_ascii_names_ending_with_the_text_are_exact_matches() {
        let fs = FakeFs::new();
        fs.insert_dir(
            r"C:\v",
            vec![
                file("72_娜维娅！_x.png"),
                file("4_🌷_x.png"),
                file("plain.png"),
                file("other.txt"),
            ],
        );
        let (sink, rx) = collect();
        let svc = SearchService::new(fs, sink);
        let query = Query {
            names: NameMatch::Similar,
            ..Query::parse(".png", Clock::default())
        };
        let g = svc.start_parsed(PathBuf::from(r"C:\v"), false, query);
        let r = settle(&rx, g);
        assert_eq!(sorted(&r), ["4_🌷_x.png", "72_娜维娅！_x.png", "plain.png"]);
        assert_eq!(r.similar, 0, "all three have the text as typed");
    }

    /// A tab that never searches has no search thread, and what it is told before its first search
    /// (stop on leaving a folder, a query) queues nothing.
    #[test]
    fn no_thread_until_the_first_search() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\p", vec![file("notes.md")]);
        let (sink, rx) = collect();
        let svc = SearchService::new(fs, sink);
        svc.stop();
        svc.set_query("notes", Clock::default());
        assert!(svc.unstarted.lock().is_some(), "no thread yet");
        assert!(svc.cmd.is_empty(), "nothing queued");
        let g = svc.start(PathBuf::from(r"C:\p"), false, "notes", Clock::default());
        assert!(svc.unstarted.lock().is_none());
        assert_eq!(rels(&settle(&rx, g)), ["notes.md"]);
    }

    /// The point of the design: a permanently hung folder under the root (dead network drive)
    /// does not block the caller, and searching another root still returns results.
    #[test]
    fn hung_folder_does_not_block_new_search() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\slow", vec![file("a.txt")]);
        fs.hang(r"C:\slow");
        fs.insert_dir(r"C:\fast", vec![file("target.txt")]);
        let (sink, rx) = collect();
        let svc = SearchService::new(Arc::clone(&fs) as Arc<dyn Fs>, sink);

        let started = Instant::now();
        let _stuck = svc.start(PathBuf::from(r"C:\slow"), false, "a", Clock::default());
        let g = svc.start(PathBuf::from(r"C:\fast"), false, "target", Clock::default());
        assert!(started.elapsed() < Duration::from_millis(50));
        let r = settle(&rx, g);
        assert_eq!(rels(&r), ["target.txt"]);
        fs.release_all();
    }

    /// A NAS keeps a whole copy of the share for every snapshot: searching the share finds the
    /// snapshot folder itself, but walks and reads nothing inside one.
    #[test]
    #[cfg_attr(not(windows), ignore = "UNC paths")]
    fn snapshots_on_a_share_are_not_walked() {
        let fs = FakeFs::new();
        let snapshot = "GMT+08-2026.10.13-08.00.02";
        fs.insert_dir(
            r"\\nas\dad",
            vec![
                dir("#snapshot"),
                dir("docs"),
                dir("@GMT-2026.10.13-00.00.00"),
            ],
        );
        fs.insert_dir(r"\\nas\dad\#snapshot", vec![dir(snapshot)]);
        for folder in [
            format!(r"\\nas\dad\#snapshot\{snapshot}"),
            r"\\nas\dad\@GMT-2026.10.13-00.00.00".to_owned(),
            r"\\nas\dad\docs".to_owned(),
        ] {
            fs.insert_dir(&folder, vec![file("plan.txt")]);
            fs.set_content(format!(r"{folder}\plan.txt"), b"budget".to_vec());
        }
        let (sink, rx) = collect();
        let svc = SearchService::new(Arc::clone(&fs) as Arc<dyn Fs>, sink);
        let g = svc.start(PathBuf::from(r"\\nas\dad"), false, "plan", Clock::default());
        assert_eq!(rels(&settle(&rx, g)), [r"docs\plan.txt"]);
        let g = svc.set_query("#snapshot", Clock::default());
        assert_eq!(rels(&settle(&rx, g)), ["#snapshot"]);
        let g = svc.start(
            PathBuf::from(r"\\nas\dad"),
            false,
            "content:budget",
            Clock::default(),
        );
        let r = settle(&rx, g);
        assert_eq!((rels(&r), r.read), (vec![r"docs\plan.txt".to_owned()], 1));
    }

    /// Below a folder an index covers, a search takes the items from the index: nothing is
    /// listed, and a content search opens only the files that qualify, on a network folder as on
    /// a local one. Folders no index covers are walked.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn indexed_folders_are_not_walked() {
        let fs = FakeFs::new();
        fs.insert_dir(r"\\nas\s", vec![dir("docs")]);
        fs.insert_dir(r"\\nas\s\docs", vec![file("plan.txt"), file("pic.jpg")]);
        fs.set_content(r"\\nas\s\docs\plan.txt", b"budget".to_vec());
        fs.insert_dir(r"C:\local", vec![dir("docs")]);
        fs.insert_dir(r"C:\local\docs", vec![file("plan.txt"), file("pic.jpg")]);
        fs.set_content(r"C:\local\docs\plan.txt", b"budget".to_vec());
        fs.insert_dir(r"C:\other", vec![file("plan.txt")]);
        let items = || {
            vec![
                ("docs", dir("docs")),
                (r"docs\plan.txt", file("plan.txt")),
                (r"docs\pic.jpg", file("pic.jpg")),
            ]
        };
        let asked = Arc::new(AtomicU32::new(0));
        let share = indexed(r"\\nas\s", items(), &[], &asked);
        let local = indexed(r"C:\local", items(), &[], &asked);
        let source: TreeSource = Arc::new(
            move |root: &Path, show_hidden: bool, cancel: &AtomicBool, found: &mut ItemSink<'_>| {
                share(root, show_hidden, cancel, &mut *found)
                    .or_else(|| local(root, show_hidden, cancel, found))
            },
        );
        let (sink, rx) = collect();
        let svc = SearchService::with_index(Arc::clone(&fs) as Arc<dyn Fs>, sink, Some(source));
        let g = svc.start(PathBuf::from(r"\\nas\s"), false, "plan", Clock::default());
        assert_eq!(rels(&settle(&rx, g)), [r"docs\plan.txt"]);
        let g = svc.start(
            PathBuf::from(r"\\nas\s"),
            false,
            "content:budget",
            Clock::default(),
        );
        let r = settle(&rx, g);
        assert_eq!((rels(&r), r.read), (vec![r"docs\plan.txt".to_owned()], 1));
        assert_eq!(fs.read_dir_calls(), 0, "the share was never listed");

        let g = svc.start(PathBuf::from(r"C:\local"), false, "plan", Clock::default());
        assert_eq!(rels(&settle(&rx, g)), [r"docs\plan.txt"]);
        assert_eq!(fs.read_dir_calls(), 0, "the local folder was never listed");
        let asked_before = asked.load(Ordering::SeqCst);
        let g = svc.start(
            PathBuf::from(r"C:\local"),
            false,
            "content:budget",
            Clock::default(),
        );
        let r = settle(&rx, g);
        assert_eq!((rels(&r), r.read), (vec![r"docs\plan.txt".to_owned()], 1));
        assert_eq!(fs.read_dir_calls(), 0, "nor for a content search");
        assert!(asked.load(Ordering::SeqCst) > asked_before);

        let g = svc.start(PathBuf::from(r"C:\other"), false, "plan", Clock::default());
        assert_eq!(rels(&settle(&rx, g)), ["plan.txt"]);
        assert_eq!(fs.read_dir_calls(), 1, "no index covers it: walked");
    }

    /// An index that can't stand in (not current, its children table not built, not covering the
    /// folder) answers `None` without handing anything over, and the search walks it all.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn without_a_current_index_the_folder_is_walked() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\big", vec![dir("a"), file("plan.txt")]);
        fs.insert_dir(r"C:\big\a", vec![file("plan-a.txt")]);
        let asked = Arc::new(AtomicU32::new(0));
        let source = indexed(r"C:\elsewhere", vec![], &[], &asked);
        let (sink, rx) = collect();
        let svc = SearchService::with_index(Arc::clone(&fs) as Arc<dyn Fs>, sink, Some(source));
        let g = svc.start(PathBuf::from(r"C:\big"), false, "plan", Clock::default());
        let r = settle(&rx, g);
        assert_eq!(sorted(&r), [r"a\plan-a.txt", "plan.txt"]);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        assert_eq!((fs.read_dir_calls(), r.scanned), (2, 3));
    }

    /// Folders the index doesn't enter (build folders, exclusions) are walked on top of what the
    /// index has, so a search there still finds what's inside them.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn folders_the_index_skips_are_walked() {
        let fs = FakeFs::new();
        fs.insert_dir(r"\\nas\s\node_modules", vec![file("plan-lib.js")]);
        let source = indexed(
            r"\\nas\s",
            vec![
                ("plan.txt", file("plan.txt")),
                ("node_modules", dir("node_modules")),
            ],
            &["node_modules"],
            &Arc::new(AtomicU32::new(0)),
        );
        let (sink, rx) = collect();
        let svc = SearchService::with_index(Arc::clone(&fs) as Arc<dyn Fs>, sink, Some(source));
        let g = svc.start(PathBuf::from(r"\\nas\s"), false, "plan", Clock::default());
        assert_eq!(
            sorted(&settle(&rx, g)),
            [r"node_modules\plan-lib.js", "plan.txt"]
        );
        assert_eq!(fs.read_dir_calls(), 1, "only the skipped folder is listed");
    }

    /// #1216: the root's own items come from the listing its pane shows, not from the index,
    /// which doesn't have a file just made there yet. Deeper folders still come from the index,
    /// and nothing is listed from the disk.
    #[test]
    fn the_panes_listing_stands_in_for_the_roots_items_in_the_index() {
        let fs = FakeFs::new();
        let source = indexed(
            r"C:\s",
            vec![
                ("a.txt", file("a.txt")),
                ("sub", dir("sub")),
                (r"sub\a-sub.txt", file("a-sub.txt")),
            ],
            &[],
            &Arc::new(AtomicU32::new(0)),
        );
        let (sink, rx) = collect();
        let svc = SearchService::with_index(Arc::clone(&fs) as Arc<dyn Fs>, sink, Some(source));
        let listing: RootListing = Arc::new(vec![file("a.txt"), file("a - Copy.txt"), dir("sub")]);
        let g = svc.start_listed(
            PathBuf::from(r"C:\s"),
            false,
            Query::parse("a", Clock::default()),
            Some(Arc::clone(&listing)),
        );
        let r = settle(&rx, g);
        assert_eq!(
            sorted(&r),
            ["a - Copy.txt", "a.txt", r"sub\a-sub.txt"],
            "each first-level item once, the new one too"
        );
        assert_eq!(r.scanned, 4, "the three listed items and the one below");
        assert_eq!(fs.read_dir_calls(), 0, "the folder was never listed");
        // The search let go of the pane's list once it had its items.
        assert_eq!(Arc::strong_count(&listing), 1);

        // Without a listing the index decides, as before.
        let g = svc.start(PathBuf::from(r"C:\s"), false, "a", Clock::default());
        assert_eq!(sorted(&settle(&rx, g)), ["a.txt", r"sub\a-sub.txt"]);
    }

    /// Without an index the walk starts in the listing's folders instead of listing the root
    /// again; hidden items stay out unless shown.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_walk_given_the_panes_listing_does_not_list_the_root() {
        let fs = FakeFs::new();
        // What the disk holds is older than the pane's list.
        fs.insert_dir(r"C:\p", vec![dir("sub")]);
        fs.insert_dir(r"C:\p\sub", vec![file("b.png")]);
        let hidden = Entry::new("h.png", EntryKind::File, 1, None, 0x2);
        let listing: RootListing = Arc::new(vec![dir("sub"), file("a.png"), hidden]);
        let (sink, rx) = collect();
        let svc = SearchService::new(Arc::clone(&fs) as Arc<dyn Fs>, sink);
        let g = svc.start_listed(
            PathBuf::from(r"C:\p"),
            false,
            Query::parse("png", Clock::default()),
            Some(Arc::clone(&listing)),
        );
        assert_eq!(sorted(&settle(&rx, g)), ["a.png", r"sub\b.png"]);
        assert_eq!(fs.read_dir_calls(), 1, "only the subfolder was listed");
        let g = svc.start_listed(
            PathBuf::from(r"C:\p"),
            true,
            Query::parse("png", Clock::default()),
            Some(listing),
        );
        assert_eq!(sorted(&settle(&rx, g)), ["a.png", "h.png", r"sub\b.png"]);
    }

    /// #1216 stays: a search started after the folder changed walks again, and takes the root's
    /// items from the listing handed with that query.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_new_search_after_a_change_takes_the_current_listing() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\p", vec![dir("sub"), file("a.png")]);
        fs.insert_dir(r"C:\p\sub", vec![file("b.png")]);
        let (sink, rx) = collect();
        let svc = SearchService::new(Arc::clone(&fs) as Arc<dyn Fs>, sink);
        let root = Path::new(r"C:\p");
        let png = || Query::parse("png", Clock::default());
        let listing: RootListing = Arc::new(vec![dir("sub"), file("a.png")]);
        let g = svc.start_listed(root.to_path_buf(), false, png(), Some(listing));
        assert_eq!(sorted(&settle(&rx, g)), ["a.png", r"sub\b.png"]);
        let deadline = Instant::now() + Duration::from_secs(10);
        while fs.watcher_count(root) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(fs.watcher_count(root), 1, "the root is watched once walked");

        // A copy is made; the pane's list has it, the disk's listing is not what is used.
        fs.emit_changed(root, &["a - Copy.png"]);
        let now: RootListing = Arc::new(vec![dir("sub"), file("a.png"), file("a - Copy.png")]);
        settle(
            &rx,
            svc.set_listed(Query::parse("", Clock::default()), None),
        );
        let g = svc.set_listed(png(), Some(now));
        assert_eq!(
            sorted(&settle(&rx, g)),
            ["a - Copy.png", "a.png", r"sub\b.png"]
        );
    }

    /// From a real index of the same tree, a search finds exactly what the walk finds: hidden
    /// items only when shown, links listed but not entered, snapshots and the recycle bin not
    /// entered, build folders (not in the index) walked, and the same filters. Every hit shows the
    /// attribute letters a walk shows; cloud placeholders come as placeholders, and a content
    /// search never reads them: it reads the same files either way.
    #[test]
    #[expect(clippy::too_many_lines, reason = "one tree, every query compared")]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn the_index_finds_what_the_walk_finds() {
        let fs = FakeFs::new();
        let attrs = |e: Entry, attributes: u32| Entry { attributes, ..e };
        let when = |e: Entry, secs: u64| Entry {
            modified: Some(std::time::UNIX_EPOCH + Duration::from_secs(secs)),
            ..e
        };
        let sized = |e: Entry, size: u64| Entry { size, ..e };
        fs.insert_dir(
            r"C:\t",
            vec![
                dir("docs"),
                attrs(dir("secret"), 0x2),
                Entry::new("loop", EntryKind::Link { is_dir: true }, 0, None, 0),
                dir("#snapshot"),
                dir("$RECYCLE.BIN"),
                dir("node_modules"),
                attrs(file("hidden-plan.txt"), 0x2),
                when(sized(file("plan.txt"), 10), 1_700_000_000),
            ],
        );
        fs.insert_dir(
            r"C:\t\docs",
            vec![
                when(sized(file("plan-big.txt"), 5_000_000), 1_600_000_000),
                when(sized(file("photo-plan.jpg"), 2_000), 1_750_000_000),
                dir("plan-folder"),
                // Online-only (OneDrive) and offline (moved to other storage).
                attrs(sized(file("plan-cloud.txt"), 10), 0x40_0000 | 0x20),
                attrs(sized(file("plan-offline.txt"), 10), 0x1000),
                // Read-only, system, archive, compressed (not shown).
                attrs(file("plan-ro.txt"), 0x1 | 0x20),
                attrs(file("plan-sys.dll"), 0x4 | 0x20 | 0x800),
                attrs(file("plan-all.txt"), 0x1 | 0x2 | 0x4 | 0x20),
            ],
        );
        fs.insert_dir(r"C:\t\docs\plan-folder", vec![file("inner.md")]);
        fs.insert_dir(r"C:\t\secret", vec![file("plan-secret.txt")]);
        fs.insert_dir(r"C:\t\loop", vec![file("plan-loop.txt")]);
        fs.insert_dir(r"C:\t\#snapshot", vec![file("plan-old.txt")]);
        fs.insert_dir(r"C:\t\$RECYCLE.BIN", vec![file("plan-gone.txt")]);
        fs.insert_dir(r"C:\t\node_modules", vec![file("plan-lib.js")]);
        for path in [
            r"C:\t\plan.txt",
            r"C:\t\hidden-plan.txt",
            r"C:\t\docs\plan-cloud.txt",
            r"C:\t\docs\plan-offline.txt",
            r"C:\t\docs\plan-folder\inner.md",
            r"C:\t\secret\plan-secret.txt",
            r"C:\t\node_modules\plan-lib.js",
        ] {
            fs.set_content(path, b"the budget for this year".to_vec());
        }
        let source = index_of(&fs, r"C:\t", true);
        // What a hit shows: where, its attribute letters, whether it's a placeholder, the line.
        let shown = |r: &SearchResults| {
            let mut hits: Vec<(String, &str, bool, Option<String>)> = r
                .hits
                .iter()
                .map(|h| {
                    (
                        h.rel.to_string(),
                        h.entry.attribute_letters(),
                        h.entry.is_cloud_placeholder(),
                        h.snippet.as_deref().map(str::to_owned),
                    )
                })
                .collect();
            hits.sort();
            hits
        };
        let (sink, rx) = collect();
        let walk = SearchService::new(Arc::clone(&fs) as Arc<dyn Fs>, sink);
        let (sink, irx) = collect();
        let index = SearchService::with_index(Arc::clone(&fs) as Arc<dyn Fs>, sink, Some(source));
        let root = || PathBuf::from(r"C:\t");
        for query in [
            "plan",
            "plan type:image",
            "plan ext:txt",
            "plan size:>1mb",
            "plan dm:<2021-01-01",
            "dm:>2024-01-01",
            "type:folder",
            "file:",
            "ext:md",
            r"docs\plan",
            "content:budget",
            "plan content:budget",
        ] {
            for show_hidden in [false, true] {
                let g = walk.start(root(), show_hidden, query, Clock::default());
                let walked = settle(&rx, g);
                let listed = fs.read_dir_calls();
                let g = index.start(root(), show_hidden, query, Clock::default());
                let from_index = settle(&irx, g);
                let case = format!("{query:?}, hidden shown: {show_hidden}");
                assert_eq!(shown(&from_index), shown(&walked), "{case}");
                assert_eq!(from_index.read, walked.read, "files read: {case}");
                assert_eq!(
                    fs.read_dir_calls() - listed,
                    1,
                    "only node_modules is listed ({case})"
                );
                let placeholder = shown(&from_index)
                    .into_iter()
                    .find(|(rel, ..)| rel == r"docs\plan-cloud.txt");
                if query == "plan" {
                    assert!(
                        placeholder.as_ref().is_some_and(|(_, _, cloud, _)| *cloud),
                        "{case}"
                    );
                }
                if query.contains("content:") {
                    assert!(placeholder.is_none(), "a placeholder was read ({case})");
                    assert!(!from_index.hits.is_empty(), "{case}");
                }
            }
        }
    }

    /// A new search stops the index's pass of the last one: a source that never ends on its own
    /// sees the search stop asking.
    #[test]
    fn a_new_search_stops_the_index_pass() {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\next", vec![file("plan.txt")]);
        let (ended_tx, ended_rx) = flume::bounded::<()>(1);
        let source: TreeSource = Arc::new(
            move |root: &Path, _: bool, cancel: &AtomicBool, found: &mut ItemSink<'_>| {
                if root != Path::new(r"C:\endless") {
                    return None;
                }
                let mut i = 0u64;
                loop {
                    let name = format!("f{i}.txt");
                    let entry = file(&name);
                    if cancel.load(Ordering::Relaxed) || found(&tree_item(&name, &entry)).is_break()
                    {
                        let _ = ended_tx.try_send(());
                        return None;
                    }
                    i += 1;
                    std::thread::sleep(Duration::from_millis(1));
                }
            },
        );
        let (sink, rx) = collect();
        let svc = SearchService::with_index(Arc::clone(&fs) as Arc<dyn Fs>, sink, Some(source));
        let _endless = svc.start(PathBuf::from(r"C:\endless"), false, "f1", Clock::default());
        std::thread::sleep(Duration::from_millis(50));
        let g = svc.start(PathBuf::from(r"C:\next"), false, "plan", Clock::default());
        assert!(
            ended_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "the pass went on"
        );
        assert_eq!(rels(&settle(&rx, g)), ["plan.txt"]);
    }

    /// #1912: every item below the root is kept, past the two million a search used to stop at,
    /// and counted while kept; once the search ends, all of it is let go.
    #[test]
    fn every_item_is_kept_and_let_go_when_the_search_ends() {
        // One more than the cap searches had.
        const ITEMS: u64 = 2_000_001;
        let fs = FakeFs::new();
        let source: TreeSource = Arc::new(
            move |root: &Path, _: bool, cancel: &AtomicBool, found: &mut ItemSink<'_>| {
                if root != Path::new(r"C:\huge") {
                    return None;
                }
                let mut rel = String::new();
                for i in 0..ITEMS {
                    rel.clear();
                    let _ =
                        std::fmt::Write::write_fmt(&mut rel, format_args!(r"d{}\f{i}.txt", i % 7));
                    let item = TreeItem {
                        rel: &rel,
                        name: &rel[3..],
                        kind: EntryKind::File,
                        size: 1,
                        modified: None,
                        attributes: 0,
                        kept: None,
                    };
                    if cancel.load(Ordering::Relaxed) || found(&item).is_break() {
                        return None;
                    }
                }
                Some(IndexedTree::default())
            },
        );
        let (sink, rx) = collect();
        let svc = SearchService::with_index(Arc::clone(&fs) as Arc<dyn Fs>, sink, Some(source));
        let g = svc.start(PathBuf::from(r"C:\huge"), false, "txt", Clock::default());
        let deadline = Instant::now() + Duration::from_secs(120);
        let r = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let r = rx.recv_timeout(left).expect("no search result");
            if r.generation == g && !r.searching {
                break r;
            }
        };
        assert_eq!((u64::from(r.matched), r.scanned), (ITEMS, ITEMS));
        assert!(!r.truncated);
        assert_eq!(r.hits.len(), MAX_HITS);
        assert!(
            r.hits
                .iter()
                .all(|h| h.rel.ends_with(".txt") && h.rel.len() > h.entry.name.len())
        );
        assert_eq!(svc.footprint().items(), ITEMS);
        assert!(svc.footprint().bytes() > 0);

        svc.stop();
        while svc.footprint().items() != 0 {
            assert!(
                Instant::now() < deadline,
                "the ended search still holds its items"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(svc.footprint().bytes(), 0);
    }

    /// Searching inside a snapshot folder on purpose finds what's in it.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_search_inside_a_snapshot_folder_walks_it() {
        let fs = FakeFs::new();
        let snapshot = "GMT+08-2026.10.13-08.00.02";
        fs.insert_dir(
            format!(r"\\nas\dad\#snapshot\{snapshot}"),
            vec![file("plan.txt")],
        );
        let (sink, rx) = collect();
        let svc = SearchService::new(Arc::clone(&fs) as Arc<dyn Fs>, sink);
        let g = svc.start(
            PathBuf::from(r"\\nas\dad\#snapshot"),
            false,
            "plan",
            Clock::default(),
        );
        assert_eq!(rels(&settle(&rx, g)), [format!(r"{snapshot}\plan.txt")]);
    }

    /// A cancelled walk returns even while every lister is stuck on a share that never answers.
    #[test]
    fn a_cancelled_walk_does_not_wait_for_stuck_listings() {
        let fs = FakeFs::new();
        fs.insert_dir(r"\\nas\s", vec![dir("a")]);
        fs.hang(r"\\nas\s");
        let spec = WalkSpec {
            root: PathBuf::from(r"\\nas\s"),
            show_hidden: false,
            query: Query::parse("x", Clock::default()),
            index: None,
            media_meta_cache: None,
            root_items: parking_lot::Mutex::new(None),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = flume::bounded(1);
        {
            let fs = Arc::clone(&fs) as Arc<dyn Fs>;
            let cancel = Arc::clone(&cancel);
            std::thread::spawn(move || {
                walk_items(
                    &fs,
                    &spec,
                    vec![PathBuf::new()],
                    NET_THREADS,
                    &cancel,
                    &Progress::default(),
                    &mut |_| ControlFlow::Continue(()),
                );
                let _ = tx.send(());
            });
        }
        std::thread::sleep(Duration::from_millis(50));
        cancel.store(true, Ordering::Relaxed);
        assert!(
            rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "the walk waited for the stuck listing"
        );
        fs.release_all();
    }

    /// On a file server several folders are listed at once: a slow one doesn't hold up the rest.
    #[test]
    #[cfg_attr(not(windows), ignore = "UNC paths")]
    fn network_folders_are_listed_several_at_once() {
        let fs = FakeFs::new();
        fs.insert_dir(r"\\nas\s", vec![dir("slow"), dir("a"), dir("b")]);
        fs.insert_dir(r"\\nas\s\slow", vec![file("late.txt")]);
        fs.insert_dir(r"\\nas\s\a", vec![file("one.txt")]);
        fs.insert_dir(r"\\nas\s\b", vec![file("two.txt")]);
        fs.hang(r"\\nas\s\slow");
        let (sink, rx) = collect();
        let svc = SearchService::new(Arc::clone(&fs) as Arc<dyn Fs>, sink);
        let g = svc.start(PathBuf::from(r"\\nas\s"), false, "txt", Clock::default());
        let deadline = Instant::now() + Duration::from_secs(5);
        while fs.read_dir_calls() < 4 {
            assert!(
                Instant::now() < deadline,
                "the other folders wait for the slow one"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        fs.release_all();
        let mut found = rels(&settle(&rx, g));
        found.sort();
        assert_eq!(found, [r"a\one.txt", r"b\two.txt", r"slow\late.txt"]);
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn filters_apply_while_walking_and_rewalk_when_changed() {
        let fs = FakeFs::new();
        fs.insert_dir(
            r"C:\f",
            vec![dir("pics"), file("notes.txt"), file("song.mp3")],
        );
        fs.insert_dir(r"C:\f\pics", vec![file("cat.jpg"), file("cat.txt")]);
        let (sink, rx) = collect();
        let svc = SearchService::new(Arc::clone(&fs) as Arc<dyn Fs>, sink);
        let g = svc.start(
            PathBuf::from(r"C:\f"),
            false,
            "cat type:image",
            Clock::default(),
        );
        assert_eq!(rels(&settle(&rx, g)), [r"pics\cat.jpg"]);
        let walks = fs.read_dir_calls();
        // Filters alone list everything that passes them.
        let g = svc.set_query("type:image", Clock::default());
        assert_eq!(rels(&settle(&rx, g)), [r"pics\cat.jpg"]);
        assert_eq!(fs.read_dir_calls(), walks, "same filters: no rewalk");
        let g = svc.set_query("cat ext:txt", Clock::default());
        assert_eq!(rels(&settle(&rx, g)), [r"pics\cat.txt"]);
        assert!(fs.read_dir_calls() > walks, "new filters walk again");
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn content_search_reads_files_and_keeps_the_line() {
        let fs = FakeFs::new();
        let mut big = file("big.log");
        big.size = 1 << 40;
        let cloud = Entry::new("cloud.txt", EntryKind::File, 10, None, 0x40_0000);
        fs.insert_dir(
            r"C:\c",
            vec![dir("sub"), file("a.txt"), file("b.txt"), big, cloud],
        );
        fs.insert_dir(r"C:\c\sub", vec![file("deep.md")]);
        fs.set_content(r"C:\c\a.txt", b"nothing here".to_vec());
        fs.set_content(r"C:\c\b.txt", b"one\n  Invoice 42 due\n".to_vec());
        fs.set_content(r"C:\c\sub\deep.md", b"see INVOICE list".to_vec());
        fs.set_content(r"C:\c\big.log", b"invoice".to_vec());
        fs.set_content(r"C:\c\cloud.txt", b"invoice".to_vec());
        let (sink, rx) = collect();
        let svc = SearchService::new(fs, sink);
        let g = svc.start(
            PathBuf::from(r"C:\c"),
            false,
            r#"content:"invoice""#,
            Clock::default(),
        );
        let r = settle(&rx, g);
        assert!(r.contents);
        let mut found: Vec<(String, String)> = r
            .hits
            .iter()
            .map(|h| (h.rel.to_string(), h.snippet.as_deref().unwrap().to_string()))
            .collect();
        found.sort();
        assert_eq!(
            found,
            [
                ("b.txt".to_string(), "Invoice 42 due".to_string()),
                ("big.log".to_string(), "invoice".to_string()),
                (r"sub\deep.md".to_string(), "see INVOICE list".to_string()),
            ],
            "the cloud placeholder is never read"
        );
        assert_eq!((r.read, r.unread), (4, 0));
        // Name text narrows which files are opened.
        let g = svc.set_query("deep content:invoice", Clock::default());
        assert_eq!(rels(&settle(&rx, g)), [r"sub\deep.md"]);
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn content_search_finds_text_inside_documents_only_when_asked() {
        let fs = FakeFs::new();
        fs.insert_dir(
            r"C:\d",
            vec![
                file("letter.docx"),
                file("scan.pdf"),
                file("invoice-list.txt"),
                file("old.doc"),
            ],
        );
        fs.set_content(
            r"C:\d\letter.docx",
            crate::office::fixtures::docx("<w:p><w:r><w:t>Please pay invoice 7</w:t></w:r></w:p>"),
        );
        fs.set_content(
            r"C:\d\scan.pdf",
            crate::pdf_text::fixtures::pdf(&[&["page one"], &["發票 invoice 8"]], true),
        );
        fs.set_content(r"C:\d\invoice-list.txt", b"nothing".to_vec());
        fs.set_content(r"C:\d\old.doc", b"invoice".to_vec());
        let (sink, rx) = collect();
        let svc = SearchService::new(fs, sink);
        let g = svc.start(
            PathBuf::from(r"C:\d"),
            false,
            "content:invoice",
            Clock::default(),
        );
        let r = settle(&rx, g);
        let mut found: Vec<(String, String)> = r
            .hits
            .iter()
            .map(|h| (h.rel.to_string(), h.snippet.as_deref().unwrap().to_string()))
            .collect();
        found.sort();
        assert_eq!(
            found,
            [
                (
                    "letter.docx".to_string(),
                    "Please pay invoice 7".to_string()
                ),
                ("scan.pdf".to_string(), "發票 invoice 8".to_string()),
            ],
            "the old binary format isn't read"
        );
        assert_eq!(r.read, 3);
        // A name search never opens files: only the name matches, without a snippet.
        let g = svc.set_query("invoice", Clock::default());
        let r = settle(&rx, g);
        assert_eq!(rels(&r), ["invoice-list.txt"]);
        assert!(r.hits.iter().all(|h| h.snippet.is_none()));
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn skips_hidden_and_links() {
        let fs = FakeFs::new();
        let hidden = Entry::new("secret", EntryKind::Dir, 0, None, 0x2);
        let link = Entry::new("loop", EntryKind::Link { is_dir: true }, 0, None, 0);
        fs.insert_dir(r"C:\r", vec![hidden, link, file("keep.txt")]);
        fs.insert_dir(r"C:\r\secret", vec![file("keep_hidden.txt")]);
        fs.insert_dir(r"C:\r\loop", vec![file("keep_loop.txt")]);
        let (sink, rx) = collect();
        let svc = SearchService::new(fs, sink);
        let g = svc.start(PathBuf::from(r"C:\r"), false, "keep", Clock::default());
        assert_eq!(rels(&settle(&rx, g)), ["keep.txt"]);
        let g = svc.start(PathBuf::from(r"C:\r"), true, "keep", Clock::default());
        let mut found = rels(&settle(&rx, g));
        found.sort();
        assert_eq!(found, ["keep.txt", r"secret\keep_hidden.txt"]);
    }

    /// Content search over a few hundred generated documents on disk, timed. Run with
    /// `cargo nextest run -p arke-core --run-ignored only --no-capture content_search_benchmark`.
    #[test]
    #[ignore = "benchmark"]
    #[expect(
        clippy::print_stderr,
        clippy::too_many_lines,
        clippy::format_collect,
        reason = "a benchmark run by hand prints its timings"
    )]
    fn content_search_benchmark() {
        use crate::office::fixtures as office;
        use crate::pdf_text::fixtures::pdf;
        use std::fmt::Write as _;
        let tmp_dir = tempfile::tempdir().unwrap();
        let root = tmp_dir.path().to_path_buf();
        let words = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu";
        let started = Instant::now();
        let mut bytes = 0_usize;
        let mut write = |name: String, data: Vec<u8>| {
            bytes += data.len();
            std::fs::write(root.join(name), data).unwrap();
        };
        for i in 0..100 {
            // The needle sits at the end of every tenth file, so the rest are read whole.
            let needle = if i % 10 == 0 { "needle" } else { "" };
            let mut body = String::new();
            for p in 0..200 {
                let _ = write!(body, "<w:p><w:r><w:t>{words} {p}</w:t></w:r></w:p>");
            }
            let _ = write!(body, "<w:p><w:r><w:t>end {needle}</w:t></w:r></w:p>");
            write(format!("doc{i}.docx"), office::docx(&body));
            let rows: String = (1..=300)
                .map(|r| format!(r#"<row r="{r}"><c r="A{r}" t="s"><v>{}</v></c><c r="B{r}"><v>{r}</v></c></row>"#, r % 50))
                .collect();
            let mut shared: Vec<String> = (0..50).map(|n| format!("{words} {n}")).collect();
            shared.push(format!("last {needle}"));
            let shared: Vec<&str> = shared.iter().map(String::as_str).collect();
            write(
                format!("book{i}.xlsx"),
                office::xlsx(&[("One", &rows), ("Two", &rows)], &shared, ""),
            );
            let line = format!("{words} on a slide");
            let mut slides: Vec<(String, Vec<&str>)> = (0..20)
                .map(|n| (format!("Slide {n}"), vec![line.as_str(); 6]))
                .collect();
            slides.push((format!("Final {needle}"), vec![]));
            let slides: Vec<(&str, &[&str])> = slides
                .iter()
                .map(|(t, l)| (t.as_str(), l.as_slice()))
                .collect();
            write(format!("deck{i}.pptx"), office::pptx(&slides, None));
            let page: Vec<String> = (0..40)
                .map(|n| format!("{words} line {n} 中文 {n}"))
                .collect();
            let page: Vec<&str> = page.iter().map(String::as_str).collect();
            let last = [format!("the end {needle}")];
            let last: Vec<&str> = last.iter().map(String::as_str).collect();
            let mut pages: Vec<&[&str]> = vec![page.as_slice(); 10];
            pages.push(&last);
            write(format!("paper{i}.pdf"), pdf(&pages, true));
            write(
                format!("notes{i}.txt"),
                format!("{words}\n{needle}\n").into_bytes(),
            );
        }
        // One long PDF: 300 pages of text, the needle on the one after.
        let page: Vec<String> = (0..50).map(|n| format!("{words} {n}")).collect();
        let page: Vec<&str> = page.iter().map(String::as_str).collect();
        let mut pages: Vec<&[&str]> = vec![page.as_slice(); 300];
        let tail: &[&str] = &["needle"];
        pages.push(tail);
        let long = pdf(&pages, true);
        let long_len = long.len();
        write("long.pdf".into(), long);
        // A big uncompressed PDF: the whole file is parsed before the first page is read.
        let pages: Vec<&[&str]> = vec![page.as_slice(); 3000];
        let huge = pdf(&pages, false);
        let huge_len = huge.len();
        write("huge.pdf".into(), huge);
        let generated = started.elapsed();
        let (sink, rx) = collect();
        let svc = SearchService::new(Arc::new(crate::fs::RealFs), sink);
        for (label, query) in [("hits", "content:needle"), ("no hits", "content:absent")] {
            let started = Instant::now();
            let g = svc.start(root.clone(), false, query, Clock::default());
            let mut first_hit = None;
            let r = loop {
                let r = rx.recv_timeout(Duration::from_secs(120)).unwrap();
                if r.generation != g {
                    continue;
                }
                if first_hit.is_none() && !r.hits.is_empty() {
                    first_hit = Some(started.elapsed());
                }
                if !r.searching {
                    break r;
                }
            };
            eprintln!(
                "{label}: {} matches, {} files read in {:?} (first hit after {first_hit:?})",
                r.hits.len(),
                r.read,
                started.elapsed()
            );
        }
        // One file at a time, to see what each kind costs.
        let matcher = crate::content::ContentMatcher::new("absent").unwrap();
        let cancel = AtomicBool::new(false);
        for name in [
            "doc1.docx",
            "book1.xlsx",
            "deck1.pptx",
            "paper1.pdf",
            "notes1.txt",
            "long.pdf",
            "huge.pdf",
        ] {
            let path = root.join(name);
            let size = std::fs::metadata(&path).unwrap().len();
            let started = Instant::now();
            let runs = 20;
            for _ in 0..runs {
                let searched = matcher.search_file(&crate::fs::RealFs, &path, true, &cancel);
                assert_eq!(searched, crate::office::Searched::Nothing);
            }
            eprintln!(
                "{name} ({size} bytes): {:?} per file",
                started.elapsed() / runs
            );
        }
        eprintln!(
            "corpus: 502 files, {} KB (long.pdf {} KB, huge.pdf {} KB), generated in {generated:?}",
            bytes / 1024,
            long_len / 1024,
            huge_len / 1024
        );
    }

    #[test]
    fn media_meta_cache_avoids_reopening_unchanged_pngs() {
        use crate::fs::{DirIter, ReadSeek, RealFs, WatchCallback};
        use std::sync::atomic::AtomicUsize;

        struct CountingFs {
            inner: RealFs,
            opens: AtomicUsize,
        }
        impl Fs for CountingFs {
            fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
                self.inner.read_dir(path)
            }
            fn stat(&self, path: &Path) -> io::Result<Entry> {
                self.inner.stat(path)
            }
            fn watch(&self, path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
                self.inner.watch(path, on_event)
            }
            fn read(&self, path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
                self.opens.fetch_add(1, Ordering::Relaxed);
                self.inner.read(path, max_len)
            }
            fn read_head(&self, path: &Path, len: u64) -> io::Result<Vec<u8>> {
                self.inner.read_head(path, len)
            }
            fn open_sequential(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
                self.opens.fetch_add(1, Ordering::Relaxed);
                self.inner.open_sequential(path)
            }
            fn open(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
                self.opens.fetch_add(1, Ordering::Relaxed);
                self.inner.open(path)
            }
        }

        let make_png = |text: &str| {
            let payload = serde_json::json!({ "1": { "inputs": { "text": text } } }).to_string();
            let mut chunk = b"prompt\0".to_vec();
            chunk.extend_from_slice(payload.as_bytes());
            let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
            let push_chunk = |out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]| {
                out.extend_from_slice(&(data.len() as u32).to_be_bytes());
                out.extend_from_slice(tag);
                out.extend_from_slice(data);
                out.extend_from_slice(&[0u8; 4]);
            };
            push_chunk(&mut png, b"IHDR", &[0u8; 13]);
            push_chunk(&mut png, b"tEXt", &chunk);
            push_chunk(&mut png, b"IDAT", &[0xAA; 32]);
            push_chunk(&mut png, b"IEND", &[]);
            png
        };

        let media_dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        std::fs::write(media_dir.path().join("a.png"), make_png("slime girl one")).unwrap();
        std::fs::write(media_dir.path().join("b.png"), make_png("forest elf two")).unwrap();
        std::fs::write(media_dir.path().join("c.png"), make_png("slime girl three")).unwrap();

        let fs = Arc::new(CountingFs {
            inner: RealFs,
            opens: AtomicUsize::new(0),
        });
        let cache =
            crate::media_meta_cache::MediaMetaCache::new(cache_dir.path().join("media-meta.bin"));
        let (sink, rx) = collect();
        let svc = SearchService::new(Arc::clone(&fs) as Arc<dyn Fs>, sink)
            .with_media_meta_cache(Some(Arc::clone(&cache)));

        let g = svc.start(
            media_dir.path().to_path_buf(),
            false,
            r#"content:"slime girl""#,
            Clock::default(),
        );
        assert_eq!(sorted(&settle(&rx, g)), ["a.png", "c.png"]);
        assert_eq!(fs.opens.load(Ordering::Relaxed), 3);

        // Second search across the same unchanged folder skips reopening all 3 PNGs.
        let g = svc.start(
            media_dir.path().to_path_buf(),
            false,
            r#"content:"forest elf""#,
            Clock::default(),
        );
        assert_eq!(sorted(&settle(&rx, g)), ["b.png"]);
        assert_eq!(fs.opens.load(Ordering::Relaxed), 3);

        // Modify b.png with a different size so only b.png is reopened.
        std::fs::write(
            media_dir.path().join("b.png"),
            make_png("slime girl modified longer text"),
        )
        .unwrap();
        let g = svc.start(
            media_dir.path().to_path_buf(),
            false,
            r#"content:"slime girl""#,
            Clock::default(),
        );
        assert_eq!(sorted(&settle(&rx, g)), ["a.png", "b.png", "c.png"]);
        assert_eq!(fs.opens.load(Ordering::Relaxed), 4);
    }
}
