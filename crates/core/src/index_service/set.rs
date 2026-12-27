// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The index of a set of drives ([`IndexSet`]): an index service per drive, each with a saved
//! file of its own (`index-drive-c.bin`), searched as one.
//!
//! A drive added is built alone; a drive gone takes only its own files with it (after a while,
//! so one that comes back finds its index as it left it); a merge rewrites only the drive whose
//! changes came to its share; a journal gap rebuilds only its drive. An index of several drives
//! saved before (one `index.bin`) is used as it is until its next merge writes a file per drive
//! instead, or a drive of it is gone at a start, when it is split without walking anything.

use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use parking_lot::RwLock;

use super::cache::{save_with, saved_files, usable_caches};
use super::{BuildTurns, IndexOptions, IndexService, IndexStatus, Rebuild, RootStatus, spawn};
use crate::frecency::FrecencySnapshot;
use crate::fs::Fs;
use crate::index::RootDrive;
use crate::index::{BuildRules, Index, IndexHeader, IndexHit, IndexedTree, ItemSink};
use crate::index_query::{Clock, NameMatch, Wanted};

/// A drive's saved files are deleted once it has been away this long; one that comes back
/// sooner finds its index as it left it.
const AWAY_KEPT: Duration = Duration::from_hours(24 * 30);

/// The index of a set of drives, one index service each (see the module docs). Its methods are
/// [`IndexService`]'s, over all of them.
pub struct IndexSet {
    inner: Arc<SetInner>,
}

struct SetInner {
    fs: Arc<dyn Fs>,
    /// The whole set's options: every drive's roots, the files beside `cache`.
    opts: IndexOptions,
    /// How the drives' builds go beside each other ([`IndexService::start_in`]).
    turns: Arc<BuildTurns>,
    /// The drives' services, in the order of the roots.
    parts: RwLock<Vec<Arc<IndexService>>>,
    on_change: Arc<dyn Fn() + Send + Sync>,
    stopped: AtomicBool,
}

/// The saved file of drive `root`'s index, beside `cache` (`index.bin`): `index-drive-c.bin` for
/// `C:\`, a hash of the path for other roots. Its other files are named after it
/// ([`saved_files`]).
pub(super) fn drive_file(cache: &Path, root: &Path) -> PathBuf {
    let text = root.to_string_lossy();
    let bytes = text.as_bytes();
    let letter = bytes.first().filter(|b| b.is_ascii_alphabetic());
    let key = match letter {
        Some(letter)
            if bytes.get(1) == Some(&b':')
                && bytes[2..].iter().all(|&b| b == b'\\' || b == b'/') =>
        {
            char::from(letter.to_ascii_lowercase()).to_string()
        }
        _ => format!(
            "{:016x}",
            crate::hash::fnv1a(text.to_lowercase().as_bytes())
        ),
    };
    cache.with_file_name(format!("index-drive-{key}.bin"))
}

/// The newest saved index at `cache` or its alternate and its header, if there is one.
pub(super) fn newest_header(cache: &Path) -> Option<(PathBuf, IndexHeader)> {
    let (newest, _) = usable_caches(cache, |_| true);
    let file = newest.into_iter().next()?;
    let header = Index::read_header(&file).ok()?;
    Some((file, header))
}

/// Deletes every file an index service keeps beside `cache`.
fn remove_saved(cache: &Path) {
    for file in saved_files(cache) {
        let _ = std::fs::remove_file(file);
    }
}

impl IndexSet {
    /// Starts an index service per drive of `opts.roots` (in the background; the first search
    /// may find nothing yet, as with [`IndexService::start`]). `on_change` is called when any of
    /// them changes status.
    pub fn start(
        fs: Arc<dyn Fs>,
        opts: IndexOptions,
        on_change: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let inner = Arc::new(SetInner {
            fs,
            opts,
            turns: Arc::default(),
            parts: RwLock::new(Vec::new()),
            on_change: Arc::new(on_change),
            stopped: AtomicBool::new(false),
        });
        let weak = Arc::downgrade(&inner);
        let init = Arc::clone(&inner.opts.thread_init);
        spawn("index-set", &init, move || {
            if let Some(inner) = weak.upgrade() {
                inner.start_parts();
            }
        });
        Self { inner }
    }

    /// The drives' services as they are now.
    pub(super) fn parts(&self) -> Vec<Arc<IndexService>> {
        self.inner.parts.read().clone()
    }

