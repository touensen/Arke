// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The service itself: the disks it follows, each with its journal and the thread reading its
//! fanotify group, and what keeps that right as disks come and go and the service stops and
//! starts.
//!
//! - A disk is followed from the first time Arke asks for its position, and from then on at every
//!   start while it is mounted (`volumes` in the state folder lists them).
//! - A disk that goes away (unmounted) is no longer followed and its journal is dropped: what
//!   happens to it elsewhere is in no journal, so it gets a new one when it's back.
//! - Positions are asked for on a thread that keeps root's rights ([`Service::cursor`]): the
//!   connections' threads have taken on their users' identity ([`super::privacy`]), and starting
//!   to follow a disk needs root's.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::io::{self, Read as _, Seek as _};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use arke_core::journal::{Change, Cursor};
use parking_lot::{Condvar, Mutex, RwLock};

use super::changelog::Changelog;
use super::fan::{self, Fan, Resolver};
use super::mounts::{self, Mount, Mounts};

/// How long the reader gathers changes before adding them to the journal: one write of many
/// files becomes one batch for Arke.
const GATHER: Duration = Duration::from_millis(200);
/// The most changes gathered before they're added anyway.
const GATHER_MAX: usize = 8192;
/// How long a request for a disk's position may take (marking it, mounting a btrfs top level).
const CURSOR_TIMEOUT: Duration = Duration::from_secs(10);

/// Where the service keeps what, and where it listens.
#[derive(Clone, Debug)]
pub(crate) struct Config {
    /// Journals, the disks followed, the users answered, the running version.
    pub(crate) state: PathBuf,
    /// The socket, and the service's own mounts under `top`.
    pub(crate) runtime: PathBuf,
}

impl Config {
    /// The installed service's (systemd's `StateDirectory` and `RuntimeDirectory`).
    pub(crate) fn installed() -> Self {
        Self {
            state: PathBuf::from(super::STATE_DIR),
            runtime: PathBuf::from(super::RUNTIME_DIR),
        }
    }

    pub(crate) fn socket(&self) -> PathBuf {
        self.runtime.join("socket")
    }

    /// The service's own mounts of btrfs top levels.
    pub(crate) fn top(&self) -> PathBuf {
        self.runtime.join("top")
    }

    fn journals(&self) -> PathBuf {
        self.state.join("journals")
    }

    fn volumes(&self) -> PathBuf {
        self.state.join("volumes")
    }

    pub(crate) fn users(&self) -> PathBuf {
        self.state.join("users")
    }
}

/// One followed file system.
pub(crate) struct Volume {
    /// Its name across boots ([`mounts::volume_key`]).
    key: String,
    pub(crate) log: Mutex<Changelog>,
    /// Told when changes are added or the journal starts anew.
    pub(crate) changed: Condvar,
    /// The mount the service reads folder handles through.
    marked: Mount,
    /// The service's own mount of a btrfs top level, unmounted when the disk is no longer
    /// followed.
    top: Option<PathBuf>,
    stop: AtomicBool,
    reader: Mutex<Option<JoinHandle<()>>>,
}

impl Volume {
    /// Whether `mount` shows this file system.
    pub(crate) fn holds(&self, mount: &Mount) -> bool {
        self.marked.same_fs(mount)
    }

    /// Starts the journal anew and tells its followers they lost their place.
    fn reset(&self) {
        self.log.lock().reset();
        self.changed.notify_all();
    }
}

type CursorAsk = (PathBuf, flume::Sender<Option<Cursor>>);

pub(crate) struct Service {
    pub(crate) config: Config,
    mounts: RwLock<Arc<Mounts>>,
    volumes: Mutex<HashMap<String, Arc<Volume>>>,
    asks: flume::Sender<CursorAsk>,
    next_top: AtomicUsize,
}

