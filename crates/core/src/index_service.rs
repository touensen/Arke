// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Background service for global search: load cache, rebuild in the background, watch recursively.
//!
//! - **Startup**: load the saved index first (a few hundred ms) so queries work right away. If it
//!   is fresh enough ([`IndexOptions::refresh_after`]) we skip the walk and rely on watching; if
//!   too old we rebuild in the background and swap it in. Also rechecked periodically.
//! - **Changes**: one recursive watch per root. Changed paths accumulate briefly, then get `stat`ed
//!   in the background (attributes only, no open, so cloud placeholders aren't downloaded) and
//!   recorded in the [`Delta`] over the installed index (an index of its own that searches scan
//!   beside it), whose log (`index.delta`) checkpoints append to (also when quitting), so a
//!   restart that loads the saved index as is still has what was seen while Arke ran.
//! - **Merge**: once the changes come to 1/16 of the saved index, they are folded into a new
//!   saved index without walking again, written to its file as it is worked out
//!   ([`crate::index::MergePlan`]), at a quiet moment and at most 1% of the time
//!   ([`merge_policy`]). Changes inside folders the index doesn't go into are dropped
//!   before they are stat'ed, by the same rules the build goes by (#2009).
//! - **Rebuild**: when too many changes arrive at once or watch events are lost (buffer overflow);
//!   each one logs its [`Rebuild`] reason. Records already reflected in the new index are dropped
//!   afterwards. Many changes at once count only when the last rebuild is long enough ago for what
//!   it took (1% of the time, as merges): what changed while one ran arrives at once when it ends,
//!   and is recorded into the new index instead of starting the next.
//! - **Roots that can't be listed** (#1499): the others are indexed and saved without them. One
//!   there is no permission for stays empty; one that is only away keeps what the index had of it
//!   and is looked at again later. The saved index still names every root, so leaving one out
//!   doesn't look like changed settings at the next start. When nothing could be listed, or a
//!   build was let go, the next rebuilds wait, longer each time.
//! - **Queries**: [`IndexService::search`] is fast but still belongs on a background thread. When a
//!   query extends the previous one (`car` -> `carg`), only the previous matches are searched.
//!
//! - **Journal** (with the background service, see [`crate::journal`]): NTFS volumes use the USN
//!   journal instead of watching. The journal position is saved before building and replayed on the
//!   next start, so no periodic rebuilds; only a journal gap (cleared, wrapped) forces one. Volumes
//!   without the service keep using watching.
//!
//! - **Folder sizes**: on a journaled volume that is caught up, [`IndexService::child_dir_sizes`]
//!   and [`IndexService::usage_below`] (Properties, a whole drive too) answer from the index
//!   instead of walking. The build folders and exclusions it skips count with the totals taken
//!   from the listing it was built from; changes inside them aren't recorded, only that they
//!   happened, so one that changed is walked (once: that walk counts until it changes again).
//!   Other folders the index has no contents for are walked.
//!
//! - **Open searches** ([`OpenSearches`]): a search whose results are on screen is told when a
//!   change that can alter them has been recorded, and only then.
//!
//! - **Drives** ([`IndexSet`]): the local drives' index is a service per drive, each with a
//!   saved file of its own, searched as one: adding a drive builds only it, a merge or a journal
//!   gap rewrites only its drive.
//!
//! Dropping the service stops it: walks end early and watches are removed.

use parking_lot::{Mutex, RwLock, RwLockWriteGuard};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use crate::dirsize::Usage;
use crate::fs::Fs;
use crate::index::{BuildProgress, BuildRules, Delta, Index, RootDrive, SKIPPED_CLUSTER, Seen};
use crate::journal::{Cursor, Journal};
use hot::HotFolders;
pub use hot::RootStatus;
use left_out::LeftOut;
use search::Narrows;

mod align;
mod cache;
mod changes;
mod checkpoint;
mod delta_log;
mod folders;
mod hot;
mod journal;
mod left_out;
mod merge_policy;
mod open;
mod rebuild;
mod search;
mod set;

pub use open::{Listed, OpenSearch, OpenSearches};
pub use set::IndexSet;

