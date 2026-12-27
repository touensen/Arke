// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Live directory watchers, grouped by volume.
//!
//! A watcher keeps a directory handle open on its drive, and an open handle makes Windows refuse
//! to eject or lock the drive ("This device is currently in use"). The app listens for removal
//! and lock requests (`platform/src/windows/devnotify.rs`) and calls [`release_volume`] before answering, which
//! closes every watcher on that drive and waits until their handles are gone. If the request is
//! cancelled, [`rearm_volume`] opens them again and asks each owner to rescan, since changes made
//! in between were missed. The owners keep their [`WatchGuard`] the whole time and never notice.
//!
//! An open handle also makes Windows refuse to move, rename or delete any folder holding it, even
//! one that shares delete as these do (#1131: a tab still showing `Projects\FolderA\dev` kept
//! `FolderA` from being moved, "in use", 0x80270027). So before Arke moves, renames or deletes
//! items, the file operation [`hold`]s them: every watch on them or inside them is closed the same
//! way, and new ones there wait, until the operation ends. Then each opens again where its folder
//! still is (an operation that failed or was cancelled) and its owner rescans; a folder that went
//! elsewhere is followed by its owner, which watches it at its new place.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Component, Path, Prefix};
use std::sync::{Arc, LazyLock, Weak};

use parking_lot::Mutex;

/// The OS side of one watch. Dropping it stops watching without waiting.
pub trait Armed: Send {
    /// Stops watching and returns once the directory handle is closed (or a short timeout passed).
    fn close(self: Box<Self>);
}

/// Opens the OS side of a watch.
pub type ArmFn = Box<dyn Fn() -> io::Result<Box<dyn Armed>> + Send + Sync>;
/// Told after a watch was reopened: changes may have been missed.
pub type RescanFn = Box<dyn Fn() + Send + Sync>;

struct Slot {
    volume: Option<String>,
    /// The watched folder ([`crate::path::key`]), for [`Registry::hold`].
    key: String,
    arm: ArmFn,
    rescan: RescanFn,
    armed: Mutex<Option<Box<dyn Armed>>>,
}

/// Keeps a watch registered; dropping it stops the watch.
pub struct WatchGuard {
    slot: Arc<Slot>,
}

impl Drop for WatchGuard {
    fn drop(&mut self) {
        // Plain drop: the owner may be the UI thread, which must not wait for the handle.
        drop(self.slot.armed.lock().take());
    }
}

/// Keeps the watches on some folders and inside them closed ([`Registry::hold`]); dropping it
/// opens them again where their folders still are.
#[must_use = "dropping it opens the watches again at once"]
pub struct Hold<'a> {
    registry: &'a Registry,
    /// The folders held ([`crate::path::key`]).
    keys: Vec<String>,
}

impl Drop for Hold<'_> {
    fn drop(&mut self) {
        self.registry.unhold(&self.keys);
    }
}

/// Watches by volume. One per process ([`registry`]); tests make their own.
#[derive(Default)]
pub struct Registry {
    slots: Mutex<Vec<Weak<Slot>>>,
    /// Volumes whose watchers are closed until [`Registry::rearm`] or [`Registry::forget`].
    released: Mutex<HashSet<String>>,
    /// Folders ([`crate::path::key`]) whose watches, and those inside them, are closed while a
    /// [`Hold`] lasts: one entry per folder of each hold, so holds that overlap each keep theirs.
    held: Mutex<Vec<String>>,
}

