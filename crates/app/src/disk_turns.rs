// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Reads of a spinning disk take turns: one scheduler for everything that reads many files of a
//! disk in the background (thumbnails, folder pictures, folder sizes).
//!
//! The thumbnail and folder picture loaders make several pictures at once, which on a solid-state
//! disk is quicker; on a disk that seeks, two reads at once send its head back and forth between
//! the files, so a screenful of photos took as long whatever the number of threads, and each one
//! came later. There the threads still decode side by side but read one file at a time
//! ([`DiskTurns::turn`]), the loaders' queue keeping the visible ones first.
//!
//! Folder size walks ([`DiskTurns::walk`]) go through the same turns: on a disk that seeks, or one
//! that doesn't say (most disks in a USB enclosure), one walk at a time, since two walks there
//! jump between two trees and take longer than one after the other (#937, #1280); and each folder
//! the walk lists takes the disk's turn, handed on fairly to a thumbnail read that waits, so
//! pictures on screen don't wait for a whole walk. On a solid-state disk walks run side by side, as
//! many as the processor runs threads at once. Disks don't wait for each other.
//!
//! A volume is what the media store goes by: the drive root on Windows, the mount point elsewhere
//! (`media::{drive_root, mount_root}`). Whether its disk seeks (`platform::sys::drive_seek_penalty`)
//! is asked on background threads the first time the volume is read, and again after drives come
//! or go ([`DiskTurns::drives_changed`]): another disk may be at the same letter or mount point
//! now. The media store asks when it first sees a volume, so it knows before the first thumbnail
//! is asked for whether photos' EXIF previews should stand in for their thumbnails there
//! (`media::MediaKind::Preview`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{App, Global};
use parking_lot::{Condvar, Mutex};

/// What a volume's disk said about seeking (`None`: it doesn't say), and its turn, if reads there
/// take turns.
type Known = (Option<bool>, Option<Arc<Mutex<()>>>);

/// The turns of reading, one per volume whose disk seeks, and the walks under way.
pub(crate) struct DiskTurns {
    /// Whether the disk of the volume at a root seeks; `None` when it doesn't say.
    seeks: fn(&Path) -> Option<bool>,
    state: Mutex<State>,
    walks: Mutex<Walks>,
    /// Told when a walk ends, and when one that waits may have been stopped.
    walk_done: Condvar,
    /// Walks on solid-state disks at once: as many as the processor runs threads at once.
    side_by_side: usize,
}

#[derive(Default)]
struct State {
    /// Unix: the mount points, as the media store last read them (none before: no turns then).
    #[cfg(not(windows))]
    points: Vec<PathBuf>,
    /// What is known of each volume seen, by root.
    volumes: HashMap<PathBuf, Volume>,
}

struct Volume {
    /// What its disk said: `Some(true)` seeks, `Some(false)` solid state, `None` didn't say.
    seeks: Option<bool>,
    /// Held while one of its files is read, when its disk seeks.
    turn: Option<Arc<Mutex<()>>>,
    /// Asked since drives last came or went.
    current: bool,
}

/// The walks under way.
#[derive(Default)]
struct Walks {
    /// The volumes (by root) where a walk runs that has the volume to itself.
    alone: HashSet<PathBuf>,
    /// Walks on solid-state disks.
    side_by_side: usize,
    /// Walks waiting for their turn (tests look).
    waiting: usize,
}

/// Where a walk runs.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Lane {
    /// On this volume, alone: its disk seeks or doesn't say.
    Alone(PathBuf),
    /// Beside others: a solid-state disk, or a place on no volume known.
    SideBySide,
}

/// A walk's turn ([`DiskTurns::walk`]); the next walk waiting goes when it drops.
pub(crate) struct Walk<'a> {
    turns: &'a DiskTurns,
    lane: Lane,
    /// The disk's turn, held around each folder listed, when the disk seeks.
    reads: Option<Arc<Mutex<()>>>,
}

