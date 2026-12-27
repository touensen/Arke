// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Operation queue: which copies, moves and deletes wait for one another before they start.
//!
//! Two large transfers on one physical drive run one after the other instead of at once: they
//! fight over the disk and are slower together than in turn, especially on hard disks and USB
//! sticks. Nothing else needs to wait (#1218): a job waits for another only when
//!
//! - they touch the same items: one's sources or targets are the other's, or inside them, or hold
//!   them (deleting a folder while it is copied, copying into a folder being deleted). This holds
//!   whatever the setting says, since running both at once could go wrong; or
//! - both are large transfers ([`Load::Heavy`]) sharing a physical drive, with "One job at a time
//!   per drive" on (the setting, read when the job starts).
//!
//! Deletes, the Recycle Bin, renames and moves within one volume (a rename too) are light
//! ([`Load::Light`]): little I/O, so a delete in one folder doesn't wait for a copy into another
//! on the same disk, nor does a second delete wait for the first. A copy, or a move to another
//! volume, is large unless it is small ([`SMALL_TRANSFER`]): it is measured only when it would
//! otherwise wait ([`Load::Sized`]), so a job that can start at once never spends time counting.
//! Jobs on servers (SFTP, WebDAV) take turns per server as before.
//!
//! A job waits behind an earlier waiting job it would have to wait for if that one ran, so the
//! order stays fair and a job on two drives can't be starved.
//!
//! A job's background thread calls [`enter`] before starting and holds the returned [`Turn`] until
//! it is done. While it waits, its progress says `queued` (the progress center shows "Queued"),
//! and Cancel takes it out of the line without doing anything.
//!
//! Pausing the queue holds jobs that haven't started yet. A running job is paused on its own card
//! ([`pause_job`], the progress's `pause`): it then holds its items, but not its drives,
//! so the large transfer behind it on the same drive may start; resumed, it goes on beside that
//! one. A paused job isn't stuck: only a cancelled one that doesn't stop is let go ([`let_go`]).
//!
//! A rename doesn't enter the queue: it is done at once, or refused when it is of a folder a
//! running copy or move is still filling ([`is_being_filled`]).

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use parking_lot::{Condvar, Mutex, MutexGuard};

use crate::shell::{FileOp, Landing, OpProgress, SettledOp, Shell, Undo};

/// How often a waiting job checks for Cancel even without a wake-up.
const POLL: Duration = Duration::from_millis(200);
/// A copy (or a move to another volume) up to this size is light: at most a second or two even on
/// a slow disk, less than waiting for a large one would take.
pub(crate) const SMALL_TRANSFER: u64 = 64 << 20;
/// The most files and folders counted to tell whether a transfer is small; past it, it isn't.
/// Counting stops there, so measuring a big folder costs at most a few listings.
const SMALL_TRANSFER_ITEMS: usize = 2_000;

/// How much a job loads the drives it touches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Load {
    /// Little I/O (deletes, the Recycle Bin, renames, a move within one volume, a small copy):
    /// never waits for a drive.
    Light,
    /// A large transfer: waits for the other large transfers on its drives.
    Heavy,
    /// A copy or a move to another volume of a size not known yet: heavy until it is measured,
    /// which happens only when it would otherwise wait.
    Sized,
}

impl Load {
    const fn heavy(self) -> bool {
        matches!(self, Self::Heavy | Self::Sized)
    }
}

/// What a job holds while it runs: its physical drives, its items, and how much it loads them.
#[derive(Clone, Debug)]
pub(crate) struct Claim {
    /// Physical drives it reads or writes ([`drive_keys`]).
    pub(crate) drives: Vec<String>,
    /// Its items, as path keys ([`arke_core::path::key`]): sources, what it makes, what it removes.
    pub(crate) paths: Vec<String>,
    pub(crate) load: Load,
}