/// The delta is made again without the items taken out again once this many more have piled up
/// ([`Shared::drop_needless_removals`]).
#[cfg(not(test))]
const NEEDLESS_REMOVALS_EVERY: usize = 4096;
#[cfg(test)]
const NEEDLESS_REMOVALS_EVERY: usize = 4;
/// Changes put into the delta under one hold of its lock: a large folder moved in is recorded in
/// parts, so a search waits for one part at most.
const CHANGES_PER_LOCK: usize = 8192;
/// The machine counts as idle for a merge once no search ran for this long
/// ([`merge_policy`]).
#[cfg(not(test))]
const IDLE_AFTER: Duration = Duration::from_mins(1);
#[cfg(test)]
const IDLE_AFTER: Duration = Duration::ZERO;
/// After lost watch events, minimum time since the last rebuild before rebuilding again (busy
/// system drives overflow often, and a rebuild takes tens of seconds). Sooner than that, the
/// rebuild is scheduled for when it's up.
#[cfg(not(test))]
const RESCAN_MIN_GAP: Duration = Duration::from_hours(1);
// Above the index's build time resolution (whole seconds), so "soon after" is really soon.
#[cfg(test)]
const RESCAN_MIN_GAP: Duration = Duration::from_secs(2);
/// After a journal gap, how long to wait before rebuilding: when the journal was deleted, the
/// system drive gets a new one within seconds, and with it the rebuild can read the MFT instead
/// of walking every folder.
#[cfg(not(test))]
const GAP_FIRST_DELAY: Duration = Duration::from_secs(5);
#[cfg(test)]
const GAP_FIRST_DELAY: Duration = Duration::from_millis(10);
/// Gaps coming back within this long count as repeats (something keeps deleting the journal, such
/// as a cleaner): each repeat doubles the wait before the next rebuild, from [`GAP_BACKOFF`] up
/// to [`GAP_BACKOFF_MAX`].
#[cfg(not(test))]
const GAP_REPEAT_WINDOW: Duration = Duration::from_hours(1);
#[cfg(test)]
const GAP_REPEAT_WINDOW: Duration = Duration::from_secs(5);
#[cfg(not(test))]
const GAP_BACKOFF: Duration = Duration::from_mins(2);
#[cfg(test)]
const GAP_BACKOFF: Duration = Duration::from_millis(300);
#[cfg(not(test))]
const GAP_BACKOFF_MAX: Duration = Duration::from_mins(30);
#[cfg(test)]
const GAP_BACKOFF_MAX: Duration = Duration::from_millis(1200);
/// After the index service went away, when to try following again (it restarts within seconds
/// when updated); about a minute in all before treating it as a journal gap.
#[cfg(not(test))]
const REFOLLOW_WAITS: &[Duration] = &[
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(15),
    Duration::from_secs(30),
];
#[cfg(test)]
const REFOLLOW_WAITS: &[Duration] = &[Duration::from_millis(10), Duration::from_millis(20)];
/// How often to check whether the index is stale while running.
const REFRESH_CHECK: Duration = Duration::from_mins(10);
/// A root that couldn't be listed (offline share) is tried again after this, then after twice as
/// long each time it still can't be, up to [`ROOT_RETRY_MAX`].
#[cfg(not(test))]
const ROOT_RETRY: Duration = Duration::from_mins(10);
#[cfg(test)]
const ROOT_RETRY: Duration = Duration::from_millis(50);
#[cfg(not(test))]
const ROOT_RETRY_MAX: Duration = Duration::from_hours(1);
#[cfg(test)]
const ROOT_RETRY_MAX: Duration = Duration::from_secs(2);
/// A build stopped at its memory budget (#1242) is tried again after this, with the current index
/// serving meanwhile: memory may be freer then, and a build that keeps reaching it costs a few
/// seconds an hour, not the system.
const OVER_BUDGET_RETRY: Duration = Duration::from_hours(1);
/// With [`IndexOptions::incremental`], a full walk at least this often: a refresh doesn't see
/// files changed in place, or attribute changes, in folders it takes over.
const FULL_WALK_EVERY: Duration = Duration::from_hours(24 * 7);
/// How often to consider saving a checkpoint with a journal (latest position + changes since the
/// build); [`checkpoint_due`] decides whether one is written.
#[cfg(not(test))]
const CHECKPOINT_EVERY: Duration = Duration::from_mins(2);
#[cfg(test)]
const CHECKPOINT_EVERY: Duration = Duration::from_millis(40);
/// When checkpoints are written (see [`CheckpointPolicy::due`]).
const CHECKPOINTS: CheckpointPolicy = if cfg!(test) {
    CheckpointPolicy {
        records: 1_000,
        max_age: Duration::from_millis(400),
        position_age: Duration::from_millis(1200),
    }
} else {
    CheckpointPolicy::DEFAULT
};
/// Checkpoint file magic. 2 (0.11): the folders the index skips that changed since it counted
/// them follow the changes. 3 (0.14.1): the rules the index follows by now and what changed in
/// it for them come after the build time. Version 2 is still read.
const CHECKPOINT_MAGIC: &[u8; 8] = b"ARKECKP3";
const CHECKPOINT_MAGIC_V2: &[u8; 8] = b"ARKECKP2";

/// How often to ask again when a rebuild is deferred (low memory, power saving).
#[cfg(not(test))]
const DEFERRED_RETRY: Duration = Duration::from_secs(30);
#[cfg(test)]
const DEFERRED_RETRY: Duration = Duration::from_millis(20);
/// Progress notification interval while building ("N items found" in the UI).
const PROGRESS_TICK: Duration = Duration::from_millis(400);
/// Let changes settle before processing (saving a file is often create, write, rename).
#[cfg(not(test))]
const SETTLE: Duration = Duration::from_millis(300);
#[cfg(test)]
const SETTLE: Duration = Duration::from_millis(10);

/// A changed folder is listed again (to find what left it) at most once per this many times what
/// listing it took last: a folder of a few files at once, one that takes a second to list (a
/// million entries a program keeps adding to, #884) about once a minute.
const RELIST_COST_FACTOR: u32 = 50;
/// The longest a changed folder waits to be listed again.
#[cfg(not(test))]
const RELIST_WAIT_MAX: Duration = Duration::from_secs(60);
#[cfg(test)]
const RELIST_WAIT_MAX: Duration = Duration::from_millis(300);

/// Folders whose next listing time is kept before the ones already due are dropped.
const RELIST_KEPT: usize = 10_000;

/// How long a folder's changes are counted for the index status (#884).
const HOT_WINDOW: Duration = Duration::from_secs(3600);

/// Changes kept by path while a merge or a rebuild makes the next index (`None`: gone), in the
/// order they were recorded ([`Shared::replay`]).
type Replay = Vec<(PathBuf, Option<Seen>)>;

/// Items under each root, with the index they were counted for (its address and length).
type RootCounts = ((usize, usize), Vec<usize>);
/// Slices the window is counted in (so a count is of the last 55 to 60 minutes).
const HOT_BUCKETS: usize = 12;
/// Folders the change counts are kept for; past that the quiet ones go.
const HOT_FOLDERS_KEPT: usize = 4096;
/// Changes in the last hour above which the index status lists a folder as updated often.
pub const HOT_FOLDER_THRESHOLD: u32 = 200;
/// Most folders of each drive the index status lists as updated often
/// ([`IndexService::hot_folders_per_root`]).
pub const HOT_FOLDERS_MAX: usize = 5;

/// Hook run at the start of each background thread.
pub type ThreadInit = Arc<dyn Fn() + Send + Sync>;

