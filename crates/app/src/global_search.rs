// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Global search ("this PC" scope): the index is built only when enabled in settings (off by
//! default).
//!
//! - Indexes local fixed drives (no network or removable drives), stored at
//!   `%LOCALAPPDATA%\Arke\index.bin`.
//! - The walk runs on a background thread at lowest I/O priority (`THREAD_MODE_BACKGROUND_BEGIN`).
//!   A hard disk is walked by one thread, depth first, one partition after the other
//!   ([`root_drives`], #1329).
//! - Core logic is in `arke_core::index_service`; this module handles toggling, status and
//!   dispatching queries.
//! - With the optional background service (`arke-indexd`) installed, NTFS drives update live from
//!   the USN journal and changes made while closed are caught up on next start. Install/remove goes
//!   through UAC.
//! - Network locations (SMB shares, mapped drives) are indexed too while "add network drives and
//!   recently opened shares automatically" is on (`Settings::search_network_auto`, the default),
//!   except WebDAV ones (SharePoint libraries and the like): walking those whole gets the
//!   connection dropped (#1592), so they only join when added by hand. Each location can be opted
//!   in or out from the sidebar context menu (`Settings::search_network`,
//!   `Settings::search_network_excluded`) and gets its own index and cache file, so a slow or offline share
//!   never holds up local drives. Unreachable shares use the last cache (no rebuild, results stay)
//!   and are probed again when Arke regains focus. Full rewalks happen at most daily; otherwise the
//!   watcher keeps them current. A share reached both through a mapped drive and as
//!   `\\server\share` is indexed once.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Weak;
use std::sync::atomic::{AtomicBool, Ordering};

use arke_core::Fs;
use arke_core::index::{IndexHit, ItemSink, RootDrive};
use arke_core::index_query::{self as iq, BestBy, NameMatch, Wanted};
use arke_core::index_service::{IndexOptions, IndexService, IndexSet, IndexStatus, OpenSearches};
use arke_core::journal::Journal;
use gpui::{App, AppContext, Context, Entity, Global, Subscription, Task};

use crate::settings::SettingsStore;
use crate::shell::{PlaceKind, Shell};

/// Visited items at most added to one query's results.
const FRECENT_MAX: usize = 32;

/// Ranking signals: the visit history plus the profile and system folders (from the environment,
/// read once).
fn rank_signals(
    history: Option<Arc<arke_core::frecency::FrecencySnapshot>>,
) -> arke_core::rank::RankSignals {
    static FOLDERS: std::sync::OnceLock<(Option<PathBuf>, Vec<PathBuf>)> =
        std::sync::OnceLock::new();
    let (home, system) = FOLDERS.get_or_init(|| {
        let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let home = var("USERPROFILE");
        let mut system: Vec<PathBuf> = [
            "SystemRoot",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramData",
        ]
        .into_iter()
        .filter_map(var)
        .collect();
        if let Some(home) = &home {
            system.push(home.join("AppData"));
        }
        (home, system)
    });
    arke_core::rank::RankSignals::new(history, home.as_deref(), system)
}

/// Which roots to index.
#[derive(Clone)]
pub(crate) enum Roots {
    /// Local fixed drives (discovered in the background)
    LocalDrives,
    /// Explicit roots (tests)
    #[cfg_attr(not(test), expect(dead_code, reason = "only tests use fixed roots"))]
    Fixed(Vec<PathBuf>),
}

/// Most items one network location's index holds. A share can be far larger than anyone searches
/// (a NAS with years of files), and walking all of it keeps the NAS and Arke busy for hours.
const NET_MAX_ITEMS: usize = 2_000_000;
/// Folders of one network location listed at once while indexing it. Listing a folder on a share
/// is a round trip that the server answers from its disks: one at a time, a share of 1.4 million
/// items took eight minutes; eight at once (with large fetches) take a little over three.
const NET_THREADS: usize = 8;

/// The network locations' index services, for searches on background threads (see
/// [`indexed_tree`]).
static NET_SERVICES: parking_lot::RwLock<Vec<Arc<IndexService>>> =
    parking_lot::RwLock::new(Vec::new());

/// The local drives' index (a service per drive), for searches on background threads (see
/// [`indexed_tree`]). Weak: turning global search off drops the services, and with them this.
static LOCAL_SERVICE: parking_lot::RwLock<Weak<IndexSet>> = parking_lot::RwLock::new(Weak::new());

/// Everything below `dir` from the index of the drive or network location it is in, handed to
/// `found` as found, so a search there doesn't walk all of it (#563); `None` when no current
/// index covers it. Background threads only.
pub(crate) fn indexed_tree(
    dir: &std::path::Path,
    show_hidden: bool,
    cancel: &AtomicBool,
    found: &mut ItemSink<'_>,
) -> Option<arke_core::index::IndexedTree> {
    let services = NET_SERVICES.read().clone();
    let mut handed = false;
    for service in services {
        let tree = service.items_under(dir, show_hidden, cancel, &mut |item| {
            handed = true;
            found(item)
        });
        // Once one handed over items, it was the one covering `dir`, even if it stopped.
        if tree.is_some() || handed {
            return tree;
        }
    }
    let local = LOCAL_SERVICE.read().upgrade()?;
    local.items_under(dir, show_hidden, cancel, found)
}

/// Index of one network location.
pub(crate) struct NetIndex {
    pub(crate) root: PathBuf,
    service: Option<Arc<IndexService>>,
    pub(crate) status: IndexStatus,
    /// Unreachable at last probe (using the cache, not updating)
    pub(crate) offline: bool,
    /// Opened during this session (the NAS is awake); only then is it watched and updated,
    /// otherwise the cache is used
    pub(crate) awake: bool,
    worker: Option<Task<()>>,
}

pub(crate) struct GlobalSearch {
    /// Network locations added by the user (same order as settings)
    pub(crate) net: Vec<NetIndex>,
    /// Skip build and package cache folders (from settings)
    skip_build_dirs: bool,
    /// Local drives and folders excluded from the index (from settings)
    skipped_drives: Vec<PathBuf>,
    excluded: Vec<PathBuf>,
    /// The default exclusions added back (from settings).
    added_back: Vec<String>,
    fs: Arc<dyn Fs>,
    shell: Arc<dyn Shell>,
    roots: Roots,
    cache: Option<PathBuf>,
    enabled: bool,
    service: Option<Arc<IndexSet>>,
    /// The "this PC" searches on screen: every index started here tells them of the changes that
    /// concern them (#2343). Outlives the indexes, so one that is started over finds them.
    searches: Arc<OpenSearches>,
    pub(crate) status: IndexStatus,
    /// Whether the background service is installed (`None`: not asked yet, or a system without
    /// one)
    pub(crate) service_installed: Option<bool>,
    /// The installed service's version when it isn't this Arke's (its program was copied at
    /// install and stays as it was when Arke updates): Settings offers to update it.
    pub(crate) service_outdated: Option<String>,
    /// Install or remove in progress (waiting for UAC consent)
    pub(crate) service_busy: bool,
    _settings: Subscription,
    /// Saves what the index services recorded when Arke quits ([`Self::save_before_quit`]).
    _quit: Subscription,
    worker: Option<Task<()>>,
}

