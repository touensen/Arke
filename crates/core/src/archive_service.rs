// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The archives that are open as folders: [`Archives`] is the app's [`ArchiveFs`], and what takes
//! items out of them.
//!
//! # What is kept, and for how long
//!
//! - The tree of an archive's contents, in memory: about 90 bytes for a file with a name of 20.
//!   At most [`KEEP_ARCHIVES`] of them and [`KEEP_ITEMS`] items in all, the last one always, and
//!   none longer than [`ArchiveConfig::keep_for`] after it was last asked for. A tree is the one
//!   of the file as it was then ([`ArchiveStamp`]); once the file is another, it is read again.
//! - Passwords that opened an archive, in memory, until the process ends. They are never written
//!   anywhere and never logged.
//! - Single files taken out for a program, a preview or because they are archives themselves, on
//!   the disk in [`ArchiveConfig::cache_dir`], in folders named as those of files downloaded from a
//!   server, so the same clean-up takes them ([`Archives::copies_of`]).
//!
//! # Reading
//!
//! An archive is read by one thread at a time, whoever asks. What has no list of contents (a
//! tar.gz) can be looked at while it is read. The reading stops [`ALONE`] after the last one who
//! waited for it has gone: going from one folder to another in it isn't long enough to lose it.
//!
//! # Passwords
//!
//! Only what the user asked for may ask for a password ([`Job::ask`], [`ArchiveFs::list_until`]):
//! whoever shows things by itself gets the error. A wrong one is asked again.
//!
//! # Changing
//!
//! Changes to one zip are made one after the other ([`Archives::change`]), each worked out on what
//! is in it once its turn has come.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime};

use parking_lot::{Condvar, Mutex};
use rust_i18n::t;

use crate::archive::{
    self, ArchiveError, ArchiveKind, ArchiveStamp, ArchiveTree, ChangeOptions, ChangeSummary,
    ExtractOptions, ExtractProgress, ExtractSummary, NodeId, TreeOptions, Unchangeable, ZipChange,
    archive_kind,
};
use crate::archive_fs::{ArchiveFs, FolderFacts, Stale};
use crate::archive_path::ArchivePath;
use crate::fs::{DirIter, Listed, Outdated, ReadSeek};
use crate::net::{FailKind, LocationError};
use crate::{Entry, EntryKind, hash};

/// Trees kept at most.
const KEEP_ARCHIVES: usize = 4;
/// Items in all the trees kept, at most (some 90 MB), unless the last archive alone has more.
const KEEP_ITEMS: usize = 1_000_000;
/// How long an archive is read on when nobody waits for it any more.
const ALONE: Duration = Duration::from_secs(2);
/// How often somebody who waits looks whether it is still wanted.
const LOOK: Duration = Duration::from_millis(50);
/// How often an archive that is read from front to back shows what it has so far.
const PARTIAL_EVERY: Duration = Duration::from_millis(250);
/// The largest file [`ArchiveFs::open`] keeps in memory; a larger one goes through the disk.
const OPEN_IN_MEMORY: u64 = 8 * 1024 * 1024;

/// Converts a time to local (year, month, day, hour, minute, second).
pub type LocalTime = Box<dyn Fn(SystemTime) -> Option<[u16; 6]> + Send + Sync>;

/// Decodes a name that isn't UTF-8.
pub type DecodeLegacy = Box<dyn Fn(&[u8]) -> String + Send + Sync>;

/// What the service needs of the app.
pub struct ArchiveConfig {
    /// Where files are put that something wants on the disk.
    pub cache_dir: PathBuf,
    /// Decoder for names that aren't UTF-8.
    pub decode_legacy: DecodeLegacy,
    /// The dates in archives are local ones.
    pub local_time: LocalTime,
    /// How long a tree is kept after it was last asked for.
    pub keep_for: Duration,
}

/// Why something didn't come out of an archive.
#[derive(Clone, Debug, thiserror::Error)]
pub enum TakeError {
    /// Stopped by the user, who cancelled it or the question for the password.
    #[error("{}", t!("archive.declined"))]
    Cancelled,
    /// It can't be done.
    #[error(transparent)]
    Failed(Arc<ArchiveError>),
}

impl TakeError {
    /// Whether it takes a password, or another one.
    pub fn needs_password(&self) -> bool {
        matches!(self, Self::Failed(e)
            if matches!(**e, ArchiveError::Encrypted | ArchiveError::WrongPassword))
    }
}

impl From<ArchiveError> for TakeError {
    fn from(error: ArchiveError) -> Self {
        Self::Failed(Arc::new(error))
    }
}

impl From<TakeError> for io::Error {
    fn from(error: TakeError) -> Self {
        let (kind, fail) = match &error {
            TakeError::Cancelled => (io::ErrorKind::Interrupted, FailKind::Declined),
            TakeError::Failed(e) => match &**e {
                // The archive file itself: what the system says decides what is offered then, such
                // as signing in to the share it is on.
                ArchiveError::Open { source, .. } => {
                    return source
                        .raw_os_error()
                        .map_or_else(|| source.kind().into(), Self::from_raw_os_error);
                }
                ArchiveError::NotThere { .. } => return io::ErrorKind::NotFound.into(),
                ArchiveError::Encrypted | ArchiveError::WrongPassword => {
                    (io::ErrorKind::PermissionDenied, FailKind::Other)
                }
                _ => (io::ErrorKind::InvalidData, FailKind::Other),
            },
        };
        LocationError {
            message: error.to_string(),
            kind: fail,
        }
        .into_io(kind)
    }
}