impl Service {
    /// The service, with the thread that answers position requests as root.
    pub(crate) fn start(config: Config) -> io::Result<Arc<Self>> {
        std::fs::create_dir_all(config.journals())?;
        std::fs::create_dir_all(config.top())?;
        let (asks, asked) = flume::unbounded::<CursorAsk>();
        let service = Arc::new(Self {
            config,
            mounts: RwLock::new(Arc::new(Mounts::read()?)),
            volumes: Mutex::new(HashMap::new()),
            asks,
            next_top: AtomicUsize::new(0),
        });
        service.restore();
        let answering = Arc::clone(&service);
        std::thread::Builder::new()
            .name("cursor".into())
            .spawn(move || {
                for (root, reply) in asked {
                    let _ = reply.send(answering.cursor_as_root(&root));
                }
            })?;
        let watching = Arc::clone(&service);
        std::thread::Builder::new()
            .name("mounts".into())
            .spawn(move || watching.watch_mounts())?;
        Ok(service)
    }

    /// The mounts as last read.
    pub(crate) fn mounts(&self) -> Arc<Mounts> {
        Arc::clone(&self.mounts.read())
    }

    fn reread_mounts(&self) -> Arc<Mounts> {
        match Mounts::read() {
            Ok(mounts) => {
                let mounts = Arc::new(mounts);
                *self.mounts.write() = Arc::clone(&mounts);
                mounts
            }
            Err(err) => {
                log::warn!("can't read the mounts: {err}");
                self.mounts()
            }
        }
    }

    /// Whether the user `uid` is answered: root, and those who installed the service or were
    /// added.
    pub(crate) fn allows(&self, uid: u32) -> bool {
        uid == 0
            || std::fs::read_to_string(self.config.users())
                .is_ok_and(|users| users.lines().any(|line| line.trim() == uid.to_string()))
    }

    /// The disk `root` is on, if it's followed.
    pub(crate) fn volume_of(&self, root: &Path) -> Option<Arc<Volume>> {
        let mounts = self.mounts();
        let mount = mounts.of(root)?;
        self.volumes
            .lock()
            .values()
            .find(|v| v.holds(mount))
            .cloned()
    }

    /// The position after the last change on the disk `root` is on, following it from now if it
    /// wasn't; `None` for what the service can't follow. Asked on the thread that keeps root's
    /// rights.
    pub(crate) fn cursor(&self, root: &Path) -> Option<Cursor> {
        let (reply, answer) = flume::bounded(1);
        self.asks.send((root.to_path_buf(), reply)).ok()?;
        answer.recv_timeout(CURSOR_TIMEOUT).ok().flatten()
    }

    fn cursor_as_root(self: &Arc<Self>, root: &Path) -> Option<Cursor> {
        if let Some(volume) = self.volume_of(root) {
            return Some(volume.log.lock().cursor());
        }
        let mounts = self.reread_mounts();
        let mount = mounts.of(root)?.clone();
        if !mount.followable() {
            log::info!("{} ({}): not followed", root.display(), mount.fs_type);
            return None;
        }
        // Changes made before now are in no journal: a new one.
        match self.follow(&mount, Changelog::new()) {
            Ok(volume) => {
                self.save_list();
                Some(volume.log.lock().cursor())
            }
            Err(err) => {
                log::warn!("can't follow {} ({}): {err}", root.display(), mount.fs_type);
                None
            }
        }
    }

