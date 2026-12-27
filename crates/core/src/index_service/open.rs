// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The searches whose results are on screen ([`OpenSearches`]), told by the indexes when a change
//! they recorded can alter what is listed (#2343).
//!
//! One list for all the index services an app has ([`IndexOptions::searches`]). A thread that
//! records changes notes them while such a search is open ([`Told`]) and, with no lock of the index
//! held, tries each on it by the query's own matching ([`PathMatcher`], [`Query::accepts`]) and by
//! what it lists. A drive's temporary files, logs and caches match nothing and lie nowhere above a
//! hit, so they wake nobody. With no search open a batch costs one look at a counter.
//!
//! A search is woken once ([`OpenSearch::due`]) until it asks again ([`OpenSearch::begin`]), which
//! it does whenever suits it: right away, after the query still running, or once it is back on
//! screen. No change is lost in between: a query that begins after a change was recorded finds it,
//! and one recorded while a query runs is tried on the names alone, as nobody knows yet what that
//! query lists.
//!
//! [`IndexOptions::searches`]: super::IndexOptions::searches

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use parking_lot::Mutex;

use crate::index::{Delta, PathMatcher, Recorded, Seen, split_query};
use crate::index_query::{BestBy, Clock, NameMatch, Query, has_similar};
use crate::search::SearchHit;

/// A change recorded in an index, for the open searches.
pub(super) struct Told {
    /// The item (for a folder moved, where it was).
    pub(super) path: PathBuf,
    pub(super) what: What,
}

/// What became of an item.
pub(super) enum What {
    /// There now, and wasn't (or was spelled in other letter case).
    New(Seen),
    /// There before too: its size, date or attributes may be others.
    Changed(Seen),
    /// Gone, with what was below it when it was a folder.
    Gone { folder: bool },
    /// A folder that is here now, with everything below it.
    Moved(PathBuf, Seen),
}

impl What {
    /// What [`Delta::record`] did, seen from a search; `None` when nothing changed. `before` is the
    /// delta's [`mark`] from before it.
    pub(super) fn of(
        recorded: &Recorded,
        seen: Option<&Seen>,
        delta: &Delta,
        before: (usize, u64),
    ) -> Option<Self> {
        match (recorded, seen) {
            (Recorded::Removed(id), _) => Some(Self::Gone {
                folder: is_folder(delta, *id),
            }),
            (Recorded::Put { replaces, .. }, Some(seen)) => {
                let (len, renewed) = mark(delta);
                // An item of the main index changed for the first time gets a copy: not new.
                let added = replaces.is_none() && len != before.0;
                Some(if added || renewed != before.1 {
                    Self::New(*seen)
                } else {
                    Self::Changed(*seen)
                })
            }
            _ => None,
        }
    }
}

/// How many items `delta` has and how many came back or were spelled anew: what tells an item new
/// to it from one changed in place ([`What::of`]).
pub(super) fn mark(delta: &Delta) -> (usize, u64) {
    (delta.len(), delta.version().1)
}

/// Whether item `id` of `delta` is a folder, taken out or not.
pub(super) fn is_folder(delta: &Delta, id: u32) -> bool {
    delta.look(id).is_some_and(|look| look.seen().is_dir)
}

impl Told {
    /// Where the item is now, if it is.
    fn there(&self) -> Option<&Path> {
        match &self.what {
            What::New(_) | What::Changed(_) => Some(&self.path),
            What::Moved(to, _) => Some(to),
            What::Gone { .. } => None,
        }
    }
}

/// The searches on screen (see the module docs).
#[derive(Default)]
pub struct OpenSearches {
    open: Mutex<Vec<Arc<Open>>>,
    /// How many: read for every batch of changes.
    count: AtomicUsize,
}

impl OpenSearches {
    /// Adds a search, until the value returned is dropped. `wake` is called when it is due
    /// ([`OpenSearch::due`]), on the thread that recorded the change: it should only pass that on.
    pub fn open(self: &Arc<Self>, wake: impl Fn() + Send + Sync + 'static) -> OpenSearch {
        let search = Arc::new(Open {
            state: Mutex::default(),
            tester: Mutex::new(None),
            wake: Box::new(wake),
        });
        let mut open = self.open.lock();
        open.push(Arc::clone(&search));
        self.count.store(open.len(), Ordering::Release);
        drop(open);
        OpenSearch {
            list: Arc::clone(self),
            search,
        }
    }

