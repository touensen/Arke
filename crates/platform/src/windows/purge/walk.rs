// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Empties and removes a folder with everything in it, on several threads.
//!
//! On a drive without a seek penalty whole folders are emptied side by side: a `node_modules` has
//! thousands of folders with a few files each, so threads within one folder never had anything to
//! share (#1032). Elsewhere (hard disks, network folders) folders go one after another, and only
//! the files of a big one are shared, so the disk isn't sent back and forth.
//!
//! Every folder is a [`Node`] that counts what is left in it; whoever removes the last of it
//! removes the folder and goes on with its parent. Nothing recurses, so a folder nested thousands
//! of levels deep (which `\\?\` paths allow) can't overflow a thread's stack.
//!
//! How many threads remove at once follows how long a removal takes ([`pace`]). The walk starts
//! with one and adds more only while a removal takes at most twice as long as with one alone.
//! Where removals don't slow down (a fast SSD) every thread works, as before; where they do, the
//! file system (or antivirus, which looks at every file deleted) is only queuing them up: more
//! threads then delete little faster, but the queue makes every other program wait on the same
//! drive, which stalled a whole PC while a `node_modules` was deleted (#1032).
//!
//! Every thread of a walk runs in Windows' background mode ([`Background`]): its disk reads and
//! writes, and its CPU time, come after the other programs', so they stay responsive while a big
//! folder goes (#1032). With nothing else using the drive this costs nothing.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

use super::{
    Child, Kind, PARALLEL_MIN, Patience, account, list_dir, remove_child, remove_writable, workers,
};
use crate::types::OpProgress;

/// How many files a thread takes of a big folder at a time.
const CHUNK: usize = 16;

/// Removals timed together before the number of threads at work is looked at again.
const WINDOW: u32 = 32;
/// One more thread may work while a removal takes at most this many times as long as with one
/// thread at work (twice: half of its time is spent queuing behind the others)...
const GROW_BELOW: u32 = 2;
/// ...and one fewer while it takes more than this many times as long. Neither is measured on the
/// PC of #1032; they are where queuing starts to dominate, by reasoning alone.
const SHRINK_ABOVE: u32 = 3;

/// A folder being emptied.
struct Node {
    path: PathBuf,
    readonly: bool,
    /// Its place in [`Queue::nodes`]; `None` for the folder the walk is for.
    parent: Option<usize>,
    /// Subfolders and shares of files not dealt with yet.
    left: usize,
    /// Something in it couldn't be removed, which is reported already: the folder itself isn't.
    failed: bool,
}

/// What a thread does next.
enum Task {
    /// Lists this folder and removes what is in it.
    Folder(usize),
    /// Removes these files and links of a big folder.
    Files(usize, Vec<Child>),
}

#[derive(Default)]
struct Queue {
    nodes: Vec<Node>,
    folders: Vec<usize>,
    files: Vec<(usize, Vec<Child>)>,
    /// Threads busy with a task, which may add more.
    active: usize,
    /// Threads that may be busy at once ([`pace`]).
    allowed: usize,
    failed: Vec<(PathBuf, io::Error)>,
    cancelled: bool,
}

/// How many threads may work, kept over the folders of one operation, so each one after the first
/// starts where the last left off ([`pace`]).
#[derive(Default)]
pub(super) struct Pace(Mutex<Timing>);

/// The removals of the window going on, and what earlier ones found ([`pace`]).
#[derive(Default)]
struct Timing {
    /// Mean time of a removal with one thread at work: the shortest window seen so.
    alone: Option<Duration>,
    /// Removals timed in this window, and their total time.
    count: u32,
    total: Duration,
    /// A window was slower than [`SHRINK_ABOVE`] allows: threads now come one at a time, no
    /// longer doubling.
    settled: bool,
    /// Threads that may work, as the last window found; 0 before the first.
    allowed: usize,
}

struct Walk<'a> {
    queue: Mutex<Queue>,
    /// Signalled when there is more to do, or nothing left.
    changed: Condvar,
    progress: &'a OpProgress,
    patience: &'a Patience,
    /// Every thread takes folders, not only the calling one.
    across: bool,
    pace: &'a Pace,
    /// Threads in all.
    most: usize,
}

/// Which thread asks for work.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Who {
    /// The calling thread before there is enough to share: stops when there is.
    Alone,
    Caller,
    Helper,
}