struct GlobalSearchHandle(Entity<GlobalSearch>);

impl Global for GlobalSearchHandle {}

impl GlobalSearch {
    /// Create (or reuse the existing one). On/off follows the `global_search` setting.
    pub(crate) fn init(
        fs: Arc<dyn Fs>,
        shell: Arc<dyn Shell>,
        roots: Roots,
        cache: Option<PathBuf>,
        cx: &mut App,
    ) -> Entity<Self> {
        if let Some(handle) = cx.try_global::<GlobalSearchHandle>() {
            return handle.0.clone();
        }
        let settings = SettingsStore::global(cx);
        let entity = cx.new(|cx| {
            let sub = cx.observe(&settings, |this: &mut Self, _, cx| this.sync(cx));
            let mut this = Self {
                net: Vec::new(),
                skip_build_dirs: SettingsStore::global(cx)
                    .read(cx)
                    .settings
                    .search_skip_build_dirs,
                skipped_drives: SettingsStore::global(cx)
                    .read(cx)
                    .settings
                    .search_skipped_drives
                    .clone(),
                excluded: SettingsStore::global(cx)
                    .read(cx)
                    .settings
                    .search_excluded
                    .clone(),
                added_back: SettingsStore::global(cx)
                    .read(cx)
                    .settings
                    .search_defaults_added_back
                    .clone(),
                fs,
                shell,
                roots,
                cache,
                enabled: false,
                service: None,
                searches: Arc::default(),
                status: IndexStatus::default(),
                service_installed: None,
                service_outdated: None,
                service_busy: false,
                _settings: sub,
                _quit: cx.on_app_quit(Self::save_before_quit),
                worker: None,
            };
            this.sync(cx);
            this
        });
        cx.set_global(GlobalSearchHandle(entity.clone()));
        entity
    }

    /// Quitting: what the index services recorded since their last checkpoint is saved, so what
    /// was added while Arke ran is found after it starts again, also without the search service
    /// (whose journal would replay it). Written on a background thread; nothing to write, no
    /// write.
    fn save_before_quit(&mut self, cx: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
        let local = self.service.clone();
        let services: Vec<Arc<IndexService>> = self
            .net
            .iter()
            .filter_map(|n| n.service.as_ref())
            .cloned()
            .collect();
        let background = cx.background_executor().clone();
        async move {
            if local.is_none() && services.is_empty() {
                return;
            }
            background
                .spawn(async move {
                    if let Some(local) = local {
                        local.save_changes();
                    }
                    for service in services {
                        service.save_changes();
                    }
                })
                .await;
        }
    }