impl Walk<'_> {
    /// What the walk holds around each folder it lists: the turn the disk's other readers take.
    pub(crate) fn reads(&self) -> Option<&Mutex<()>> {
        self.reads.as_deref()
    }
}

impl Drop for Walk<'_> {
    fn drop(&mut self) {
        let mut walks = self.turns.walks.lock();
        match &self.lane {
            Lane::Alone(root) => {
                walks.alone.remove(root);
            }
            Lane::SideBySide => walks.side_by_side -= 1,
        }
        drop(walks);
        self.turns.walk_done.notify_all();
    }
}

impl DiskTurns {
    /// Turns for the disks `seeks` says seek, given a volume's root.
    pub(crate) fn new(seeks: fn(&Path) -> Option<bool>) -> Self {
        Self {
            seeks,
            state: Mutex::new(State::default()),
            walks: Mutex::default(),
            walk_done: Condvar::new(),
            side_by_side: std::thread::available_parallelism().map_or(1, std::num::NonZero::get),
        }
    }

    /// Unix: the mount points volumes are found by, read again by the media store after the
    /// mount table changed: each volume's disk is asked again at its next read.
    #[cfg(not(windows))]
    pub(crate) fn set_mount_points(&self, points: Vec<PathBuf>) {
        let mut state = self.state.lock();
        state.points = points;
        for volume in state.volumes.values_mut() {
            volume.current = false;
        }
    }

    /// Drives came or went: each volume's disk is asked again at its next read, since the letter
    /// may be another disk's now. A turn held meanwhile stays the one its volume's readers take.
    /// Elsewhere a mount table change does this ([`Self::set_mount_points`]).
    #[cfg(any(windows, test))]
    pub(crate) fn drives_changed(&self) {
        for volume in self.state.lock().volumes.values_mut() {
            volume.current = false;
        }
    }

    /// The root of the volume `path` is on, as the turns go by it. Path work only.
    pub(crate) fn volume_of(&self, path: &Path) -> Option<PathBuf> {
        self.state.lock().root_of(path)
    }

    /// The turn reads of the file at `path` take: its volume's, held around each read, when the
    /// disk seeks; `None` when reads there may run side by side (a solid-state disk, a volume not
    /// known, a disk that doesn't say). Background thread: the first time a volume is seen, and
    /// after drives came or went, the system is asked about its disk.
    pub(crate) fn turn(&self, path: &Path) -> Option<Arc<Mutex<()>>> {
        self.known(path)?.1
    }

    /// Asks the system about the disk of the volume `path` is on now, whatever is known, and
    /// returns its turn as [`Self::turn`] does. Background thread.
    #[cfg(test)]
    pub(crate) fn ask(&self, path: &Path) -> Option<Arc<Mutex<()>>> {
        let root = self.state.lock().root_of(path)?;
        self.ask_root(root).1
    }

    /// What the disk of the volume `path` is on said, and its turn, asking it if that isn't
    /// current. `None` for a path on no volume known.
    fn known(&self, path: &Path) -> Option<Known> {
        let root = {
            let state = self.state.lock();
            let root = state.root_of(path)?;
            match state.volumes.get(&root) {
                Some(volume) if volume.current => {
                    return Some((volume.seeks, volume.turn.clone()));
                }
                _ => root,
            }
        };
        Some(self.ask_root(root))
    }

    fn ask_root(&self, root: PathBuf) -> Known {
        // Not holding the lock: this reads the system (sysfs, or the drive on Windows).
        let seeks = (self.seeks)(&root);
        let mut state = self.state.lock();
        let volume = state.volumes.entry(root).or_insert(Volume {
            seeks,
            turn: None,
            current: true,
        });
        volume.seeks = seeks;
        volume.current = true;
        if seeks != Some(true) {
            volume.turn = None;
        } else if volume.turn.is_none() {
            volume.turn = Some(Arc::default());
        }
        let known = (volume.seeks, volume.turn.clone());
        drop(state);
        known
    }