/// Removes the folder `path` (not a link) and everything in it. What couldn't be removed goes to
/// `failed`, by path. Returns true if cancelled. `across`: folders side by side. `pace` carries
/// how many threads may work from one folder of the operation to the next.
pub(super) fn remove_folder(
    path: &Path,
    readonly: bool,
    across: bool,
    progress: &OpProgress,
    patience: &Patience,
    pace: &Pace,
    failed: &mut Vec<(PathBuf, io::Error)>,
) -> bool {
    let allowed = pace.0.lock().allowed.max(1);
    let walk = Walk {
        queue: Mutex::new(Queue {
            nodes: vec![Node {
                path: path.to_path_buf(),
                readonly,
                parent: None,
                left: 0,
                failed: false,
            }],
            folders: vec![0],
            allowed,
            ..Queue::default()
        }),
        changed: Condvar::new(),
        progress,
        patience,
        across,
        pace,
        most: workers(),
    };
    let caller = Background::begin();
    if walk.work(Who::Alone) {
        std::thread::scope(|scope| {
            for _ in 1..walk.most {
                scope.spawn(|| {
                    let _helper = Background::begin();
                    walk.work(Who::Helper)
                });
            }
            walk.work(Who::Caller);
        });
    }
    drop(caller);
    let mut queue = walk.queue.into_inner();
    queue.failed.sort_by(|a, b| a.0.cmp(&b.0));
    failed.append(&mut queue.failed);
    queue.cancelled
}

impl Walk<'_> {
    /// Does what there is to do until nothing is left, or cancelled. True when `who` is alone and
    /// there is now enough to share.
    fn work(&self, who: Who) -> bool {
        let mut seen = 0;
        while let Some(task) = self.next(who) {
            seen += match task {
                Task::Folder(node) => self.empty(node),
                Task::Files(node, files) => {
                    let failed = self.remove(&files);
                    self.done(node, failed);
                    files.len()
                }
            };
            let mut queue = self.queue.lock();
            queue.active -= 1;
            let share = !queue.files.is_empty() || (self.across && queue.folders.len() > 1);
            drop(queue);
            self.changed.notify_all();
            if who == Who::Alone && seen >= PARALLEL_MIN && share {
                return true;
            }
        }
        false
    }

    /// The next task, waiting for the other threads' while they may add one; `None` at the end.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the lock is held from looking to taking, and the wait releases it"
    )]
    fn next(&self, who: Who) -> Option<Task> {
        let mut queue = self.queue.lock();
        loop {
            if queue.cancelled {
                return None;
            }
            let task = if queue.active >= queue.allowed {
                None
            } else if let Some((node, files)) = queue.files.pop() {
                Some(Task::Files(node, files))
            } else if self.across || who != Who::Helper {
                queue.folders.pop().map(Task::Folder)
            } else {
                None
            };
            if task.is_some() {
                queue.active += 1;
                return task;
            }
            if queue.active == 0 && queue.folders.is_empty() {
                return None;
            }
            self.changed.wait(&mut queue);
        }
    }

    /// Whether the operation was cancelled; the walk then ends. A paused one waits here first, so
    /// nothing more is listed or removed until it is resumed.
    fn cancelled(&self) -> bool {
        self.progress.wait_if_paused();
        let cancelled = self.progress.cancel.load(Ordering::Relaxed);
        if cancelled {
            self.queue.lock().cancelled = true;
        }
        cancelled
    }

    fn report(&self, path: PathBuf, error: io::Error) {
        self.queue.lock().failed.push((path, error));
    }

    /// Lists folder `node`, removes its files (or leaves them to share, when there are many) and
    /// adds its subfolders. Returns how many items it held.
    fn empty(&self, node: usize) -> usize {
        if self.cancelled() {
            return 0;
        }
        let path = self.queue.lock().nodes[node].path.clone();
        // Listed in full and closed before going deeper.
        let children = match list_dir(&path) {
            Ok(children) => children,
            Err(e) => {
                let gone = e.kind() == io::ErrorKind::NotFound;
                if !gone {
                    self.report(path, e);
                }
                self.leave(node, !gone);
                return 0;
            }
        };
        let count = children.len();
        // Each child is one more item to remove: the total grows as folders are listed, so the
        // progress moves all the way through a big item.
        self.progress.grow_work_total(count as u64, false);
        let (folders, files): (Vec<Child>, Vec<Child>) =
            children.into_iter().partition(|c| c.kind == Kind::Dir);
        let mut failed = false;
        let mut shares = Vec::new();
        if files.len() < PARALLEL_MIN {
            failed = self.remove(&files);
        } else {
            shares = in_shares(node, files);
        }
        let mut queue = self.queue.lock();
        // One for this listing, so nobody finishes the folder before `done` below.
        queue.nodes[node].left = folders.len() + shares.len() + 1;
        for child in folders.into_iter().rev() {
            let at = queue.nodes.len();
            queue.nodes.push(Node {
                path: child.path,
                readonly: child.readonly,
                parent: Some(node),
                left: 0,
                failed: false,
            });
            queue.folders.push(at);
        }
        queue.files.append(&mut shares);
        drop(queue);
        self.changed.notify_all();
        self.done(node, failed);
        count
    }

    /// Removes files and links; cancel is checked before each. True when one couldn't be.
    fn remove(&self, files: &[Child]) -> bool {
        let mut failed = false;
        for child in files {
            if self.cancelled() {
                break;
            }
            let started = Instant::now();
            let result = remove_child(child, self.patience);
            if result.is_ok() {
                self.paced(started.elapsed());
            }
            if let Some(e) = account(result, self.progress) {
                self.report(child.path.clone(), e);
                failed = true;
            }
        }
        failed
    }

    /// One of what was left in folder `node` is dealt with (`failed`: not all of it could be
    /// removed); the last of it removes the folder, then its parent if that was its last, and so
    /// on.
    fn done(&self, mut node: usize, mut failed: bool) {
        loop {
            let mut queue = self.queue.lock();
            if queue.cancelled {
                return;
            }
            let at = &mut queue.nodes[node];
            at.left -= 1;
            at.failed |= failed;
            if at.left > 0 {
                return;
            }
            failed = at.failed;
            let (path, readonly, parent) = (std::mem::take(&mut at.path), at.readonly, at.parent);
            drop(queue);
            let remove = || remove_writable(&path, readonly, |p| fs::remove_dir(p));
            // A folder that stays for a child already reported isn't tried again, which would only
            // spend the waiting budget, and isn't reported itself.
            let started = Instant::now();
            let result = if failed {
                remove()
            } else {
                self.patience.run(remove)
            };
            if result.is_ok() {
                self.paced(started.elapsed());
            }
            if (!failed || result.is_ok())
                && let Some(e) = account(result, self.progress)
            {
                self.report(path, e);
                failed = true;
            }
            let Some(up) = parent else { return };
            node = up;
        }
    }

    /// Folder `node` couldn't be listed (`failed`) or is gone: it is left as it is.
    fn leave(&self, node: usize, failed: bool) {
        let parent = self.queue.lock().nodes[node].parent;
        if let Some(parent) = parent {
            self.done(parent, failed);
        }
    }

    /// A removal took `took`; after each [`WINDOW`] of them, how many threads may work is looked
    /// at again ([`pace`]). Timing costs next to nothing beside a removal.
    fn paced(&self, took: Duration) {
        let mut timing = self.pace.0.lock();
        timing.count += 1;
        timing.total = timing.total.saturating_add(took);
        if timing.count < WINDOW {
            return;
        }
        let mean = timing.total / timing.count;
        timing.count = 0;
        timing.total = Duration::ZERO;
        let mut queue = self.queue.lock();
        let allowed = pace(&mut timing, queue.allowed, self.most, mean);
        timing.allowed = allowed;
        drop(timing);
        let more = allowed > queue.allowed;
        queue.allowed = allowed;
        drop(queue);
        if more {
            self.changed.notify_all();
        }
    }
}