/// Configuration for [`IndexService::start`].
pub struct IndexOptions {
    /// Roots to index (e.g. `C:\`, `D:\`).
    pub roots: Vec<PathBuf>,
    /// The drive each root is on (same order as `roots`; empty or shorter: the rest are
    /// [`RootDrive::Parallel`]). A root walked on a hard disk gets one thread of its own instead
    /// of `threads` (#1329).
    pub drives: Vec<RootDrive>,
    /// Where to save the index; `None` to not save.
    pub cache: Option<PathBuf>,
    /// Number of threads listing directories in parallel (on drives without a seek penalty).
    pub threads: usize,
    /// Called at the start of every background thread (the app lowers I/O priority there).
    pub thread_init: ThreadInit,
    /// Rewalk once the index is older than this (at startup or on the periodic check). Changes
    /// made while closed only show up after a rebuild on volumes without a USN journal; journaled
    /// volumes ignore this.
    pub refresh_after: Duration,
    /// Change journal (background service); `None` means watch everything.
    pub journal: Option<Arc<dyn Journal>>,
    /// Whether walking is allowed now (in the app: no memory pressure, no power saving). If not,
    /// it is deferred and asked again later; the existing index stays queryable.
    pub can_build: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Skip build output and package cache folders (`node_modules`, `target` in Rust projects,
    /// see [`crate::index::is_build_dir`]).
    pub skip_build_dirs: bool,
    /// Read the saved index only: no watching, no walking (avoids waking a NAS that hasn't been
    /// opened yet).
    pub passive: bool,
    /// User-excluded folders (the folder itself is findable, its contents are not indexed).
    pub excluded: Vec<PathBuf>,
    /// Folders left out by default ([`crate::index::DefaultExclusions`]); empty for none (network
    /// locations, tests).
    pub defaults: crate::index::DefaultExclusions,
    /// Stop walking past this many items (network locations); `None` for no limit.
    pub max_items: Option<usize>,
    /// Rewalks list again only the folders that may have changed since the last one (see
    /// [`Index::refresh`]); network locations, where every listing is a round trip.
    pub incremental: bool,
    /// This process's private memory now, in bytes, where the system tells: each merge logs it
    /// before and at its height (the platform layer has it; `|| None` where it doesn't).
    pub private_bytes: fn() -> Option<u64>,
    /// The searches on screen, told of the changes that concern them: one list for all the
    /// services an app has.
    pub searches: Arc<OpenSearches>,
}

impl IndexOptions {
    fn rules(&self) -> BuildRules {
        BuildRules {
            skip_build_dirs: self.skip_build_dirs,
            excluded: self.excluded.clone(),
            max_items: self.max_items,
            defaults: self.defaults.clone(),
        }
    }
}

/// Status for display.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndexStatus {
    /// Items currently searchable; `None` before the first index exists.
    pub count: Option<usize>,
    /// Items listed so far while walking.
    pub scanning: Option<usize>,
    /// Some volume is updated live from the journal (changes made while closed already applied).
    pub live: bool,
    /// A rebuild is due but deferred because resources are tight (queries use the previous index).
    pub waiting: bool,
    /// Changes are seen as they happen in only part of the folders: the system's limit on
    /// watched folders ran out (Linux without the background service). The rest catches up at
    /// the next walk.
    pub partial: bool,
}

/// Why a whole root is walked (or listed from the MFT) again; logged with every rebuild so a
/// report shows what keeps triggering them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rebuild {
    /// No saved index (first run, or the file is gone).
    NoIndex,
    /// The saved index can't be read (damaged, older format).
    Unreadable,
    /// The saved index was built with other roots, build-folder or exclusion settings.
    SettingsChanged,
    /// Older than [`IndexOptions::refresh_after`] (volumes without the journal miss changes
    /// made while Arke was closed).
    Stale,
    /// The saved journal position doesn't connect to the journal on disk (recreated, wrapped).
    JournalMismatch,
    /// The journal lost records while following.
    JournalGap,
    /// The folder watcher lost events (its buffer overflowed).
    WatchOverflow,
    /// This many changes recorded since the build (folded in by a merge, not walked).
    OverlayFull(usize),
    /// This many changes arrived at once (e.g. replaying a long absence): more than twice what
    /// makes a merge due ([`merge_policy::burst_limit`]), long after the last rebuild.
    TooManyChanges(usize),
    /// A folder moved in holds more than this many items (the same limit).
    LargeMoveIn(usize),
    /// Asked for ("Rebuild" in settings).
    Requested,
    /// Started again with a saved index of a location without a journal: catch up on changes
    /// made meanwhile (an incremental rewalk, see [`IndexOptions::incremental`]).
    Resumed,
    /// A root the index was built without can be listed now.
    RootReadable,
}

impl std::fmt::Display for Rebuild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::NoIndex => f.write_str("no saved index"),
            Self::Unreadable => f.write_str("saved index unreadable"),
            Self::SettingsChanged => f.write_str("index settings changed"),
            Self::Stale => f.write_str("saved index too old"),
            Self::JournalMismatch => f.write_str("journal doesn't match the saved index"),
            Self::JournalGap => f.write_str("journal gap"),
            Self::WatchOverflow => f.write_str("folder watch lost events"),
            Self::OverlayFull(n) => write!(f, "{n} changes since the last build"),
            Self::TooManyChanges(n) => write!(f, "{n} changes at once"),
            Self::LargeMoveIn(n) => write!(f, "moved-in folder with over {n} items"),
            Self::Requested => f.write_str("requested"),
            Self::Resumed => f.write_str("catching up on changes made while closed"),
            Self::RootReadable => f.write_str("a drive left out before can be listed now"),
        }
    }
}

/// Global search index kept up to date in the background (see the module docs).
pub struct IndexService {
    shared: Arc<Shared>,
}