    /// The service of the drive `path` is on.
    fn part_of(&self, path: &Path) -> Option<Arc<IndexService>> {
        self.inner
            .parts
            .read()
            .iter()
            .find(|part| {
                part.roots()
                    .iter()
                    .any(|root| crate::path::is_within(path, root))
            })
            .map(Arc::clone)
    }

    /// The drives' status as one: items of all, scanning while any builds.
    pub fn status(&self) -> IndexStatus {
        let all: Vec<IndexStatus> = self.parts().iter().map(|p| p.status()).collect();
        let counted: Vec<usize> = all.iter().filter_map(|s| s.count).collect();
        let scanning: Vec<usize> = all.iter().filter_map(|s| s.scanning).collect();
        IndexStatus {
            count: (!counted.is_empty()).then(|| counted.iter().sum()),
            scanning: (!scanning.is_empty()).then(|| scanning.iter().sum()),
            live: all.iter().any(|s| s.live),
            waiting: all.iter().any(|s| s.waiting),
            partial: all.iter().any(|s| s.partial),
        }
    }

    /// Rewalks every drive, one after the other.
    pub fn rebuild(&self) {
        for part in self.parts() {
            part.rebuild();
        }
    }

    /// [`IndexService::set_excluded`] for every drive.
    pub fn set_excluded(&self, excluded: Vec<PathBuf>) {
        for part in self.parts() {
            part.set_excluded(excluded.clone());
        }
    }

    /// [`IndexService::set_defaults_added_back`] for every drive.
    pub fn set_defaults_added_back(&self, added_back: &[String]) {
        for part in self.parts() {
            part.set_defaults_added_back(added_back);
        }
    }

    /// The default exclusion rules in effect.
    pub fn default_exclusions(&self) -> crate::index::DefaultExclusions {
        self.parts().first().map_or_else(
            || self.inner.opts.defaults.clone(),
            |part| part.default_exclusions(),
        )
    }

    /// Merges of all drives so far.
    pub fn merges(&self) -> u64 {
        self.parts().iter().map(|p| p.merges()).sum()
    }

    /// Rebuilds of all drives so far.
    pub fn rebuilds(&self) -> u64 {
        self.parts().iter().map(|p| p.rebuilds()).sum()
    }

    /// Why a drive's last rebuild started, the first drive's that had one.
    pub fn last_rebuild(&self) -> Option<Rebuild> {
        self.parts().iter().find_map(|p| p.last_rebuild())
    }

    /// [`IndexService::save_changes`] for every drive.
    pub fn save_changes(&self) {
        for part in self.parts() {
            part.save_changes();
        }
    }

    /// Checkpoints written by all drives so far, and their total size in bytes.
    pub fn checkpoint_writes(&self) -> (u64, u64) {
        self.parts()
            .iter()
            .map(|p| p.checkpoint_writes())
            .fold((0, 0), |(n, b), (pn, pb)| (n + pn, b + pb))
    }

    /// [`IndexService::drives_changed`] for every drive.
    pub fn drives_changed(&self) {
        for part in self.parts() {
            part.drives_changed();
        }
    }

    /// Runs a query over every drive ([`IndexService::search`]).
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

    /// [`IndexService::search_until`] over every drive at once, a thread each (and each drive
    /// on several threads, narrowing within its own earlier matches), so a search takes about as
    /// long as the slowest drive's; their best `limit` hits as one list. `None` once `cancel` is
    /// set.
    pub fn search_until(
        &self,
        input: &str,
        clock: Clock,
        wanted: impl Into<Wanted>,
        limit: usize,
        show_hidden: bool,
        cancel: &AtomicBool,
    ) -> Option<Vec<IndexHit>> {
        let wanted = wanted.into();
        let parts = self.parts();
        let search = |part: &Arc<IndexService>| {
            part.search_until(input, clock, wanted, limit, show_hidden, cancel)
        };
        let (first, others) = match parts.as_slice() {
            [] => return Some(Vec::new()),
            [one] => return search(one),
            [first, others @ ..] => (first, others),
        };
        let found: Vec<Option<Vec<IndexHit>>> = std::thread::scope(|scope| {
            let running: Vec<_> = others
                .iter()
                .map(|part| {
                    let started = std::thread::Builder::new()
                        .name("index-search-drive".into())
                        .spawn_scoped(scope, || search(part));
                    // A thread that can't start: that drive is searched here instead.
                    started.map_err(|err| {
                        log::warn!("index: searching a drive on this thread, no thread: {err}");
                        part
                    })
                })
                .collect();
            let mut found = vec![search(first)];
            for one in running {
                found.push(match one {
                    Ok(thread) => thread
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                    Err(part) => search(part),
                });
            }
            found
        });
        let mut hits = Vec::new();
        for one in found {
            hits.extend(one?);
        }
        Some(best(hits, limit))
    }