/// How many threads may work after a window of removals that took `mean` each with `allowed`
/// threads at work (`most` at most), `timing` holding what the windows before found. The walk
/// starts with one thread, which gives the time of a removal alone. Then the count doubles after
/// each window whose removals took at most [`GROW_BELOW`] times that, until one takes more than
/// [`SHRINK_ABOVE`] times; from then on it goes up or down one at a time.
fn pace(timing: &mut Timing, allowed: usize, most: usize, mean: Duration) -> usize {
    if allowed <= 1 {
        timing.alone = Some(timing.alone.map_or(mean, |alone| alone.min(mean)));
    }
    let Some(alone) = timing.alone else {
        return allowed;
    };
    if mean > alone.saturating_mul(SHRINK_ABOVE) {
        timing.settled = true;
        allowed.saturating_sub(1).max(1)
    } else if mean <= alone.saturating_mul(GROW_BELOW) {
        let more = if timing.settled {
            allowed + 1
        } else {
            allowed * 2
        };
        more.min(most)
    } else {
        allowed
    }
}

/// The calling thread in Windows' background mode until dropped: lowest I/O priority, low memory
/// priority and a low scheduling priority, so a big delete gives way to the other programs. A
/// thread already in that mode is left as it is. Not `Send`: the mode is the thread's own.
struct Background(bool, std::marker::PhantomData<*const ()>);