impl Claim {
    /// A claim on `drives` and the items at `paths`.
    pub(crate) fn new<'a>(
        drives: Vec<String>,
        paths: impl IntoIterator<Item = &'a Path>,
        load: Load,
    ) -> Self {
        let mut keys: Vec<String> = Vec::new();
        for path in paths {
            let key = arke_core::path::key(path);
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        Self {
            drives,
            paths: keys,
            load,
        }
    }

    /// The claim of `op` on `drives` (the drives of its paths): its sources and where they land,
    /// or the items it deletes or makes; how heavy it is by its kind (see the module docs).
    pub(crate) fn of_op(op: &FileOp, drives: Vec<String>) -> Self {
        let (paths, load): (Vec<PathBuf>, Load) = match op {
            FileOp::Copy { sources, dest } => (landing(sources, dest), Load::Sized),
            FileOp::Move { sources, dest } => {
                let within = sources.iter().all(|source| same_volume(source, dest));
                let load = if within { Load::Light } else { Load::Sized };
                (landing(sources, dest), load)
            }
            FileOp::Delete { paths, .. } => (paths.clone(), Load::Light),
            FileOp::Rename { path, new_name } => (
                vec![path.clone(), path.with_file_name(new_name)],
                Load::Light,
            ),
            FileOp::RenameMany { items } => (
                items
                    .iter()
                    .flat_map(|(path, name)| [path.clone(), path.with_file_name(name)])
                    .collect(),
                Load::Light,
            ),
            FileOp::NewFolder { parent, name } | FileOp::NewFile { parent, name } => {
                (vec![parent.join(name)], Load::Light)
            }
        };
        Self::new(drives, paths.iter().map(PathBuf::as_path), load).heavy_off_disk()
    }

    /// The claim of `undo` on `drives`: where its items are and where they go back to (light
    /// unless they go back to another volume), or the items it removes (light).
    pub(crate) fn of_undo(undo: &Undo, drives: Vec<String>) -> Self {
        let (paths, load): (Vec<PathBuf>, Load) = match undo {
            Undo::PutBack(items) => {
                let within = items
                    .iter()
                    .all(|i| same_volume(Path::new(&i.now), &i.parent));
                (
                    items
                        .iter()
                        .flat_map(|i| [PathBuf::from(&i.now), i.parent.join(&i.name)])
                        .collect(),
                    if within { Load::Light } else { Load::Sized },
                )
            }
            Undo::Remove(paths) => (paths.clone(), Load::Light),
        };
        Self::new(drives, paths.iter().map(PathBuf::as_path), load).heavy_off_disk()
    }

    /// Jobs on a server take turns as before: they count as heavy, whatever they do. So do those
    /// in an archive, where changing one name can write the whole file again.
    fn heavy_off_disk(mut self) -> Self {
        if self
            .paths
            .iter()
            .any(|p| arke_core::site::off_disk(Path::new(p)))
        {
            self.load = Load::Heavy;
        }
        self
    }

    /// Whether this job must wait for `other` (running, or waiting ahead of it): they share an
    /// item, or both are large transfers sharing a drive while `serialize` (the setting) is on and
    /// `other` holds its drives (a paused job doesn't).
    fn waits_for(&self, other: &Self, other_holds_drives: bool, serialize: bool) -> bool {
        let overlap = |a: &String, b: &String| {
            arke_core::path::key_within(a, b) || arke_core::path::key_within(b, a)
        };
        self.paths
            .iter()
            .any(|a| other.paths.iter().any(|b| overlap(a, b)))
            || (serialize
                && other_holds_drives
                && self.load.heavy()
                && other.load.heavy()
                && self.drives.iter().any(|d| other.drives.contains(d)))
    }
}

/// Where a copy or move of `sources` into `dest` reads and writes: the sources, and the items of
/// the same names in `dest`.
fn landing(sources: &[PathBuf], dest: &Path) -> Vec<PathBuf> {
    sources
        .iter()
        .cloned()
        .chain(
            sources
                .iter()
                .filter_map(|source| source.file_name().map(|name| dest.join(name))),
        )
        .collect()
}