    /// Whether the disk of the volume `path` is on seeks, as [`Self::turn`] last found out; `None`
    /// before it was asked about there. Never asks the system, so the UI thread may call it.
    pub(crate) fn seeks(&self, path: &Path) -> Option<bool> {
        let state = self.state.lock();
        let root = state.root_of(path)?;
        state.volumes.get(&root).map(|volume| volume.turn.is_some())
    }

    /// Waits for the turn of a walk of the folder `path` (folder sizes): alone on its volume
    /// when the disk seeks or doesn't say, beside the others on a solid-state disk. `None` once
    /// `cancel` is set; whoever sets it calls [`Self::wake_walks`] so a waiting walk sees it.
    /// Background thread: the disk may be asked about first.
    pub(crate) fn walk(&self, path: &Path, cancel: &AtomicBool) -> Option<Walk<'_>> {
        let (seeks, reads) = self.known(path).unwrap_or((Some(false), None));
        let lane = match (seeks, self.volume_of(path)) {
            (Some(false), _) | (_, None) => Lane::SideBySide,
            (_, Some(root)) => Lane::Alone(root),
        };
        let mut walks = self.walks.lock();
        loop {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let free = match &lane {
                Lane::Alone(root) => walks.alone.insert(root.clone()),
                Lane::SideBySide if walks.side_by_side < self.side_by_side => {
                    walks.side_by_side += 1;
                    true
                }
                Lane::SideBySide => false,
            };
            if free {
                break;
            }
            walks.waiting += 1;
            self.walk_done.wait(&mut walks);
            walks.waiting -= 1;
        }
        drop(walks);
        Some(Walk {
            turns: self,
            lane,
            reads,
        })
    }

    /// A walk waiting in [`Self::walk`] may have been stopped: it looks again.
    pub(crate) fn wake_walks(&self) {
        // Taken so a walk that looked at its flag before it was set is waiting by now.
        drop(self.walks.lock());
        self.walk_done.notify_all();
    }

    /// Walks waiting for their turn.
    #[cfg(test)]
    fn waiting(&self) -> usize {
        self.walks.lock().waiting
    }
}

impl State {
    /// The root of the volume `path` is on.
    #[cfg_attr(
        windows,
        expect(clippy::unused_self, reason = "the mount points are kept on unix only")
    )]
    fn root_of(&self, path: &Path) -> Option<PathBuf> {
        #[cfg(windows)]
        {
            crate::media::drive_root(path)
        }
        #[cfg(not(windows))]
        {
            crate::media::mount_root(&self.points, path)
        }
    }
}

/// Whether the disk of the volume at `root` seeks. Tests read side by side: their files are in
/// memory.
fn system_seeks(root: &Path) -> Option<bool> {
    if cfg!(test) {
        Some(false)
    } else {
        crate::platform::sys::drive_seek_penalty(root)
    }
}

struct GlobalTurns(Arc<DiskTurns>);

impl Global for GlobalTurns {}