    /// Follows the file system `mount` shows, adding to `log`.
    fn follow(self: &Arc<Self>, mount: &Mount, log: Changelog) -> io::Result<Arc<Volume>> {
        let key = mounts::volume_key(mount);
        let fan = Fan::new()?;
        let mounts = self.mounts();
        let ours = self.config.top();
        // Folder handles are opened through a mount of the whole file system where there is one.
        let whole = mounts
            .0
            .iter()
            .find(|m| m.same_fs(mount) && m.root == Path::new("/") && !m.point.starts_with(&ours))
            .cloned();
        let (marked, top) = match &whole {
            Some(whole) => {
                fan.mark_file_system(&whole.point)?;
                (whole.clone(), None)
            }
            None if mount.fs_type == "btrfs" => self.mount_top(mount, &fan)?,
            None => {
                // A bind mount of a folder: what's outside it can't be opened through it, and
                // isn't where Arke looks anyway.
                fan.mark_file_system(&mount.point)?;
                (mount.clone(), None)
            }
        };
        let resolver = Resolver::new(&marked.point)?;
        log::info!(
            "following {} ({key}) through {}, journal {:x}",
            mount.point.display(),
            marked.point.display(),
            log.id
        );
        let volume = Arc::new(Volume {
            key: key.clone(),
            log: Mutex::new(log),
            changed: Condvar::new(),
            marked,
            top,
            stop: AtomicBool::new(false),
            reader: Mutex::new(None),
        });
        let reader = {
            let service = Arc::clone(self);
            let volume = Arc::clone(&volume);
            std::thread::Builder::new()
                .name(format!("fanotify {key}"))
                .spawn(move || service.read(&volume, &fan, resolver))?
        };
        *volume.reader.lock() = Some(reader);
        self.volumes.lock().insert(key, Arc::clone(&volume));
        Ok(volume)
    }

    /// Mounts the btrfs file system's top level (read only, in the service's own mount
    /// namespace) and marks it: fanotify refuses a subvolume, and the top level holds them all.
    fn mount_top(&self, mount: &Mount, fan: &Fan) -> io::Result<(Mount, Option<PathBuf>)> {
        let dir = self
            .config
            .top()
            .join(self.next_top.fetch_add(1, Ordering::Relaxed).to_string());
        std::fs::create_dir_all(&dir)?;
        let source = CString::new(mount.source.as_bytes())?;
        let target = CString::new(dir.as_os_str().as_bytes())?;
        // SAFETY: every string is NUL-terminated and lives across the call.
        let mounted = unsafe {
            libc::mount(
                source.as_ptr(),
                target.as_ptr(),
                c"btrfs".as_ptr(),
                libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
                c"subvolid=5".as_ptr().cast(),
            )
        };
        if mounted < 0 {
            let err = io::Error::last_os_error();
            let _ = std::fs::remove_dir(&dir);
            return Err(err);
        }
        let marked = fan.mark_file_system(&dir).and_then(|()| {
            self.reread_mounts()
                .of(&dir)
                .filter(|m| m.point == dir)
                .cloned()
                .ok_or_else(|| io::Error::other("the top level's mount isn't listed"))
        });
        match marked {
            Ok(marked) => Ok((marked, Some(dir))),
            Err(err) => {
                unmount(&dir);
                Err(err)
            }
        }
    }

    /// The reader of one disk's fanotify group, until the disk is no longer followed.
    fn read(&self, volume: &Volume, fan: &Fan, mut resolver: Resolver) {
        let mut buf = vec![0u8; 1 << 18];
        let mut gathered = Gathered::default();
        let ours = self.config.top();
        while !volume.stop.load(Ordering::Relaxed) {
            let wait = if gathered.since.is_some() { 50 } else { 1000 };
            let mut poll = libc::pollfd {
                fd: fan.fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one pollfd, valid for the call.
            unsafe { libc::poll(&raw mut poll, 1, wait) };
            loop {
                let n = match fan.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(err) => {
                        log::error!("reading {}'s changes: {err}", volume.key);
                        volume.reset();
                        std::thread::sleep(Duration::from_secs(1));
                        break;
                    }
                };
                let events = fan::parse(&buf[..n]);
                log::debug!("{}: {events:?}", volume.key);
                if let Ok(changes) = fan::changes(events, &mut resolver) {
                    log::debug!("{}: {changes:?}", volume.key);
                    let mounts = self.mounts();
                    gathered.add(changes.into_iter().filter_map(|change| {
                        let inner = volume.marked.inner(&change.path)?;
                        Some(Change::at(
                            mounts.visible(&volume.marked, &inner, &ours)?,
                            change.moved_in,
                        ))
                    }));
                } else {
                    log::warn!("{}: too many changes at once, starting anew", volume.key);
                    gathered = Gathered::default();
                    volume.reset();
                }
                if gathered.changes.len() >= GATHER_MAX {
                    break;
                }
            }
            // Not held open between batches, or the disk couldn't be unmounted.
            resolver.release();
            if gathered.ready() {
                volume.log.lock().push(gathered.take());
                volume.changed.notify_all();
            }
        }
    }