/// Whether `a` and `b` are on one volume, as far as their paths tell: a move between them is a
/// rename. Unknown (a Recycle Bin item's parsing name) counts as the same.
fn same_volume(a: &Path, b: &Path) -> bool {
    use arke_core::watches::volume_key;
    match (volume_key(a), volume_key(b)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// Whether a copy of `sources` is small ([`SMALL_TRANSFER`]): their sizes, with folders counted
/// through `fs` up to [`SMALL_TRANSFER_ITEMS`] items. Anything that can't be read counts as
/// large. Background thread; only called for a job that would otherwise wait.
pub(crate) fn transfer_is_small(fs: &dyn arke_core::Fs, sources: &[PathBuf]) -> bool {
    use arke_core::EntryKind;
    use arke_core::fs::SizeItem;
    let (mut bytes, mut items) = (0u64, 0usize);
    let mut folders: Vec<PathBuf> = Vec::new();
    for source in sources {
        let Ok(entry) = fs.stat(source) else {
            return false;
        };
        match entry.kind {
            EntryKind::File => bytes = bytes.saturating_add(entry.size),
            EntryKind::Dir => folders.push(source.clone()),
            EntryKind::Link { .. } => {}
        }
        items += 1;
    }
    while bytes <= SMALL_TRANSFER && items <= SMALL_TRANSFER_ITEMS {
        let Some(folder) = folders.pop() else {
            return true;
        };
        let mut unreadable = false;
        let listed = fs.scan_sizes(&folder, &mut |item| match item {
            SizeItem::File(size) => {
                bytes = bytes.saturating_add(size);
                items += 1;
            }
            SizeItem::Dir { name, .. } => {
                folders.push(folder.join(name));
                items += 1;
            }
            SizeItem::Unreadable => unreadable = true,
            SizeItem::Link | SizeItem::Skip => {}
        });
        if listed.is_err() || unreadable {
            return false;
        }
    }
    false
}

/// How much earlier than the job a folder may say it was made and still be the job's: a server's
/// clock isn't this PC's.
const CLOCKS_APART: Duration = Duration::from_secs(300);

/// Where an item of a running copy or move lands ([`Turn::makes`]).
enum Lands {
    /// At this path ([`arke_core::path::key`]).
    At(String),
    /// Beside its source, under a name only the system knows ("a - Copy"): the source's key, and
    /// since when the copy may have been made.
    Beside(String, SystemTime),
}

impl Lands {
    /// Whether the folder `key`, made at `created`, is where this item lands, holds it or is
    /// inside it.
    fn touches(&self, key: &str, created: Option<SystemTime>) -> bool {
        use arke_core::path::key_within;
        match self {
            Self::At(target) => key_within(target, key) || key_within(key, target),
            Self::Beside(source, since) => {
                let holds_both = key != source && key_within(source, key);
                // The name of the copy starts with the source's; an older folder that happens to
                // be called so isn't it.
                let copy = key
                    .strip_prefix(source.as_str())
                    .is_some_and(|rest| !rest.is_empty() && !rest.starts_with(['\\', '/']));
                holds_both || (copy && created.is_none_or(|made| made >= *since))
            }
        }
    }
}

struct Waiter {
    ticket: u64,
    claim: Claim,
    /// Large transfers on the same drives wait (the setting, read when the job started).
    serialize: bool,
}

/// A running job.
struct Runner {
    ticket: u64,
    claim: Claim,
    /// The address of the job's progress, which tells it apart when it is let go
    /// ([`Queue::let_go`]) or paused ([`Queue::set_job_paused`]).
    at: usize,
    /// Paused on its card: it holds its items, not its drives.
    paused: bool,
    /// Where the items it copies or moves land, once that is settled ([`Turn::makes`]).
    lands: Vec<Lands>,
}

#[derive(Default)]
struct State {
    paused: bool,
    next_ticket: u64,
    /// Not started yet, in arrival order.
    waiting: Vec<Waiter>,
    running: Vec<Runner>,
}

impl State {
    /// Whether the job with this ticket may start now: the queue isn't paused, and it needn't
    /// wait for any running job nor any job that arrived earlier ([`Claim::waits_for`]). Waiting
    /// behind an earlier job keeps the order fair, so a job on two drives can't be starved.
    fn may_start(&self, ticket: u64) -> bool {
        if self.paused {
            return false;
        }
        let Some(pos) = self.waiting.iter().position(|w| w.ticket == ticket) else {
            return false;
        };
        let me = &self.waiting[pos];
        let serialize = me.serialize;
        !self
            .running
            .iter()
            .any(|r| me.claim.waits_for(&r.claim, !r.paused, serialize))
            && !self.waiting[..pos]
                .iter()
                .any(|w| me.claim.waits_for(&w.claim, true, serialize))
    }

    fn take_waiter(&mut self, ticket: u64) -> Option<Waiter> {
        let pos = self.waiting.iter().position(|w| w.ticket == ticket)?;
        Some(self.waiting.remove(pos))
    }

    fn waiter_mut(&mut self, ticket: u64) -> Option<&mut Waiter> {
        self.waiting.iter_mut().find(|w| w.ticket == ticket)
    }
}

/// The queue. One per process ([`enter`] and friends); tests make their own.
#[derive(Default)]
pub(crate) struct Queue {
    state: Mutex<State>,
    changed: Condvar,
}

/// A job's turn; dropping it lets the jobs waiting for it start.
pub(crate) struct Turn<'a> {
    queue: &'a Queue,
    ticket: u64,
}

impl Turn<'_> {
    /// The job is about to put the items of `settled` where they land. Until its turn ends, the
    /// folders among them aren't renamed ([`Queue::fills`]), and jobs on an item that lands under
    /// a name of its own ("a (2)"), which the claim couldn't know, wait as for the others.
    pub(crate) fn makes(&self, settled: &SettledOp) {
        use arke_core::path::key;
        let now = SystemTime::now();
        let since = now.checked_sub(CLOCKS_APART).unwrap_or(now);
        let lands: Vec<Lands> = settled
            .items
            .iter()
            .map(|item| match item.target() {
                Some(target) => Lands::At(key(&target)),
                None => Lands::Beside(key(&item.source), since),
            })
            .collect();
        let renamed: Vec<String> = settled
            .items
            .iter()
            .filter(|item| matches!(item.landing, Landing::Renamed(_)))
            .filter_map(|item| Some(key(&item.target()?)))
            .collect();
        let mut state = self.queue.state.lock();
        if let Some(me) = state.running.iter_mut().find(|r| r.ticket == self.ticket) {
            me.lands = lands;
            me.claim.paths.extend(renamed);
        }
        drop(state);
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.queue
            .state
            .lock()
            .running
            .retain(|r| r.ticket != self.ticket);
        self.queue.changed.notify_all();
    }
}

/// What tells a job's progress apart in the queue: its address, compared, never followed.
fn address(progress: &OpProgress) -> usize {
    std::ptr::from_ref(progress).addr()
}