    /// [`IndexService::count_until`] over every drive.
    pub fn count_until(
        &self,
        input: &str,
        clock: Clock,
        names: NameMatch,
        show_hidden: bool,
        cancel: &AtomicBool,
    ) -> Option<usize> {
        self.parts()
            .iter()
            .map(|part| part.count_until(input, clock, names, show_hidden, cancel))
            .sum()
    }

    /// [`IndexService::frecent_hits`] over every drive.
    pub fn frecent_hits(
        &self,
        input: &str,
        clock: Clock,
        names: NameMatch,
        show_hidden: bool,
        snapshot: &FrecencySnapshot,
        max: usize,
    ) -> Vec<IndexHit> {
        let mut hits = Vec::new();
        for part in self.parts() {
            hits.extend(part.frecent_hits(input, clock, names, show_hidden, snapshot, max));
        }
        best(hits, max)
    }

    /// [`IndexService::usage_below`] from the drive `dir` is on.
    pub fn usage_below(
        &self,
        dir: &Path,
        cluster: u64,
        profiles: Option<&crate::dirsize::Profiles>,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(&crate::dirsize::Space),
    ) -> Option<crate::dirsize::Space> {
        self.part_of(dir)?
            .usage_below(dir, cluster, profiles, cancel, progress)
    }

    /// [`IndexService::child_dir_sizes`] from the drive `dir` is on.
    pub fn child_dir_sizes(
        &self,
        dir: &Path,
        cancel: &AtomicBool,
    ) -> Option<Vec<(String, crate::dirsize::DirSize)>> {
        self.part_of(dir)?.child_dir_sizes(dir, cancel)
    }

    /// [`IndexService::items_under`] from the drive `dir` is on.
    pub fn items_under(
        &self,
        dir: &Path,
        show_hidden: bool,
        cancel: &AtomicBool,
        found: &mut ItemSink<'_>,
    ) -> Option<IndexedTree> {
        self.part_of(dir)?
            .items_under(dir, show_hidden, cancel, found)
    }

    /// [`IndexService::hot_folders`] of all drives, the most changed first, at most `max`.
    pub fn hot_folders(&self, threshold: u32, max: usize) -> Vec<(PathBuf, u32)> {
        let mut all: Vec<(PathBuf, u32)> = self
            .parts()
            .iter()
            .flat_map(|p| p.hot_folders(threshold, max))
            .collect();
        all.sort_by_key(|(_, count)| Reverse(*count));
        all.truncate(max);
        all
    }

    /// [`IndexService::hot_folders_per_root`] of all drives.
    pub fn hot_folders_per_root(&self, threshold: u32, per_root: usize) -> Vec<(PathBuf, u32)> {
        self.parts()
            .iter()
            .flat_map(|p| p.hot_folders_per_root(threshold, per_root))
            .collect()
    }

    /// [`IndexService::root_status`] of every root, in the order of the roots; a drive whose
    /// service isn't started yet as one without an index.
    pub fn root_status(&self) -> Vec<RootStatus> {
        let known: Vec<RootStatus> = self.parts().iter().flat_map(|p| p.root_status()).collect();
        self.inner
            .opts
            .roots
            .iter()
            .map(|root| {
                known
                    .iter()
                    .find(|s| crate::path::same(&s.root, root))
                    .cloned()
                    .unwrap_or_else(|| RootStatus {
                        root: root.clone(),
                        items: None,
                        changed_at: None,
                    })
            })
            .collect()
    }
}

impl Drop for IndexSet {
    fn drop(&mut self) {
        self.inner.stopped.store(true, Ordering::Relaxed);
        // Each service stops as it is dropped (walks end, watches go).
        let parts = std::mem::take(&mut *self.inner.parts.write());
        drop(parts);
    }
}