impl Registry {
    /// Registers a watch on `path` and opens it, unless its volume is released or its folder held
    /// right now (then it opens when the volume is rearmed or the hold ends).
    ///
    /// # Errors
    /// Whatever `arm` returns when opening fails.
    pub fn watch(&self, path: &Path, arm: ArmFn, rescan: RescanFn) -> io::Result<WatchGuard> {
        let volume = volume_key(path);
        let key = crate::path::key(path);
        let closed = volume
            .as_ref()
            .is_some_and(|v| self.released.lock().contains(v))
            || self.is_held(&key);
        let armed = if closed { None } else { Some(arm()?) };
        let slot = Arc::new(Slot {
            volume,
            key,
            arm,
            rescan,
            armed: Mutex::new(armed),
        });
        let mut slots = self.slots.lock();
        slots.retain(|s| s.strong_count() > 0);
        slots.push(Arc::downgrade(&slot));
        drop(slots);
        // A hold that began while this opened didn't see it: closed here instead, and opened with
        // the others when the hold ends.
        if self.is_held(&slot.key) {
            let armed = slot.armed.lock().take();
            if let Some(armed) = armed {
                armed.close();
            }
        }
        Ok(WatchGuard { slot })
    }

    fn on_volume(&self, volume: &str) -> Vec<Arc<Slot>> {
        self.slots
            .lock()
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|s| s.volume.as_deref() == Some(volume))
            .collect()
    }

    /// The watches on any of the folders `keys` ([`crate::path::key`]) or inside one.
    fn inside(&self, keys: &[String]) -> Vec<Arc<Slot>> {
        self.slots
            .lock()
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|s| keys.iter().any(|k| crate::path::key_within(&s.key, k)))
            .collect()
    }

    /// Whether the folder `key` is held right now: it, or a folder holding it, is in a [`Hold`].
    fn is_held(&self, key: &str) -> bool {
        self.held
            .lock()
            .iter()
            .any(|held| crate::path::key_within(key, held))
    }

    /// Whether `slot` has to stay closed: its volume is released or its folder held.
    fn keeps_closed(&self, slot: &Slot) -> bool {
        slot.volume
            .as_ref()
            .is_some_and(|v| self.released.lock().contains(v))
            || self.is_held(&slot.key)
    }

    /// Opens `slot` again and asks its owner to rescan (changes were missed while it was closed),
    /// unless it is open already or has to stay closed. A release or hold that came while it
    /// opened closes it again (it opens with the others when that ends). Returns whether it opened.
    ///
    /// # Errors
    /// Whatever its `arm` returns: the folder is gone, say. Then it stays closed.
    fn reopen(&self, slot: &Slot) -> io::Result<bool> {
        if self.keeps_closed(slot) {
            return Ok(false);
        }
        let mut armed = slot.armed.lock();
        if armed.is_some() {
            return Ok(false);
        }
        *armed = Some((slot.arm)()?);
        drop(armed);
        if self.keeps_closed(slot) {
            let armed = slot.armed.lock().take();
            if let Some(armed) = armed {
                armed.close();
            }
            return Ok(false);
        }
        (slot.rescan)();
        Ok(true)
    }

    /// Closes every watch on any of `paths` or inside one and waits until their handles are
    /// released; new watches there stay closed too. When the returned [`Hold`] drops, each opens
    /// again where its folder still is, and its owner rescans. For a file operation about to move,
    /// rename or delete `paths` (#1131). Costs a look through the watches when none is there.
    /// Background threads: closing waits for the handles (2 s at most each).
    pub fn hold<'a>(&self, paths: impl IntoIterator<Item = &'a Path>) -> Hold<'_> {
        let keys: Vec<String> = paths.into_iter().map(crate::path::key).collect();
        if keys.is_empty() {
            return Hold {
                registry: self,
                keys,
            };
        }
        self.held.lock().extend(keys.iter().cloned());
        let mut closed = 0;
        for slot in self.inside(&keys) {
            let armed = slot.armed.lock().take();
            if let Some(armed) = armed {
                armed.close();
                closed += 1;
            }
        }
        if closed > 0 {
            log::info!(
                "closed {closed} folder watches inside {} items moved, renamed or deleted",
                keys.len()
            );
        }
        Hold {
            registry: self,
            keys,
        }
    }

    /// A [`Hold`] of the folders `keys` ended: the watches inside them that no other hold or
    /// release keeps closed open again where their folders still are.
    fn unhold(&self, keys: &[String]) {
        if keys.is_empty() {
            return;
        }
        // Each of `keys` takes one entry out, as many times as it is there; counted first, so a
        // hold of 20,000 files ends in one pass rather than in a search per file (seconds).
        let mut taking: HashMap<&str, usize> = HashMap::with_capacity(keys.len());
        for key in keys {
            *taking.entry(key.as_str()).or_default() += 1;
        }
        self.held
            .lock()
            .retain(|k| match taking.get_mut(k.as_str()) {
                Some(left) if *left > 0 => {
                    *left -= 1;
                    false
                }
                _ => true,
            });
        for slot in self.inside(keys) {
            // A folder that is gone (moved, deleted) isn't watched there: its owner follows it.
            if let Err(err) = self.reopen(&slot) {
                log::debug!("watch on {} not reopened: {err}", slot.key);
            }
        }
    }

    /// Closes every watch on `volume` (a [`volume_key`]) and waits until their handles are
    /// released. New watches on it stay closed until [`Registry::rearm`]. Returns how many closed.
    pub fn release(&self, volume: &str) -> usize {
        self.released.lock().insert(volume.to_owned());
        let mut closed = 0;
        for slot in self.on_volume(volume) {
            let armed = slot.armed.lock().take();
            if let Some(armed) = armed {
                armed.close();
                closed += 1;
            }
        }
        closed
    }

    /// The removal or lock was cancelled: reopens the watches on `volume` and asks their owners to
    /// rescan. Watches that can't be reopened stay closed, and so do those a [`Hold`] keeps
    /// closed (until it ends). Returns how many reopened.
    pub fn rearm(&self, volume: &str) -> usize {
        if !self.released.lock().remove(volume) {
            return 0;
        }
        let mut opened = 0;
        for slot in self.on_volume(volume) {
            match self.reopen(&slot) {
                Ok(true) => opened += 1,
                Ok(false) => {}
                Err(err) => log::info!("watch on {volume} not reopened: {err}"),
            }
        }
        opened
    }

    /// The volume is gone: its watches stay closed (their owners move elsewhere), and a new drive
    /// that later gets the same letter is watched normally.
    pub fn forget(&self, volume: &str) {
        self.released.lock().remove(volume);
    }

    /// Whether `volume` is released right now.
    pub fn is_released(&self, volume: &str) -> bool {
        self.released.lock().contains(volume)
    }

    /// Open watches on `volume`.
    pub fn open_on(&self, volume: &str) -> usize {
        self.on_volume(volume)
            .iter()
            .filter(|s| s.armed.lock().is_some())
            .count()
    }
}