/// The app's turns, which every reader of the disks goes through.
pub(crate) fn global(cx: &mut App) -> Arc<DiskTurns> {
    if let Some(turns) = cx.try_global::<GlobalTurns>() {
        return Arc::clone(&turns.0);
    }
    let turns = Arc::new(DiskTurns::new(system_seeks));
    cx.set_global(GlobalTurns(Arc::clone(&turns)));
    turns
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// Times [`hdd_only`] was asked.
    static ASKED: AtomicUsize = AtomicUsize::new(0);

    /// Only the spinning disk's volume seeks.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "stands in for the system's answer, which may be unknown"
    )]
    fn hdd_only(root: &Path) -> Option<bool> {
        ASKED.fetch_add(1, Ordering::SeqCst);
        Some(root == Path::new(if cfg!(windows) { r"D:\" } else { "/mnt/hdd" }))
    }

    /// Files of the spinning disk share one turn, asked about once; others have none.
    #[test]
    fn files_of_a_spinning_disk_share_one_turn() {
        let turns = DiskTurns::new(hdd_only);
        #[cfg(not(windows))]
        turns.set_mount_points(vec![PathBuf::from("/"), PathBuf::from("/mnt/hdd")]);
        let (a, b, ssd) = if cfg!(windows) {
            (r"D:\photos\a.jpg", r"D:\other\b.jpg", r"C:\photos\c.jpg")
        } else {
            (
                "/mnt/hdd/photos/a.jpg",
                "/mnt/hdd/other/b.jpg",
                "/home/me/c.jpg",
            )
        };
        let first = turns
            .turn(Path::new(a))
            .expect("a turn on the spinning disk");
        let second = turns.turn(Path::new(b)).expect("the same disk's");
        assert!(Arc::ptr_eq(&first, &second));
        assert!(turns.turn(Path::new(ssd)).is_none());
        assert!(turns.turn(Path::new(ssd)).is_none());
        assert_eq!(
            ASKED.load(Ordering::SeqCst),
            2,
            "each volume asked about once"
        );
        // A path on no volume has none, and nothing is asked.
        assert!(turns.turn(Path::new("relative.jpg")).is_none());
        assert_eq!(ASKED.load(Ordering::SeqCst), 2);

        // Drives came or went: each is asked again at its next read, and a disk that still seeks
        // keeps the turn its readers hold.
        turns.drives_changed();
        let again = turns.turn(Path::new(a)).expect("still a spinning disk");
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(ASKED.load(Ordering::SeqCst), 3, "asked again once");
        assert!(turns.turn(Path::new(b)).is_some());
        assert_eq!(ASKED.load(Ordering::SeqCst), 3);
    }

    /// The disks of a test machine: `D:` spins, `C:` is solid state, `E:` doesn't say.
    fn disks(root: &Path) -> Option<bool> {
        let (hdd, ssd) = if cfg!(windows) {
            (r"D:\", r"C:\")
        } else {
            ("/mnt/hdd", "/")
        };
        if root == Path::new(hdd) {
            Some(true)
        } else if root == Path::new(ssd) {
            Some(false)
        } else {
            None
        }
    }

    fn test_turns() -> Arc<DiskTurns> {
        let turns = DiskTurns::new(disks);
        #[cfg(not(windows))]
        turns.set_mount_points(vec![
            PathBuf::from("/"),
            PathBuf::from("/mnt/hdd"),
            PathBuf::from("/mnt/usb"),
        ]);
        Arc::new(turns)
    }

    /// `(spinning disk, solid-state disk, a disk that doesn't say)`, two folders on each.
    fn places() -> [[&'static Path; 2]; 3] {
        if cfg!(windows) {
            [
                [Path::new(r"D:\a"), Path::new(r"D:\b")],
                [Path::new(r"C:\a"), Path::new(r"C:\b")],
                [Path::new(r"E:\a"), Path::new(r"E:\b")],
            ]
        } else {
            [
                [Path::new("/mnt/hdd/a"), Path::new("/mnt/hdd/b")],
                [Path::new("/home/a"), Path::new("/home/b")],
                [Path::new("/mnt/usb/a"), Path::new("/mnt/usb/b")],
            ]
        }
    }

    /// Spins until `turns` has a walk waiting for its turn.
    fn until_waiting(turns: &DiskTurns, walks: usize) {
        while turns.waiting() < walks {
            std::thread::yield_now();
        }
    }

    /// #937: two walks of one spinning disk run one after the other, and so do two of a disk
    /// that doesn't say; a walk of another disk doesn't wait for them. The one waiting goes when
    /// the first is done.
    #[test]
    fn walks_of_one_spinning_disk_take_turns_and_other_disks_dont_wait() {
        let turns = test_turns();
        let never = AtomicBool::new(false);
        let [hdd, ssd, usb] = places();
        let first = turns.walk(hdd[0], &never).expect("the disk is free");
        assert!(
            first.reads().is_some(),
            "folders are listed in the disk's turn"
        );
        // Other disks: at once, without the spinning disk's turn of reading.
        let beside = turns.walk(ssd[0], &never).expect("another disk");
        assert!(beside.reads().is_none());
        let unknown = turns.walk(usb[0], &never).expect("another disk");
        assert!(
            unknown.reads().is_none(),
            "thumbnails there don't take turns"
        );

        let second_done = Arc::new(AtomicBool::new(false));
        let second = {
            let (turns, done) = (Arc::clone(&turns), Arc::clone(&second_done));
            std::thread::spawn(move || {
                let walk = turns.walk(hdd[1], &AtomicBool::new(false));
                done.store(true, Ordering::SeqCst);
                walk.is_some()
            })
        };
        until_waiting(&turns, 1);
        assert!(!second_done.load(Ordering::SeqCst), "waits for the first");
        // A walk ending elsewhere doesn't let it go.
        drop(beside);
        assert!(!second_done.load(Ordering::SeqCst));
        drop(first);
        assert!(second.join().unwrap(), "goes once the first is done");

        // The disk that doesn't say is walked alone too.
        let held = Arc::clone(&turns);
        let other =
            std::thread::spawn(move || held.walk(usb[1], &AtomicBool::new(false)).is_some());
        until_waiting(&turns, 1);
        drop(unknown);
        assert!(other.join().unwrap());
    }

    /// Walks of a solid-state disk run side by side, as many as the processor runs at once.
    #[test]
    fn walks_of_a_solid_state_disk_run_side_by_side() {
        let turns = test_turns();
        let never = AtomicBool::new(false);
        let [_, ssd, _] = places();
        let held: Vec<Walk<'_>> = (0..turns.side_by_side)
            .map(|_| turns.walk(ssd[0], &never).expect("side by side"))
            .collect();
        assert_eq!(held.len(), turns.side_by_side);
        let more = {
            let turns = Arc::clone(&turns);
            std::thread::spawn(move || turns.walk(ssd[1], &AtomicBool::new(false)).is_some())
        };
        until_waiting(&turns, 1);
        drop(held);
        assert!(more.join().unwrap());
    }

    /// A walk waiting for its turn gives up once it is stopped (its folder was left), without
    /// waiting for the walk ahead of it.
    #[test]
    fn a_waiting_walk_gives_up_once_stopped() {
        let turns = test_turns();
        let [hdd, _, _] = places();
        let first = turns.walk(hdd[0], &AtomicBool::new(false)).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let waiting = {
            let (turns, cancel) = (Arc::clone(&turns), Arc::clone(&cancel));
            std::thread::spawn(move || turns.walk(hdd[1], &cancel).is_some())
        };
        until_waiting(&turns, 1);
        cancel.store(true, Ordering::Relaxed);
        turns.wake_walks();
        assert!(!waiting.join().unwrap(), "gave up");
        assert!(turns.walk(hdd[1], &AtomicBool::new(true)).is_none());
        drop(first);
    }

    /// What a volume's disk is, as far as a turn asked, without asking the system again.
    #[test]
    fn whether_a_disk_seeks_is_known_once_a_turn_asked() {
        let turns = test_turns();
        let (hdd, ssd, hdd_root, ssd_root) = if cfg!(windows) {
            (r"D:\photos\a.jpg", r"C:\photos\c.jpg", r"D:\", r"C:\")
        } else {
            ("/mnt/hdd/photos/a.jpg", "/home/me/c.jpg", "/mnt/hdd", "/")
        };
        assert_eq!(turns.seeks(Path::new(hdd)), None, "not asked yet");
        assert_eq!(turns.seeks(Path::new(ssd)), None);
        // Asked by the volume's root, as the media store does when it first sees it.
        assert!(turns.ask(Path::new(hdd_root)).is_some());
        assert!(turns.ask(Path::new(ssd_root)).is_none());
        assert_eq!(turns.seeks(Path::new(hdd)), Some(true));
        assert_eq!(turns.seeks(Path::new(ssd)), Some(false));
        assert_eq!(turns.seeks(Path::new("relative.jpg")), None);
    }
}