/// The question for an archive's password ([`Archives::set_ask`]).
pub struct Question<'a> {
    /// The archive, as a path like the ones the app shows: a file on the disk, or a place in
    /// another archive.
    pub archive: &'a Path,
    /// The password given last was wrong.
    pub wrong: bool,
    /// Whether the answer isn't wanted any more.
    pub gone: &'a dyn Fn() -> bool,
}

/// Asks the user, and waits for the answer. `None`: no password.
pub type Ask = Box<dyn Fn(&Question<'_>) -> Option<String> + Send + Sync>;

/// How taking something out is followed and stopped.
pub struct Job<'a> {
    /// Set from another thread to stop it.
    pub cancel: &'a AtomicBool,
    /// Told how far it is, from the threads that do it.
    pub progress: &'a (dyn Fn(ExtractProgress) + Sync),
    /// Whether the user may be asked for a password.
    pub ask: bool,
    /// As [`ExtractOptions::workers`].
    pub workers: usize,
}

impl<'a> Job<'a> {
    /// Something nobody follows, and that asks nothing.
    pub fn quiet(cancel: &'a AtomicBool) -> Self {
        Self {
            cancel,
            progress: &|_| {},
            ask: false,
            workers: 1,
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// A change that was made to a zip ([`Archives::change`]).
#[derive(Clone, Debug)]
pub struct Changed {
    /// The state the file was in.
    pub before: ArchiveStamp,
    /// The state it is in now.
    pub after: ArchiveStamp,
    /// What was done.
    pub summary: ChangeSummary,
}

/// Why the archive `place` is in can't be changed, as far as its path tells: it isn't a zip, or is
/// one in another archive.
pub fn fixed_by_name(place: &ArchivePath) -> Option<Unchangeable> {
    if place.is_nested() {
        return Some(Unchangeable::Nested);
    }
    let name = place.file().file_name()?.to_string_lossy();
    Unchangeable::by_name(&name)
}

/// Who may be asked for a password, and until when: `None` for nobody.
type Asking<'a> = Option<&'a dyn Fn() -> bool>;

// ───────────────────────── One archive being read ─────────────────────────

/// One reading of an archive's contents, and everybody who waits for it.
struct Reading {
    /// The state of the file it reads.
    stamp: ArchiveStamp,
    now: Mutex<Now>,
    /// There is something new in `now`.
    news: Condvar,
    cancel: AtomicBool,
}

struct Now {
    /// What was read so far.
    tree: Option<Arc<ArchiveTree>>,
    /// How it ended, once it has.
    end: Option<Result<(), TakeError>>,
    waiting: usize,
    /// When the last one who waited left.
    left: Instant,
}

/// Somebody who wants to know what is in the archive.
struct Waiting(Arc<Reading>);

impl Drop for Waiting {
    fn drop(&mut self) {
        let mut now = self.0.now.lock();
        now.waiting -= 1;
        now.left = Instant::now();
    }
}

impl Reading {
    fn new(stamp: ArchiveStamp) -> Arc<Self> {
        Arc::new(Self {
            stamp,
            now: Mutex::new(Now {
                tree: None,
                end: None,
                waiting: 0,
                left: Instant::now(),
            }),
            news: Condvar::new(),
            cancel: AtomicBool::new(false),
        })
    }

    /// Waits along; `None` when it failed or was given up.
    fn join(self: &Arc<Self>) -> Option<Waiting> {
        let mut now = self.now.lock();
        if self.cancel.load(Ordering::Relaxed) || matches!(now.end, Some(Err(_))) {
            return None;
        }
        now.waiting += 1;
        drop(now);
        Some(Waiting(Arc::clone(self)))
    }

    /// Stops it when nobody has waited for it for a while.
    fn stop_if_alone(&self) {
        // Under the lock, so nobody joins in between.
        let now = self.now.lock();
        if now.waiting == 0 && now.left.elapsed() > ALONE {
            self.cancel.store(true, Ordering::Relaxed);
        }
        drop(now);
    }

    fn show(&self, tree: ArchiveTree) {
        self.now.lock().tree = Some(Arc::new(tree));
        self.news.notify_all();
    }

    fn finish(&self, result: Result<ArchiveTree, TakeError>) {
        let mut now = self.now.lock();
        now.end = Some(result.map(|tree| now.tree = Some(Arc::new(tree))));
        drop(now);
        self.news.notify_all();
    }

    /// How many items its tree has so far.
    fn items(&self) -> usize {
        self.now.lock().tree.as_ref().map_or(0, |tree| tree.len())
    }
}

impl Waiting {
    /// Waits until `look` finds what it wants: given the tree so far and whether that is all of it.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the wait gives the lock back, and looking costs a search in memory"
    )]
    fn until<T>(
        &self,
        stale: &dyn Fn() -> bool,
        look: &mut dyn FnMut(&Arc<ArchiveTree>, bool) -> Option<T>,
    ) -> Result<T, TakeError> {
        let mut now = self.0.now.lock();
        loop {
            if let Some(Err(e)) = &now.end {
                return Err(e.clone());
            }
            let whole = now.end.is_some();
            if let Some(tree) = &now.tree
                && let Some(found) = look(tree, whole)
            {
                return Ok(found);
            }
            if stale() {
                return Err(TakeError::Cancelled);
            }
            self.0.news.wait_for(&mut now, LOOK);
        }
    }
}

/// An archive that was asked for lately.
struct Opened {
    key: String,
    reading: Arc<Reading>,
    used: Instant,
}

#[derive(Default)]
struct Open {
    /// The one used last at the end.
    list: Vec<Opened>,
    /// A thread is there that lets go of them in time.
    watched: bool,
}

// ───────────────────────── The service ─────────────────────────

/// The archives open as folders (see the module's comment).
pub struct Archives {
    this: Weak<Self>,
    config: ArchiveConfig,
    ask: OnceLock<Ask>,
    /// Held while the user is asked, so that one answer serves everybody who wants it.
    asking: Mutex<()>,
    open: Mutex<Open>,
    /// By the key of the archive's path.
    passwords: Mutex<HashMap<String, Arc<str>>>,
    /// The files in the cache being written.
    writing: Mutex<HashSet<PathBuf>>,
    written: Condvar,
}

/// An archive as a file that can be read, and what is in it.
struct Source {
    /// On the disk; the copy taken out, for an archive in another.
    file: PathBuf,
    tree: Arc<ArchiveTree>,
}

impl Archives {
    /// No archive open yet.
    pub fn new(config: ArchiveConfig) -> Arc<Self> {
        Arc::new_cyclic(|this| Self {
            this: Weak::clone(this),
            config,
            ask: OnceLock::new(),
            asking: Mutex::new(()),
            open: Mutex::default(),
            passwords: Mutex::default(),
            writing: Mutex::default(),
            written: Condvar::new(),
        })
    }