/// The registry every [`crate::fs::RealFs`] watch goes through.
pub fn registry() -> &'static Registry {
    static REGISTRY: LazyLock<Registry> = LazyLock::new(Registry::default);
    &REGISTRY
}

/// [`Registry::release`] on the process registry, for the drive holding `root`.
pub fn release_volume(root: &Path) -> usize {
    volume_key(root).map_or(0, |v| registry().release(&v))
}

/// [`Registry::rearm`] on the process registry, for the drive holding `root`.
pub fn rearm_volume(root: &Path) -> usize {
    volume_key(root).map_or(0, |v| registry().rearm(&v))
}

/// [`Registry::hold`] on the process registry: before a file operation moves, renames or deletes
/// `paths`.
pub fn hold<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Hold<'static> {
    registry().hold(paths)
}

/// Whether a file operation is moving, renaming or deleting `path`, or a folder holding it, right
/// now (a [`Hold`] on the process registry). What is inside changes on every step of it, so a
/// folder size worked out meanwhile is out of date at once.
pub fn held(path: &Path) -> bool {
    registry().is_held(&crate::path::key(path))
}

/// [`Registry::forget`] on the process registry, for the drive holding `root`.
pub fn forget_volume(root: &Path) {
    if let Some(v) = volume_key(root) {
        registry().forget(&v);
    }
}