    pub(crate) fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalSearchHandle>().map(|h| h.0.clone())
    }

    pub(crate) const fn enabled(&self) -> bool {
        self.enabled
    }

    /// The "this PC" searches on screen, for one to join.
    pub(crate) const fn searches(&self) -> &Arc<OpenSearches> {
        &self.searches
    }

    /// Turn on global search (writes the setting; `sync` then starts it).
    pub(crate) fn enable(cx: &mut App) {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.global_search = true, cx));
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let store = SettingsStore::global(cx).read(cx);
        let settings = &store.settings;
        let want = settings.global_search;
        let skip = settings.search_skip_build_dirs;
        // The history's use is read from other threads too (the integration API's `search`).
        crate::search_history::publish_used(settings.search_history);
        let scope = (
            settings.search_skipped_drives.clone(),
            settings.search_excluded.clone(),
        );
        let want_net = if want {
            let real = matches!(self.roots, Roots::LocalDrives);
            let drives = if real {
                crate::platform::sys::network_drive_roots()
            } else {
                Vec::new()
            };
            // The shares opened lately are the session's (`session_state.rs`).
            let shares = store.state.get().net_places.clone();
            // Where a mapped drive points comes from Windows' own record, no network access.
            one_walk_per_share(
                settings.searched_network(&drives, &shares, network_target),
                |root| real.then(|| network_target(root)).flatten(),
            )
        } else {
            Vec::new()
        };
        let same_drives = skip == self.skip_build_dirs && scope.0 == self.skipped_drives;
        let added_back = settings.search_defaults_added_back.clone();
        if added_back != self.added_back {
            // Default exclusions added back or taken again: the index there is is brought in
            // line, no rebuild (a service started over below starts with them).
            if same_drives && let Some(service) = &self.service {
                service.set_defaults_added_back(&added_back);
            }
            self.added_back = added_back;
        }
        if same_drives
            && scope.1 != self.excluded
            && let Some(service) = &self.service
        {
            // Only the folders left out: what is inside them is taken out of the index there is
            // (or listed again), no rebuild, and Settings keeps its list of the busiest folders.
            self.excluded = scope.1;
            service.set_excluded(self.excluded.clone());
        } else if !same_drives || scope.1 != self.excluded {
            // Build-folder skipping or excluded drives changed: start over, the index scope is
            // different.
            self.skip_build_dirs = skip;
            (self.skipped_drives, self.excluded) = scope;
            self.net.clear();
            if self.enabled {
                self.service = None;
                self.worker = None;
                self.status = IndexStatus::default();
                self.start(cx);
            }
        }
        self.sync_net(&want_net, cx);
        if want == self.enabled {
            return;
        }
        self.enabled = want;
        // Off: dropping the service stops the walk and the watcher.
        self.service = None;
        self.worker = None;
        self.status = IndexStatus::default();
        self.publish_services();
        if want {
            self.start(cx);
        } else {
            // Nothing to list any more.
            self.searches.all_changed();
        }
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let fs = Arc::clone(&self.fs);
        let shell = Arc::clone(&self.shell);
        let roots = self.roots.clone();
        let real = matches!(roots, Roots::LocalDrives);
        let skip_build_dirs = self.skip_build_dirs;
        let skipped_drives = self.skipped_drives.clone();
        let excluded = self.excluded.clone();
        let added_back = self.added_back.clone();
        let cache = self.cache.clone();
        let searches = Arc::clone(&self.searches);
        let (changed_tx, changed_rx) = flume::unbounded::<()>();
        let (service_tx, service_rx) = flume::bounded::<(Arc<IndexSet>, bool, Option<String>)>(1);
        crate::explorer::spawn_thread("index-roots", move || {
            // The background service only applies to real drives, not the fake ones in tests.
            let installed = matches!(roots, Roots::LocalDrives)
                && crate::platform::sys::search_service_installed();
            let outdated = installed
                .then(|| service_outdated(crate::platform::sys::search_service_version()))
                .flatten();
            let roots = match roots {
                Roots::Fixed(roots) => roots,
                Roots::LocalDrives => local_drives(shell.as_ref()),
            };
            let roots = without_skipped(roots, &skipped_drives);
            log::info!("global search index roots: {roots:?}");
            // Only real drives are asked about their disks; the fake ones in tests have none.
            let drives = if real {
                root_drives(&roots, crate::platform::sys::drive_seeks, |root| {
                    shell.drive_key(root)
                })
            } else {
                Vec::new()
            };
            let options = IndexOptions {
                searches,
                ..local_index_options(
                    roots,
                    drives,
                    cache,
                    installed.then(|| {
                        Arc::new(crate::platform::sys::SearchServiceJournal::new())
                            as Arc<dyn Journal>
                    }),
                    can_build(real),
                    skip_build_dirs,
                    excluded,
                    default_exclusions(real, &added_back),
                )
            };
            // A service per drive, each with a file of its own, searched as one.
            let service = IndexSet::start(fs, options, move || {
                let _ = changed_tx.send(());
            });
            // Receiver already gone (turned off again): the service drops here and stops.
            let _ = service_tx.send((Arc::new(service), installed, outdated));
        });
        self.worker = Some(cx.spawn(async move |this, cx| {
            let Ok((service, installed, outdated)) = service_rx.recv_async().await else {
                return;
            };
            let stored = this.update(cx, |this, cx| {
                this.joined(service.status());
                this.service = Some(service);
                // Only Windows and Linux have the service to offer; elsewhere nothing asks about
                // it, so the search panel shows no button to install it.
                this.service_installed =
                    (cfg!(windows) || cfg!(target_os = "linux")).then_some(installed);
                this.service_outdated = outdated;
                this.refresh_status(cx);
            });
            if stored.is_err() {
                return;
            }
            // The service notifies on status changes, and periodically while building.
            while changed_rx.recv_async().await.is_ok() {
                while changed_rx.try_recv().is_ok() {}
                if this.update(cx, Self::refresh_status).is_err() {
                    return;
                }
            }
        }));
    }

    /// An index is about to be searched along with the others (or alone). If it is loaded already
    /// (`status` has a count), it said so before searches could reach it, and the ones on screen
    /// are asked again; otherwise it says so once it is. They run after this update.
    fn joined(&self, status: IndexStatus) {
        if status.count.is_some() {
            self.searches.all_changed();
        }
    }

    /// Sync network locations with settings: stop removed ones (dropping the service stops
    /// watching), start new ones.
    fn sync_net(&mut self, want: &[PathBuf], cx: &mut Context<Self>) {
        let before = self.net.len();
        self.net.retain(|n| want.contains(&n.root));
        let mut changed = before != self.net.len();
        if changed {
            // What was found there goes.
            self.searches.all_changed();
        }
        for root in want {
            if !self.net.iter().any(|n| n.root == *root) {
                self.net.push(NetIndex {
                    root: root.clone(),
                    service: None,
                    status: IndexStatus::default(),
                    offline: false,
                    // Fake test drives count as awake from the start.
                    awake: !matches!(self.roots, Roots::LocalDrives),
                    worker: None,
                });
                self.start_net(root.clone(), cx);
                changed = true;
            }
        }
        self.publish_services();
        if changed {
            cx.notify();
        }
    }

    /// Makes the local drives' and the network locations' indexes available to searches below
    /// them ([`indexed_tree`]). Called whenever one of them is started or dropped.
    fn publish_services(&self) {
        *NET_SERVICES.write() = self.net.iter().filter_map(|n| n.service.clone()).collect();
        *LOCAL_SERVICE.write() = self.service.as_ref().map_or_default(Arc::downgrade);
    }

    /// Start indexing a network location. If not opened yet this session (NAS may be asleep), read
    /// only the cache. If opened, probe the server (a few seconds max): reachable means watch and
    /// rewalk when stale (weekly, one connection); otherwise cache only.
    fn start_net(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let fs = Arc::clone(&self.fs);
        let real = matches!(self.roots, Roots::LocalDrives);
        let awake = self.net.iter().any(|n| n.root == root && n.awake);
        let skip_build_dirs = self.skip_build_dirs;
        let cache_dir = self
            .cache
            .as_ref()
            .and_then(|c| c.parent())
            .map(std::path::Path::to_path_buf);
        let searches = Arc::clone(&self.searches);
        let (changed_tx, changed_rx) = flume::unbounded::<()>();
        let (service_tx, service_rx) = flume::bounded::<(Arc<IndexService>, bool)>(1);
        let key = root.clone();
        crate::explorer::spawn_thread("index-net", move || {
            let online = awake && (!real || reachable(&root));
            log::info!(
                "global search: network location {} ({})",
                root.display(),
                match (awake, online) {
                    (false, _) => "not opened yet, using last cache",
                    (true, true) => "reachable",
                    (true, false) => "unreachable, using last cache",
                }
            );
            // A drive letter mapped to another share gets another cache.
            let target = real
                .then(|| {
                    use arke_core::net::NetProbe as _;
                    crate::platform::sys::SystemNetProbe.unc(&root)
                })
                .flatten();
            let cache = cache_dir.map(|dir| dir.join(net_cache_name(&root, target.as_deref())));
            let options = IndexOptions {
                roots: vec![root],
                // A share: what is behind it is the server's, and each listing waits on the
                // network more than on its disks.
                drives: Vec::new(),
                cache,
                // Each listing waits on the server: several at once, but few enough that the NAS
                // still answers everyone else.
                threads: NET_THREADS,
                thread_init: Arc::new(crate::platform::sys::lower_io_priority),
                // The watcher keeps it current while Arke runs; changes made while it was closed come
                // in with a daily rewalk, which lists again only folders that may have changed.
                refresh_after: std::time::Duration::from_hours(24),
                journal: None,
                can_build: can_build(real),
                skip_build_dirs,
                passive: !online,
                excluded: Vec::new(),
                // The default exclusions are this PC's system folders, not a share's.
                defaults: arke_core::index::DefaultExclusions::default(),
                max_items: Some(NET_MAX_ITEMS),
                // After the first walk, folders whose contents can't have changed aren't listed again.
                incremental: true,
                private_bytes,
                searches,
            };
            let service = IndexService::start(fs, options, move || {
                let _ = changed_tx.send(());
            });
            let _ = service_tx.send((Arc::new(service), awake && !online));
        });
        let slot = key.clone();
        let worker = cx.spawn(async move |this, cx| {
            let Ok((service, offline)) = service_rx.recv_async().await else {
                return;
            };
            let key2 = key.clone();
            let stored = this.update(cx, move |this, cx| {
                this.joined(service.status());
                if let Some(net) = this.net.iter_mut().find(|n| n.root == key2) {
                    net.service = Some(service);
                    net.offline = offline;
                }
                this.refresh_status(cx);
            });
            if stored.is_err() {
                return;
            }
            while changed_rx.recv_async().await.is_ok() {
                while changed_rx.try_recv().is_ok() {}
                if this.update(cx, Self::refresh_status).is_err() {
                    return;
                }
            }
        });
        if let Some(net) = self.net.iter_mut().find(|n| n.root == slot) {
            net.worker = Some(worker);
        }
    }

    /// A path was opened: if it's inside a network location that isn't awake yet, wake its index
    /// (the NAS is up, so it can update).
    pub(crate) fn wake(path: &std::path::Path, cx: &mut App) {
        let Some(global) = Self::global(cx) else {
            return;
        };
        let sleeping: Vec<PathBuf> = global
            .read(cx)
            .net
            .iter()
            .filter(|n| !n.awake && arke_core::path::is_within(path, &n.root))
            .map(|n| n.root.clone())
            .collect();
        if sleeping.is_empty() {
            return;
        }
        global.update(cx, |this, cx| {
            for root in sleeping {
                if let Some(net) = this.net.iter_mut().find(|n| n.root == root) {
                    log::info!("global search: {} opened, updating index", root.display());
                    net.awake = true;
                    net.service = None;
                    net.worker = None;
                    net.offline = false;
                    this.start_net(root, cx);
                }
            }
            this.publish_services();
            cx.notify();
        });
    }

    /// Arke regained focus: probe previously unreachable network locations and restart the ones
    /// that respond.
    pub(crate) fn recheck_network(&mut self, cx: &mut Context<Self>) {
        let offline: Vec<PathBuf> = self
            .net
            .iter()
            .filter(|n| n.offline && n.service.is_some())
            .map(|n| n.root.clone())
            .collect();
        if offline.is_empty() {
            return;
        }
        let (tx, rx) = flume::bounded::<Vec<PathBuf>>(1);
        crate::explorer::spawn_thread("index-net-recheck", move || {
            let _ = tx.send(offline.into_iter().filter(|r| reachable(r)).collect());
        });
        cx.spawn(async move |this, cx| {
            let Ok(back) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                for root in back {
                    if let Some(net) = this.net.iter_mut().find(|n| n.root == root) {
                        net.service = None;
                        net.worker = None;
                        net.offline = false;
                        this.start_net(root, cx);
                    }
                }
                this.publish_services();
            });
        })
        .detach();
    }

    fn refresh_status(&mut self, cx: &mut Context<Self>) {
        self.publish_services();
        for net in &mut self.net {
            let status = net.service.as_ref().map_or_default(|s| s.status());
            if status != net.status {
                net.status = status;
                cx.notify();
            }
        }
        let status = self.service.as_ref().map_or_default(|s| s.status());
        if status != self.status {
            self.status = status;
            cx.notify();
        }
    }

    /// The local drives' index service, for folder sizes (it answers only for volumes it follows
    /// live through the change journal).
    pub(crate) fn local_service(cx: &App) -> Option<Arc<IndexSet>> {
        Self::global(cx).and_then(|g| g.read(cx).service.clone())
    }

    /// Query in the background; `None` when there's no index yet. Names that match as typed
    /// come first (#396); similar ones (fuzzy) are looked for when `similar` asks, or when nothing
    /// matches as typed, and only if the query can have any ([`iq::has_similar`]). `best`: which
    /// `limit` of them, when more match.
    pub(crate) fn search(
        &self,
        query: String,
        limit: usize,
        similar: bool,
        best: BestBy,
        cx: &App,
    ) -> Option<Task<Found>> {
        let service = self.service.clone()?;
        let net: Vec<Arc<IndexService>> =
            self.net.iter().filter_map(|n| n.service.clone()).collect();
        let history = crate::search_history::SearchHistory::snapshot_for_search(cx);
        // Set when the returned task is dropped: the caller replaced it with a newer query, so
        // this one stops scanning instead of finishing for nobody.
        let cancel = Arc::new(AtomicBool::new(false));
        // Its own thread rather than the executor's pool: reading visited items from disk blocks.
        let (tx, rx) = flume::bounded(1);
        let flag = Arc::clone(&cancel);
        crate::explorer::spawn_thread("global-search", move || {
            if let Some(found) = query_indexes(
                &Indexes {
                    local: &service,
                    net: &net,
                    history,
                },
                &query,
                limit,
                similar,
                best,
                flag.as_ref(),
            ) {
                let _ = tx.send(found);
            }
        });
        Some(cx.background_executor().spawn(async move {
            let _cancel_on_drop = CancelOnDrop(cancel);
            rx.recv_async().await.unwrap_or_default()
        }))
    }

    /// Install or remove the background service (Windows: UAC's prompt, Linux: `pkexec`'s).
    /// Restarts indexing afterwards to use (or stop using) the journal.
    pub(crate) fn set_service(&mut self, install: bool, cx: &mut Context<Self>) {
        // It installs into Program Files and the service list; a portable copy writes nothing
        // outside its folder (#345).
        if self.service_busy || crate::paths::is_portable() || service_from_config() {
            return;
        }
        // Single binary: the service is `arke --indexd …` (Windows copies it to Program Files on
        // install; Linux uses a package's program where it is, copies another).
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        self.service_busy = true;
        cx.notify();
        let (tx, rx) = flume::bounded::<bool>(1);
        crate::explorer::spawn_thread("index-service-setup", move || {
            let args = if install {
                let Some(user) = crate::platform::sys::search_service_user() else {
                    let _ = tx.send(false);
                    return;
                };
                format!("--indexd install --user {user}")
            } else {
                "--indexd uninstall".to_string()
            };
            let ok = match crate::platform::sys::run_elevated(&exe, &args) {
                Ok(0) => true,
                Ok(code) => {
                    log::warn!(
                        "background service {} failed (exit code {code})",
                        if install { "install" } else { "removal" }
                    );
                    false
                }
                // e.g. the user declined UAC's or pkexec's prompt
                Err(err) => {
                    log::info!(
                        "background service {} not done: {err}",
                        if install { "install" } else { "removal" }
                    );
                    false
                }
            };
            let _ = tx.send(ok);
        });
        cx.spawn(async move |this, cx| {
            let ok = rx.recv_async().await.unwrap_or(false);
            let _ = this.update(cx, |this, cx| {
                this.service_busy = false;
                if ok && this.enabled {
                    // Restart: query the service and choose journal or watcher.
                    this.service = None;
                    this.worker = None;
                    this.status = IndexStatus::default();
                    this.publish_services();
                    this.start(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Rewalk everything ("Rebuild").
    pub(crate) fn rebuild(&self) {
        if let Some(service) = &self.service {
            service.rebuild();
        }
    }

    /// Drives came, went or were unlocked: one the index had to be built without may be readable
    /// now. Looks in the background.
    pub(crate) fn drives_changed(&self) {
        if let Some(service) = &self.service {
            service.drives_changed();
        }
    }
}

/// Whether the system's configuration turns the service on or off, not Arke (NixOS): no install
/// or remove button, a line saying how instead. Looked at once.
pub(crate) fn service_from_config() -> bool {
    static FROM_CONFIG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FROM_CONFIG.get_or_init(crate::platform::sys::search_service_from_config)
}

/// The oldest service program that still does everything this Arke needs from it. The service
/// is a copy of `arke.exe` made at install, replaced only by an update that asks for
/// administrator approval, and the pipe protocol keeps working across versions (a new request an
/// old service doesn't know just makes Arke fall back, see `arke_indexd::proto`). So an Arke
/// update must not ask for that approval each time: raise this only in a release that changes
/// what the service does for the index (journal reading, MFT listing), never for other changes.
/// 0.12.0: cloud placeholder folders are listed from the MFT.
const MIN_SERVICE_VERSION: (u64, u64, u64) = (0, 12, 0);

/// `major.minor.patch` of a version text (`0.12.0`, `0.12.0-rc.1`, `0.12.0-nightly.20261201`); the
/// suffix is ignored: a pre-release of a version has what that version's changes brought.
fn version_core(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.trim().split('-').next()?.split('.');
    let mut next = || parts.next()?.parse::<u64>().ok();
    Some((next()?, next()?, next()?))
}

/// Whether an installed service program of this version serves this Arke: the same version, or
/// one from [`MIN_SERVICE_VERSION`] on.
fn service_adequate(installed: &str, this_arke: &str, minimum: (u64, u64, u64)) -> bool {
    if installed == this_arke {
        return true;
    }
    version_core(installed).is_some_and(|v| v >= minimum)
}

/// The installed service's version if it is too old for this Arke (`installed`: what its program
/// says; `None` when that can't be read, e.g. the file is gone, which an update repairs too).
fn service_outdated(installed: Option<String>) -> Option<String> {
    match installed {
        Some(v) if service_adequate(&v, crate::build_info::VERSION, MIN_SERVICE_VERSION) => None,
        Some(v) => {
            log::info!(
                "search service is version {v}, too old for Arke {}: Settings › Search offers to \
                 update it",
                crate::build_info::VERSION
            );
            Some(v)
        }
        None => {
            log::info!(
                "search service program has no readable version; Settings offers to update it"
            );
            Some(String::from("?"))
        }
    }
}

/// What a "this PC" query found: the names that match as typed and, when looked for, the similar
/// ones (fuzzy, the exact ones left out).
#[derive(Default)]
pub(crate) struct Found {
    pub(crate) exact: Vec<IndexHit>,
    /// `None` when similar names weren't looked for.
    pub(crate) similar: Option<Vec<IndexHit>>,
}

/// What a query looks through: the local drives' index, the network locations', and what the
/// user visits (for ranking).
struct Indexes<'a> {
    local: &'a IndexSet,
    net: &'a [Arc<IndexService>],
    history: Option<Arc<arke_core::frecency::FrecencySnapshot>>,
}

/// Runs one "this PC" query: the one both the search box ([`GlobalSearch::search`]) and the
/// integration API ([`search_published`]) use, so they find the same items in the same order.
/// `None` when `cancel` was set. Blocks: call it from a background thread.
fn query_indexes(
    indexes: &Indexes<'_>,
    query: &str,
    limit: usize,
    similar: bool,
    best: BestBy,
    cancel: &AtomicBool,
) -> Option<Found> {
    let Indexes {
        local: service,
        net,
        history,
    } = indexes;
    let signals = rank_signals(history.clone());
    let clock = crate::platform::sys::clock();
    // Top hits from each index, merged and ordered by match quality, then by what the user opens
    // and where it is (`arke_core::rank`); picked by date or size, only by that.
    let pass = |names: NameMatch| -> Option<Vec<IndexHit>> {
        let wanted = Wanted { names, best };
        let mut hits = service.search_until(query, clock, wanted, limit, false, cancel)?;
        for service in *net {
            hits.extend(service.search_until(query, clock, wanted, limit, false, cancel)?);
        }
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        // Visited items the local index matched but didn't rank high enough to return. Not for
        // network locations: reading an item there can hang on a sleeping NAS.
        let extra = history
            .as_ref()
            .filter(|_| best == BestBy::Match)
            .map_or_else(Vec::new, |history| {
                service.frecent_hits(query, clock, names, false, history, FRECENT_MAX)
            });
        let parsed = iq::Query {
            names,
            best,
            ..iq::Query::parse(query, clock)
        };
        Some(arke_core::rank::merge(
            hits, extra, &parsed, &signals, limit,
        ))
    };
    let exact = pass(NameMatch::Exact)?;
    let wanted =
        (similar || exact.is_empty()) && iq::has_similar(&iq::Query::parse(query, clock).text);
    let similar = if wanted {
        Some(pass(NameMatch::Similar)?)
    } else {
        None
    };
    Some(Found { exact, similar })
}

/// Why [`search_published`] has nothing to search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotSearchable {
    /// "This PC" search is off (or just switched on and not started).
    Off,
    /// The first index is still being built.
    Building,
    /// Stopped by the caller.
    Cancelled,
}

impl NotSearchable {
    /// English text for the integration API's error message.
    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::Off => "the computer index is off",
            Self::Building => "the computer index is still being built",
            Self::Cancelled => "the search was stopped",
        }
    }
}

/// The names of the whole computer matching `query`, from the indexes the app published
/// ([`indexed_tree`] reads them too): what the integration API (`api.rs`) answers `search` from,
/// on a thread that isn't the UI thread's and has no GPUI context. The best `limit` exact matches
/// in the order the This PC search lists them (similar names are left out). Blocks.
///
/// With them, how many items match in all: `None` when that can't be told (a query with a
/// folder's name in it that has more matches than asked for).
pub(crate) fn search_published(
    query: &str,
    limit: usize,
    cancel: &AtomicBool,
) -> Result<(Vec<IndexHit>, Option<usize>), NotSearchable> {
    let local = LOCAL_SERVICE.read().upgrade().ok_or(NotSearchable::Off)?;
    if local.status().count.is_none() {
        return Err(NotSearchable::Building);
    }
    // The index has names only: `content:` is left out, as in the search box.
    let query = iq::without_content(query);
    let query = query.trim();
    if query.is_empty() {
        return Ok((Vec::new(), Some(0)));
    }
    let net = NET_SERVICES.read().clone();
    let indexes = Indexes {
        local: &local,
        net: &net,
        history: crate::search_history::published_for_search(),
    };
    // One more than asked for tells whether there are more; only then are they counted.
    let mut hits = query_indexes(&indexes, query, limit + 1, false, BestBy::Match, cancel)
        .map(|found| found.exact)
        .ok_or(NotSearchable::Cancelled)?;
    if hits.len() <= limit {
        let total = hits.len();
        return Ok((hits, Some(total)));
    }
    hits.truncate(limit);
    let clock = crate::platform::sys::clock();
    let total = net
        .iter()
        .map(|service| service.count_until(query, clock, NameMatch::Exact, false, cancel))
        .chain([local.count_until(query, clock, NameMatch::Exact, false, cancel)])
        .sum::<Option<usize>>();
    Ok((hits, total))
}

/// Sets the flag when dropped (a search task dropped before its result arrived).
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// This process's private memory in bytes, for the index services' merge log lines. The merge
/// looks at its memory here, so the resource counts are checked here too (`resource_growth.rs`).
fn private_bytes() -> Option<u64> {
    let _ = crate::resource_growth::check();
    crate::platform::sys::memory_use().map(|(_, _, _, private)| private)
}

/// The folders the local drives index leaves out by default, bound to this user's system folders,
/// less the ones added back in settings. None for the fake drives of tests (`real` false).
pub(crate) fn default_exclusions(
    real: bool,
    added_back: &[String],
) -> arke_core::index::DefaultExclusions {
    if !real {
        return arke_core::index::DefaultExclusions::default();
    }
    arke_core::index::DefaultExclusions::new(&known_folders(), added_back)
}

/// The folders the default exclusions are bound to: this user's system folders, and Arke's own
/// (settings, the log, caches, the index itself), which it writes to all the time while it runs.
/// The one place both the index and Settings › Search take them from.
pub(crate) fn known_folders() -> arke_core::index::KnownFolders {
    arke_core::index::KnownFolders::of_this_user(arke_platform::paths::own_dirs())
}

/// Options for the local drives index. Shared with `--bench index` (see `bench_index.rs`) so the
/// benchmark builds exactly what the app builds.
pub(crate) fn local_index_options(
    roots: Vec<PathBuf>,
    drives: Vec<RootDrive>,
    cache: Option<PathBuf>,
    journal: Option<Arc<dyn Journal>>,
    can_build: Arc<dyn Fn() -> bool + Send + Sync>,
    skip_build_dirs: bool,
    excluded: Vec<PathBuf>,
    defaults: arke_core::index::DefaultExclusions,
) -> IndexOptions {
    // Half the cores (max 8) so indexing doesn't saturate small machines. Drives with a seek
    // penalty get one thread each instead (`drives`, #1329).
    let threads =
        (std::thread::available_parallelism().map_or(4, std::num::NonZero::get) / 2).clamp(1, 8);
    IndexOptions {
        roots,
        drives,
        cache,
        threads,
        thread_init: Arc::new(crate::platform::sys::lower_io_priority),
        // An index under a day old is used as is, no rescan at startup (changes while closed wait
        // for the scheduled rebuild).
        refresh_after: std::time::Duration::from_hours(24),
        journal,
        can_build,
        skip_build_dirs,
        passive: false,
        excluded,
        defaults,
        max_items: None,
        incremental: false,
        private_bytes,
        searches: Arc::default(),
    }
}

/// The drive each of `roots` is on, for how a walk lists it (#1329): a drive that `seeks` says
/// is a hard disk is walked by one thread of its own, and the partitions of one physical disk
/// (`disk`: [`Shell::drive_key`]) one after the other; the others share the walk's threads.
/// Asks each drive once (no disk access, microseconds); background thread.
pub(crate) fn root_drives(
    roots: &[PathBuf],
    seeks: impl Fn(&std::path::Path) -> bool,
    disk: impl Fn(&std::path::Path) -> String,
) -> Vec<RootDrive> {
    roots
        .iter()
        .map(|root| {
            if seeks(root) {
                RootDrive::Seeking(disk(root))
            } else {
                RootDrive::Parallel
            }
        })
        .collect()
}

/// Drops the drives the user excluded in settings.
pub(crate) fn without_skipped(roots: Vec<PathBuf>, skipped: &[PathBuf]) -> Vec<PathBuf> {
    roots
        .into_iter()
        .filter(|r| !skipped.iter().any(|s| arke_core::path::same(s, r)))
        .collect()
}

/// When a walk may run: real drives check system resources (defer under memory pressure or battery
/// saver); fake test drives always can.
fn can_build(real: bool) -> Arc<dyn Fn() -> bool + Send + Sync> {
    if real {
        Arc::new(crate::platform::sys::background_work_ok)
    } else {
        Arc::new(|| true)
    }
}

/// Whether the server is reachable (network locations; local is always reachable). Takes a few
/// seconds at most; call from a background thread.
fn reachable(root: &std::path::Path) -> bool {
    use arke_core::net::{NetProbe, Reach};
    let probe = crate::platform::sys::SystemNetProbe;
    let Some(server) = probe
        .unc(root)
        .and_then(|unc| arke_core::net::server_of(&unc))
    else {
        return true;
    };
    // A server the probe misjudged (#1161) is searched as Windows reaches it.
    !arke_core::net::probe_trusted(&server)
        || !matches!(probe.reach(&server), Reach::Down | Reach::NoSuchHost)
}

/// Cache file name of a network location's index. A mapped drive's name also covers the share it
/// points to (`target`), so remapping the letter to another share starts a new index instead of
/// using the old share's; a `\\server\share` location keeps the name it always had.
fn net_cache_name(root: &std::path::Path, target: Option<&std::path::Path>) -> String {
    let hash = match target.filter(|t| !arke_core::path::same(t, root)) {
        Some(target) => fnv(&PathBuf::from(format!(
            "{}|{}",
            root.display(),
            target.display()
        ))),
        None => fnv(root),
    };
    format!("index-net-{hash:016x}.bin")
}

/// Hash for network cache file names (FNV-1a, case-insensitive, stable across versions).
fn fnv(path: &std::path::Path) -> u64 {
    arke_core::hash::fnv1a(path.to_string_lossy().to_lowercase().as_bytes())
}

/// Network locations to index, each part of a share once: a mapped drive and the same
/// `\\server\share` (both added automatically when the share was opened both ways), or a folder
/// inside another location, would walk the same files twice and list them twice. The first of two
/// equal ones stays. `unc` gives where a mapped drive points.
fn one_walk_per_share(
    roots: Vec<PathBuf>,
    unc: impl Fn(&std::path::Path) -> Option<PathBuf>,
) -> Vec<PathBuf> {
    let keys: Vec<String> = roots
        .iter()
        .map(|root| arke_core::path::key(&unc(root).unwrap_or_else(|| root.clone())))
        .collect();
    let covered = |i: usize| {
        keys.iter().enumerate().any(|(j, other)| {
            j != i
                && if other == &keys[i] {
                    j < i
                } else {
                    arke_core::path::key_within(&keys[i], other)
                }
        })
    };
    roots
        .into_iter()
        .enumerate()
        .filter(|&(i, ref root)| {
            let keep = !covered(i);
            if !keep {
                log::info!(
                    "global search: {} is already indexed through another location",
                    root.display()
                );
            }
            keep
        })
        .map(|(_, root)| root)
        .collect()
}

/// Whether a local folder is in global search scope: `Some(true)` searched, `Some(false)` excluded
/// itself. `None` when not applicable (network, global search off, or a parent or whole drive
/// excluded; change it there or in settings). Reads settings only.
pub(crate) fn local_search_state(
    st: &crate::settings::Settings,
    path: &std::path::Path,
) -> Option<bool> {
    if !st.global_search || is_network_path(path) {
        return None;
    }
    let within = |root: &std::path::Path| arke_core::path::is_within(path, root);
    if st
        .search_excluded
        .iter()
        .any(|e| arke_core::path::same(e, path))
    {
        return Some(false);
    }
    let skipped = st.search_skipped_drives.iter().any(|d| within(d))
        || st.search_excluded.iter().any(|e| within(e));
    (!skipped).then_some(true)
}

/// Folder context menu "Exclude from this PC search" / "Include in this PC search". Removes the
/// exclusion when it's on this folder; an excluded parent can't be overridden here (use settings).
pub(crate) fn toggle_local_exclusion(path: PathBuf, cx: &mut App) {
    SettingsStore::global(cx).update(cx, |s, cx| {
        s.update(
            |st| {
                let before = st.search_excluded.len();
                st.search_excluded
                    .retain(|e| !arke_core::path::same(e, &path));
                if st.search_excluded.len() == before {
                    st.search_excluded.push(path);
                }
            },
            cx,
        );
    });
}

/// Roots of local fixed drives (no network or removable drives), each volume once: `subst`
/// drives and extra letters for an already listed volume are left out. Call from a background
/// thread.
pub(crate) fn local_drives(shell: &dyn Shell) -> Vec<PathBuf> {
    let roots: Vec<PathBuf> = shell
        .load_places()
        .into_iter()
        .filter(|p| matches!(p.kind, PlaceKind::Drive { remote: false, .. }))
        .map(|p| p.path)
        .filter(|p| {
            let fixed = shell.is_fixed_disk(p);
            if !fixed {
                log::info!(
                    "global search: {} is no fixed disk, not indexed",
                    p.display()
                );
            }
            fixed
        })
        .collect();
    // Fixed disks mounted where the sidebar lists none (`/home` on a partition of its own) are
    // part of this computer too.
    #[cfg(target_os = "linux")]
    let roots = {
        let mut roots = roots;
        let more = crate::platform::sys::unlisted_fixed_roots(&roots);
        roots.extend(more);
        roots
    };
    distinct_volumes(roots, |root| {
        drive_of(root)
            .and_then(crate::platform::sys::dos_device)
            .map(|device| DriveTarget::parse(&device))
    })
}

/// What a drive letter points at, from the DOS device table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DriveTarget {
    /// A volume (`\Device\HarddiskVolume3`).
    Volume(String),
    /// A folder on another drive (`subst S: C:\Users\me\Demo` maps S: to `\??\C:\Users\me\Demo`).
    Folder(PathBuf),
}

impl DriveTarget {
    pub(crate) fn parse(device: &str) -> Self {
        match device.strip_prefix(r"\??\") {
            Some(folder) => Self::Folder(PathBuf::from(folder)),
            None => Self::Volume(device.to_ascii_lowercase()),
        }
    }
}

/// Drive letter of a path (`C:\Users` to `C`).
fn drive_of(path: &std::path::Path) -> Option<char> {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return None;
    };
    match prefix.kind() {
        Prefix::Disk(l) | Prefix::VerbatimDisk(l) => Some(char::from(l).to_ascii_uppercase()),
        _ => None,
    }
}

