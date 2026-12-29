// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Searching by tag: `tag:work,later` in the search box (`arke_core::index_query`).
//!
//! What has the tags is known from the app-wide list ([`TagStore`]), so nothing is walked and no
//! index is asked, whatever the scope: the items the list has are looked at where they are, in the
//! background, and the rest of the query (name, type, size, date, contents) narrows them. In the
//! folder shown its own listing is narrowed instead, with no look at the disk at all.
//!
//! A change of tags while the results are on screen asks again ([`Explorer::follow_tags`]).

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use arke_core::content::{ContentReader, Outcome, worth_reading};
use arke_core::filter::{NameHits, filter_by_query};
use arke_core::index_query::Query;
use arke_core::search::MAX_HITS;
use arke_core::tags::{TagId, TagItems, named, row_key};
use arke_core::{Entry, EntryKind, Fs, Gen, SearchHit, SearchResults};
use gpui::{App, Context, ScrollStrategy, Task, Window};

use super::super::scope::Scope;
use super::super::search_select::Fresh;
use super::super::{Explorer, spawn_thread};
use crate::tags::TagStore;

/// Minimum time between list updates while items are looked at.
const STREAM_EVERY: Duration = Duration::from_millis(80);

/// The tags a query's `tag:` terms ask for: an item has one of each. A name no tag has yet, as it
/// is still being typed, is every tag with that in its name.
fn wanted(terms: &[Vec<String>], cx: &App) -> Vec<Vec<TagId>> {
    let tags = crate::tags::tags(cx);
    let ids = |name: &String| -> Vec<TagId> {
        if let Some(tag) = named(&tags, name) {
            return vec![tag.id];
        }
        let typed = name.to_lowercase();
        let like = tags
            .iter()
            .filter(|tag| tag.name.to_lowercase().contains(&typed));
        like.map(|tag| tag.id).collect()
    };
    terms
        .iter()
        .map(|names| names.iter().flat_map(ids).collect())
        .collect()
}

/// The items of a folder that have the tags asked for.
#[derive(Clone)]
pub(in crate::explorer) struct Among {
    /// The folder's key.
    folder: String,
    keys: HashSet<String>,
}

impl Among {
    fn has(&self, entry: &Entry) -> bool {
        self.keys.contains(&row_key(&self.folder, &entry.name))
    }
}

/// What is said of items that have the tags and weren't found where they are listed
/// ([`SearchResults::missing`]).
pub(in crate::explorer) fn missing_info(items: usize) -> Option<String> {
    (items > 0).then(|| tn!("tag.missing", items).into_owned())
}

/// The `entries` that `query` finds, of those `among` when tags were asked for.
pub(in crate::explorer) fn find(
    entries: &[Entry],
    query: &Query,
    among: Option<&Among>,
    similar: bool,
) -> NameHits {
    let narrowed: Vec<Entry>;
    let entries = match among {
        Some(among) => {
            narrowed = entries.iter().filter(|e| among.has(e)).cloned().collect();
            &narrowed
        }
        None => entries,
    };
    filter_by_query(entries, query, similar).unwrap_or_else(|| NameHits {
        entries: entries.to_vec(),
        similar: 0,
    })
}

/// Items from a list kept in Arke (the tags', the shelf's), to look at where they are.
pub(in crate::explorer) struct Listed {
    pub(in crate::explorer) paths: Vec<PathBuf>,
    /// Below this folder; empty for anywhere.
    pub(in crate::explorer) root: PathBuf,
    /// Shown in the order of `paths`; otherwise the latest changed first.
    pub(in crate::explorer) in_order: bool,
    /// Of this state of the list of tags; `None` when no tag was asked for.
    pub(in crate::explorer) revision: Option<u64>,
}

/// The search among [`Listed`] items on screen. Dropping it stops it.
pub(in crate::explorer) struct TagSearch {
    cancel: Arc<AtomicBool>,
    /// [`Listed::revision`].
    revision: Option<u64>,
    _task: Task<()>,
}