struct Shared {
    fs: Arc<dyn Fs>,
    opts: IndexOptions,
    /// Build rules: from `opts`, then as [`IndexService::set_excluded`] changed them.
    rules: RwLock<Arc<BuildRules>>,
    /// Rules the next rebuild starts with: until then changes are recorded by the rules the
    /// current index was built with, so it stays right.
    next_rules: Mutex<Option<Arc<BuildRules>>>,
    index: RwLock<Option<Arc<Index>>>,
    /// The changes since the installed index was built, over it: made again for each index
    /// installed ([`Shared::install`]). Searches clone the `Arc`; the thread that records
    /// changes changes it in place through [`Arc::make_mut`] (a copy only while a search holds
    /// it). Written to through [`Shared::delta_mut`], which keeps `counted`.
    delta: RwLock<Option<Arc<Delta>>>,
    /// Items searchable now ([`IndexStatus::count`]), `None` before the first index: noted by
    /// each change of the delta as it lets go of its lock, so the status never waits for that
    /// lock. It can be held for long: recording reads the mapped index, at low I/O priority.
    counted: Mutex<Option<usize>>,
    /// While a merge or a rebuild makes the next index: the changes recorded meanwhile, by path,
    /// to record again into the new index's delta once it is installed (ids of the old one mean
    /// nothing there).
    replay: Mutex<Option<Replay>>,
    /// What changed in the delta since its log was last written to, as the log's records.
    unsaved: Mutex<delta_log::Unsaved>,
    progress: BuildProgress,
    building: AtomicBool,
    /// What holds `building` now ([`Shared::step`]), for the log when it holds it long.
    step: Mutex<Step>,
    stopped: AtomicBool,
    /// Rebuild deferred ([`IndexOptions::can_build`] said no).
    deferred: AtomicBool,
    /// Saved file currently mapped (only the other one may be written).
    cache_file: Mutex<Option<PathBuf>>,
    /// Journal position per root (after the last batch received; same order as `opts.roots`).
    /// Its changes may still be waiting to be stat'ed.
    latest: Mutex<Vec<Option<Cursor>>>,
    /// Journal positions whose changes are all in the delta (same order as `opts.roots`), and
    /// the [`Shared::follow_all`] call they belong to (a count). What a checkpoint saves while
    /// changes keep coming: on a busy system drive the queue is hardly ever empty (#1389).
    applied: Mutex<(u64, Vec<Option<Cursor>>)>,
    /// Positions last written to the checkpoint (skip saving if unchanged).
    checkpointed: Mutex<Vec<Option<Cursor>>>,
    /// Positions read from the checkpoint at startup (newer than the ones saved at build time).
    resumed_from: Mutex<Vec<Option<Cursor>>>,
    /// When the last checkpoint was written in this run and the changes it covered
    /// ([`delta_log::Unsaved::seq`]).
    last_checkpoint: Mutex<Option<(Instant, u64)>>,
    /// Held while a checkpoint is written ([`Shared::save_checkpoint`]).
    saving: Mutex<()>,
    /// The log of changes on disk (`index.delta`) that checkpoints append to.
    delta_file: Mutex<delta_log::DeltaFile>,
    /// Checkpoints written and their total bytes (to keep SSD writes in check; tests read them).
    checkpoint_writes: std::sync::atomic::AtomicU64,
    checkpoint_bytes: std::sync::atomic::AtomicU64,
    /// Why there is no usable saved index (set by `load_cache`).
    no_index: Mutex<Rebuild>,
    /// Reason of a rebuild waiting for resources ([`IndexOptions::can_build`]).
    deferred_reason: Mutex<Option<Rebuild>>,
    /// A rebuild asked for while one was running, or held back on purpose (journal gaps coming
    /// back, lost watch events soon after a rebuild): started by the periodic check once due.
    scheduled: Mutex<Option<(Rebuild, Instant)>>,
    /// Roots the last build couldn't list, and what waits because of them.
    left_out: Mutex<LeftOut>,
    /// A thread is looking whether the roots left out can be listed again.
    looking: AtomicBool,
    /// When rebuilds for journal gaps started lately (to space repeats out).
    gap_rebuilds: Mutex<Vec<Instant>>,
    /// Reason of the last rebuild started.
    last_rebuild: Mutex<Option<Rebuild>>,
    /// When the last rebuild ended and what it took; one that runs, or was asked for, counts as
    /// taking forever. Many changes at once are only a reason for the next one once its
    /// share of time has come ([`Shared::burst_limit`]).
    last_build: Mutex<Option<(Instant, Duration)>>,
    /// Folding the delta into the index ([`Shared::merge`]): not a walk, no progress to show.
    merging: AtomicBool,
    /// Merges done so far.
    merges: std::sync::atomic::AtomicU64,
    /// When the last merge ended and what it took ([`merge_policy`]).
    last_merge: Mutex<Option<(Instant, Duration)>>,
    /// When the last search ran: merges wait for a quiet moment ([`IDLE_AFTER`]).
    last_query: Mutex<Option<Instant>>,
    /// Bytes of saved index files written in this run (merges and rebuilds), for the log.
    index_bytes_written: std::sync::atomic::AtomicU64,
    /// The rules the installed index follows: as built, or as brought in line with the rules
    /// since ([`Shared::align_if_due`]); `None` before there is one.
    followed: Mutex<Option<Followed>>,
    /// The index was brought in line with other rules since the last checkpoint: write one, so a
    /// restart knows ([`Shared::save_checkpoint`]).
    rules_unsaved: AtomicBool,
    /// The folders the current index doesn't go into, made for it once
    /// ([`Shared::pruned_folders`]).
    pruned: Mutex<Option<(std::sync::Weak<Index>, Arc<crate::index::PrunedFolders>)>>,
    /// Items of the delta taken out again when [`Shared::drop_needless_removals`] last looked.
    removals_looked_at: AtomicUsize,
    /// When each folder listed to find what left it may be listed again ([`RELIST_COST_FACTOR`]).
    relist_after: Mutex<std::collections::HashMap<PathBuf, Instant>>,
    /// Folders waiting for that, with when they are due.
    relist_waiting: Mutex<std::collections::HashMap<PathBuf, Instant>>,
    /// A thread hands the waiting folders back in when due (one for all of them).
    relist_timer: AtomicBool,
    /// Rebuilds (walks or MFT listings) started so far.
    rebuilds: std::sync::atomic::AtomicU64,
    /// Cache of which `target`, `bin` and `obj` folders are a project's build output (by their
    /// path), from what their folder holds.
    project_dirs: Mutex<std::collections::HashMap<PathBuf, bool>>,
    /// Changes waiting for stat, in the order they came: paths (`true`: moved-in folder, list
    /// its contents too) and folders renamed or moved.
    pending: Mutex<Vec<changes::Queued>>,
    draining: AtomicBool,
    watchers: Mutex<Vec<Box<dyn Send>>>,
    /// Whether each root uses the journal (same order as `opts.roots`).
    journaled: Mutex<Vec<bool>>,
    /// Active journal followers (restarted from the new position after a rebuild).
    followers: Mutex<Vec<Box<dyn Send>>>,
    /// Number of roots caught up with the journal.
    live: std::sync::atomic::AtomicUsize,
    /// Which roots are caught up with the journal (same order as `opts.roots`).
    caught_up: Mutex<Vec<bool>>,
    /// Matches of the previous query, used to narrow the next one.
    narrow: Mutex<Narrows>,
    /// Folders the index skips that changed since it counted them.
    skipped: Mutex<SkippedChanges>,
    /// The folder watcher works: attached to every watched root, and no events lost since.
    watch_alive: AtomicBool,
    /// The watcher covers only part of some root ([`WatchEvent::Partial`]): changes elsewhere wait
    /// for a walk. The next walk tries to watch everything again.
    ///
    /// [`WatchEvent::Partial`]: crate::fs::WatchEvent::Partial
    watch_partial: AtomicBool,
    /// Bumped each time the watcher is attached to every watched root.
    watch_epoch: std::sync::atomic::AtomicU64,
    /// `watch_epoch` when the current index's walk started with the watcher working (0: the
    /// index wasn't walked while watched in this run, so changes since may be missing).
    fresh_epoch: std::sync::atomic::AtomicU64,
    /// When the last full walk (not a refresh) of these roots ended, Unix seconds.
    last_full_walk: Mutex<Option<u64>>,
    /// Changes per folder over the last hour ([`IndexService::hot_folders`]).
    hot: Mutex<HotFolders>,
    /// When the last change under each root was recorded (same order as `opts.roots`; short
    /// until the first change).
    root_changed: Mutex<Vec<Option<std::time::SystemTime>>>,
    /// Items under each root of the index it was counted for (address and length of the index).
    root_counts: Mutex<Option<RootCounts>>,
    /// A thread is counting items per root.
    root_counting: AtomicBool,
    /// How its builds go beside those of the other drives of its set ([`IndexSet`]).
    turns: Arc<BuildTurns>,
    /// What the next merge does instead of saving one file ([`IndexService::split_at_next_merge`]).
    split: Mutex<Option<Split>>,
    on_change: Box<dyn Fn() + Send + Sync>,
}