/// Drops roots that would index a volume a second time: a `subst` drive whose folder lies on
/// another root (followed through chained `subst`s), and a second letter for a volume already
/// listed. Roots whose target is unknown are kept.
pub(crate) fn distinct_volumes(
    roots: Vec<PathBuf>,
    target: impl Fn(&std::path::Path) -> Option<DriveTarget>,
) -> Vec<PathBuf> {
    let targets: Vec<Option<DriveTarget>> = roots.iter().map(|r| target(r)).collect();
    let folder_of = |letter: char| {
        roots.iter().zip(&targets).find_map(|(r, t)| match t {
            Some(DriveTarget::Folder(f)) if drive_of(r) == Some(letter) => Some(f.clone()),
            _ => None,
        })
    };
    // Where a subst folder really is: rewrite the drive while it is itself a subst drive.
    let resolve = |folder: &std::path::Path| {
        let mut folder = folder.to_path_buf();
        for _ in 0..8 {
            let Some(base) = drive_of(&folder).and_then(folder_of) else {
                break;
            };
            // Past `C:` and `\`.
            let rest: PathBuf = folder.components().skip(2).collect();
            folder = base.join(rest);
        }
        folder
    };
    let mut volumes: Vec<&str> = Vec::new();
    let mut kept = Vec::with_capacity(roots.len());
    for (root, t) in roots.iter().zip(&targets) {
        match t {
            Some(DriveTarget::Folder(folder)) => {
                let real = resolve(folder);
                let covered = roots.iter().zip(&targets).find(|(r, t)| {
                    !matches!(t, Some(DriveTarget::Folder(_)))
                        && arke_core::path::is_within(&real, r.as_path())
                });
                if let Some((other, _)) = covered {
                    log::info!(
                        "global search: {} is {} on {}, not indexed twice",
                        root.display(),
                        real.display(),
                        other.display()
                    );
                    continue;
                }
            }
            Some(DriveTarget::Volume(volume)) => {
                if volumes.contains(&volume.as_str()) {
                    log::info!(
                        "global search: {} is a volume already indexed, skipped",
                        root.display()
                    );
                    continue;
                }
                volumes.push(volume);
            }
            None => {}
        }
        kept.push(root.clone());
    }
    kept
}

