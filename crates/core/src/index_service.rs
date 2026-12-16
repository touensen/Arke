//! Background service for global search: load cache, rebuild in the background, watch recursively.
//!
//! - **Startup**: load the saved index first (a few hundred ms) so queries work right away. If it
//!   is fresh enough ([`IndexOptions::refresh_after`]) we skip the walk and rely on watching; if
//!   too old we rebuild in the background and swap it in. Also rechecked periodically.
//! - **Changes**: one recursive watch per root. Changed paths accumulate briefly, then get `stat`ed
//!   in the background (attributes only, no open, so cloud placeholders aren't downloaded) and
//!   recorded in the [`Overlay`], which checkpoints save (also when quitting), so a restart that
//!   loads the saved index as is still has what was seen while Arke ran.
//! - **Merge**: when the overlay grows too large, it is folded into a new saved index
//!   ([`Index::merged`]) without walking again.
//! - **Rebuild**: when too many changes arrive at once or watch events are lost (buffer overflow);
//!   each one logs its [`Rebuild`] reason. Records already reflected in the new index are dropped
//!   afterwards.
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
//! Dropping the service stops it: walks end early and watches are removed.

use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::dirsize::Usage;
use crate::fs::Fs;
use crate::index::{BuildProgress, BuildRules, Index, Overlay, RootDrive, SKIPPED_CLUSTER};
use crate::journal::{Cursor, Journal};
use hot::HotFolders;
pub use hot::RootStatus;
use left_out::LeftOut;
use search::Narrows;

mod cache;
mod changes;
mod checkpoint;
mod folders;
mod hot;
mod journal;
mod left_out;
mod rebuild;
mod search;

/// Rebuild once the overlay exceeds this many records.
#[cfg(not(test))]
const OVERLAY_MAX: usize = 100_000;
/// Removal records looked over again once this many more have piled up ([`Shared::drop_needless_removals`]).
#[cfg(not(test))]
const NEEDLESS_REMOVALS_EVERY: usize = 4096;
#[cfg(test)]
const OVERLAY_MAX: usize = 20;
#[cfg(test)]
const NEEDLESS_REMOVALS_EVERY: usize = 4;
/// List at most this many items in a moved-in folder; more means rebuild.
#[cfg(not(test))]
const MOVED_IN_MAX: usize = 50_000;
#[cfg(test)]
const MOVED_IN_MAX: usize = 10;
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
/// them follow the changes.
const CHECKPOINT_MAGIC: &[u8; 8] = b"ARKECKP2";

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

/// Items under each root, with the index they were counted for (its address and length).
type RootCounts = ((usize, usize), Vec<usize>);
/// Slices the window is counted in (so a count is of the last 55 to 60 minutes).
const HOT_BUCKETS: usize = 12;
/// Folders the change counts are kept for; past that the quiet ones go.
const HOT_FOLDERS_KEPT: usize = 4096;
/// Changes in the last hour above which the index status lists a folder as updated often.
pub const HOT_FOLDER_THRESHOLD: u32 = 200;
/// Most folders the index status lists as updated often.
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
    /// Stop walking past this many items (network locations); `None` for no limit.
    pub max_items: Option<usize>,
    /// Rewalks list again only the folders that may have changed since the last one (see
    /// [`Index::refresh`]); network locations, where every listing is a round trip.
    pub incremental: bool,
}