impl Drop for TagSearch {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// What the thread that looks at the items is given.
struct Looking {
    fs: Arc<dyn Fs>,
    listed: Listed,
    query: Query,
    similar: bool,
    generation: Gen,
    cancel: Arc<AtomicBool>,
}

impl Looking {
    /// Looks at each item, those on this PC first: what a server that is asleep has would hold
    /// them up. A server that didn't answer isn't asked for its other items.
    fn run(self, tx: &flume::Sender<SearchResults>) {
        let (net, local): (Vec<_>, Vec<_>) = self
            .listed
            .paths
            .iter()
            .partition(|path| arke_core::fs::is_network_path(path));
        let reader = self.query.content_needle().and_then(ContentReader::new);
        let unread = || reader.as_ref().map_or(0, ContentReader::unread);
        let mut found: Vec<(&Path, Entry, Option<Arc<str>>)> = Vec::new();
        let mut silent: HashSet<Option<&std::ffi::OsStr>> = HashSet::new();
        let mut missing: Vec<&Path> = Vec::new();
        let mut told = Instant::now();
        for (at, path) in local.iter().chain(&net).enumerate() {
            if self.cancel.load(Ordering::Relaxed) {
                return;
            }
            let server = path.components().next().map(Component::as_os_str);
            if silent.contains(&server) {
                missing.push(path);
                continue;
            }
            match self.fs.stat(path) {
                Ok(entry) => match &reader {
                    None => found.push((path, entry, None)),
                    Some(reader) => {
                        let alone = std::slice::from_ref(&entry);
                        let named = find(alone, &self.query, None, true);
                        if named.entries.is_empty() || !worth_reading(&entry) {
                            continue;
                        }
                        let (at, size) = (PathBuf::clone(path), entry.size);
                        let file = (path.as_path(), entry);
                        let outcome = reader.read(&*self.fs, at, size, file, &self.cancel);
                        let Outcome::Match((path, entry), line) = outcome else {
                            continue;
                        };
                        found.push((path, entry, Some(Arc::from(line))));
                    }
                },
                Err(err) => {
                    missing.push(path);
                    // No answer.
                    if err.kind() != io::ErrorKind::NotFound && at >= local.len() {
                        silent.insert(server);
                    }
                }
            }
            if at + 1 == local.len() || told.elapsed() >= STREAM_EVERY {
                told = Instant::now();
                let _ = tx.send(self.results(&found, unread(), true));
            }
        }
        // What the reader set aside: the big files, and those that take long.
        let later = || reader.as_ref()?.read_later(&*self.fs, &self.cancel);
        while let Some(outcome) = later() {
            if let Outcome::Match((path, entry), line) = outcome {
                found.push((path, entry, Some(Arc::from(line))));
                let _ = tx.send(self.results(&found, unread(), true));
            }
        }
        if self.cancel.load(Ordering::Relaxed) {
            return;
        }
        let mut results = self.results(&found, unread(), false);
        results.missing = self.missing(&missing);
        let _ = tx.send(results);
    }

    /// How many of the items at `paths`, which weren't found there, the search could be for: of
    /// what it asks, only the name is known. 0 when no tag was asked for.
    fn missing(&self, paths: &[&Path]) -> usize {
        if self.listed.revision.is_none() {
            return 0;
        }
        let entry = |path: &&Path| {
            let name = path.file_name()?.to_string_lossy();
            Some(Entry::new(name, EntryKind::File, 0, None, 0))
        };
        let entries: Vec<Entry> = paths.iter().filter_map(entry).collect();
        let by_name = Query {
            size: None,
            modified: None,
            kind: None,
            content: None,
            ..self.query.clone()
        };
        find(&entries, &by_name, None, false).entries.len()
    }