    /// Who asks the user for a password. Without it nobody is asked.
    pub fn set_ask(&self, ask: Ask) {
        let _ = self.ask.set(ask);
    }

    // ── Contents ──

    /// Reads the archive `file` on the disk, or joins who does already.
    fn reading(
        &self,
        file: &Path,
        kind: ArchiveKind,
        password: Option<&str>,
    ) -> Result<Waiting, TakeError> {
        let failed = |source| ArchiveError::Open {
            path: file.to_path_buf(),
            source,
        };
        let stamp = ArchiveStamp::of(file).map_err(failed)?;
        let key = crate::path::key(file);
        let mut open = self.open.lock();
        if let Some(at) = open.list.iter().position(|opened| opened.key == key) {
            let mut opened = open.list.remove(at);
            if opened.reading.stamp == stamp
                && let Some(waiting) = opened.reading.join()
            {
                opened.used = Instant::now();
                open.list.push(opened);
                return Ok(waiting);
            }
        }
        let reading = Reading::new(stamp);
        let Some(waiting) = reading.join() else {
            return Err(TakeError::Cancelled);
        };
        open.list.push(Opened {
            key,
            reading: Arc::clone(&reading),
            used: Instant::now(),
        });
        self.watch(&mut open);
        drop(open);
        let (this, file) = (Weak::clone(&self.this), file.to_path_buf());
        let password = password.map(str::to_owned);
        let job = Arc::clone(&reading);
        let spawned = std::thread::Builder::new()
            .name("archive-list".to_owned())
            .spawn(move || {
                if let Some(this) = this.upgrade() {
                    this.read_listing(&job, &file, kind, password.as_deref());
                }
            });
        if let Err(source) = spawned {
            reading.finish(Err(failed(source).into()));
        }
        Ok(waiting)
    }