/// The best `limit` of `hits` (each drive's come sorted), best first; at equal scores in the
/// order of the drives.
fn best(mut hits: Vec<IndexHit>, limit: usize) -> Vec<IndexHit> {
    // Stable: equal scores keep their order.
    hits.sort_by_key(|hit| Reverse(hit.score()));
    hits.truncate(limit);
    hits
}

impl SetInner {
    /// Starts each drive's service ([`Self::plan`]), then tells.
    fn start_parts(self: &Arc<Self>) {
        for (roots, cache) in self.plan() {
            if self.stopped.load(Ordering::Relaxed) {
                return;
            }
            self.start_part(roots, cache);
        }
        (self.on_change)();
    }

    /// Which services to start, each with its roots and saved file: one per drive, its own
    /// file. An index of several drives saved before is used as it is for them while all of
    /// them are still there (until its next merge splits it), and split now when one of them
    /// isn't; one whose drives have newer files of their own (a merge split it) is deleted.
    fn plan(&self) -> Vec<(Vec<PathBuf>, Option<PathBuf>)> {
        let roots = &self.opts.roots;
        let Some(cache) = self.opts.cache.clone() else {
            return roots.iter().map(|r| (vec![r.clone()], None)).collect();
        };
        let ours = |r: &PathBuf| roots.iter().any(|root| crate::path::same(root, r));
        // The roots of an index of several drives saved before, used as it is.
        let mut together: Option<Vec<PathBuf>> = None;
        if let Some((file, header)) = newest_header(&cache) {
            let split_since = header.roots.iter().all(|r| {
                newest_header(&drive_file(&cache, r))
                    .is_some_and(|(_, own)| own.built_at > header.built_at)
            });
            if split_since {
                log::info!("global search: each drive has its own index file now");
                remove_saved(&cache);
            } else if header.roots.iter().all(ours) {
                together = Some(header.roots);
            } else if self.split_saved(&file, &cache) {
                remove_saved(&cache);
            }
        }
        let mut parts: Vec<(Vec<PathBuf>, Option<PathBuf>)> = roots
            .iter()
            .filter(|root| {
                together
                    .iter()
                    .flatten()
                    .all(|r| !crate::path::same(r, root))
            })
            .map(|root| (vec![root.clone()], Some(drive_file(&cache, root))))
            .collect();
        self.forget_away(&cache);
        if let Some(together) = together {
            parts.push((together, Some(cache)));
        }
        let place = |part: &(Vec<PathBuf>, Option<PathBuf>)| {
            roots
                .iter()
                .position(|root| part.0.iter().any(|r| crate::path::same(r, root)))
                .unwrap_or(usize::MAX)
        };
        parts.sort_by_key(place);
        parts
    }

    /// Writes a file per drive of the index of several drives saved at `file`, one of which
    /// isn't among the roots any more, without walking any of them ([`Index::merge_plan_of_root`]):
    /// the drives still there go on from them, the one gone keeps its own while it is away
    /// ([`AWAY_KEPT`]). What was recorded in its log since it was saved is not carried over:
    /// the journal replays it, or a drive without one is walked when its index is stale, as
    /// after any start. Whether all were written.
    fn split_saved(&self, file: &Path, cache: &Path) -> bool {
        let index = match Index::open(file) {
            Ok(index) => index,
            Err(err) => {
                log::info!("global search: cannot split {}: {err}", file.display());
                return false;
            }
        };
        let rules = BuildRules::default();
        for (r, root) in index.roots().iter().enumerate() {
            let Some(mut plan) = index.merge_plan_of_root(None, None, &rules, &self.stopped, r)
            else {
                return false;
            };
            plan.keep_build_rules();
            let own = drive_file(cache, root);
            if let Err(err) = save_with(&own, |w| plan.write_to(w, &self.stopped)) {
                log::warn!("failed to save index file {}: {err}", own.display());
                return false;
            }
        }
        log::info!(
            "global search: split the index of {} into a file per drive (drives changed)",
            crate::index::roots_label(index.roots())
        );
        true
    }