/// `%LOCALAPPDATA%\Arke\index.bin` (string handling only).
pub(crate) fn default_cache_path() -> Option<PathBuf> {
    crate::paths::index_cache_file()
}

pub(crate) use crate::platform::sys::is_network_path;

/// Whether a network location is in "this PC" search: added explicitly, or (in auto mode) a mapped
/// drive or recent share (`shares`, the session's network list) that isn't excluded.
pub(crate) fn is_searched(
    st: &crate::settings::Settings,
    shares: &[PathBuf],
    path: &std::path::Path,
) -> bool {
    st.search_network.iter().any(|p| p == path)
        || (auto_covered(st, shares, path) && !st.search_network_excluded.iter().any(|p| p == path))
}

fn auto_covered(
    st: &crate::settings::Settings,
    shares: &[PathBuf],
    path: &std::path::Path,
) -> bool {
    st.auto_covers(
        path,
        &crate::platform::sys::network_drive_roots(),
        shares,
        network_target,
    )
}

/// Where a network location points (`\\server\share\...`), from Windows' own record; no network
/// access. What tells a mapped drive on a WebDAV server from one on a file server.
pub(crate) fn network_target(path: &std::path::Path) -> Option<PathBuf> {
    use arke_core::net::NetProbe as _;
    crate::platform::sys::SystemNetProbe.unc(path)
}