    /// Reads `file` for `reading`, on a thread of its own.
    fn read_listing(
        &self,
        reading: &Reading,
        file: &Path,
        kind: ArchiveKind,
        password: Option<&str>,
    ) {
        let options = TreeOptions {
            cancel: &reading.cancel,
            progress: &|_| reading.stop_if_alone(),
            partial: &|tree| reading.show(tree),
            partial_every: PARTIAL_EVERY,
            decode_legacy: &*self.config.decode_legacy,
            local_time: &*self.config.local_time,
            password,
        };
        // A reader that gives up on a broken file must not leave the others waiting for ever.
        let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            archive::read_tree(file, kind, &options)
        }));
        reading.finish(match read {
            Ok(Ok(tree)) if tree.is_complete() => Ok(tree),
            Ok(Ok(_)) => Err(TakeError::Cancelled),
            Ok(Err(e)) => Err(e.into()),
            Err(_) => Err(ArchiveError::Open {
                path: file.to_path_buf(),
                source: io::ErrorKind::InvalidData.into(),
            }
            .into()),
        });
        self.let_go(&mut self.open.lock());
    }

    /// Lets go of the trees there are too many of, or that were kept long enough. Returns when the
    /// next one was.
    fn let_go(&self, open: &mut Open) -> Option<Instant> {
        let wanted = |opened: &Opened| opened.reading.now.lock().waiting > 0;
        let old = |opened: &Opened| opened.used.elapsed() >= self.config.keep_for;
        open.list.retain(|opened| wanted(opened) || !old(opened));
        let mut items = 0;
        for (kept, at) in (0..open.list.len()).rev().enumerate() {
            items += open.list[at].reading.items();
            if kept > 0 && (kept >= KEEP_ARCHIVES || items > KEEP_ITEMS) {
                open.list.drain(..=at);
                break;
            }
        }
        let oldest = open.list.iter().map(|opened| opened.used).min()?;
        Some(oldest + self.config.keep_for)
    }

    /// Starts the thread that lets go of archives in time, unless there is one.
    fn watch(&self, open: &mut Open) {
        if open.watched {
            return;
        }
        let this = Weak::clone(&self.this);
        let spawned = std::thread::Builder::new()
            .name("archive-trees".to_owned())
            .spawn(move || {
                while let Some(next) = this.upgrade().and_then(|this| this.watched()) {
                    let pause = next.saturating_duration_since(Instant::now());
                    std::thread::sleep(pause.max(LOOK));
                }
            });
        open.watched = spawned.is_ok();
    }

    /// When the next archive is let go of; `None` once there is none, which ends the thread.
    fn watched(&self) -> Option<Instant> {
        let mut open = self.open.lock();
        let next = self.let_go(&mut open);
        open.watched = next.is_some();
        drop(open);
        next
    }

    /// How many trees are kept.
    #[cfg(test)]
    fn kept(&self) -> usize {
        self.open.lock().list.len()
    }

    /// The archive `place` is in as a file on the disk: an archive in another is taken out first.
    fn file_of(&self, place: &ArchivePath, asking: Asking<'_>) -> Result<PathBuf, TakeError> {
        let archive = place.archive();
        let Some(outer) = ArchivePath::from_path(&archive) else {
            return Ok(archive);
        };
        let never = AtomicBool::new(false);
        let copies = self.copies(std::slice::from_ref(&outer), &Job::quiet(&never), asking)?;
        copies.into_iter().next().ok_or(TakeError::Cancelled)
    }

    /// Looks into the archive `place` is in with `look` ([`Waiting::until`]), asking for its
    /// password if its names are protected.
    fn look<T>(
        &self,
        place: &ArchivePath,
        asking: Asking<'_>,
        stale: &dyn Fn() -> bool,
        look: &mut dyn FnMut(&Arc<ArchiveTree>, bool) -> Option<T>,
    ) -> Result<(PathBuf, Waiting, T), TakeError> {
        let file = self.file_of(place, asking)?;
        let archive = place.archive();
        let kind = kind_of(&archive);
        self.with_password(&archive, asking, &mut |password| {
            let waiting = self.reading(&file, kind, password)?;
            let found = waiting.until(stale, look)?;
            Ok((file.clone(), waiting, found))
        })
    }

    /// The archive `place` is in, with everything that is in it.
    fn source(&self, place: &ArchivePath, asking: Asking<'_>) -> Result<Source, TakeError> {
        let stale = || asking.is_some_and(|gone| gone());
        let all = &mut |tree: &Arc<ArchiveTree>, whole: bool| whole.then(|| Arc::clone(tree));
        let (file, _, tree) = self.look(place, asking, &stale, all)?;
        Ok(Source { file, tree })
    }

    /// Whether `place` can be read by itself in little time: other archives have to be decoded from
    /// the front, or from that of the part it is in, so what is wanted of them should be taken out
    /// at once.
    pub fn is_direct(place: &ArchivePath) -> bool {
        matches!(
            kind_of(&place.archive()),
            ArchiveKind::Zip | ArchiveKind::Tar
        )
    }

    // ── Passwords ──

    fn password(&self, archive: &Path) -> Option<Arc<str>> {
        let passwords = self.passwords.lock();
        passwords.get(&crate::path::key(archive)).cloned()
    }

    /// Runs `run` with the password of `archive` known so far, if any, and while that doesn't do
    /// with the ones the user gives.
    fn with_password<T>(
        &self,
        archive: &Path,
        asking: Asking<'_>,
        run: &mut dyn FnMut(Option<&str>) -> Result<T, TakeError>,
    ) -> Result<T, TakeError> {
        let known = self.password(archive);
        let error = match run(known.as_deref()) {
            Err(error) if error.needs_password() => error,
            result => return result,
        };
        let (Some(ask), Some(gone)) = (self.ask.get(), asking) else {
            return Err(error);
        };
        // Until the answer was tried: whoever waits here finds the password known then.
        let question = self.asking.lock();
        let given_meanwhile = self
            .password(archive)
            .filter(|now| Some(now) != known.as_ref());
        if let Some(password) = given_meanwhile {
            match run(Some(&password)) {
                Err(error) if error.needs_password() => {}
                result => return result,
            }
        }
        let mut wrong = false;
        loop {
            let answer = ask(&Question {
                archive,
                wrong,
                gone,
            });
            let password = answer.filter(|_| !gone()).ok_or(TakeError::Cancelled)?;
            match run(Some(&password)) {
                Err(error) if error.needs_password() => wrong = true,
                result => {
                    if result.is_ok() {
                        let key = crate::path::key(archive);
                        self.passwords.lock().insert(key, Arc::from(password));
                    }
                    drop(question);
                    return result;
                }
            }
        }
    }

    /// Whether `place`, or something in it, needs a password nobody has given yet. Reads the
    /// archive's list of contents if need be, and asks nobody.
    pub fn needs_password(&self, place: &ArchivePath) -> bool {
        if self.password(&place.archive()).is_some() {
            return false;
        }
        match self.source(place, None) {
            Ok(Source { tree, .. }) => tree
                .find(place.inner())
                .is_some_and(|item| tree.with_contents(item).any(|id| tree.node(id).encrypted)),
            Err(error) => error.needs_password(),
        }
    }

    /// Whether `place` is a folder; `None` when that can't be told. Reads the archive's list of
    /// contents if need be, and asks nobody.
    pub fn is_folder(&self, place: &ArchivePath) -> Option<bool> {
        let Source { tree, .. } = self.source(place, None).ok()?;
        let item = tree.find(place.inner())?;
        Some(tree.node(item).is_dir)
    }

    /// Whether [`Self::change`] could change the zip `place` is in, as far as that can be told
    /// without writing: why not otherwise. Asks nobody.
    pub fn can_change(&self, place: &ArchivePath) -> Result<(), TakeError> {
        let refused = |reason| TakeError::from(ArchiveError::Unchangeable { reason });
        if let Some(reason) = fixed_by_name(place) {
            return Err(refused(reason));
        }
        let Source { file, tree } = self.source(place, None)?;
        tree.changeable().map_err(refused)?;
        Ok(archive::check_replaceable(&file)?)
    }

    /// The security zone the archive `place` is in came from (3 is the internet), if Windows
    /// marked the file.
    pub fn zone(place: &ArchivePath) -> Option<u32> {
        archive::zone_of(place.file())
    }

    /// Makes sure the password for `places` is there, if they need one: asks the user, and tries
    /// what they say before it counts.
    pub fn unlock(&self, places: &[ArchivePath], gone: &dyn Fn() -> bool) -> Result<(), TakeError> {
        for (archive, places) in by_archive(places, |place| place) {
            let Some(first) = places.first() else {
                continue;
            };
            let source = self.source(first, Some(gone))?;
            let items = places
                .iter()
                .filter_map(|place| source.tree.find(place.inner()));
            let items: Vec<NodeId> = items.collect();
            self.unlock_items(&archive, &source, &items, gone)?;
        }
        Ok(())
    }

    /// [`Self::unlock`] for `items` of one archive.
    fn unlock_items(
        &self,
        archive: &Path,
        source: &Source,
        items: &[NodeId],
        gone: &dyn Fn() -> bool,
    ) -> Result<(), TakeError> {
        /// Enough to tell a wrong password by what comes out, without reading a big file.
        const TRY: usize = 1 << 20;
        if self.password(archive).is_some() {
            return Ok(());
        }
        let tree = &source.tree;
        // Tried on the first of the protected files: the others of a solid archive take all that
        // is before them.
        let first = items
            .iter()
            .flat_map(|id| tree.with_contents(*id))
            .filter(|id| tree.node(*id).encrypted)
            .min_by_key(|id| tree.entry(*id));
        let Some(item) = first else {
            return Ok(());
        };
        let cancel = AtomicBool::new(false);
        self.with_password(archive, Some(gone), &mut |password| {
            let options = self.options(&Job::quiet(&cancel), password);
            archive::read_item(&source.file, tree, item, TRY, &options)?;
            Ok(())
        })
    }

    // ── Taking out ──

    fn options<'a>(&'a self, job: &Job<'a>, password: Option<&'a str>) -> ExtractOptions<'a> {
        ExtractOptions {
            cancel: job.cancel,
            progress: job.progress,
            decode_legacy: &*self.config.decode_legacy,
            local_time: &*self.config.local_time,
            password,
            workers: job.workers,
            taken: None,
        }
    }

    /// Takes `items` out, each to its path, where nothing is yet: one pass over each archive they
    /// are in. Files get the mark of one that came from the internet if the archive has it, and
    /// `placed` is told of each once it is there.
    pub fn take_out(
        &self,
        items: &[(ArchivePath, PathBuf)],
        placed: &(dyn Fn(&Path) + Sync),
        job: &Job<'_>,
    ) -> Result<ExtractSummary, TakeError> {
        let gone: &dyn Fn() -> bool = &|| job.cancelled();
        self.take(items, placed, job, job.ask.then_some(gone))
    }

    fn take(
        &self,
        items: &[(ArchivePath, PathBuf)],
        placed: &(dyn Fn(&Path) + Sync),
        job: &Job<'_>,
        asking: Asking<'_>,
    ) -> Result<ExtractSummary, TakeError> {
        let mut all = ExtractSummary::default();
        let before = Mutex::new((ExtractProgress::default(), ExtractProgress::default()));
        for (archive, items) in by_archive(items, |(place, _)| place) {
            let Some((first, _)) = items.first() else {
                continue;
            };
            let source = self.source(first, asking)?;
            let mut wanted: Vec<(NodeId, PathBuf)> = Vec::with_capacity(items.len());
            for (place, to) in items {
                let item = source.tree.find(place.inner());
                let item = item.ok_or_else(|| not_there(place))?;
                wanted.push((item, to.clone()));
            }
            // Of several archives, what is done of the ones before this is added to its own.
            let progress = |now: ExtractProgress| {
                let mut counted = before.lock();
                counted.1 = now;
                let sum = added(counted.0, now);
                drop(counted);
                (job.progress)(sum);
            };
            let any = AtomicBool::new(false);
            let hook = |path: &Path| {
                any.store(true, Ordering::Relaxed);
                placed(path);
            };
            let job = Job {
                progress: &progress,
                ..*job
            };
            let ids: Vec<NodeId> = wanted.iter().map(|(item, _)| *item).collect();
            let summary = loop {
                if let Some(gone) = asking {
                    self.unlock_items(&archive, &source, &ids, gone)?;
                }
                let password = self.password(&archive);
                let options = self.options(&job, password.as_deref());
                let taken =
                    archive::extract_to(&source.file, &source.tree, &wanted, &hook, &options);
                // The password known was another archive's, which was there under this name: asked
                // for anew. Not once something came out, which a second try would stumble over.
                if matches!(taken, Err(ArchiveError::WrongPassword))
                    && asking.is_some()
                    && password.is_some()
                    && !any.load(Ordering::Relaxed)
                {
                    let key = crate::path::key(&archive);
                    self.passwords.lock().remove(&key);
                    continue;
                }
                break taken?;
            };
            all.files += summary.files;
            all.dirs += summary.dirs;
            all.skipped_existing += summary.skipped_existing;
            all.skipped_unsafe += summary.skipped_unsafe;
            if summary.cancelled {
                return Err(TakeError::Cancelled);
            }
            let mut counted = before.lock();
            counted.0 = added(counted.0, counted.1);
        }
        Ok(all)
    }

    /// Hands the file `place` to `out`, piece by piece, without writing it to the disk. Asks for no
    /// password ([`Self::unlock`] first).
    pub fn pour(
        &self,
        place: &ArchivePath,
        out: &mut (dyn io::Write + Send),
        cancel: &AtomicBool,
    ) -> Result<(), TakeError> {
        let (source, item) = self.file_at(place)?;
        let password = self.password(&place.archive());
        let options = self.options(&Job::quiet(cancel), password.as_deref());
        if archive::copy_item(&source.file, &source.tree, item, out, &options)? {
            Ok(())
        } else {
            Err(TakeError::Cancelled)
        }
    }

    /// The archive of the file `place`, and the file in it.
    fn file_at(&self, place: &ArchivePath) -> Result<(Source, NodeId), TakeError> {
        let source = self.source(place, None)?;
        let item = source.tree.find(place.inner());
        let file = item.filter(|id| !source.tree.node(*id).is_dir);
        let item = file.ok_or_else(|| not_there(place))?;
        Ok((source, item))
    }

    /// Copies of the files `places` on the disk, for what reads only files there: taken out now, or
    /// the ones from before. They are in the cache, which is cleaned up now and then, and changes
    /// to them go nowhere. A copy somebody has changed since is left as it is, and another made.
    pub fn copies_of(
        &self,
        places: &[ArchivePath],
        job: &Job<'_>,
    ) -> Result<Vec<PathBuf>, TakeError> {
        let gone: &dyn Fn() -> bool = &|| job.cancelled();
        self.copies(places, job, job.ask.then_some(gone))
    }

    fn copies(
        &self,
        places: &[ArchivePath],
        job: &Job<'_>,
        asking: Asking<'_>,
    ) -> Result<Vec<PathBuf>, TakeError> {
        let mut paths: Vec<(&ArchivePath, Cached)> = Vec::with_capacity(places.len());
        for (_, group) in by_archive(places, |place| place) {
            let Some(first) = group.first() else {
                continue;
            };
            let source = self.source(first, asking)?;
            for place in group {
                let item = source.tree.find(place.inner());
                let node = item.map(|id| source.tree.node(id));
                let node = node
                    .filter(|node| !node.is_dir)
                    .ok_or_else(|| not_there(place))?;
                let copy = Cached {
                    base: self.config.cache_dir.clone(),
                    key: copy_key(place, source.tree.stamp()),
                    name: node.name.to_owned(),
                    size: node.size,
                    modified: node.modified,
                };
                paths.push((place, copy));
            }
        }
        // Where each goes is only asked once nobody writes it: one half written looks like one
        // somebody has changed, and another would be made beside it.
        let turns: Vec<PathBuf> = paths.iter().map(|(_, copy)| copy.turn()).collect();
        let writing = self.reserve(&turns, &|| job.cancelled())?;
        let wanted: Vec<PathBuf> = paths.iter().map(|(_, copy)| copy.path()).collect();
        let mut missing: Vec<(ArchivePath, PathBuf)> = Vec::new();
        for ((place, copy), path) in paths.iter().zip(&wanted) {
            if copy.is_at(path) {
                let _ = touch(path);
            } else if missing.iter().all(|(_, to)| to != path) {
                missing.push(((*place).clone(), path.clone()));
            }
        }
        if !missing.is_empty() {
            self.take(&missing, &|_| {}, job, asking)?;
        }
        drop(writing);
        // In the order they were asked for, which the archives may not be in.
        let made: HashMap<&ArchivePath, PathBuf> =
            paths.iter().map(|(place, _)| *place).zip(wanted).collect();
        Ok(places
            .iter()
            .filter_map(|place| made.get(place).cloned())
            .collect())
    }

    // ── Changing ──

    /// Changes the zip `place` is in, all of it at once or nothing: `plan` says what to do, given
    /// what is in it. Waits for the changes before this one, so what `plan` is told stays so until
    /// it is done; asked again if another program changed the file meanwhile. Files added to a zip
    /// whose files have a password get the same one, which the user is asked for if it isn't known.
    pub fn change(
        &self,
        place: &ArchivePath,
        plan: &mut dyn FnMut(&ArchiveTree) -> Result<Vec<ZipChange>, TakeError>,
        job: &Job<'_>,
    ) -> Result<Changed, TakeError> {
        let refused = |reason| TakeError::from(ArchiveError::Unchangeable { reason });
        if let Some(reason) = fixed_by_name(place) {
            return Err(refused(reason));
        }
        let file = place.file();
        let gone: &dyn Fn() -> bool = &|| job.cancelled();
        let asking = job.ask.then_some(gone);
        let turn = self.reserve(&[PathBuf::from(crate::path::key(file))], gone)?;
        let mut tried = false;
        loop {
            let Source { tree, .. } = self.source(place, asking)?;
            tree.changeable().map_err(refused)?;
            let changes = plan(&tree)?;
            let before = tree.stamp();
            let made = self.with_password(file, asking, &mut |password| {
                let options = ChangeOptions {
                    cancel: job.cancel,
                    progress: job.progress,
                    decode_legacy: &*self.config.decode_legacy,
                    local_time: &*self.config.local_time,
                    password,
                };
                Ok(archive::change_zip(file, before, &changes, &options)?)
            });
            let summary = match made {
                Err(TakeError::Failed(error))
                    if !tried && matches!(*error, ArchiveError::Changed { .. }) =>
                {
                    tried = true;
                    continue;
                }
                made => made?,
            };
            drop(turn);
            if summary.cancelled {
                return Err(TakeError::Cancelled);
            }
            return Ok(Changed {
                before,
                after: summary.stamp.unwrap_or(before),
                summary,
            });
        }
    }

    /// Waits until nobody else writes one of `paths`, and keeps the others from it.
    fn reserve(
        &self,
        paths: &[PathBuf],
        gone: &dyn Fn() -> bool,
    ) -> Result<Writing<'_>, TakeError> {
        let mut writing = self.writing.lock();
        while paths.iter().any(|path| writing.contains(path)) {
            if gone() {
                return Err(TakeError::Cancelled);
            }
            self.written.wait_for(&mut writing, LOOK);
        }
        writing.extend(paths.iter().cloned());
        drop(writing);
        Ok(Writing {
            archives: self,
            paths: paths.to_vec(),
        })
    }
}