    /// Deletes the files of drives away for longer than [`AWAY_KEPT`] (not among the roots, their
    /// index not written to since).
    fn forget_away(&self, cache: &Path) {
        let Some(dir) = cache.parent() else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let ours: Vec<PathBuf> = self
            .opts
            .roots
            .iter()
            .map(|root| drive_file(cache, root))
            .collect();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            // `index-drive-c.bin`, not its alternate (`index-drive-c.alt.bin`).
            let drive_index = name.starts_with("index-drive-")
                && path.extension().is_some_and(|ext| ext == "bin")
                && !name.contains(".alt.");
            if !drive_index || ours.contains(&path) {
                continue;
            }
            let away = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|at| at.elapsed().ok())
                .is_some_and(|age| age >= AWAY_KEPT);
            if away {
                log::info!("global search: drive away for long, deleting {name}");
                remove_saved(&path);
            }
        }
    }

    /// Starts the service of `roots` with saved file `cache`. One of several drives saved before
    /// splits at its next merge ([`IndexService::split_at_next_merge`]).
    fn start_part(self: &Arc<Self>, roots: Vec<PathBuf>, cache: Option<PathBuf>) {
        let opts = self.part_options(&roots, cache);
        let on_change = Arc::clone(&self.on_change);
        let service = Arc::new(IndexService::start_in(
            Arc::clone(&self.fs),
            opts,
            Arc::clone(&self.turns),
            move || on_change(),
        ));
        if roots.len() > 1
            && let Some(cache) = self.opts.cache.clone()
        {
            let weak = Arc::downgrade(self);
            let split = roots;
            service.split_at_next_merge(
                move |root| drive_file(&cache, root),
                move || {
                    if let Some(set) = weak.upgrade() {
                        set.replace_split(&split);
                    }
                },
            );
        }
        let mut parts = self.parts.write();
        parts.push(service);
        let roots = &self.opts.roots;
        parts.sort_by_key(|part| {
            roots
                .iter()
                .position(|root| part.roots().iter().any(|r| crate::path::same(r, root)))
                .unwrap_or(usize::MAX)
        });
    }

    /// The service of several drives `roots` wrote a file per drive at its merge: it goes, and
    /// each of its drives still among the roots starts from its own file.
    fn replace_split(self: &Arc<Self>, roots: &[PathBuf]) {
        let mut parts = self.parts.write();
        let at = parts.iter().position(|part| part.roots() == roots);
        let old = at.map(|at| parts.remove(at));
        drop(parts);
        // Its journal followers and watchers stop before the drives' own start.
        drop(old);
        let Some(cache) = self.opts.cache.clone() else {
            return;
        };
        for root in roots {
            if self.stopped.load(Ordering::Relaxed) {
                return;
            }
            if self.opts.roots.iter().any(|r| crate::path::same(r, root)) {
                self.start_part(vec![root.clone()], Some(drive_file(&cache, root)));
            }
        }
        (self.on_change)();
    }

    /// The set's options for the service of `roots`, saved at `cache`.
    fn part_options(&self, roots: &[PathBuf], cache: Option<PathBuf>) -> IndexOptions {
        let o = &self.opts;
        let drives = roots
            .iter()
            .map(|root| {
                o.roots
                    .iter()
                    .position(|r| crate::path::same(r, root))
                    .and_then(|i| o.drives.get(i).cloned())
                    .unwrap_or_default()
            })
            .collect::<Vec<RootDrive>>();
        // Drives without a seek penalty build at once, sharing the threads one build of all of
        // them had ([`IndexOptions::threads`]) rather than each taking them all; an index of
        // several drives shares them within.
        let parallel = (0..o.roots.len())
            .filter(|&i| matches!(o.drives.get(i), None | Some(RootDrive::Parallel)))
            .count();
        let threads = if roots.len() == 1 && drives.iter().all(|d| *d == RootDrive::Parallel) {
            (o.threads / parallel.max(1)).max(1)
        } else {
            o.threads
        };
        IndexOptions {
            roots: roots.to_vec(),
            drives,
            cache,
            threads,
            thread_init: Arc::clone(&o.thread_init),
            refresh_after: o.refresh_after,
            journal: o.journal.as_ref().map(Arc::clone),
            can_build: Arc::clone(&o.can_build),
            skip_build_dirs: o.skip_build_dirs,
            passive: o.passive,
            // All of them, as an index of several drives saved before has them: one of its own
            // with others would look like other rules.
            excluded: o.excluded.clone(),
            defaults: o.defaults.clone(),
            max_items: o.max_items,
            incremental: o.incremental,
            private_bytes: o.private_bytes,
            searches: Arc::clone(&o.searches),
        }
    }
}