/// How the builds of the drives of one set ([`IndexSet`]) go beside each other, as one build of
/// all of them went (#1329, #1242): the drives of one hard disk take turns (a lock per disk, by
/// [`RootDrive::Seeking`]), other drives build at once, and the builds running share the memory
/// budget ([`crate::index::BuildProgress::builds_now`]).
#[derive(Default)]
pub(super) struct BuildTurns {
    /// A lock per hard disk, by its name.
    disks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Builds running now.
    running: Arc<AtomicUsize>,
}

impl BuildTurns {
    /// The lock a build of `drives` takes its turn by: its hard disk's. `None` for drives without
    /// a seek penalty, or not known: built at once with the others.
    fn disk(&self, drives: &[RootDrive]) -> Option<Arc<Mutex<()>>> {
        let disk = drives.iter().find_map(|drive| match drive {
            RootDrive::Seeking(disk) => Some(disk),
            RootDrive::Parallel => None,
        })?;
        Some(Arc::clone(
            self.disks.lock().entry(disk.clone()).or_default(),
        ))
    }
}

/// Counts a build as running while it lives ([`BuildTurns::running`]).
struct Running<'a>(&'a AtomicUsize);

impl<'a> Running<'a> {
    fn start(running: &'a AtomicUsize) -> Self {
        running.fetch_add(1, Ordering::Relaxed);
        Self(running)
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A merge of an index of several drives that writes one file per drive instead
/// ([`IndexService::split_at_next_merge`]).
struct Split {
    /// Each root's own saved file.
    file_of: Box<dyn Fn(&Path) -> PathBuf + Send + Sync>,
    /// Run once they are all written: the caller starts each drive's index from its file and
    /// drops this one.
    then: Box<dyn FnOnce() + Send>,
}

/// The folders the index skips (build folders, exclusions) whose totals it took from a listing
/// ([`crate::index::IndexedDirSize::skipped`]), and which of them changed since. Changes inside
/// them aren't recorded, so one that changed is walked instead when counted, and that walk's
/// totals stand in until it changes again. Saved with checkpoints: a restart that replays the
/// journal from one doesn't see the changes before it again.
#[derive(Default)]
struct SkippedChanges {
    /// The number of each folder's last change, by path key (lowercase).
    changed: HashMap<String, u64>,
    /// Totals from walks, by path key: the numbered changes when the walk started, the cluster
    /// size it counted space on disk for, and what it found.
    walked: HashMap<String, (u64, u64, Usage)>,
    /// Changes numbered so far.
    seq: u64,
}

impl SkippedChanges {
    /// Something changed inside `folder`.
    fn mark(&mut self, folder: &Path) {
        self.seq += 1;
        self.changed.insert(crate::path::key(folder), self.seq);
    }

    /// What to count for the skipped folder `path`, whose totals in the index are `recorded`:
    /// those when nothing changed in it since (and `cluster` is the size they are for, or
    /// `None` for sizes alone), else a walk's from after its last change; `None`: walk it.
    fn usage(&self, path: &Path, recorded: &Usage, cluster: Option<u64>) -> Option<Usage> {
        let key = crate::path::key(path);
        let changed = self.changed.get(&key).copied();
        if changed.is_none() && cluster.is_none_or(|c| c == SKIPPED_CLUSTER) {
            return Some(*recorded);
        }
        let &(since, counted_for, usage) = self.walked.get(&key)?;
        (changed.is_none_or(|c| c <= since) && cluster.is_none_or(|c| c == counted_for))
            .then_some(usage)
    }

    /// Keeps the totals of a walk of `path` that started when `since` changes were numbered,
    /// unless it changed during the walk.
    fn walked(&mut self, path: &Path, since: u64, cluster: u64, usage: Usage) {
        let key = crate::path::key(path);
        if self.changed.get(&key).is_none_or(|&c| c <= since) {
            self.walked.insert(key, (since, cluster, usage));
        }
    }

    /// A new index was built from listings that started when `since` changes were numbered: its
    /// totals have the changes before.
    fn rebuilt(&mut self, since: u64) {
        self.changed.retain(|_, c| *c > since);
        self.walked.retain(|_, w| w.0 >= since);
        self.changed.shrink_to_fit();
        self.walked.shrink_to_fit();
    }
}

/// The items searchable with `delta`: its index's, less what was taken out since the build
/// (removed, changed, or in folders left out since), plus its own (new, and copies of the changed
/// ones). `None` without one.
fn items_with(delta: Option<&Arc<Delta>>) -> Option<usize> {
    delta.map(|d| d.main().live_len() + d.live_len())
}

/// The delta to change ([`Shared::delta_mut`]): its lock, and the count of items noted as it is
/// let go ([`Shared::counted`]).
struct DeltaMut<'a> {
    delta: RwLockWriteGuard<'a, Option<Arc<Delta>>>,
    counted: &'a Mutex<Option<usize>>,
}

impl std::ops::Deref for DeltaMut<'_> {
    type Target = Option<Arc<Delta>>;

    fn deref(&self) -> &Self::Target {
        &self.delta
    }
}

impl std::ops::DerefMut for DeltaMut<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.delta
    }
}

impl Drop for DeltaMut<'_> {
    fn drop(&mut self) {
        *self.counted.lock() = items_with(self.delta.as_ref());
    }
}

/// A step of the work that holds `building` (the start, a build, a merge, an alignment) and when
/// it began ([`Shared::step`]).
struct Step {
    what: &'static str,
    since: Instant,
    /// Logged as held long already.
    warned: bool,
}

impl Step {
    fn new(what: &'static str) -> Self {
        Self {
            what,
            since: Instant::now(),
            warned: false,
        }
    }
}