impl Queue {
    /// Waits until this job may start (see [`State::may_start`]). `small` tells whether a
    /// [`Load::Sized`] claim is small after all; it is asked at most once, only when the job
    /// would otherwise wait, without the queue's lock. `None` if it was cancelled while waiting.
    /// Background thread.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the lock is held across the wait loop; every exit drops it before notifying"
    )]
    pub(crate) fn enter(
        &self,
        claim: Claim,
        serialize: bool,
        progress: &OpProgress,
        small: impl FnOnce() -> bool,
    ) -> Option<Turn<'_>> {
        let mut small = Some(small);
        let mut state = self.state.lock();
        state.next_ticket += 1;
        let ticket = state.next_ticket;
        state.waiting.push(Waiter {
            ticket,
            claim,
            serialize,
        });
        // The jobs already waiting have a new line length to show.
        self.changed.notify_all();
        loop {
            if progress.cancel.load(Ordering::Relaxed) {
                state.take_waiter(ticket);
                drop(state);
                progress.queued.store(false, Ordering::Relaxed);
                // Jobs behind this one may be free now.
                self.changed.notify_all();
                return None;
            }
            if state.may_start(ticket) {
                let me = state.take_waiter(ticket)?;
                state.running.push(Runner {
                    ticket,
                    claim: me.claim,
                    at: address(progress),
                    paused: false,
                    lands: Vec::new(),
                });
                drop(state);
                progress.queued.store(false, Ordering::Relaxed);
                self.changed.notify_all();
                return Some(Turn {
                    queue: self,
                    ticket,
                });
            }
            // It would wait: a transfer of unknown size is measured now, once. Small, it is light
            // and looks again at once; large, it waits as it would have.
            let sized = state
                .waiter_mut(ticket)
                .is_some_and(|w| w.claim.load == Load::Sized);
            if sized && let Some(measure) = small.take() {
                let light = MutexGuard::unlocked(&mut state, measure);
                if let Some(me) = state.waiter_mut(ticket) {
                    me.claim.load = if light { Load::Light } else { Load::Heavy };
                }
                // Jobs behind it may no longer wait for it.
                self.changed.notify_all();
                continue;
            }
            let place = state
                .waiting
                .iter()
                .position(|w| w.ticket == ticket)
                .map_or(0, |ix| ix + 1);
            progress
                .queue_place
                .store(u32::try_from(place).unwrap_or(u32::MAX), Ordering::Relaxed);
            progress.queue_total.store(
                u32::try_from(state.waiting.len()).unwrap_or(u32::MAX),
                Ordering::Relaxed,
            );
            progress.queued.store(true, Ordering::Relaxed);
            self.changed.wait_for(&mut state, POLL);
        }
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        self.state.lock().paused = paused;
        self.changed.notify_all();
    }

    pub(crate) fn paused(&self) -> bool {
        self.state.lock().paused
    }

    /// Something changed for a waiting job (Cancel pressed): check now instead of at the next poll.
    pub(crate) fn wake(&self) {
        self.changed.notify_all();
    }

    /// The running job with `progress` was paused (or resumed) on its card: while paused, the
    /// large transfers waiting for its drives may start; its items stay held.
    pub(crate) fn set_job_paused(&self, progress: &OpProgress, paused: bool) {
        let at = address(progress);
        let mut state = self.state.lock();
        let mut changed = false;
        for runner in state
            .running
            .iter_mut()
            .filter(|r| r.at == at && r.paused != paused)
        {
            runner.paused = paused;
            changed = true;
        }
        drop(state);
        if changed {
            self.changed.notify_all();
        }
    }

    /// The running job with `progress` no longer holds its drives or items: it was cancelled and
    /// is stuck in Windows (a drive that doesn't answer), so the jobs behind it go on. Its thread
    /// still lets go of its turn when it comes back, which then does nothing.
    pub(crate) fn let_go(&self, progress: &OpProgress) {
        let at = address(progress);
        let mut state = self.state.lock();
        let before = state.running.len();
        state.running.retain(|r| r.at != at);
        let freed = before != state.running.len();
        drop(state);
        if freed {
            self.changed.notify_all();
        }
    }

    /// Whether a transfer is running that reads or writes items at `place`, a server or a drive
    /// (`\\nas`, `z:`): a copy, or a move to another volume, that isn't paused on its card. Deletes
    /// and renames are light and don't count.
    fn transfers_at(&self, place: &Path) -> bool {
        let place = arke_core::path::key(place);
        self.state
            .lock()
            .running
            .iter()
            .filter(|r| !r.paused && r.claim.load.heavy())
            .any(|r| {
                r.claim
                    .paths
                    .iter()
                    .any(|path| arke_core::path::key_within(path, &place))
            })
    }

    /// Whether the folder at `path`, made at `created` (`None`: not known, taken as just now), is
    /// one a running copy or move puts items into: what it makes, a folder around that, or a
    /// folder inside it.
    fn fills(&self, path: &Path, created: Option<SystemTime>) -> bool {
        let key = arke_core::path::key(path);
        self.state
            .lock()
            .running
            .iter()
            .flat_map(|r| &r.lands)
            .any(|lands| lands.touches(&key, created))
    }
}

fn queue() -> &'static Queue {
    static QUEUE: LazyLock<Queue> = LazyLock::new(Queue::default);
    &QUEUE
}

/// [`Queue::enter`] on the process queue.
pub(crate) fn enter(
    claim: Claim,
    serialize: bool,
    progress: &OpProgress,
    small: impl FnOnce() -> bool,
) -> Option<Turn<'static>> {
    queue().enter(claim, serialize, progress, small)
}

/// Whether `path` is a folder a copy or move running in any window is still putting items into.
/// Renamed now, the system would make the rest under its old name, which leaves two folders with
/// part of the items each. A file never is: the system keeps one it is writing from being
/// renamed, and one it is done with may be. Background thread: looks at the item, though only
/// when some job is at work there.
pub(crate) fn is_being_filled(fs: &dyn arke_core::Fs, path: &Path) -> bool {
    queue().fills(path, None)
        && fs
            .stat(path)
            .is_ok_and(|item| item.is_dir_like() && queue().fills(path, item.created))
}