    /// Whether there are any. Asked in the lock a change is recorded in: a search opened after that
    /// reads the index after it too, and finds the change.
    pub(super) fn any(&self) -> bool {
        self.count.load(Ordering::Acquire) > 0
    }

    /// Anything may have changed (another index took the place of one, an index came or went): every
    /// search is due.
    pub fn all_changed(&self) {
        for search in self.all() {
            search.set_due(None);
        }
    }

    /// Tries the changes `told` on every search.
    pub(super) fn tell(&self, told: &[Told]) {
        if told.is_empty() {
            return;
        }
        for search in self.all() {
            search.tell(told);
        }
    }

    fn all(&self) -> Vec<Arc<Open>> {
        self.open.lock().clone()
    }
}

/// A search on screen: its place among the [`OpenSearches`], which it leaves when dropped.
pub struct OpenSearch {
    list: Arc<OpenSearches>,
    search: Arc<Open>,
}

/// What a search lists ([`OpenSearch::found`]).
pub struct Listed {
    /// The hits, each `rel` its full path.
    pub hits: Arc<Vec<Arc<SearchHit>>>,
    /// Names that only match fuzzily were looked for as well.
    pub similar: bool,
    /// More names matched than are listed: as typed, and fuzzily.
    pub full: (bool, bool),
    /// What the hits were picked by, and are listed by.
    pub best: BestBy,
}

impl OpenSearch {
    /// A query for `text` begins (the same one again, or another): what was recorded until now it
    /// finds by itself. Call it before the query looks at an index. Returns the keys
    /// ([`crate::path::key`]) of the paths left out ([`Self::leave_out`]) where something is again.
    pub fn begin(&self, text: &str, clock: Clock) -> Vec<String> {
        let mut state = self.search.state.lock();
        state.run += 1;
        state.due = false;
        state.listed = None;
        state.clock = clock;
        if *state.text != *text {
            state.text = Arc::from(text);
        }
        std::mem::take(&mut state.back)
    }

    /// What the query begun last found, or what is still listed of it.
    pub fn found(&self, listed: Listed) {
        self.search.state.lock().listed = Some(Arc::new(listed));
    }

    /// Something changed since the last query began that it may list.
    pub fn due(&self) -> bool {
        self.search.state.lock().due
    }

    /// The search leaves out these paths, deleted or moved away by the app before the indexes knew.
    /// One that something is made at again makes it due ([`Self::begin`] says which).
    pub fn leave_out(&self, gone: &[PathBuf]) {
        if gone.is_empty() {
            return;
        }
        let mut state = self.search.state.lock();
        Arc::make_mut(&mut state.gone).extend(gone.iter().map(|path| crate::path::key(path)));
    }
}

impl Drop for OpenSearch {
    fn drop(&mut self) {
        let mut open = self.list.open.lock();
        open.retain(|search| !Arc::ptr_eq(search, &self.search));
        self.list.count.store(open.len(), Ordering::Release);
    }
}