/// Add to or remove from "this PC" search (sidebar and folder context menus). Auto-added locations
/// use the exclusion list; adding also turns on global search.
pub(crate) fn toggle_network(path: PathBuf, cx: &mut App) {
    SettingsStore::global(cx).update(cx, |s, cx| {
        let shares = s.state.get().net_places.clone();
        s.update(
            |st| {
                let auto = auto_covered(st, &shares, &path);
                if is_searched(st, &shares, &path) {
                    st.search_network.retain(|p| *p != path);
                    if auto && !st.search_network_excluded.contains(&path) {
                        st.search_network_excluded.push(path);
                    }
                } else {
                    st.search_network_excluded.retain(|p| *p != path);
                    if !auto && !st.search_network.contains(&path) {
                        st.search_network.push(path);
                    }
                    st.global_search = true;
                }
            },
            cx,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The service is outdated when its program reports another version, or none at all.
    #[test]
    fn a_service_from_another_version_is_outdated() {
        assert_eq!(
            service_outdated(Some(crate::build_info::VERSION.to_owned())),
            None
        );
        assert_eq!(
            service_outdated(Some("0.0.1-test".to_owned())),
            Some("0.0.1-test".to_owned())
        );
        assert_eq!(service_outdated(None), Some("?".to_owned()));
    }

    /// An Arke update doesn't ask to update the service while the installed one is new enough.
    #[test]
    fn a_service_new_enough_is_not_outdated_after_an_arke_update() {
        let min = (0, 12, 0);
        assert!(service_adequate("0.12.0", "0.12.3", min));
        assert!(service_adequate("0.12.1", "0.13.0", min));
        assert!(service_adequate("0.12.0-rc.1", "0.12.2", min));
        assert!(service_adequate("0.13.0-nightly.20261201", "0.12.2", min));
        assert!(service_adequate("0.11.2", "0.11.2", min), "same version");
        assert!(!service_adequate("0.11.2", "0.12.0", min));
        assert!(!service_adequate("0.9.10", "0.12.0", min));
        assert!(!service_adequate("garbage", "0.12.0", min));
        assert!(!service_adequate("", "0.12.0", min));
    }
    use std::path::Path;

    /// #1329: hard disks are named by their physical disk, so two partitions of one disk walk
    /// one after the other; a drive without a seek penalty isn't asked which disk it is on.
    #[test]
    fn hard_disks_are_named_by_their_physical_disk() {
        let roots: Vec<PathBuf> = [r"C:\", r"D:\", r"E:\", r"F:\"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let seeks = |root: &Path| !root.starts_with(r"C:\");
        let disk = |root: &Path| {
            assert!(!root.starts_with(r"C:\"), "the SSD isn't asked");
            if root.starts_with(r"F:\") {
                "disk2".to_owned()
            } else {
                "disk1".to_owned()
            }
        };
        assert_eq!(
            root_drives(&roots, seeks, disk),
            [
                RootDrive::Parallel,
                RootDrive::Seeking("disk1".into()),
                RootDrive::Seeking("disk1".into()),
                RootDrive::Seeking("disk2".into()),
            ]
        );
    }

    /// A drive letter mapped to another share gets another cache (its old index is another
    /// share's); a `\\server\share` location keeps the name it always had.
    #[test]
    fn a_remapped_drive_letter_gets_its_own_cache() {
        let p = PathBuf::from;
        let x = p(r"X:\");
        let first = net_cache_name(&x, Some(&p(r"\\10.0.0.1\dad")));
        assert_ne!(first, net_cache_name(&x, Some(&p(r"\\10.0.0.2\other"))));
        assert_eq!(first, net_cache_name(&x, Some(&p(r"\\10.0.0.1\DAD"))));
        let share = p(r"\\nas\share");
        assert_eq!(
            net_cache_name(&share, Some(&share)),
            format!("index-net-{:016x}.bin", fnv(&share))
        );
    }

    /// A share opened both through its mapped drive and as `\\server\share` (both added
    /// automatically) is walked once; so is a folder inside another location.
    #[test]
    #[cfg_attr(not(windows), ignore = "UNC paths")]
    fn each_share_is_indexed_once() {
        let p = PathBuf::from;
        let unc = |root: &Path| {
            root.to_string_lossy()
                .starts_with("X:")
                .then(|| p(r"\\10.0.0.1\dad"))
        };
        let roots = vec![
            p(r"X:\"),
            p(r"\\10.0.0.1\DAD"),
            p(r"\\10.0.0.1\dad\Projects"),
            p(r"\\nas\other"),
            p(r"\\nas\other\"),
            p(r"\\nas\other2"),
        ];
        assert_eq!(
            one_walk_per_share(roots, unc),
            [p(r"X:\"), p(r"\\nas\other"), p(r"\\nas\other2")]
        );
        // A folder listed before its share still goes: the share covers it.
        assert_eq!(
            one_walk_per_share(vec![p(r"\\nas\s\sub"), p(r"\\nas\s")], |_| None),
            [p(r"\\nas\s")]
        );
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
    fn local_folders_can_be_excluded_only_where_they_were_excluded() {
        let p = PathBuf::from;
        let mut st = crate::settings::Settings {
            global_search: true,
            search_excluded: vec![p(r"C:\Games")],
            search_skipped_drives: vec![p(r"D:\")],
            ..crate::settings::Settings::default()
        };
        assert_eq!(local_search_state(&st, Path::new(r"C:\Work")), Some(true));
        assert_eq!(local_search_state(&st, Path::new(r"c:\games")), Some(false));
        // Parent excluded or whole drive not indexed: can't change it here.
        assert_eq!(local_search_state(&st, Path::new(r"C:\Games\Steam")), None);
        assert_eq!(local_search_state(&st, Path::new(r"D:\Media")), None);
        assert_eq!(
            local_search_state(&st, Path::new(r"C:\GamesBackup")),
            Some(true)
        );
        st.global_search = false;
        assert_eq!(local_search_state(&st, Path::new(r"C:\Work")), None);
        assert!(arke_core::path::same(
            Path::new(r"C:\Games\"),
            Path::new(r"c:\GAMES")
        ));
    }

    /// A `subst` drive is a folder of another drive, and a volume can have more than one letter:
    /// each volume is indexed once (a `subst` drive used to be walked a second time).
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn each_volume_is_indexed_once() {
        let p = PathBuf::from;
        let table = |root: &Path| {
            let device = match root.to_str()? {
                r"C:\" => r"\Device\HarddiskVolume3",
                r"D:\" => r"\Device\HarddiskVolume5",
                // Same volume as D: under a second letter.
                r"E:\" => r"\Device\HARDDISKVOLUME5",
                r"S:\" => r"\??\C:\Users\me\AppData\Local\Temp\Arke Demo",
                // subst of a subst: still on C:.
                r"T:\" => r"\??\S:\nested",
                // subst of a folder on a drive that isn't indexed (skipped in settings).
                r"U:\" => r"\??\F:\Media",
                _ => return None,
            };
            Some(DriveTarget::parse(device))
        };
        let roots = ["C:\\", "D:\\", "E:\\", "S:\\", "T:\\", "U:\\", "V:\\"].map(p);
        assert_eq!(
            distinct_volumes(roots.to_vec(), table),
            ["C:\\", "D:\\", "U:\\", "V:\\"].map(p),
            "S: and T: are folders on C:, E: is D: again; U: and the unknown V: stay"
        );
        // Order doesn't matter: a subst drive listed before its drive is still dropped.
        assert_eq!(
            distinct_volumes(["S:\\", "C:\\"].map(p).to_vec(), table),
            [p("C:\\")]
        );
        assert_eq!(
            DriveTarget::parse(r"\??\C:\Users"),
            DriveTarget::Folder(p(r"C:\Users"))
        );
    }

    /// The real DOS device table: a fixed drive maps to a volume device, never to a folder.
    #[test]
    #[cfg_attr(not(windows), ignore = "the DOS device table is Windows only")]
    fn the_system_drive_is_a_volume() {
        let device = crate::platform::sys::dos_device('C').expect("C: exists");
        assert!(
            matches!(DriveTarget::parse(&device), DriveTarget::Volume(v) if v.starts_with(r"\device\")),
            "{device}"
        );
    }
}