impl Background {
    fn begin() -> Self {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
        };
        // SAFETY: a pseudo handle for this thread, valid while it runs; nothing to close.
        let this = unsafe { GetCurrentThread() };
        // SAFETY: `this` is the calling thread's pseudo handle.
        let began = unsafe { SetThreadPriority(this, THREAD_MODE_BACKGROUND_BEGIN) }.is_ok();
        Self(began, std::marker::PhantomData)
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_END,
        };
        if self.0 {
            // SAFETY: as in `begin`, on the same thread: the guard isn't sent elsewhere.
            let this = unsafe { GetCurrentThread() };
            // SAFETY: `this` is the calling thread's pseudo handle.
            let _ = unsafe { SetThreadPriority(this, THREAD_MODE_BACKGROUND_END) };
        }
    }
}

/// The files of folder `node` in shares of [`CHUNK`] for the threads, last share first (they are
/// taken from the end, so the first files go first). Each share is a list of its own size: the
/// items are moved out one by one. Splitting the list off from its end instead (`split_off`) left
/// every share holding the whole list's room, so a folder with 360,000 files asked for some 70 GB
/// and Arke ran out of memory (#1242).
fn in_shares<T>(node: usize, files: Vec<T>) -> Vec<(usize, Vec<T>)> {
    let mut files = files.into_iter();
    let mut shares = Vec::with_capacity(files.len().div_ceil(CHUNK));
    loop {
        let share: Vec<T> = files.by_ref().take(CHUNK).collect();
        if share.is_empty() {
            break;
        }
        shares.push((node, share));
    }
    shares.reverse();
    shares
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #1242: a big folder's shares each hold their own files and no more room than a share
    /// needs, in order, the first files taken first (from the end).
    #[test]
    fn a_big_folders_shares_hold_only_their_own_files() {
        let files: Vec<usize> = (0..CHUNK * 1000 + 5).collect();
        let shares = in_shares(7, files);
        assert_eq!(shares.len(), 1001);
        assert!(shares.iter().all(|(node, _)| *node == 7));
        assert!(
            shares.iter().all(|(_, share)| share.capacity() <= CHUNK),
            "no share keeps the room of the files after it"
        );
        let in_order: Vec<usize> = shares
            .iter()
            .rev()
            .flat_map(|(_, share)| share.iter().copied())
            .collect();
        assert_eq!(in_order, (0..CHUNK * 1000 + 5).collect::<Vec<_>>());
        assert_eq!(
            shares.last().unwrap().1[0],
            0,
            "taken from the end: the first files first"
        );
        assert!(in_shares::<usize>(0, Vec::new()).is_empty());
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// #1032: a walk's thread goes into background mode and comes out of it after; a thread
    /// already there is left there by an inner one.
    #[test]
    fn a_thread_is_in_background_mode_only_while_it_removes() {
        std::thread::spawn(|| {
            let outer = Background::begin();
            assert!(outer.0, "in background mode");
            let inner = Background::begin();
            assert!(!inner.0, "already there");
            drop(inner);
            drop(outer);
            let again = Background::begin();
            assert!(again.0, "out of it once dropped, so it can go in again");
        })
        .join()
        .unwrap();
    }

    /// #1032: threads are added while removals take as long as with one thread, and taken away
    /// while they only queue up.
    #[test]
    fn threads_are_added_only_while_removals_dont_slow_down() {
        let mut timing = Timing::default();
        assert_eq!(pace(&mut timing, 1, 8, ms(1)), 2, "1 ms alone");
        assert_eq!(pace(&mut timing, 2, 8, ms(1)), 4);
        assert_eq!(pace(&mut timing, 4, 8, ms(2)), 8);
        assert_eq!(
            pace(&mut timing, 8, 8, ms(1)),
            8,
            "a drive that keeps up: all of them"
        );
        assert_eq!(pace(&mut timing, 8, 8, ms(6)), 7, "only queuing");
        assert_eq!(pace(&mut timing, 7, 8, ms(4)), 6);
        assert_eq!(pace(&mut timing, 6, 8, ms(3)), 6, "in between: kept");
        assert_eq!(pace(&mut timing, 6, 8, ms(2)), 7, "one at a time now");
        assert_eq!(pace(&mut timing, 1, 8, ms(9)), 1, "never fewer than one");
    }

    /// A slow first window (a cold disk) doesn't make every later one look fast: a faster window
    /// on one thread takes its place.
    #[test]
    fn the_time_alone_is_the_fastest_seen_alone() {
        let mut timing = Timing::default();
        assert_eq!(pace(&mut timing, 1, 8, ms(10)), 2);
        assert_eq!(timing.alone, Some(ms(10)));
        timing.settled = true;
        assert_eq!(pace(&mut timing, 1, 8, ms(2)), 2);
        assert_eq!(timing.alone, Some(ms(2)));
        assert_eq!(pace(&mut timing, 2, 8, ms(9)), 1, "measured against 2 ms");
    }
}