struct Open {
    /// Held for a moment only: the UI thread takes it.
    state: Mutex<State>,
    /// Made when a change first needs it, on the thread that recorded it, so typing never waits.
    tester: Mutex<Option<Tester>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

#[derive(Default)]
struct State {
    /// Queries begun.
    run: u64,
    text: Arc<str>,
    clock: Clock,
    /// `None` while the query runs.
    listed: Option<Arc<Listed>>,
    due: bool,
    /// Keys of the paths left out ([`OpenSearch::leave_out`]).
    gone: Arc<HashSet<String>>,
    /// The ones of them that are there again.
    back: Vec<String>,
}

impl Open {
    fn tell(&self, told: &[Told]) {
        let (run, text, clock, listed, gone) = {
            let state = self.state.lock();
            if state.due && state.gone.is_empty() {
                return;
            }
            (
                state.run,
                Arc::clone(&state.text),
                state.clock,
                state.listed.clone(),
                Arc::clone(&state.gone),
            )
        };
        let mut slot = self.tester.lock();
        // The time only counts for a query of dates.
        if slot
            .as_ref()
            .is_none_or(|t| t.text != text || (t.query.modified.is_some() && t.clock != clock))
        {
            *slot = Some(Tester::new(text, clock));
        }
        let Some(tester) = slot.as_mut() else {
            return;
        };
        let mut due = false;
        let mut back = Vec::new();
        for change in told {
            due = due || tester.concerns(change, listed.as_deref());
            if gone.is_empty() {
                if due {
                    break;
                }
            } else if let Some(path) = change.there() {
                let key = crate::path::key(path);
                back.extend(
                    Path::new(&key)
                        .ancestors()
                        .filter_map(Path::to_str)
                        .filter(|at| gone.contains(*at))
                        .map(str::to_owned),
                );
            }
        }
        drop(slot);
        if !back.is_empty() {
            let mut state = self.state.lock();
            let gone = Arc::make_mut(&mut state.gone);
            back.retain(|key| gone.remove(key));
            state.back.append(&mut back);
            drop(state);
            self.set_due(None);
        } else if due {
            self.set_due(Some(run));
        }
    }

    /// Marks the search due and wakes it, once until its next query. With `run`, only if no query
    /// began since that one: a later one finds the change by itself, and may be another.
    fn set_due(&self, run: Option<u64>) {
        let mut state = self.state.lock();
        if state.due || run.is_some_and(|run| run != state.run) {
            return;
        }
        state.due = true;
        drop(state);
        (self.wake)();
    }
}

/// How a name matches.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Match {
    AsTyped,
    Similar,
}

/// Tells whether a change concerns a search: its query, taken apart, and what it lists, by path.
struct Tester {
    text: Arc<str>,
    clock: Clock,
    query: Query,
    /// The query without the filters by what a change can alter (size, date).
    by_name: Query,
    /// `None` without a name in the query: filters alone.
    exact: Option<PathMatcher>,
    similar: Option<PathMatcher>,
    /// The query looks at the folder an item is in (`docs\report`).
    folder_part: bool,
    /// The hits the two below are of.
    hits: Option<Arc<Vec<Arc<SearchHit>>>>,
    /// Each hit by its path's key.
    at: HashMap<String, usize>,
    /// The keys of the folders the hits lie below, made when first asked.
    above: Option<HashSet<String>>,
}

impl Tester {
    fn new(text: Arc<str>, clock: Clock) -> Self {
        let query = Query {
            names: NameMatch::Exact,
            ..Query::parse(&text, clock)
        };
        let similar = has_similar(&query.text)
            .then(|| {
                PathMatcher::new(&Query {
                    names: NameMatch::Similar,
                    ..query.clone()
                })
            })
            .flatten();
        Self {
            text,
            clock,
            by_name: Query {
                size: None,
                modified: None,
                ..query.clone()
            },
            exact: PathMatcher::new(&query),
            similar,
            folder_part: split_query(query.text.trim()).0.is_some(),
            query,
            hits: None,
            at: HashMap::new(),
            above: None,
        }
    }

    /// Whether `told` can alter what is listed, or, with a query still running (`None`), what that
    /// one lists. In doubt, yes.
    fn concerns(&mut self, told: &Told, listed: Option<&Listed>) -> bool {
        let path = told.path.as_path();
        let Some(listed) = listed else {
            return match &told.what {
                What::Gone { folder } => *folder || self.may_list(path, false),
                What::New(seen) | What::Changed(seen) => self.may_list(path, seen.is_dir),
                What::Moved(..) => true,
            };
        };
        self.look_at(&listed.hits);
        let key = crate::path::key(path);
        match &told.what {
            What::Gone { folder } => self.at.contains_key(&key) || (*folder && self.is_above(&key)),
            What::New(seen) => self.is_other(&key, path, seen, listed, true),
            What::Changed(seen) => self.is_other(&key, path, seen, listed, false),
            // What is below keeps its name and its place in the order: only its path is another,
            // which matters when it is listed, or to a query that looks at folders.
            What::Moved(to, seen) => {
                self.folder_part
                    || self.at.contains_key(&key)
                    || self.is_above(&key)
                    || self.is_other(&crate::path::key(to), to, seen, listed, true)
            }
        }
    }