/// Files in the cache kept from others while they are written.
struct Writing<'a> {
    archives: &'a Archives,
    paths: Vec<PathBuf>,
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        let mut writing = self.archives.writing.lock();
        for path in &self.paths {
            writing.remove(path);
        }
        drop(writing);
        self.archives.written.notify_all();
    }
}

fn not_there(place: &ArchivePath) -> ArchiveError {
    ArchiveError::NotThere {
        name: place.inner().to_owned(),
    }
}

/// The format of `archive` by its name. One that isn't named as an archive is taken for a zip,
/// which many files are under names of their own.
fn kind_of(archive: &Path) -> ArchiveKind {
    archive
        .file_name()
        .and_then(|name| archive_kind(&name.to_string_lossy()))
        .unwrap_or(ArchiveKind::Zip)
}

/// `items` by the archive they are in, in the order the archives come first.
fn by_archive<T>(items: &[T], place: impl Fn(&T) -> &ArchivePath) -> Vec<(PathBuf, Vec<&T>)> {
    let mut groups: Vec<(PathBuf, Vec<&T>)> = Vec::new();
    for item in items {
        let archive = place(item).archive();
        match groups.iter_mut().find(|(known, _)| *known == archive) {
            Some((_, group)) => group.push(item),
            None => groups.push((archive, vec![item])),
        }
    }
    groups
}