    /// Takes up, at start, the disks followed before that are mounted now, with their journals
    /// if the service stopped cleanly.
    fn restore(self: &Arc<Self>) {
        let Ok(list) = std::fs::read_to_string(self.config.volumes()) else {
            return;
        };
        let wanted: HashSet<&str> = list.lines().map(str::trim).collect();
        let mounts = self.mounts();
        let ours = self.config.top();
        let mut seen: Vec<&Mount> = Vec::new();
        for mount in &mounts.0 {
            if !mount.followable()
                || mount.point.starts_with(&ours)
                || seen.iter().any(|m| m.same_fs(mount))
            {
                continue;
            }
            seen.push(mount);
            let key = mounts::volume_key(mount);
            if !wanted.contains(key.as_str()) {
                continue;
            }
            let log = Changelog::take(&self.journal_file(&key)).unwrap_or_else(|| {
                log::info!("{key}: no journal from a clean stop, starting anew");
                Changelog::new()
            });
            if let Err(err) = self.follow(mount, log) {
                log::warn!("can't follow {} again: {err}", mount.point.display());
            }
        }
        // Journals of disks not mounted now are no good when they're back.
        if let Ok(files) = std::fs::read_dir(self.config.journals()) {
            for file in files.flatten() {
                let _ = std::fs::remove_file(file.path());
            }
        }
        self.save_list();
    }

    fn journal_file(&self, key: &str) -> PathBuf {
        let name: String = key
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.config.journals().join(name)
    }

    /// Writes down which disks are followed, for the next start.
    fn save_list(&self) {
        let mut keys: Vec<String> = self.volumes.lock().keys().cloned().collect();
        keys.sort();
        let mut text = keys.join("\n");
        text.push('\n');
        let partial = self.config.volumes().with_extension("partial");
        if let Err(err) = std::fs::write(&partial, text)
            .and_then(|()| std::fs::rename(&partial, self.config.volumes()))
        {
            log::warn!("can't save the disks followed: {err}");
        }
    }