/// Which volume a path is on: `E:` for drive letters (any case, `\\?\` too), `\\server\share`
/// (lowercase) for network shares; the archive file's for a place in an archive. `None` for
/// relative paths, servers and phones.
pub fn volume_key(path: &Path) -> Option<String> {
    if crate::archive_path::in_archive(path) {
        return volume_key(crate::archive_path::ArchivePath::from_path(path)?.file());
    }
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return None;
    };
    Some(match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            format!("{}:", char::from(letter).to_ascii_uppercase())
        }
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => format!(
            r"\\{}\{}",
            server.to_string_lossy().to_lowercase(),
            share.to_string_lossy().to_lowercase()
        ),
        Prefix::DeviceNS(name) => name.to_string_lossy().to_uppercase(),
        Prefix::Verbatim(name) => name.to_string_lossy().to_lowercase(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Default)]
    struct Counts {
        opened: AtomicUsize,
        closed: AtomicUsize,
        rescans: AtomicUsize,
        /// The folder is gone: opening fails.
        gone: AtomicBool,
    }

    struct Fake(Arc<Counts>);

    impl Armed for Fake {
        fn close(self: Box<Self>) {
            self.0.closed.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn watch(registry: &Registry, path: &str, counts: &Arc<Counts>) -> WatchGuard {
        let (arm, rescan) = (Arc::clone(counts), Arc::clone(counts));
        registry
            .watch(
                Path::new(path),
                Box::new(move || {
                    if arm.gone.load(Ordering::SeqCst) {
                        return Err(io::ErrorKind::NotFound.into());
                    }
                    arm.opened.fetch_add(1, Ordering::SeqCst);
                    Ok(Box::new(Fake(Arc::clone(&arm))) as Box<dyn Armed>)
                }),
                Box::new(move || {
                    rescan.rescans.fetch_add(1, Ordering::SeqCst);
                }),
            )
            .unwrap()
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn volume_keys_ignore_case_and_verbatim_prefixes() {
        assert_eq!(volume_key(Path::new(r"e:\photos")).as_deref(), Some("E:"));
        assert_eq!(
            volume_key(Path::new(r"\\?\E:\photos")).as_deref(),
            Some("E:")
        );
        assert_eq!(volume_key(Path::new(r"E:\")).as_deref(), Some("E:"));
        assert_eq!(
            volume_key(Path::new(r"\\NAS\Share\docs")).as_deref(),
            Some(r"\\nas\share")
        );
        assert_eq!(volume_key(Path::new(r"relative\path")), None);
        // An archive keeps the drive it is on in use.
        assert_eq!(
            volume_key(Path::new("archive://e:/docs/pack.zip!/a")).as_deref(),
            Some("E:")
        );
        assert_eq!(
            volume_key(Path::new("archive:////NAS/Share/pack.zip!")).as_deref(),
            Some(r"\\nas\share")
        );
        assert_eq!(volume_key(Path::new("archive://pack.zip!")), None);
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn releasing_a_volume_closes_only_its_watches_and_rearming_reopens_them() {
        let registry = Registry::default();
        let usb = Arc::new(Counts::default());
        let system = Arc::new(Counts::default());
        let _a = watch(&registry, r"E:\photos", &usb);
        let _b = watch(&registry, r"e:\music", &usb);
        let _c = watch(&registry, r"C:\Users", &system);
        assert_eq!(usb.opened.load(Ordering::SeqCst), 2);

        assert_eq!(registry.release("E:"), 2);
        assert_eq!(usb.closed.load(Ordering::SeqCst), 2);
        assert_eq!(registry.open_on("E:"), 0);
        assert_eq!(
            system.closed.load(Ordering::SeqCst),
            0,
            "other drives keep theirs"
        );
        assert_eq!(registry.open_on("C:"), 1);

        // Released twice (lock, then removal): nothing left to close.
        assert_eq!(registry.release("E:"), 0);

        assert_eq!(registry.rearm("E:"), 2);
        assert_eq!(usb.opened.load(Ordering::SeqCst), 4);
        assert_eq!(
            usb.rescans.load(Ordering::SeqCst),
            2,
            "missed changes are rescanned"
        );
        assert_eq!(registry.open_on("E:"), 2);
        assert_eq!(registry.rearm("E:"), 0, "already armed");
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn watches_started_while_released_wait_for_rearm() {
        let registry = Registry::default();
        let counts = Arc::new(Counts::default());
        registry.release("F:");
        let _w = watch(&registry, r"F:\new", &counts);
        assert_eq!(counts.opened.load(Ordering::SeqCst), 0);
        registry.rearm("F:");
        assert_eq!(counts.opened.load(Ordering::SeqCst), 1);
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn a_removed_volume_is_not_reopened_and_dropped_watches_are_gone() {
        let registry = Registry::default();
        let counts = Arc::new(Counts::default());
        let kept = watch(&registry, r"G:\a", &counts);
        let dropped = watch(&registry, r"G:\b", &counts);
        drop(dropped);
        assert_eq!(
            registry.release("G:"),
            1,
            "the dropped watch is not tracked"
        );
        registry.forget("G:");
        assert!(!registry.is_released("G:"));
        assert_eq!(
            registry.rearm("G:"),
            0,
            "removal completed: nothing to reopen"
        );
        assert_eq!(registry.open_on("G:"), 0);
        // A new drive with the same letter is watched normally.
        let _fresh = watch(&registry, r"G:\c", &counts);
        assert_eq!(registry.open_on("G:"), 1);
        drop(kept);
    }

    /// #1131: moving `FolderA` closes the watches on it and inside it (`FolderA\dev`, in any case)
    /// for the move, not those beside or above it (`FolderAB` only starts with its name). One
    /// started meanwhile waits. When the hold ends, each opens again and its owner rescans.
    #[cfg(windows)]
    #[test]
    fn holding_a_folder_closes_the_watches_inside_it_until_it_ends() {
        let registry = Registry::default();
        let inside = Arc::new(Counts::default());
        let others = Arc::new(Counts::default());
        let _folder = watch(&registry, r"C:\Projects\FolderA", &inside);
        let _dev = watch(&registry, r"c:\projects\foldera\DEV", &inside);
        let _parent = watch(&registry, r"C:\Projects", &others);
        let _beside = watch(&registry, r"C:\Projects\FolderAB", &others);

        let hold = registry.hold([Path::new(r"C:\Projects\FolderA\")]);
        assert_eq!(inside.closed.load(Ordering::SeqCst), 2);
        assert_eq!(others.closed.load(Ordering::SeqCst), 0);
        assert_eq!(registry.open_on("C:"), 2);
        let _new = watch(&registry, r"C:\Projects\FolderA\new", &inside);
        assert_eq!(
            inside.opened.load(Ordering::SeqCst),
            2,
            "waits for the hold"
        );

        drop(hold);
        assert_eq!(registry.open_on("C:"), 5);
        assert_eq!(inside.opened.load(Ordering::SeqCst), 5);
        assert_eq!(inside.rescans.load(Ordering::SeqCst), 3);
        assert_eq!(others.rescans.load(Ordering::SeqCst), 0, "never closed");

        // Nothing watched inside: nothing to close or open.
        drop(registry.hold([Path::new(r"C:\Elsewhere")]));
        assert_eq!(registry.open_on("C:"), 5);
        assert_eq!(inside.rescans.load(Ordering::SeqCst), 3);
    }

    /// A folder an operation holds, and what is inside it, is held until the hold ends; one that
    /// only starts with its name, or holds it, isn't.
    #[cfg(windows)]
    #[test]
    fn what_an_operation_holds_is_held_until_it_ends() {
        let hold = super::hold([Path::new(r"C:\Projects\FolderA")]);
        assert!(held(Path::new(r"c:\projects\foldera")));
        assert!(held(Path::new(r"C:\Projects\FolderA\dev\x")));
        assert!(!held(Path::new(r"C:\Projects\FolderAB")));
        assert!(!held(Path::new(r"C:\Projects")));
        drop(hold);
        assert!(!held(Path::new(r"C:\Projects\FolderA")));
    }

    /// An operation on 20,000 files holds each of them: its hold ends at once, and takes out only
    /// its own entries, so another hold of one of the same files lasts. Ending one once searched
    /// the list for each file, seconds at the end of such an operation.
    #[cfg(windows)]
    #[test]
    fn a_hold_of_20000_files_ends_at_once_and_leaves_the_others() {
        let registry = Registry::default();
        let files: Vec<PathBuf> = (0..20_000)
            .map(|i| PathBuf::from(format!(r"C:\w\note {i:05}.txt")))
            .collect();
        let other = registry.hold([files[7].as_path()]);
        let hold = registry.hold(files.iter().map(PathBuf::as_path));
        let started = std::time::Instant::now();
        drop(hold);
        let took = started.elapsed();
        assert!(
            registry.is_held(&crate::path::key(&files[7])),
            "the other hold lasts"
        );
        assert!(!registry.is_held(&crate::path::key(&files[8])));
        assert_eq!(registry.held.lock().len(), 1);
        drop(other);
        assert!(registry.held.lock().is_empty());
        assert!(took < std::time::Duration::from_secs(1), "took {took:?}");
    }

    /// A watch whose folder went away with the operation stays closed: its owner follows the
    /// folder. Holds that overlap (an operation run in parts) each keep theirs closed.
    #[cfg(windows)]
    #[test]
    fn a_moved_folder_is_not_watched_again_and_overlapping_holds_wait_for_each_other() {
        let registry = Registry::default();
        let counts = Arc::new(Counts::default());
        let _dev = watch(&registry, r"C:\Projects\FolderA\dev", &counts);
        let outer = registry.hold([Path::new(r"C:\Projects\FolderA")]);
        let inner = registry.hold([Path::new(r"C:\Projects\FolderA\dev")]);
        drop(inner);
        assert_eq!(registry.open_on("C:"), 0, "the outer hold still lasts");
        counts.gone.store(true, Ordering::SeqCst);
        drop(outer);
        assert_eq!(registry.open_on("C:"), 0);
        assert_eq!(counts.rescans.load(Ordering::SeqCst), 0);
        assert_eq!(counts.opened.load(Ordering::SeqCst), 1);
    }

    /// A drive lock cancelled during an operation reopens the drive's watches, but not those the
    /// operation holds: they open when it ends. A hold ending while the drive is released leaves
    /// them to the drive's rearm.
    #[cfg(windows)]
    #[test]
    fn a_hold_and_a_volume_release_each_keep_their_watches_closed() {
        let registry = Registry::default();
        let inside = Arc::new(Counts::default());
        let other = Arc::new(Counts::default());
        let _a = watch(&registry, r"E:\a\b", &inside);
        let _c = watch(&registry, r"E:\c", &other);
        registry.release("E:");
        let move_of_a = registry.hold([Path::new(r"E:\a")]);
        assert_eq!(registry.rearm("E:"), 1);
        assert_eq!(registry.open_on("E:"), 1);
        drop(move_of_a);
        assert_eq!(registry.open_on("E:"), 2);
        assert_eq!(inside.rescans.load(Ordering::SeqCst), 1);

        registry.release("E:");
        drop(registry.hold([Path::new(r"E:\a")]));
        assert_eq!(registry.open_on("E:"), 0, "the drive is still released");
        assert_eq!(registry.rearm("E:"), 2);
    }
}