/// The progress of several archives, one after another.
const fn added(before: ExtractProgress, now: ExtractProgress) -> ExtractProgress {
    ExtractProgress {
        done: before.done.saturating_add(now.done),
        total: before.total.saturating_add(now.total),
        files: before.files.saturating_add(now.files),
    }
}

// ───────────────────────── The cache ─────────────────────────

/// What a copy in the cache is called, but for the number of the try: another file, or the same one
/// in an archive that has changed, has another.
fn copy_key(place: &ArchivePath, stamp: ArchiveStamp) -> u64 {
    let key = hash::fnv1a(crate::path::key(&place.to_path()).as_bytes());
    hash::fnv1a_more(key, format!("{stamp:?}").as_bytes())
}

/// A file of an archive in the cache.
struct Cached {
    base: PathBuf,
    key: u64,
    name: String,
    size: u64,
    modified: Option<SystemTime>,
}

impl Cached {
    /// What is reserved while it is written ([`Archives::reserve`]): one name for all its tries.
    fn turn(&self) -> PathBuf {
        self.base.join(format!("{:016x}", self.key))
    }

    /// Where it is, or is to go: past the ones somebody has changed.
    fn path(&self) -> PathBuf {
        /// Nobody changes that many copies of one file; the last one is used then.
        const TRIES: u8 = 100;
        let at = |n: u8| {
            let folder = format!("{:016x}", hash::fnv1a_more(self.key, &[n]));
            self.base.join(folder).join(&self.name)
        };
        (0..TRIES)
            .map(at)
            .find(|path| self.is_at(path) || fs::symlink_metadata(path).is_err())
            .unwrap_or_else(|| at(TRIES))
    }