    /// Whether an item that is at `path` (keyed `key`) as `seen` makes for other results: it is
    /// listed otherwise, or isn't and may be now. `new`: it wasn't there before.
    fn is_other(
        &mut self,
        key: &str,
        path: &Path,
        seen: &Seen,
        listed: &Listed,
        new: bool,
    ) -> bool {
        // Newest first without a name, so the date places an item.
        let by_date =
            self.query.modified.is_some() || self.exact.is_none() || listed.best.by_date();
        if let Some(hit) = self.at.get(key).and_then(|&ix| listed.hits.get(ix)) {
            let shown = Seen::of(&hit.entry);
            // A folder's date changes with every file made in it, which is all the time for the
            // ones programs work in: it only matters where the date places it.
            let shows_date = !seen.is_dir || by_date;
            return seen.hidden
                || shown.is_dir != seen.is_dir
                || shown.size != seen.size
                || (shows_date && shown.modified != seen.modified.min(u64::from(u32::MAX)))
                || path
                    .file_name()
                    .is_none_or(|name| name.to_string_lossy() != *hit.entry.name);
        }
        // A file where a folder was: what was below it is gone.
        if !seen.is_dir && self.is_above(key) {
            return true;
        }
        if seen.hidden {
            return false;
        }
        let modified = i64::try_from(seen.modified).unwrap_or(i64::MAX);
        let full = match self.matches(path, seen.is_dir, Some((seen.size, modified))) {
            None => return false,
            Some(Match::AsTyped) => listed.full.0,
            Some(Match::Similar) if !listed.similar => return false,
            Some(Match::Similar) => listed.full.1,
        };
        // There before and not among the best the list holds: its size or date brings it in only
        // where the query goes by them.
        new || !full || by_date || self.query.size.is_some() || listed.best.by_size()
    }

    /// Whether an item at `path` could be listed, whatever its size and date.
    fn may_list(&mut self, path: &Path, is_dir: bool) -> bool {
        self.matches(path, is_dir, None).is_some()
    }

    /// How the item at `path` matches the query; with `size_date` (bytes, Unix seconds) by all its
    /// filters, without by the ones on its name and kind.
    fn matches(
        &mut self,
        path: &Path,
        is_dir: bool,
        size_date: Option<(u64, i64)>,
    ) -> Option<Match> {
        if self.query.has_filters() {
            let name = path.file_name()?.to_string_lossy();
            let accepted = match size_date {
                Some((size, modified)) => self.query.accepts(&name, is_dir, size, modified),
                None => self.by_name.accepts(&name, is_dir, 0, 0),
            };
            if !accepted {
                return None;
            }
        }
        let Some(exact) = &mut self.exact else {
            return self.query.has_filters().then_some(Match::AsTyped);
        };
        if exact.matches(path).is_some() {
            return Some(Match::AsTyped);
        }
        self.similar.as_mut()?.matches(path).map(|_| Match::Similar)
    }

    /// Takes `hits` as what is listed, if they are others than last time.
    fn look_at(&mut self, hits: &Arc<Vec<Arc<SearchHit>>>) {
        if self.hits.as_ref().is_some_and(|of| Arc::ptr_eq(of, hits)) {
            return;
        }
        self.at.clear();
        self.at.extend(
            hits.iter()
                .enumerate()
                .map(|(ix, hit)| (crate::path::key(Path::new(&*hit.rel)), ix)),
        );
        self.above = None;
        self.hits = Some(Arc::clone(hits));
    }

    /// Whether a hit lies below the folder keyed `key`.
    fn is_above(&mut self, key: &str) -> bool {
        let at = &self.at;
        self.above
            .get_or_insert_with(|| {
                let mut above = HashSet::new();
                for hit in at.keys() {
                    for dir in Path::new(hit).ancestors().skip(1).filter_map(Path::to_str) {
                        // Known: so are the ones above it.
                        if !above.insert(dir.to_owned()) {
                            break;
                        }
                    }
                }
                above
            })
            .contains(key)
    }
}