/// Whether a copy or a move to another volume (in any window) is reading or writing at `place`, a
/// server or a drive, as far as its paths tell. The thumbnails there wait for it (#1606): they
/// would be read over the same line.
pub(crate) fn transfers_at(place: &Path) -> bool {
    queue().transfers_at(place)
}

/// Holds (or releases) jobs that haven't started.
pub(crate) fn set_paused(paused: bool) {
    queue().set_paused(paused);
}

pub(crate) fn paused() -> bool {
    queue().paused()
}

/// Pauses or resumes the running job with `progress` (its card's Pause): its threads wait where
/// they look at its cancel, and the queue lets large transfers on its drives start meanwhile
/// ([`Queue::set_job_paused`]). Extractions keep their place in their tab's line: the next one
/// there still waits.
pub(crate) fn pause_job(progress: &OpProgress, paused: bool) {
    progress.pause.set(paused);
    queue().set_job_paused(progress, paused);
}

/// See [`Queue::wake`]; wakes the archive queue too.
pub(crate) fn wake() {
    queue().wake();
    archive_queue().wake();
}

/// See [`Queue::let_go`]; in the archive queue too.
pub(crate) fn let_go(progress: &OpProgress) {
    queue().let_go(progress);
    archive_queue().let_go(progress);
}

/// Extractions and compressions (#407): one at a time per tab, the next waiting in line. Apart
/// from the file operation queue, so pausing that doesn't hold them, as before.
fn archive_queue() -> &'static Queue {
    static QUEUE: LazyLock<Queue> = LazyLock::new(Queue::default);
    &QUEUE
}

/// [`Queue::enter`] on the archive queue, behind the earlier jobs of the same tab (`tab`: its
/// `archives.line`). Background thread.
pub(crate) fn enter_archive(tab: u64, progress: &OpProgress) -> Option<Turn<'static>> {
    let line = Claim {
        drives: vec![format!("archive:{tab}")],
        paths: Vec::new(),
        load: Load::Heavy,
    };
    archive_queue().enter(line, true, progress, || false)
}