/// A step that holds the index this long is logged (once), so a start or a build that waits on
/// something shows in the log with where it waits.
#[cfg(not(test))]
const STEP_WARN: Duration = Duration::from_secs(30);
#[cfg(test)]
const STEP_WARN: Duration = Duration::from_millis(300);
/// How often the watch over the steps looks.
#[cfg(not(test))]
const STEP_WATCH: Duration = Duration::from_secs(5);
#[cfg(test)]
const STEP_WATCH: Duration = Duration::from_millis(50);

impl Shared {
    /// The delta, locked to change it.
    fn delta_mut(&self) -> DeltaMut<'_> {
        DeltaMut {
            delta: self.delta.write(),
            counted: &self.counted,
        }
    }

    /// Counts the items again after some were taken out of the index itself.
    fn count_items(&self) {
        let delta = self.delta.read();
        *self.counted.lock() = items_with(delta.as_ref());
        drop(delta);
    }

    /// Notes the step the work holding the index is at, logged at debug level: the last one
    /// logged is where a start or a build stopped.
    fn step(&self, what: &'static str) {
        log::debug!(
            "global search {}: {what}",
            crate::index::roots_label(&self.opts.roots)
        );
        *self.step.lock() = Step::new(what);
    }

    /// Logs once, as a warning, a step that holds the index longer than [`STEP_WARN`] (the index
    /// shows as updating all the while). Whether it did.
    fn warn_if_held_long(&self) -> bool {
        if !self.building.load(Ordering::Acquire) || self.merging.load(Ordering::Acquire) {
            return false;
        }
        let (what, held) = {
            let mut step = self.step.lock();
            let held = step.since.elapsed();
            if step.warned || held < STEP_WARN {
                return false;
            }
            step.warned = true;
            (step.what, held)
        };
        log::warn!(
            "global search: {} has been at \"{what}\" for {} s, the index shows as updating \
             meanwhile",
            crate::index::roots_label(&self.opts.roots),
            held.as_secs()
        );
        true
    }

    /// Watches the steps ([`Self::warn_if_held_long`]) until the service stops.
    fn watch_steps(weak: &Weak<Self>) {
        loop {
            std::thread::sleep(STEP_WATCH);
            let Some(shared) = weak.upgrade() else {
                return;
            };
            if shared.stopped.load(Ordering::Relaxed) {
                return;
            }
            shared.warn_if_held_long();
        }
    }
}

impl IndexService {
    /// Starts the service (cache loading, watching and rebuilding all happen in the background).
    /// Calls `on_change` on a background thread when status changes.
    pub fn start(
        fs: Arc<dyn Fs>,
        opts: IndexOptions,
        on_change: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self::start_in(fs, opts, Arc::default(), on_change)
    }