    /// The items of `found` that the rest of the query leaves, in the order [`Listed`] says.
    fn results(
        &self,
        found: &[(&Path, Entry, Option<Arc<str>>)],
        unread: u64,
        searching: bool,
    ) -> SearchResults {
        let entries: Vec<Entry> = found.iter().map(|(_, entry, _)| entry.clone()).collect();
        // Items in different folders have the same name; the text a name is kept in is its own.
        let place = |entry: &Entry| Arc::as_ptr(&entry.name).addr();
        let of: HashMap<usize, usize> = entries
            .iter()
            .enumerate()
            .map(|(ix, entry)| (place(entry), ix))
            .collect();
        let mut names = find(&entries, &self.query, None, self.similar);
        let exact = names.entries.len() - names.similar;
        let (as_typed, others) = names.entries.split_at_mut(exact);
        let listed = self.listed.paths.iter().enumerate();
        let order: HashMap<&Path, usize> = if self.listed.in_order {
            listed.map(|(ix, path)| (path.as_path(), ix)).collect()
        } else {
            HashMap::new()
        };
        let listed_at = |entry: &Entry| {
            let (path, ..) = found.get(*of.get(&place(entry))?)?;
            order.get(path).copied()
        };
        for part in [as_typed, others] {
            if self.listed.in_order {
                part.sort_by_key(listed_at);
            } else {
                part.sort_by_key(|entry| std::cmp::Reverse(entry.modified));
            }
        }
        let depth = self.listed.root.components().count();
        // The shelf's list is the place to look through many of its items.
        let most = if self.listed.in_order {
            usize::MAX
        } else {
            MAX_HITS
        };
        let hits: Vec<Arc<SearchHit>> = names
            .entries
            .iter()
            .filter_map(|entry| found.get(*of.get(&place(entry))?))
            .take(most)
            .map(|(path, entry, line)| {
                // The root may be written another way than where the item was tagged.
                let rel: PathBuf = path.components().skip(depth).collect();
                Arc::new(SearchHit {
                    rel: Arc::from(rel.to_string_lossy()),
                    entry: entry.clone(),
                    snippet: line.clone(),
                })
            })
            .collect();
        SearchResults {
            generation: self.generation,
            root: self.listed.root.clone(),
            matched: u32::try_from(names.entries.len()).unwrap_or(u32::MAX),
            similar: names.similar.min(hits.len()),
            hits: Arc::new(hits),
            scanned: found.len() as u64,
            errors: 0,
            searching,
            truncated: false,
            contents: self.query.content_needle().is_some(),
            read: found.len() as u64,
            unread,
            missing: 0,
        }
    }
}

impl Explorer {
    fn tagged_items<T>(cx: &App, read: impl FnOnce(&TagItems) -> T) -> Option<T> {
        TagStore::try_global(cx).map(|store| read(store.read(cx).items()))
    }

    /// Takes the tags asked for out of `query`: the items of the folder shown that have them.
    /// `None` when it asks for none.
    pub(in crate::explorer) fn tagged_here(&self, query: &mut Query, cx: &App) -> Option<Among> {
        let terms = std::mem::take(&mut query.tags);
        if terms.is_empty() {
            return None;
        }
        let folder = self
            .model
            .as_ref()
            .map_or_default(|model| arke_core::path::key(&model.path));
        let wanted = wanted(&terms, cx);
        let names = Self::tagged_items(cx, |items| items.names_having(&wanted, &folder));
        let keys = names
            .unwrap_or_default()
            .iter()
            .map(|name| row_key(&folder, name))
            .collect();
        Some(Among { folder, keys })
    }

    /// The state of the list of tags the box's query depends on; `None` when it asks for no tag.
    pub(in crate::explorer) fn tags_revision(&self, cx: &App) -> Option<u64> {
        if !arke_core::index_query::has_tag_term(&self.query) {
            return None;
        }
        Some(Self::tagged_items(cx, TagItems::revision).unwrap_or_default())
    }

    /// Whether what the search lists comes from a list Arke keeps (the tags', the shelf's): no
    /// folder is walked and no index asked.
    pub(in crate::explorer) const fn searches_tags(&self) -> bool {
        self.search.tagged.is_some()
    }