/// Physical drives the paths are on, one key each ([`Shell::drive_key`], asked once per volume).
/// Background thread: the real shell asks the drive for its disk number.
pub(crate) fn drive_keys<'a>(
    shell: &dyn Shell,
    paths: impl IntoIterator<Item = &'a Path>,
) -> Vec<String> {
    let mut volumes: Vec<String> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    for path in paths {
        // Server paths have no volume: their connection stands in for it. A place in an archive
        // has its archive file's.
        let volume = arke_core::watches::volume_key(path)
            .or_else(|| arke_core::remote::RemoteUrl::from_path(path).map(|url| url.origin()))
            .unwrap_or_default();
        if volumes.contains(&volume) {
            continue;
        }
        volumes.push(volume);
        let key = shell.drive_key(path);
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

/// Drives an undo touches: where items are now and where they go back to.
pub(crate) fn undo_paths(undo: &Undo) -> Vec<PathBuf> {
    match undo {
        Undo::PutBack(items) => items
            .iter()
            .flat_map(|i| [PathBuf::from(&i.now), i.parent.clone()])
            .collect(),
        Undo::Remove(paths) => paths.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// A claim on `drives` and `paths`.
    fn claim(drives: &[&str], paths: &[&str], load: Load) -> Claim {
        Claim::new(
            drives.iter().map(|d| (*d).to_owned()).collect(),
            paths.iter().map(Path::new),
            load,
        )
    }

    /// A large transfer on `drives` touching nothing in particular.
    fn heavy(drives: &[&str]) -> Claim {
        claim(drives, &[], Load::Heavy)
    }

    fn waiter(ticket: u64, claim: Claim) -> Waiter {
        Waiter {
            ticket,
            claim,
            serialize: true,
        }
    }

    fn runner(ticket: u64, claim: Claim) -> Runner {
        Runner {
            ticket,
            claim,
            at: 0,
            paused: false,
            lands: Vec::new(),
        }
    }

    /// The folders a running copy fills, and the ones around and inside them, are told from those
    /// it has nothing to do with: also one kept beside an item of its name, and a copy beside its
    /// source, which the system names.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_running_copy_fills_the_folders_it_makes() {
        use crate::shell::Placed;
        let placed = |source: &str, folder: &str, landing: Landing| Placed {
            source: PathBuf::from(source),
            folder: PathBuf::from(folder),
            landing,
        };
        let settled = SettledOp {
            items: vec![
                placed(r"C:\from\Photos", r"D:\all\to", Landing::Free),
                placed(
                    r"C:\from\Docs",
                    r"D:\all\to",
                    Landing::Renamed("Docs (2)".into()),
                ),
                placed(r"E:\x\Trip", r"E:\x", Landing::Duplicate),
            ],
            ..SettledOp::plain(FileOp::Copy {
                sources: Vec::new(),
                dest: PathBuf::from(r"D:\all\to"),
            })
        };
        let queue = Queue::default();
        let progress = OpProgress::default();
        let turn = queue.enter(heavy(&["disk1"]), true, &progress, || false);
        let turn = turn.expect("nothing to wait for");
        let now = SystemTime::now();
        let fills = |path: &str| queue.fills(Path::new(path), Some(now));
        assert!(!fills(r"D:\all\to\Photos"), "nothing lands anywhere yet");
        turn.makes(&settled);
        for path in [
            r"D:\all\to\Photos",
            r"d:\ALL\to\photos\2026",
            r"D:\all\to",
            r"D:\all",
            r"D:\all\to\Docs (2)",
            r"E:\x\Trip - Copy",
            r"E:\x\Trip - Copy\day 1",
            r"E:\x",
        ] {
            assert!(fills(path), "{path}");
        }
        for path in [
            r"C:\from\Photos",
            r"D:\all\to\Photos 2025",
            r"D:\all\to\Docs",
            r"D:\all\other",
            r"E:\x\Trip",
            r"E:\x\Trip\day 1",
        ] {
            assert!(!fills(path), "{path}");
        }
        let long_ago = SystemTime::UNIX_EPOCH;
        assert!(
            !queue.fills(Path::new(r"E:\x\Trip 2025"), Some(long_ago)),
            "there before the copy"
        );
        drop(turn);
        assert!(!fills(r"D:\all\to\Photos"), "done");
    }

    #[test]
    fn same_drive_waits_other_drives_run() {
        let state = State {
            running: vec![runner(1, heavy(&["disk1"]))],
            waiting: vec![waiter(2, heavy(&["disk1"])), waiter(3, heavy(&["disk2"]))],
            ..State::default()
        };
        assert!(!state.may_start(2), "disk1 is busy");
        assert!(state.may_start(3), "disk2 is free");
    }

    #[test]
    fn later_jobs_keep_their_place_in_line() {
        // Job 2 needs disk1 and disk2; job 3 only disk2. Job 3 must not jump ahead of 2.
        let state = State {
            running: vec![runner(1, heavy(&["disk1"]))],
            waiting: vec![
                waiter(2, heavy(&["disk1", "disk2"])),
                waiter(3, heavy(&["disk2"])),
            ],
            ..State::default()
        };
        assert!(!state.may_start(3));
    }

    #[test]
    fn pause_holds_everything_and_the_setting_off_runs_side_by_side() {
        let mut state = State {
            running: vec![runner(1, heavy(&["disk1"]))],
            waiting: vec![Waiter {
                serialize: false,
                ..waiter(2, heavy(&["disk1"]))
            }],
            ..State::default()
        };
        assert!(
            state.may_start(2),
            "queue off: no waiting for the same drive"
        );
        state.paused = true;
        assert!(!state.may_start(2), "paused: nothing new starts");
    }

    /// #1218: a delete in one folder doesn't wait for a large copy into another folder on the
    /// same disk, nor for another delete; a small copy doesn't wait either. Two large copies on
    /// one disk still take turns.
    #[test]
    fn light_jobs_on_a_busy_drive_dont_wait() {
        let copy = claim(
            &["disk1"],
            &[r"D:\src\big.iso", r"C:\backup\big.iso"],
            Load::Heavy,
        );
        let state = State {
            running: vec![
                runner(1, copy),
                runner(2, claim(&["disk1"], &[r"C:\work\a.txt"], Load::Light)),
            ],
            waiting: vec![
                waiter(3, claim(&["disk1"], &[r"C:\work\b.txt"], Load::Light)),
                waiter(
                    4,
                    claim(
                        &["disk1"],
                        &[r"C:\notes\n.txt", r"C:\docs\n.txt"],
                        Load::Light,
                    ),
                ),
                waiter(5, claim(&["disk1"], &[r"C:\more\big2.iso"], Load::Heavy)),
            ],
            ..State::default()
        };
        assert!(state.may_start(3), "a second delete in the same folder");
        assert!(state.may_start(4), "a small copy on the same disk");
        assert!(!state.may_start(5), "a second large copy takes its turn");
    }

    /// Jobs that touch the same items wait whatever their weight and the setting: deleting what is
    /// being copied, or the folder a copy goes into, and copying out of a folder being deleted.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn jobs_on_the_same_items_wait_for_each_other() {
        let copy = claim(
            &["disk1"],
            &[r"C:\work\reports", r"D:\backup\reports"],
            Load::Heavy,
        );
        let queued = |claim: Claim| Waiter {
            serialize: false,
            ..waiter(2, claim)
        };
        let starts = |claim: Claim| {
            State {
                running: vec![runner(1, copy.clone())],
                waiting: vec![queued(claim)],
                ..State::default()
            }
            .may_start(2)
        };
        let light = |path: &str| claim(&["disk1"], &[path], Load::Light);
        assert!(!starts(light(r"C:\work\reports")), "the source itself");
        assert!(
            !starts(light(r"C:\work\reports\q3.xlsx")),
            "inside the source"
        );
        assert!(!starts(light(r"D:\backup")), "the folder it goes into");
        assert!(
            !starts(light(r"D:\backup\reports\q3.xlsx")),
            "inside the copy"
        );
        assert!(
            starts(light(r"C:\work\reports-old")),
            "a name that only starts alike"
        );
        assert!(starts(light(r"D:\backup\other")), "beside the copy");
    }

    /// A paused job holds its items but lets the large transfer behind it on its drive start.
    #[test]
    fn a_paused_job_lets_the_next_transfer_on_its_drive_start() {
        let mut state = State {
            running: vec![runner(
                1,
                claim(&["disk1"], &[r"C:\a\big.iso", r"C:\b\big.iso"], Load::Heavy),
            )],
            waiting: vec![
                waiter(2, claim(&["disk1"], &[r"C:\c\other.iso"], Load::Heavy)),
                waiter(3, claim(&["disk1"], &[r"C:\a\big.iso"], Load::Light)),
            ],
            ..State::default()
        };
        assert!(!state.may_start(2));
        state.running[0].paused = true;
        assert!(state.may_start(2), "its drive is free while it is paused");
        assert!(!state.may_start(3), "its items aren't");
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn claims_follow_the_operation() {
        let drives = || vec!["disk1".to_owned()];
        let copy = FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\a\x.txt")],
            dest: PathBuf::from(r"C:\b"),
        };
        let claimed = Claim::of_op(&copy, drives());
        assert_eq!(claimed.load, Load::Sized);
        assert_eq!(
            claimed.paths,
            [
                arke_core::path::key(Path::new(r"C:\a\x.txt")),
                arke_core::path::key(Path::new(r"C:\b\x.txt"))
            ]
        );
        let within = FileOp::Move {
            sources: vec![PathBuf::from(r"C:\a\x.txt")],
            dest: PathBuf::from(r"C:\b"),
        };
        assert_eq!(
            Claim::of_op(&within, drives()).load,
            Load::Light,
            "a rename"
        );
        let across = FileOp::Move {
            sources: vec![PathBuf::from(r"C:\a\x.txt")],
            dest: PathBuf::from(r"D:\b"),
        };
        assert_eq!(Claim::of_op(&across, drives()).load, Load::Sized);
        let delete = FileOp::Delete {
            paths: vec![PathBuf::from(r"C:\a\x.txt")],
            recycle: true,
        };
        assert_eq!(Claim::of_op(&delete, drives()).load, Load::Light);
        let back = Undo::PutBack(vec![crate::shell::PutBack {
            now: r"D:\b\x.txt".to_owned(),
            parent: PathBuf::from(r"C:\a"),
            name: "x.txt".to_owned(),
        }]);
        assert_eq!(Claim::of_undo(&back, drives()).load, Load::Sized);
    }

    /// A transfer is small by its size, counted through its folders, and large past the size,
    /// past the count, or when something can't be read.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_transfer_is_small_by_what_it_holds() {
        use arke_core::{Entry, EntryKind};
        let fs = arke_core::fake::FakeFs::new();
        let file = |name: &str, size: u64| Entry::new(name, EntryKind::File, size, None, 0);
        fs.insert_dir(
            r"C:\s",
            vec![file("small.txt", 10), file("big.iso", SMALL_TRANSFER + 1)],
        );
        fs.insert_dir(
            r"C:\s\folder",
            vec![file("a.txt", 1_000), file("b.txt", 1_000)],
        );
        fs.insert_dir(
            r"C:\s\many",
            (0..=SMALL_TRANSFER_ITEMS)
                .map(|i| file(&format!("{i}.txt"), 1))
                .collect(),
        );
        let small = |paths: &[&str]| {
            let sources: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
            transfer_is_small(&*fs, &sources)
        };
        assert!(small(&[r"C:\s\small.txt", r"C:\s\folder"]));
        assert!(!small(&[r"C:\s\big.iso"]), "too big");
        assert!(!small(&[r"C:\s\many"]), "too many to count");
        assert!(!small(&[r"C:\s\missing.txt"]), "unreadable");
    }

    /// A copy that would wait is measured, once: small, it starts beside the large one; large, it
    /// waits. One that can start at once is never measured.
    #[test]
    fn a_copy_is_measured_only_when_it_would_wait() {
        use std::sync::atomic::AtomicUsize;
        /// Says `small`, counting the times it is asked in `measured`.
        fn measure(measured: &AtomicUsize, small: bool) -> impl FnOnce() -> bool + '_ {
            move || {
                measured.fetch_add(1, Ordering::Relaxed);
                small
            }
        }
        let queue = Arc::new(Queue::default());
        let measured = AtomicUsize::new(0);
        let sized = || claim(&["disk1"], &[], Load::Sized);
        let first = OpProgress::default();
        let turn = queue.enter(sized(), true, &first, measure(&measured, false));
        assert!(turn.is_some());
        assert_eq!(measured.load(Ordering::Relaxed), 0, "nothing to wait for");
        let second = OpProgress::default();
        let beside = queue.enter(sized(), true, &second, measure(&measured, true));
        assert!(beside.is_some(), "small: starts at once");
        assert_eq!(measured.load(Ordering::Relaxed), 1);
        drop(beside);

        let third = Arc::new(OpProgress::default());
        let waited = {
            let (queue, third) = (Arc::clone(&queue), Arc::clone(&third));
            std::thread::spawn(move || queue.enter(sized(), true, &third, || false).is_some())
        };
        while !third.queued.load(Ordering::Relaxed) {
            std::thread::yield_now();
        }
        drop(turn);
        assert!(waited.join().unwrap(), "large: waited for the first");
    }

    #[test]
    fn a_queued_job_starts_when_the_first_finishes_and_can_be_cancelled() {
        let queue = Arc::new(Queue::default());
        let first = OpProgress::default();
        let turn = queue.enter(heavy(&["disk1"]), true, &first, || false);
        assert!(turn.is_some());

        let second = Arc::new(OpProgress::default());
        let started = {
            let (queue, second) = (Arc::clone(&queue), Arc::clone(&second));
            std::thread::spawn(move || {
                queue
                    .enter(heavy(&["disk1"]), true, &second, || false)
                    .is_some()
            })
        };
        while !second.queued.load(Ordering::Relaxed) {
            std::thread::yield_now();
        }
        drop(turn);
        assert!(started.join().unwrap(), "runs once the first is done");
        assert!(!second.queued.load(Ordering::Relaxed));

        // Cancelled while waiting: leaves the line without running.
        let holder = OpProgress::default();
        let _held = queue.enter(heavy(&["disk1"]), true, &holder, || false);
        let third = Arc::new(OpProgress::default());
        let cancelled = {
            let (queue, third) = (Arc::clone(&queue), Arc::clone(&third));
            std::thread::spawn(move || {
                queue
                    .enter(heavy(&["disk1"]), true, &third, || false)
                    .is_none()
            })
        };
        while !third.queued.load(Ordering::Relaxed) {
            std::thread::yield_now();
        }
        third.request_cancel();
        queue.wake();
        assert!(cancelled.join().unwrap());
    }

    /// A cancelled job stuck in Windows is let go: the job behind it on the same drive starts,
    /// and its turn, given back when it does come back at last, changes nothing.
    #[test]
    fn a_stuck_job_let_go_lets_the_next_one_start() {
        let queue = Arc::new(Queue::default());
        let stuck = OpProgress::default();
        let turn = queue.enter(heavy(&["disk1"]), true, &stuck, || false);
        assert!(turn.is_some());
        let next = Arc::new(OpProgress::default());
        let started = {
            let (queue, next) = (Arc::clone(&queue), Arc::clone(&next));
            std::thread::spawn(move || {
                queue
                    .enter(heavy(&["disk1"]), true, &next, || false)
                    .map(|_| ())
            })
        };
        while !next.queued.load(Ordering::Relaxed) {
            std::thread::yield_now();
        }
        queue.let_go(&stuck);
        assert!(
            started.join().unwrap().is_some(),
            "runs though the first never ended"
        );
        drop(turn);
        assert!(queue.state.lock().running.is_empty());
    }

    /// Pausing a running job lets the job waiting for its drive start; it keeps its turn.
    #[test]
    fn pausing_a_running_job_lets_the_next_one_start() {
        let queue = Arc::new(Queue::default());
        let first = OpProgress::default();
        let turn = queue.enter(heavy(&["disk1"]), true, &first, || false);
        assert!(turn.is_some());
        let next = Arc::new(OpProgress::default());
        let started = {
            let (queue, next) = (Arc::clone(&queue), Arc::clone(&next));
            std::thread::spawn(move || {
                queue
                    .enter(heavy(&["disk1"]), true, &next, || false)
                    .map(|_| ())
            })
        };
        while !next.queued.load(Ordering::Relaxed) {
            std::thread::yield_now();
        }
        queue.set_job_paused(&first, true);
        assert!(started.join().unwrap().is_some(), "started beside it");
        assert_eq!(queue.state.lock().running.len(), 1, "the first still runs");
        drop(turn);
        assert!(queue.state.lock().running.is_empty());
    }

    #[test]
    fn waiting_jobs_know_their_place_in_line() {
        let queue = Arc::new(Queue::default());
        let first = OpProgress::default();
        let turn = queue.enter(heavy(&["disk2"]), true, &first, || false);
        let mut handles = Vec::new();
        let mut jobs = Vec::new();
        for _ in 0..3 {
            let job = Arc::new(OpProgress::default());
            let (shared, waiter) = (Arc::clone(&queue), Arc::clone(&job));
            handles.push(std::thread::spawn(move || {
                shared
                    .enter(heavy(&["disk2"]), true, &waiter, || false)
                    .is_some()
            }));
            // One at a time, so the arrival order is the order they were made in.
            while !job.queued.load(Ordering::Relaxed) {
                std::thread::yield_now();
            }
            jobs.push(job);
        }
        let places = |jobs: &[Arc<OpProgress>]| -> Vec<u32> {
            jobs.iter()
                .map(|j| j.queue_place.load(Ordering::Relaxed))
                .collect()
        };
        // The ones that were waiting first learn of the later ones on the wake-up.
        while !jobs
            .iter()
            .all(|j| j.queue_total.load(Ordering::Relaxed) == 3)
        {
            std::thread::yield_now();
        }
        assert_eq!(places(&jobs), [1, 2, 3]);
        drop(turn);
        for handle in handles {
            assert!(handle.join().expect("job thread"));
        }
    }

    #[test]
    fn paused_jobs_wait_until_resumed() {
        let queue = Arc::new(Queue::default());
        queue.set_paused(true);
        let job = Arc::new(OpProgress::default());
        let started = {
            let (queue, job) = (Arc::clone(&queue), Arc::clone(&job));
            std::thread::spawn(move || {
                queue
                    .enter(heavy(&["disk9"]), true, &job, || false)
                    .is_some()
            })
        };
        while !job.queued.load(Ordering::Relaxed) {
            std::thread::yield_now();
        }
        queue.set_paused(false);
        assert!(started.join().unwrap());
    }
}