    /// [`Self::start`] for one of the drives of a set ([`IndexSet`]), whose builds go beside
    /// each other by `turns`.
    #[expect(clippy::too_many_lines, reason = "the startup steps, in order")]
    pub(super) fn start_in(
        fs: Arc<dyn Fs>,
        opts: IndexOptions,
        turns: Arc<BuildTurns>,
        on_change: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let progress = BuildProgress::default();
        let _ = progress.builds_now.set(Arc::clone(&turns.running));
        let shared = Arc::new(Shared {
            fs,
            rules: RwLock::new(Arc::new(opts.rules())),
            next_rules: Mutex::new(None),
            opts,
            index: RwLock::new(None),
            delta: RwLock::new(None),
            counted: Mutex::new(None),
            replay: Mutex::new(None),
            unsaved: Mutex::new(delta_log::Unsaved::default()),
            progress,
            building: AtomicBool::new(true),
            step: Mutex::new(Step::new("starting")),
            stopped: AtomicBool::new(false),
            deferred: AtomicBool::new(false),
            cache_file: Mutex::new(None),
            latest: Mutex::new(Vec::new()),
            applied: Mutex::new((0, Vec::new())),
            checkpointed: Mutex::new(Vec::new()),
            resumed_from: Mutex::new(Vec::new()),
            last_checkpoint: Mutex::new(None),
            saving: Mutex::new(()),
            delta_file: Mutex::new(delta_log::DeltaFile::default()),
            checkpoint_writes: std::sync::atomic::AtomicU64::new(0),
            checkpoint_bytes: std::sync::atomic::AtomicU64::new(0),
            no_index: Mutex::new(Rebuild::NoIndex),
            deferred_reason: Mutex::new(None),
            scheduled: Mutex::new(None),
            left_out: Mutex::new(LeftOut::default()),
            looking: AtomicBool::new(false),
            gap_rebuilds: Mutex::new(Vec::new()),
            last_rebuild: Mutex::new(None),
            last_build: Mutex::new(None),
            merging: AtomicBool::new(false),
            merges: std::sync::atomic::AtomicU64::new(0),
            last_merge: Mutex::new(None),
            last_query: Mutex::new(None),
            index_bytes_written: std::sync::atomic::AtomicU64::new(0),
            pruned: Mutex::new(None),
            followed: Mutex::new(None),
            rules_unsaved: AtomicBool::new(false),
            removals_looked_at: AtomicUsize::new(0),
            relist_after: Mutex::new(std::collections::HashMap::new()),
            relist_waiting: Mutex::new(std::collections::HashMap::new()),
            relist_timer: AtomicBool::new(false),
            rebuilds: std::sync::atomic::AtomicU64::new(0),
            project_dirs: Mutex::new(std::collections::HashMap::new()),
            pending: Mutex::new(Vec::new()),
            draining: AtomicBool::new(false),
            watchers: Mutex::new(Vec::new()),
            journaled: Mutex::new(Vec::new()),
            followers: Mutex::new(Vec::new()),
            live: std::sync::atomic::AtomicUsize::new(0),
            caught_up: Mutex::new(Vec::new()),
            narrow: Mutex::new(Narrows::default()),
            skipped: Mutex::new(SkippedChanges::default()),
            watch_alive: AtomicBool::new(false),
            watch_partial: AtomicBool::new(false),
            watch_epoch: std::sync::atomic::AtomicU64::new(0),
            fresh_epoch: std::sync::atomic::AtomicU64::new(0),
            last_full_walk: Mutex::new(None),
            hot: Mutex::new(HotFolders::new(HOT_WINDOW, Instant::now())),
            root_changed: Mutex::new(Vec::new()),
            root_counts: Mutex::new(None),
            root_counting: AtomicBool::new(false),
            turns,
            split: Mutex::new(None),
            on_change: Box::new(on_change),
        });
        let watched = Arc::downgrade(&shared);
        spawn(
            "index-steps",
            &Arc::clone(&shared.opts.thread_init),
            move || {
                Shared::watch_steps(&watched);
            },
        );
        let weak = Arc::downgrade(&shared);
        spawn(
            "index-start",
            &Arc::clone(&shared.opts.thread_init),
            move || {
                let Some(shared) = weak.upgrade() else {
                    return;
                };
                shared.step("start: loading the saved index");
                shared.load_cache();
                shared.step("start: reading the log of changes");
                shared.load_checkpoint();
                if shared.index.read().is_some() {
                    shared.opts.searches.all_changed();
                }
                if shared.opts.passive {
                    shared.building.store(false, Ordering::Release);
                    (shared.on_change)();
                    return;
                }
                // Saved with other exclusions and nothing says which: rebuilt. Otherwise brought
                // in line with the rules now, before following changes (`building` is held);
                // rebuilt too when that would list too much again, or how much isn't known.
                shared.step("start: looking at the rules the saved index follows");
                let has_index = shared.index.read().is_some();
                let unknown_rules = has_index && shared.followed.lock().is_none();
                shared.step("start: bringing the index in line with the rules");
                let taken_back = if unknown_rules {
                    None
                } else {
                    shared.align_held()
                };
                shared.step("start: looking at the drives left out before");
                let back = shared.recall_left_out();
                // Which roots have the journal, whatever comes next.
                shared.step("start: asking the index service for journal positions");
                let resume = shared.choose_sources();
                let resume = if taken_back.is_none() {
                    Start::Build(Rebuild::SettingsChanged)
                } else {
                    resume
                };
                shared.step("start: watching the drives without the journal");
                shared.watch_roots(&weak);
                shared.list_taken_back(taken_back.unwrap_or_default());
                shared.step("start: following the journal");
                match resume {
                    Start::Build(reason) => shared.build(reason),
                    _ if back => shared.build(Rebuild::RootReadable),
                    // Journal available and the saved position still connects: replay changes from
                    // while we were closed, no rewalk.
                    Start::Resume(cursors) if !(shared.has_unjournaled() && shared.is_stale()) => {
                        shared.follow_all(&cursors);
                        shared.done_starting();
                    }
                    Start::Resume(_) => shared.build(Rebuild::Stale),
                    Start::NoJournal if shared.is_stale() => shared.build(shared.stale_reason()),
                    // Cheap to rewalk (only changed folders): catch up on what changed while Arke
                    // was closed, so the index is current again.
                    Start::NoJournal
                        if shared.opts.incremental && shared.index.read().is_some() =>
                    {
                        shared.build(Rebuild::Resumed);
                    }
                    Start::NoJournal => {
                        // Saved index is fresh enough: no rewalk.
                        shared.done_starting();
                    }
                }
                drop(shared);
                // Periodic staleness check while running; deferred rebuilds are retried.
                let mut since_check = Duration::ZERO;
                let mut since_checkpoint = Duration::ZERO;
                let tick = DEFERRED_RETRY.min(CHECKPOINT_EVERY);
                loop {
                    std::thread::sleep(tick);
                    since_check += tick;
                    since_checkpoint += tick;
                    let Some(shared) = weak.upgrade() else {
                        return;
                    };
                    if shared.stopped.load(Ordering::Relaxed) {
                        return;
                    }
                    if since_checkpoint >= CHECKPOINT_EVERY {
                        since_checkpoint = Duration::ZERO;
                        shared.save_checkpoint(false);
                    }
                    if shared.deferred.load(Ordering::Relaxed) && (shared.opts.can_build)() {
                        let reason = shared.deferred_reason.lock().unwrap_or(Rebuild::Stale);
                        shared.request_build(reason);
                    }
                    shared.start_scheduled();
                    // A merge that waited for a quiet moment, or for its share of time.
                    shared.merge_if_due();
                    shared.look_if_due();
                    if since_check >= REFRESH_CHECK {
                        since_check = Duration::ZERO;
                        // No periodic rebuild needed if every root is journaled.
                        if shared.has_unjournaled() && shared.is_stale() {
                            shared.request_build(shared.stale_reason());
                        }
                    }
                }
            },
        );
        Self { shared }
    }

    /// Current status for display; cheap, fine on the UI thread: it waits for neither the index's
    /// lock nor the delta's.
    pub fn status(&self) -> IndexStatus {
        let count = *self.shared.counted.lock();
        let scanning = (self.shared.building.load(Ordering::Relaxed)
            && !self.shared.merging.load(Ordering::Relaxed))
        .then(|| self.shared.progress.scanned.load(Ordering::Relaxed));
        let live = self.shared.live.load(Ordering::Relaxed) > 0;
        IndexStatus {
            count,
            scanning,
            live,
            waiting: self.shared.deferred.load(Ordering::Relaxed),
            partial: self.shared.watch_partial.load(Ordering::Relaxed),
        }
    }

    /// The roots this service indexes.
    pub fn roots(&self) -> &[PathBuf] {
        &self.shared.opts.roots
    }

    /// Has the next merge write one saved file per root, each named by `file_of`, instead of
    /// one for all, then run `then` (which starts each root's index from its file): how an index
    /// of several drives saved before 0.14.1 becomes one per drive without a rebuild.
    pub(super) fn split_at_next_merge(
        &self,
        file_of: impl Fn(&Path) -> PathBuf + Send + Sync + 'static,
        then: impl FnOnce() + Send + 'static,
    ) {
        *self.shared.split.lock() = Some(Split {
            file_of: Box::new(file_of),
            then: Box::new(then),
        });
    }

    /// Rewalks (no-op if a build is already running).
    pub fn rebuild(&self) {
        self.shared.request_build(Rebuild::Requested);
    }

    /// Changes the folders left out of the index. No rebuild: what is inside a folder excluded
    /// now is taken out of the index there is (its totals counted first), and a folder added
    /// back is listed again, in the background ([`Shared::align_if_due`]). Changes are recorded
    /// by the new rules from now on.
    pub fn set_excluded(&self, excluded: Vec<PathBuf>) {
        let shared = &self.shared;
        let current = shared.rules();
        let rules = BuildRules {
            excluded,
            ..(*current).clone()
        };
        if rules.fingerprint() == current.fingerprint() {
            return;
        }
        *shared.rules.write() = Arc::new(rules);
        shared.align_soon();
    }