    /// Searches below the folder shown, or this PC, for what has the tags the query asks for;
    /// `false` when it asks for none, which is left to the walk and the index.
    pub(in crate::explorer) fn search_tagged(
        &mut self,
        why: Fresh,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.shows_shelf() {
            self.list_shelf(why, cx);
            return true;
        }
        let mut query = self.search_query();
        let terms = std::mem::take(&mut query.tags);
        if terms.is_empty() {
            self.search.tagged = None;
            return false;
        }
        if self.search.tagged.is_none() {
            self.search.service.stop();
            self.search.root = None;
            self.pc_query.close();
        }
        let root = if self.search.global {
            // As in the index: names only, and the result area says so.
            query.content = None;
            Some(PathBuf::new())
        } else {
            let within = self.search.within.clone();
            within.or_else(|| self.current_path().map(Path::to_path_buf))
        };
        let Some(root) = root else {
            return true;
        };
        let folder = (!self.search.global).then(|| arke_core::path::key(&root));
        let wanted = wanted(&terms, cx);
        let (revision, paths) = Self::tagged_items(cx, |items| {
            (items.revision(), items.having(&wanted, folder.as_deref()))
        })
        .unwrap_or_default();
        let listed = Listed {
            paths,
            root,
            in_order: false,
            revision: Some(revision),
        };
        self.look_at(listed, query, why, cx);
        true
    }

    /// Takes the tags asked for out of `query`, and out of `paths` what doesn't have them.
    pub(in crate::explorer) fn keep_tagged(query: &mut Query, paths: &mut Vec<PathBuf>, cx: &App) {
        let terms = std::mem::take(&mut query.tags);
        if terms.is_empty() {
            return;
        }
        let wanted = wanted(&terms, cx);
        let having = Self::tagged_items(cx, |items| items.having(&wanted, None));
        let having: HashSet<String> = having
            .unwrap_or_default()
            .iter()
            .map(|path| arke_core::path::key(path))
            .collect();
        paths.retain(|path| having.contains(&arke_core::path::key(path)));
    }

    /// Looks at the `listed` items in the background and shows those `query` leaves as they come
    /// in. With [`Fresh::Changed`] what is on screen stays until all of them are known.
    pub(in crate::explorer) fn look_at(
        &mut self,
        listed: Listed,
        query: Query,
        why: Fresh,
        cx: &mut Context<Self>,
    ) {
        let revision = listed.revision;
        let cancel = Arc::new(AtomicBool::new(false));
        let looking = Looking {
            fs: Arc::clone(&self.services.fs),
            listed,
            query,
            similar: self.similar_opened(),
            generation: self.search.service.current_gen(),
            cancel: Arc::clone(&cancel),
        };
        let (tx, rx) = flume::unbounded::<SearchResults>();
        spawn_thread("tag-search", move || looking.run(&tx));
        let task = cx.spawn(async move |this, cx| {
            while let Ok(results) = rx.recv_async().await {
                if results.searching && why == Fresh::Changed {
                    continue;
                }
                let told = this.update(cx, |this, cx| {
                    if this.show_search_results(results, why) {
                        cx.notify();
                    }
                });
                if told.is_err() {
                    return;
                }
            }
        });
        self.search.tagged = Some(TagSearch {
            cancel,
            revision,
            _task: task,
        });
        if why == Fresh::Query {
            self.search.scroll.scroll_to_item(0, ScrollStrategy::Top);
            self.search.cursor = None;
            self.similar.unfocus();
        }
    }

    /// Searches this PC for `query`, as chosen elsewhere than in the box: it says so, and the
    /// keyboard is on the results.
    pub(super) fn search_everywhere(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (terms, rest) = arke_core::index_query::take_conditions(&query, false);
        self.filter_terms = terms;
        self.filter_input
            .update(cx, |input, cx| input.replace_text(rest, cx));
        self.query = query;
        self.panel.strip_open = false;
        self.panel.menu = None;
        self.on_query_changed(cx);
        self.set_scope(Scope::Computer, cx);
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    /// Tags changed while the list shows what has some: it follows.
    pub(super) fn follow_tags(&mut self, cx: &mut Context<Self>) {
        if self.search.mode {
            let of = self.search.tagged.as_ref().map(|search| search.revision);
            if of.is_some_and(|of| of != self.tags_revision(cx)) {
                self.search_tagged(Fresh::Changed, cx);
            }
        } else if self.filter.result.is_some() {
            let now = self.tags_revision(cx);
            if now.is_some() && self.filter.result.as_ref().is_some_and(|f| f.key.5 != now) {
                self.ensure_filtered(cx);
            }
        }
    }
}