    /// Whether the file at `path` is the one in the archive, as it was taken out.
    fn is_at(&self, path: &Path) -> bool {
        /// File systems keep times in steps of up to this.
        const STEP: Duration = Duration::from_secs(2);
        let Ok(meta) = fs::metadata(path) else {
            return false;
        };
        let apart = |a: SystemTime, b: SystemTime| {
            a.duration_since(b)
                .unwrap_or_else(|earlier| earlier.duration())
        };
        let same_time = match (self.modified, meta.modified()) {
            (Some(there), Ok(here)) => apart(there, here) <= STEP,
            _ => true,
        };
        meta.is_file() && meta.len() == self.size && same_time
    }
}

/// Notes that the copy at `path` is in use: the clean-up goes by that.
fn touch(path: &Path) -> io::Result<()> {
    let file = fs::File::options().write(true).open(path)?;
    file.set_times(fs::FileTimes::new().set_accessed(SystemTime::now()))
}

// ───────────────────────── As a file system ─────────────────────────

/// The entry the app lists the item `id` as.
fn entry_of(tree: &ArchiveTree, id: NodeId) -> Entry {
    let node = tree.node(id);
    let kind = if node.is_dir {
        EntryKind::Dir
    } else {
        EntryKind::File
    };
    Entry::new(node.name, kind, node.size, node.modified, 0)
}

/// The items of a folder, also while the archive is still being read.
struct Items {
    waiting: Waiting,
    /// The folder in the archive.
    folder: String,
    stale: Stale,
    /// The tree whose items were handed out last.
    seen: Option<Arc<ArchiveTree>>,
    /// Handed out already, while more is to come. (Empty for an archive that is there at once.)
    sent: HashSet<NodeId>,
    ready: VecDeque<Entry>,
    done: bool,
}

impl Items {
    /// Waits for more, and gets it ready.
    fn more(&mut self) -> Result<(), TakeError> {
        let seen = self.seen.as_ref().map(Arc::as_ptr);
        let (tree, whole) = self.waiting.until(&*self.stale, &mut |tree, whole| {
            (whole || seen != Some(Arc::as_ptr(tree))).then(|| (Arc::clone(tree), whole))
        })?;
        if let Some(folder) = tree.find(&self.folder) {
            for id in tree.children(folder) {
                // An archive read at once is all there the first time.
                if (whole && self.sent.is_empty()) || self.sent.insert(id) {
                    self.ready.push_back(entry_of(&tree, id));
                }
            }
        }
        self.seen = Some(tree);
        self.done = whole;
        Ok(())
    }
}

impl Iterator for Items {
    type Item = io::Result<Entry>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(entry) = self.ready.pop_front() {
                return Some(Ok(entry));
            }
            if self.done {
                return None;
            }
            if let Err(error) = self.more() {
                self.done = true;
                // Not wanted any more: nobody reads what comes after it either.
                return match error {
                    TakeError::Cancelled => None,
                    error @ TakeError::Failed(_) => Some(Err(error.into())),
                };
            }
        }
    }
}