    /// Follows mounts and unmounts: a disk that went away is no longer followed.
    fn watch_mounts(&self) {
        let Ok(mut file) = std::fs::File::open("/proc/self/mountinfo") else {
            log::error!("can't watch the mounts");
            return;
        };
        let mut text = Vec::new();
        loop {
            let mut poll = libc::pollfd {
                fd: std::os::fd::AsRawFd::as_raw_fd(&file),
                events: libc::POLLPRI,
                revents: 0,
            };
            // SAFETY: one pollfd, valid for the call.
            let ready = unsafe { libc::poll(&raw mut poll, 1, -1) };
            if ready < 0 {
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            // Reading the file to its end again is what waits for the next change.
            text.clear();
            if file
                .rewind()
                .and_then(|()| file.read_to_end(&mut text))
                .is_err()
            {
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            let mounts = Arc::new(Mounts::parse(&text));
            *self.mounts.write() = Arc::clone(&mounts);
            let ours = self.config.top();
            let gone: Vec<Arc<Volume>> = self
                .volumes
                .lock()
                .values()
                .filter(|v| {
                    !mounts
                        .0
                        .iter()
                        .any(|m| v.holds(m) && !m.point.starts_with(&ours))
                })
                .cloned()
                .collect();
            for volume in gone {
                log::info!("{} was unmounted: no longer followed", volume.key);
                self.volumes.lock().remove(&volume.key);
                Self::end(&volume);
                self.save_list();
            }
            // Followers look again whether their folder is still on the disk they follow. Under
            // the journal's lock, which they hold from that look until they wait: none misses it.
            let volumes: Vec<Arc<Volume>> = self.volumes.lock().values().cloned().collect();
            for volume in volumes {
                drop(volume.log.lock());
                volume.changed.notify_all();
            }
        }
    }

    /// Stops following a disk: its followers lose their place.
    fn end(volume: &Volume) {
        volume.stop.store(true, Ordering::Relaxed);
        let reader = volume.reader.lock().take();
        if let Some(reader) = reader {
            let _ = reader.join();
        }
        volume.reset();
        if let Some(top) = &volume.top {
            unmount(top);
        }
    }

    /// A clean stop: every journal saved, to be taken up at the next start.
    pub(crate) fn stop(&self) {
        let volumes: Vec<Arc<Volume>> = self.volumes.lock().values().cloned().collect();
        for volume in &volumes {
            volume.stop.store(true, Ordering::Relaxed);
        }
        let started = Instant::now();
        for volume in &volumes {
            let reader = volume.reader.lock().take();
            if let Some(reader) = reader {
                let _ = reader.join();
            }
            let file = self.journal_file(&volume.key);
            let saved = volume.log.lock().save(&file);
            match saved {
                Ok(()) => log::info!("saved {}'s journal", volume.key),
                Err(err) => log::warn!("can't save {}'s journal: {err}", volume.key),
            }
            if let Some(top) = &volume.top {
                unmount(top);
            }
        }
        self.save_list();
        log::info!("stopped in {:?}", started.elapsed());
    }
}

/// Changes gathered for one batch, each path once.
#[derive(Default)]
struct Gathered {
    changes: Vec<Change>,
    at: HashMap<PathBuf, usize>,
    since: Option<Instant>,
}

impl Gathered {
    fn add(&mut self, changes: impl Iterator<Item = Change>) {
        for change in changes {
            self.since.get_or_insert_with(Instant::now);
            if let Some(&i) = self.at.get(&change.path) {
                self.changes[i].moved_in |= change.moved_in;
            } else {
                self.at.insert(change.path.clone(), self.changes.len());
                self.changes.push(change);
            }
        }
    }

    fn ready(&self) -> bool {
        self.since
            .is_some_and(|t| t.elapsed() >= GATHER || self.changes.len() >= GATHER_MAX)
    }

    fn take(&mut self) -> Vec<Change> {
        std::mem::take(self).changes
    }
}

fn unmount(dir: &Path) {
    if let Ok(target) = CString::new(dir.as_os_str().as_bytes()) {
        // SAFETY: target is NUL-terminated and lives across the call.
        if unsafe { libc::umount2(target.as_ptr(), libc::MNT_DETACH) } < 0 {
            log::warn!(
                "can't unmount {}: {}",
                dir.display(),
                io::Error::last_os_error()
            );
        }
    }
    let _ = std::fs::remove_dir(dir);
}

/// Moves the service into a mount namespace of its own (systemd's `PrivateMounts` does too),
/// where the mounts of btrfs top levels stay: nobody else sees them, and they go with the
/// service. Mounts made outside still come in. Before any thread is started.
pub(crate) fn own_mounts() -> io::Result<()> {
    // SAFETY: plain flags; the process has one thread now.
    if unsafe { libc::unshare(libc::CLONE_NEWNS) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the strings are NUL-terminated literals; no data.
    let slave = unsafe {
        libc::mount(
            std::ptr::null(),
            c"/".as_ptr(),
            std::ptr::null(),
            libc::MS_REC | libc::MS_SLAVE,
            std::ptr::null(),
        )
    };
    if slave < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str, moved_in: bool) -> Change {
        Change::at(path, moved_in)
    }

    #[test]
    fn a_batch_has_each_path_once() {
        let mut gathered = Gathered::default();
        assert!(!gathered.ready());
        gathered.add(
            [
                change("/a", false),
                change("/d", false),
                change("/a", false),
                change("/d", true),
            ]
            .into_iter(),
        );
        assert!(!gathered.ready(), "gathers a little longer");
        std::thread::sleep(GATHER);
        assert!(gathered.ready());
        assert_eq!(
            gathered.take(),
            vec![change("/a", false), change("/d", true)]
        );
        assert!(!gathered.ready());
    }
}