impl IndexOptions {
    fn rules(&self) -> BuildRules {
        BuildRules {
            skip_build_dirs: self.skip_build_dirs,
            excluded: self.excluded.clone(),
            max_items: self.max_items,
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
    /// This many changes recorded since the build.
    OverlayFull(usize),
    /// This many changes arrived at once (e.g. replaying a long absence).
    TooManyChanges(usize),
    /// A folder moved in holds more than this many items.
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
    overlay: Mutex<Overlay>,
    progress: BuildProgress,
    building: AtomicBool,
    stopped: AtomicBool,
    /// Rebuild deferred ([`IndexOptions::can_build`] said no).
    deferred: AtomicBool,
    /// Saved file currently mapped (only the other one may be written).
    cache_file: Mutex<Option<PathBuf>>,
    /// Journal position per root (after the last batch received; same order as `opts.roots`).
    /// Its changes may still be waiting to be stat'ed.
    latest: Mutex<Vec<Option<Cursor>>>,
    /// Journal positions whose changes are all in the overlay (same order as `opts.roots`), and
    /// the [`Shared::follow_all`] call they belong to (a count). What a checkpoint saves while
    /// changes keep coming: on a busy system drive the queue is hardly ever empty (#1389).
    applied: Mutex<(u64, Vec<Option<Cursor>>)>,
    /// Positions last written to the checkpoint (skip saving if unchanged).
    checkpointed: Mutex<Vec<Option<Cursor>>>,
    /// Positions read from the checkpoint at startup (newer than the ones saved at build time).
    resumed_from: Mutex<Vec<Option<Cursor>>>,
    /// When the last checkpoint was written in this run and the overlay sequence it covered.
    last_checkpoint: Mutex<Option<(Instant, u64)>>,
    /// Held while a checkpoint is written ([`Shared::save_checkpoint`]).
    saving: Mutex<()>,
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
    /// Folding the overlay into the index ([`Shared::merge`]): not a walk, no progress to show.
    merging: AtomicBool,
    /// Merges done so far.
    merges: std::sync::atomic::AtomicU64,
    /// Removal records left after [`Shared::drop_needless_removals`] last looked them over.
    removals_looked_at: AtomicUsize,
    /// When each folder listed to find what left it may be listed again ([`RELIST_COST_FACTOR`]).
    relist_after: Mutex<std::collections::HashMap<PathBuf, Instant>>,
    /// Folders waiting for that, with when they are due.
    relist_waiting: Mutex<std::collections::HashMap<PathBuf, Instant>>,
    /// A thread hands the waiting folders back in when due (one for all of them).
    relist_timer: AtomicBool,
    /// Rebuilds (walks or MFT listings) started so far.
    rebuilds: std::sync::atomic::AtomicU64,
    /// Cache of which folders are Rust projects (their `target` is build output).
    cargo_targets: Mutex<std::collections::HashMap<PathBuf, bool>>,
    /// Changed paths waiting for stat (`true`: moved-in folder, list its contents too).
    pending: Mutex<Vec<(PathBuf, bool)>>,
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
    on_change: Box<dyn Fn() + Send + Sync>,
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

impl IndexService {
    /// Starts the service (cache loading, watching and rebuilding all happen in the background).
    /// Calls `on_change` on a background thread when status changes.
    #[expect(clippy::too_many_lines, reason = "the startup steps, in order")]
    pub fn start(
        fs: Arc<dyn Fs>,
        opts: IndexOptions,
        on_change: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            fs,
            rules: RwLock::new(Arc::new(opts.rules())),
            next_rules: Mutex::new(None),
            opts,
            index: RwLock::new(None),
            overlay: Mutex::new(Overlay::default()),
            progress: BuildProgress::default(),
            building: AtomicBool::new(true),
            stopped: AtomicBool::new(false),
            deferred: AtomicBool::new(false),
            cache_file: Mutex::new(None),
            latest: Mutex::new(Vec::new()),
            applied: Mutex::new((0, Vec::new())),
            checkpointed: Mutex::new(Vec::new()),
            resumed_from: Mutex::new(Vec::new()),
            last_checkpoint: Mutex::new(None),
            saving: Mutex::new(()),
            checkpoint_writes: std::sync::atomic::AtomicU64::new(0),
            checkpoint_bytes: std::sync::atomic::AtomicU64::new(0),
            no_index: Mutex::new(Rebuild::NoIndex),
            deferred_reason: Mutex::new(None),
            scheduled: Mutex::new(None),
            left_out: Mutex::new(LeftOut::default()),
            looking: AtomicBool::new(false),
            gap_rebuilds: Mutex::new(Vec::new()),
            last_rebuild: Mutex::new(None),
            merging: AtomicBool::new(false),
            merges: std::sync::atomic::AtomicU64::new(0),
            removals_looked_at: AtomicUsize::new(0),
            relist_after: Mutex::new(std::collections::HashMap::new()),
            relist_waiting: Mutex::new(std::collections::HashMap::new()),
            relist_timer: AtomicBool::new(false),
            rebuilds: std::sync::atomic::AtomicU64::new(0),
            cargo_targets: Mutex::new(std::collections::HashMap::new()),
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
            on_change: Box::new(on_change),
        });
        let weak = Arc::downgrade(&shared);
        spawn(
            "index-start",
            &Arc::clone(&shared.opts.thread_init),
            move || {
                let Some(shared) = weak.upgrade() else {
                    return;
                };
                shared.load_cache();
                shared.load_checkpoint();
                if shared.opts.passive {
                    shared.building.store(false, Ordering::Release);
                    (shared.on_change)();
                    return;
                }
                let back = shared.recall_left_out();
                let resume = shared.choose_sources();
                shared.watch_roots(&weak);
                match resume {
                    Start::Build(reason) => shared.build(reason),
                    _ if back => shared.build(Rebuild::RootReadable),
                    // Journal available and the saved position still connects: replay changes from
                    // while we were closed, no rewalk.
                    Start::Resume(cursors) if !(shared.has_unjournaled() && shared.is_stale()) => {
                        shared.follow_all(&cursors);
                        shared.building.store(false, Ordering::Release);
                        (shared.on_change)();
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
                        shared.building.store(false, Ordering::Release);
                        (shared.on_change)();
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

    /// Current status for display; cheap, fine on the UI thread.
    pub fn status(&self) -> IndexStatus {
        let count = self.shared.index.read().as_ref().map(|i| i.len());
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

    /// Rewalks (no-op if a build is already running).
    pub fn rebuild(&self) {
        self.shared.request_build(Rebuild::Requested);
    }

    /// Changes the folders left out of the index. It is rebuilt for that in the background while
    /// the current one keeps answering; a change while one is being built follows it.
    pub fn set_excluded(&self, excluded: Vec<PathBuf>) {
        let shared = &self.shared;
        let mut next = shared.next_rules.lock();
        let latest = next.clone().unwrap_or_else(|| shared.rules());
        let rules = BuildRules {
            excluded,
            ..(*latest).clone()
        };
        if rules.fingerprint() == latest.fingerprint() {
            return;
        }
        *next = Some(Arc::new(rules));
        drop(next);
        shared.request_build(Rebuild::SettingsChanged);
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
        let seq = shared.overlay.lock().seq();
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