    /// Changes which default exclusions are added back (by their ids,
    /// [`crate::index::DefaultRule::id`]); like [`Self::set_excluded`], without a rebuild.
    pub fn set_defaults_added_back(&self, added_back: &[String]) {
        let shared = &self.shared;
        let current = shared.rules();
        let defaults = current.defaults.with_added_back(added_back);
        if defaults == current.defaults {
            return;
        }
        *shared.rules.write() = Arc::new(BuildRules {
            defaults,
            ..(*current).clone()
        });
        shared.align_soon();
    }

    /// The default exclusion rules in effect.
    pub fn default_exclusions(&self) -> crate::index::DefaultExclusions {
        self.shared.rules().defaults.clone()
    }

    /// Times the recorded changes were folded into the index instead of a rebuild.
    pub fn merges(&self) -> u64 {
        self.shared.merges.load(Ordering::Relaxed)
    }

    /// Rebuilds (walks or MFT listings, not merges) started so far.
    pub fn rebuilds(&self) -> u64 {
        self.shared.rebuilds.load(Ordering::Relaxed)
    }

    /// Why the last rebuild started; `None` if none ran (the saved index was used as is).
    pub fn last_rebuild(&self) -> Option<Rebuild> {
        *self.shared.last_rebuild.lock()
    }

    /// Saves the changes recorded since the last checkpoint now, if there are any (the app calls
    /// this when quitting): on roots without the journal, changes the periodic checkpoints didn't
    /// get to yet would be lost. Writes a file (a few MB at most): background threads only.
    pub fn save_changes(&self) {
        self.shared.save_checkpoint(true);
    }

    /// Checkpoints written by this service so far, and their total size in bytes.
    pub fn checkpoint_writes(&self) -> (u64, u64) {
        (
            self.shared.checkpoint_writes.load(Ordering::Relaxed),
            self.shared.checkpoint_bytes.load(Ordering::Relaxed),
        )
    }

    /// The last checkpoint holds every recorded change and the latest journal position.
    #[cfg(test)]
    fn checkpoint_is_current(&self) -> bool {
        let shared = &self.shared;
        let seq = shared.unsaved.lock().seq;
        shared.last_checkpoint.lock().is_some_and(|(_, s)| s == seq)
            && *shared.checkpointed.lock() == *shared.latest.lock()
    }

    /// Journal position of root `i` in the last checkpoint written (or read at startup).
    #[cfg(test)]
    fn checkpointed(&self, i: usize) -> Option<Cursor> {
        self.shared.checkpointed.lock().get(i).copied().flatten()
    }
}

/// When to write a checkpoint.
///
/// Every checkpoint rewrites all changes since the build (a few MB on a busy disk), so they are
/// spaced out. A restart replays the journal from the saved position anyway, so an older one
/// only means a few more records to replay, never lost changes; only if the journal wrapped past
/// it would a restart rebuild, and a journal holds far more than `max_age` of changes.
struct CheckpointPolicy {
    /// Write once this many changes piled up since the last one...
    records: u64,
    /// ...or once the last one is this old and anything changed.
    max_age: Duration,
    /// Only the journal position moved (changes outside the index, like temp files): keep it
    /// fresh enough that a restart still finds it in the journal.
    position_age: Duration,
}

impl CheckpointPolicy {
    const DEFAULT: Self = Self {
        records: 20_000,
        max_age: Duration::from_mins(10),
        position_age: Duration::from_mins(30),
    };

    /// Whether to write one now. `changes`: records since the last one; `moved`: the journal
    /// position moved; `age`: time since the last one this run (`None`: none yet, so the
    /// position on disk may be from an earlier run and is refreshed right away).
    const fn due(&self, changes: u64, moved: bool, age: Option<Duration>) -> bool {
        let Some(age) = age else {
            return changes > 0 || moved;
        };
        if changes > 0 {
            changes >= self.records || age.as_nanos() >= self.max_age.as_nanos()
        } else {
            moved && age.as_nanos() >= self.position_age.as_nanos()
        }
    }
}

impl Drop for IndexService {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Relaxed);
        self.shared.watchers.lock().clear();
        self.shared.followers.lock().clear();
    }
}

/// The rules an installed index follows (what [`Shared::align_if_due`] compares with the rules
/// now): the user's exclusions, whether build folders are skipped, and the default exclusions
/// added back. Saved with the changes, as the index may follow other rules than it was built
/// with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Followed {
    excluded: Vec<PathBuf>,
    skip_build_dirs: bool,
    /// Ids of the default rules added back, sorted (every one for an index made before there were
    /// any).
    added_back: Vec<String>,
}

impl Followed {
    fn of(rules: &BuildRules) -> Self {
        Self {
            excluded: rules.excluded.clone(),
            skip_build_dirs: rules.skip_build_dirs,
            added_back: rules.defaults.added_back().to_vec(),
        }
    }

    /// What an index saved before the default exclusions followed: every one added back.
    fn without_defaults(
        excluded: Vec<PathBuf>,
        skip_build_dirs: bool,
        opts: &IndexOptions,
    ) -> Self {
        let mut added_back: Vec<String> =
            crate::index::DefaultExclusions::all(opts.defaults.known())
                .iter()
                .map(|rule| rule.id.to_owned())
                .collect();
        added_back.sort();
        Self {
            excluded,
            skip_build_dirs,
            added_back,
        }
    }

    /// Whether these are `rules` (the exclusions compared as [`BuildRules::fingerprint`] does).
    fn matches(&self, rules: &BuildRules) -> bool {
        self.skip_build_dirs == rules.skip_build_dirs
            && self.added_back.as_slice() == rules.defaults.added_back()
            && self.rules(rules).fingerprint() == rules.fingerprint()
    }

    /// As build rules, with the rest taken from `now`.
    fn rules(&self, now: &BuildRules) -> BuildRules {
        BuildRules {
            excluded: self.excluded.clone(),
            skip_build_dirs: self.skip_build_dirs,
            defaults: now.defaults.with_added_back(&self.added_back),
            max_items: now.max_items,
        }
    }
}

/// How to start up.
enum Start {
    /// No journaled volumes: decide by the saved index's age as before.
    NoJournal,
    /// Journal available but the saved position doesn't connect (no save, journal replaced):
    /// rebuild.
    Build(Rebuild),
    /// Resume from saved positions (same order as `roots`, `None` for unjournaled ones).
    Resume(Vec<Option<Cursor>>),
}

fn spawn(name: &str, init: &ThreadInit, f: impl FnOnce() + Send + 'static) {
    let init = Arc::clone(init);
    let spawned = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            init();
            f();
        });
    if let Err(err) = spawned {
        log::warn!("failed to spawn thread {name}: {err}");
    }
}

#[cfg(test)]
mod tests;