impl Archives {
    fn listing(
        &self,
        folder: &ArchivePath,
        stale: Stale,
        asking: Asking<'_>,
    ) -> io::Result<Listed> {
        // An archive in another is read from a copy, which stays as it is: what changes is the
        // file on the disk, and it is looked at before the copy is made.
        let file = folder.file();
        let outer = folder.is_nested().then(|| ArchiveStamp::of(file));
        let inner = folder.inner();
        let find = &mut |tree: &Arc<ArchiveTree>, whole: bool| match tree.find(inner) {
            Some(id) => Some(Ok(tree.node(id).is_dir)),
            None if whole => Some(Err(io::Error::from(io::ErrorKind::NotFound))),
            None => None,
        };
        let (_, waiting, found) = self.look(folder, asking, &*stale, find)?;
        if !found? {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        let stamp = match outer {
            Some(outer) => outer.ok(),
            None => Some(waiting.0.stamp),
        };
        let file = file.to_path_buf();
        let outdated = stamp.map(|listed| -> Outdated {
            Box::new(move || ArchiveStamp::of(&file).ok() != Some(listed))
        });
        Ok(Listed {
            entries: Box::new(Items {
                waiting,
                folder: inner.to_owned(),
                stale,
                seen: None,
                sent: HashSet::new(),
                ready: VecDeque::new(),
                done: false,
            }),
            outdated,
        })
    }

    /// The start of the file `place`, at most `limit` bytes; whether that is all of it.
    fn start(&self, place: &ArchivePath, limit: usize) -> io::Result<(Vec<u8>, bool)> {
        let (source, item) = self.file_at(place)?;
        self.start_of(place, &source, item, limit)
    }

    fn start_of(
        &self,
        place: &ArchivePath,
        source: &Source,
        item: NodeId,
        limit: usize,
    ) -> io::Result<(Vec<u8>, bool)> {
        let cancel = AtomicBool::new(false);
        let password = self.password(&place.archive());
        let options = self.options(&Job::quiet(&cancel), password.as_deref());
        let start = archive::read_item(&source.file, &source.tree, item, limit, &options)
            .map_err(TakeError::from)?
            .ok_or(TakeError::Cancelled)?;
        Ok((start.bytes, start.whole))
    }
}

/// As [`crate::Fs::read`] refuses a file that is too big.
fn too_big() -> io::Error {
    io::Error::other(t!("io.too_large").into_owned())
}

impl ArchiveFs for Archives {
    fn list(&self, folder: &ArchivePath) -> io::Result<DirIter> {
        let listed = self.listing(folder, Box::new(|| false), None)?;
        Ok(listed.entries)
    }

    fn list_until(&self, folder: &ArchivePath, stale: Stale) -> io::Result<Listed> {
        let stale: Arc<dyn Fn() -> bool + Send + Sync> = Arc::from(stale);
        let still = Arc::clone(&stale);
        let gone = || still();
        self.listing(folder, Box::new(move || stale()), Some(&gone))
    }

    fn stat(&self, item: &ArchivePath) -> io::Result<Entry> {
        if item.is_root() {
            let archive = item.archive();
            let modified = match ArchivePath::from_path(&archive) {
                Some(outer) => self.stat(&outer)?.modified,
                None => fs::metadata(&archive)?.modified().ok(),
            };
            return Ok(Entry::new(item.name(), EntryKind::Dir, 0, modified, 0));
        }
        let inner = item.inner();
        let find = &mut |tree: &Arc<ArchiveTree>, whole: bool| match tree.find(inner) {
            Some(id) => Some(Some(entry_of(tree, id))),
            None => whole.then_some(None),
        };
        let (_, _, found) = self.look(item, None, &|| false, find)?;
        found.ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    fn read(&self, file: &ArchivePath, max_len: u64) -> io::Result<Vec<u8>> {
        let (source, item) = self.file_at(file)?;
        if source.tree.node(item).size > max_len {
            return Err(too_big());
        }
        let limit = usize::try_from(max_len).unwrap_or(usize::MAX);
        match self.start_of(file, &source, item, limit)? {
            (bytes, true) => Ok(bytes),
            // It has more than the archive says.
            (_, false) => Err(too_big()),
        }
    }

    fn read_head(&self, file: &ArchivePath, len: u64) -> io::Result<Vec<u8>> {
        let limit = usize::try_from(len).unwrap_or(usize::MAX);
        Ok(self.start(file, limit)?.0)
    }

    fn open(&self, file: &ArchivePath) -> io::Result<Box<dyn ReadSeek>> {
        let (source, item) = self.file_at(file)?;
        if source.tree.node(item).size <= OPEN_IN_MEMORY {
            return Ok(Box::new(io::Cursor::new(self.read(file, OPEN_IN_MEMORY)?)));
        }
        let cancel = AtomicBool::new(false);
        let copies = self.copies_of(std::slice::from_ref(file), &Job::quiet(&cancel))?;
        let copy = copies.first().ok_or(io::ErrorKind::NotFound)?;
        Ok(Box::new(io::BufReader::new(fs::File::open(copy)?)))
    }

    fn facts(&self, folder: &ArchivePath) -> io::Result<FolderFacts> {
        let Source { tree, .. } = self.source(folder, None)?;
        let id = tree.find(folder.inner()).ok_or(io::ErrorKind::NotFound)?;
        if !tree.node(id).is_dir {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        let facts = FolderFacts::of(&tree, id);
        Ok(FolderFacts {
            // A zip in another archive is a copy here, which nothing says of itself.
            fixed: fixed_by_name(folder).or(facts.fixed),
            ..facts
        })
    }
}

#[cfg(test)]
mod tests;
