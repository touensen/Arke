// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A JSON file of the user's, such as the shelf or the saved workspaces: read once at startup and
//! written as it changes, both on threads of its own, so that nothing in it is ever lost to a
//! file that couldn't be read.
//!
//! Reading tells three cases apart:
//! - no file: a first start, which begins empty;
//! - a file that can't be read now (another program has it open, its drive isn't there yet): it
//!   is tried again until it can. Until then what it holds is unknown, so nothing is written;
//! - a file that isn't what it should be, in whole or in part: it is copied aside first, and as
//!   long as that fails, nothing is written over it.
//!
//! What changed before the file was read is merged with it by its store, and written then.
//! Writing goes through one thread per file, the newest state only. A write that fails is tried
//! again with the next change, whenever everything is saved ([`save_all`]) and on quitting, which
//! waits for it.
//!
//! The settings and the session (`settings/file.rs`, `session_state.rs`) have their own way of writing
//! and share the reading rules.

use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui::{App, Context, Entity, Global, Subscription, Task};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

/// The pause before a file that couldn't be read is tried again; it doubles each time, as one that
/// is held for long will be held a while more.
const FIRST_PAUSE: Duration = Duration::from_millis(20);
/// A file is said to be unreadable once a pause got this long: a virus scanner or a backup going
/// over it holds it for less.
const HELD_FOR_LONG: Duration = Duration::from_millis(500);

/// Whether a folder above `path` can be asked (with `look`). A drive or server that isn't there
/// says "not found" of everything on it, as if it were deleted: only with this is it really gone.
pub(crate) fn reachable(path: &Path, look: impl Fn(&Path) -> io::Result<()>) -> bool {
    for folder in path.ancestors().skip(1) {
        if folder.as_os_str().is_empty() {
            return false;
        }
        match look(folder) {
            Ok(()) => return true,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    false
}

/// What the file at `path` holds; `None` when there is none. An error is a file that may be there
/// and can't be read now.
pub(crate) fn bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err)
            if err.kind() == io::ErrorKind::NotFound
                && reachable(path, |folder| std::fs::metadata(folder).map(drop)) =>
        {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

/// What was made of a file's contents.
#[derive(Debug)]
pub(crate) struct Parsed<T> {
    pub(crate) value: T,
    /// Everything in it was understood: saving `value` loses nothing.
    pub(crate) whole: bool,
}

/// A file as it was read.
#[derive(Debug)]
pub(crate) struct Loaded<T> {
    pub(crate) value: T,
    /// There was no file.
    pub(crate) first: bool,
    /// Not all of it was understood and it couldn't be copied aside: it isn't to be written over
    /// before it is ([`copy_first`]).
    pub(crate) uncopied: bool,
}

/// Reads the file at `path` with `parse`, which gives `None` for one it can't make anything of
/// (see the module's rules).
pub(crate) fn read<T: Default>(
    path: &Path,
    parse: impl FnOnce(&[u8]) -> Option<Parsed<T>>,
) -> io::Result<Loaded<T>> {
    Ok(understood(path, bytes(path)?.as_deref(), parse))
}

/// [`read`] of the file's contents, which were read already.
pub(crate) fn understood<T: Default>(
    path: &Path,
    bytes: Option<&[u8]>,
    parse: impl FnOnce(&[u8]) -> Option<Parsed<T>>,
) -> Loaded<T> {
    let Some(bytes) = bytes else {
        return Loaded {
            value: T::default(),
            first: true,
            uncopied: false,
        };
    };
    let parsed = parse(bytes).unwrap_or_else(|| Parsed {
        value: T::default(),
        whole: false,
    });
    Loaded {
        value: parsed.value,
        first: false,
        uncopied: !parsed.whole && keep_aside(path).is_err(),
    }
}

/// Copies a file this version can't read, or not all of, to `<its name>.unreadable-<unix seconds>`
/// beside it: it holds the user's data, perhaps a later version's, and what is saved over it at the
/// next change lacks what wasn't understood.
pub(crate) fn keep_aside(path: &Path) -> io::Result<()> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".unreadable-{secs}"));
    let copy = path.with_file_name(name);
    match std::fs::copy(path, &copy) {
        Ok(_) => {
            log::warn!(
                "{} can't be read in full; it was copied to {}",
                path.display(),
                copy.display()
            );
            Ok(())
        }
        // Deleted meanwhile: nothing is left to keep.
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => {
            log::error!(
                "{} can't be read in full; copying it to {} failed: {err}",
                path.display(),
                copy.display()
            );
            Err(err)
        }
    }
}

/// Copies the file at `path` aside before it is written over, when that failed as it was read
/// (`uncopied`, false from then on).
pub(crate) fn copy_first(path: &Path, uncopied: &mut bool) -> io::Result<()> {
    if *uncopied {
        keep_aside(path)?;
        *uncopied = false;
    }
    Ok(())
}

/// The object in a file's contents. Notepad and PowerShell add a byte order mark when saving
/// UTF-8, which `serde_json` rejects. `None` (logged) when it isn't one.
pub(crate) fn object(bytes: &[u8], path: &Path) -> Option<Map<String, Value>> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    serde_json::from_slice(bytes)
        .inspect_err(|err| log::warn!("{} can't be read: {err}", path.display()))
        .ok()
}

/// Takes the list `key` out of `file`, each entry on its own: one that can't be read (a mangled
/// hand edit, a later version's) doesn't lose the rest.
pub(crate) fn entries<T: DeserializeOwned>(
    file: &mut Map<String, Value>,
    key: &str,
) -> Parsed<Vec<T>> {
    let list = match file.remove(key) {
        None => Vec::new(),
        Some(Value::Array(list)) => list,
        Some(_) => {
            return Parsed {
                value: Vec::new(),
                whole: false,
            };
        }
    };
    let all = list.len();
    let value: Vec<T> = list
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect();
    Parsed {
        whole: value.len() == all,
        value,
    }
}

/// Writes `document` as the file at `path` ([`write_bytes`]).
pub(crate) fn write(path: &Path, document: &impl Serialize) -> io::Result<()> {
    let json = serde_json::to_vec_pretty(document).map_err(io::Error::other)?;
    write_bytes(path, &json)
}

/// Writes `bytes` as the file at `path` through a temporary file and a rename, so a crash halfway
/// never leaves a broken file.
pub(crate) fn write_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    arke_core::fs::replace_file(path, &path.with_extension("json.tmp"), bytes)
}

/// How reading a file goes.
pub(crate) enum Step<T> {
    /// It hasn't been possible for some time, and is still tried.
    Unreadable,
    Read(T),
}

/// Something being read on a thread of its own ([`read_on_thread`]).
pub(crate) struct Reading<T> {
    steps: flume::Receiver<Step<T>>,
    again: flume::Sender<()>,
}

/// Reads with `read` on a thread called `name`, again and again until it works. `read` is told
/// whether it has failed for long. A thread that can't be started never reads anything, so nothing
/// is written either.
pub(crate) fn read_on_thread<T: Send + 'static>(
    name: &str,
    read: impl Fn(bool) -> io::Result<T> + Send + 'static,
) -> Reading<T> {
    let (tell, steps) = flume::unbounded();
    let (again, asked) = flume::bounded::<()>(1);
    let what = name.to_owned();
    crate::explorer::spawn_thread(name, move || {
        let mut pause = FIRST_PAUSE;
        let mut told = false;
        loop {
            let long = pause >= HELD_FOR_LONG;
            match read(long) {
                Ok(value) => {
                    let _ = tell.send(Step::Read(value));
                    return;
                }
                Err(err) if long && !told => {
                    told = true;
                    log::warn!("{what}: the file can't be read, it is tried again: {err}");
                    let _ = tell.send(Step::Unreadable);
                }
                Err(_) => {}
            }
            match asked.recv_timeout(pause) {
                Ok(()) => {}
                Err(flume::RecvTimeoutError::Timeout) => pause = pause.saturating_mul(2),
                // Its store is gone.
                Err(flume::RecvTimeoutError::Disconnected) => return,
            }
        }
    });
    Reading { steps, again }
}

impl<T: 'static> Reading<T> {
    /// Asks for another try at once. Kept by the store for as long as it wants the file.
    pub(crate) fn again(&self) -> flume::Sender<()> {
        self.again.clone()
    }

    /// Hands `store` each step. With `before_window`, one that comes before the first window can
    /// open is handed over before this returns (`startup_wait.rs`), so the window opens with it.
    pub(crate) fn follow<S: 'static>(
        self,
        store: &Entity<S>,
        before_window: bool,
        take: impl Fn(&mut S, Step<T>, &mut Context<S>) + 'static,
        cx: &mut App,
    ) {
        // The store has its own sender: the thread ends with the store, not with this.
        let Self { steps, again: _ } = self;
        if before_window && let Some(step) = crate::startup_wait::for_read(&steps) {
            let read = matches!(step, Step::Read(_));
            store.update(cx, |store, cx| take(store, step, cx));
            if read {
                return;
            }
        }
        let store = store.downgrade();
        cx.spawn(async move |cx| {
            while let Ok(step) = steps.recv_async().await {
                if store.update(cx, |store, cx| take(store, step, cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
    }
}

/// Something the app keeps in a JSON file of its own. It holds its [`JsonFile`] and tells it of
/// each change ([`changed`]); the rest happens here.
pub(crate) trait JsonStore: Sized + 'static {
    /// What its threads are called after.
    const NAME: &'static str;
    /// How long a burst of changes is waited for, to become one write. `None`: changes are only
    /// written when everything is ([`save_all`]).
    const SAVE_DELAY: Option<Duration>;
    /// The first window opens with it when it is read by then.
    const BEFORE_WINDOW: bool = false;
    /// What its file holds.
    type Read: Default + Send + 'static;
    /// The file as it is written.
    type Written: Serialize + Send + 'static;

    /// The contents of its file. On the reading thread.
    fn parse(file: Map<String, Value>) -> Parsed<Self::Read>;
    fn file(&mut self) -> &mut JsonFile<Self::Written>;
    fn to_write(&self) -> Self::Written;
    /// The file was read: merges it with what changed since the start, then calls [`loaded`].
    fn was_read(&mut self, read: Self::Read, cx: &mut Context<Self>);
}

/// Runs on the writing thread before a write.
type BeforeWrite = Box<dyn FnOnce() + Send>;

/// A store's file: where it is, and what is still to be written. The default is none, for a store
/// in memory only (tests, benchmarks).
pub(crate) struct JsonFile<W> {
    path: Option<PathBuf>,
    /// The file was read and merged, or there is none to read. Nothing is written before.
    loaded: bool,
    /// Changed since it was last given to the writer.
    changed: bool,
    /// See [`Loaded::uncopied`].
    uncopied: bool,
    /// Asks for another try at reading it at once.
    again: Option<flume::Sender<()>>,
    /// The writing thread; started with the first write.
    writer: Option<flume::Sender<Job<W>>>,
    save_task: Option<Task<()>>,
    before_next: Option<BeforeWrite>,
    _quit: Option<Subscription>,
}

impl<W> Default for JsonFile<W> {
    fn default() -> Self {
        Self {
            path: None,
            loaded: true,
            changed: false,
            uncopied: false,
            again: None,
            writer: None,
            save_task: None,
            before_next: None,
            _quit: None,
        }
    }
}

impl<W> JsonFile<W> {
    /// Whether what the file holds is known, or there is none.
    pub(crate) const fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// Notes a change that can wait until everything is saved ([`save_all`]).
    pub(crate) fn note_change(&mut self) {
        self.changed = true;
    }

    /// Runs `first` on the writing thread before the next write, which waits for it.
    pub(crate) fn before_next_write(&mut self, first: impl FnOnce() + Send + 'static) {
        self.before_next = Some(Box::new(first));
    }
}

/// Reads `store`'s file at `path` in the background and keeps it up to date from then on. Without
/// a path it stays in memory.
pub(crate) fn open<S: JsonStore>(store: &Entity<S>, path: Option<PathBuf>, cx: &mut App) {
    let Some(path) = path else {
        return;
    };
    let from = path.clone();
    let reading = read_on_thread(&format!("{}-load", S::NAME), move |_| {
        read(&from, |bytes| object(bytes, &from).map(S::parse))
    });
    let again = reading.again();
    store.update(cx, |store, cx| {
        *store.file() = JsonFile {
            path: Some(path),
            loaded: false,
            again: Some(again),
            _quit: Some(cx.on_app_quit(save_before_quit::<S>)),
            ..JsonFile::default()
        };
    });
    let weak = store.downgrade();
    cx.default_global::<OpenFiles>()
        .0
        .push(Rc::new(move |cx: &mut App| {
            let _ = weak.update(cx, |store, _| hand_over(store, None));
        }));
    reading.follow(
        store,
        S::BEFORE_WINDOW,
        |store, step, cx| {
            if let Step::Read(read) = step {
                store.file().uncopied = read.uncopied;
                store.was_read(read.value, cx);
            }
        },
        cx,
    );
}

/// What `store` holds is all there is now: its file is merged. What changed before is written.
pub(crate) fn loaded<S: JsonStore>(store: &mut S, cx: &mut Context<S>) {
    let file = store.file();
    file.loaded = true;
    file.again = None;
    if file.changed {
        changed(store, cx);
    }
    cx.notify();
}

/// `store` changed: written soon, as one write with any change that follows, and not before its
/// file was read.
pub(crate) fn changed<S: JsonStore>(store: &mut S, cx: &mut Context<S>) {
    let file = store.file();
    file.changed = true;
    if file.path.is_none() {
        return;
    }
    if !file.loaded {
        file.read_again();
        return;
    }
    let Some(delay) = S::SAVE_DELAY else {
        return;
    };
    // A newer change replaces the save that hasn't happened yet.
    file.save_task = Some(cx.spawn(async move |this, cx| {
        cx.background_executor().timer(delay).await;
        let _ = this.update(cx, |store, _| hand_over(store, None));
    }));
}

/// Writes what changed of `store` now rather than soon.
pub(crate) fn save_now<S: JsonStore>(store: &mut S) {
    hand_over(store, None);
}

/// Quitting: what changed is written before the process ends, and a write under way finished.
fn save_before_quit<S: JsonStore>(
    store: &mut S,
    _: &mut Context<S>,
) -> impl Future<Output = ()> + use<S> {
    let (done, written) = flume::bounded::<()>(1);
    let sent = hand_over(store, Some(done));
    async move {
        if sent {
            let _ = written.recv_async().await;
        }
    }
}

/// One store's save.
type Save = Rc<dyn Fn(&mut App)>;

/// Every open store's save, for [`save_all`].
#[derive(Default)]
struct OpenFiles(Vec<Save>);

impl Global for OpenFiles {}

/// Writes what changed in every store with a file, in the background, and tries again what
/// couldn't be written or read. Nothing happens for one where nothing did.
pub(crate) fn save_all(cx: &mut App) {
    let Some(open) = cx.try_global::<OpenFiles>() else {
        return;
    };
    for save in open.0.clone() {
        save(cx);
    }
}

impl<W> JsonFile<W> {
    /// A file that couldn't be read yet is tried again now.
    fn read_again(&self) {
        if let Some(again) = &self.again {
            // Full: it is asked for already.
            let _ = again.try_send(());
        }
    }
}

/// Gives the writer what changed since it last got something; it also writes what it couldn't
/// before. `done` hears once that is over. Returns whether anything was sent.
fn hand_over<S: JsonStore>(store: &mut S, done: Option<flume::Sender<()>>) -> bool {
    let file = store.file();
    let Some(path) = file.path.clone() else {
        return false;
    };
    if !file.loaded {
        file.read_again();
        return false;
    }
    let document = if file.changed {
        Some(store.to_write())
    } else {
        None
    };
    let file = store.file();
    if document.is_none() && file.writer.is_none() {
        return false;
    }
    let uncopied = file.uncopied;
    let writer = file
        .writer
        .get_or_insert_with(|| start_writer(S::NAME, path, uncopied));
    let job = Job {
        document,
        first: file.before_next.take(),
        done,
    };
    match writer.send(job) {
        Ok(()) => {
            file.changed = false;
            true
        }
        // The thread couldn't start: tried again with the next save.
        Err(flume::SendError(job)) => {
            file.before_next = job.first;
            file.writer = None;
            false
        }
    }
}

/// What the writing thread is given.
struct Job<W> {
    /// The newest state; `None` to only try again what couldn't be written.
    document: Option<W>,
    first: Option<BeforeWrite>,
    done: Option<flume::Sender<()>>,
}

/// Starts the thread that writes the file at `path`. One thread writes everything in order, so an
/// older state never lands after a newer one. It ends when the store (the sender) goes away.
fn start_writer<W: Serialize + Send + 'static>(
    name: &str,
    path: PathBuf,
    mut uncopied: bool,
) -> flume::Sender<Job<W>> {
    let (tx, rx) = flume::unbounded::<Job<W>>();
    crate::explorer::spawn_thread(&format!("{name}-save"), move || {
        // Kept until it is in the file.
        let mut unwritten: Option<W> = None;
        while let Ok(job) = rx.recv() {
            let mut waiting = Vec::new();
            for job in std::iter::once(job).chain(rx.try_iter()) {
                if let Some(first) = job.first {
                    first();
                }
                // Only the newest state matters.
                if job.document.is_some() {
                    unwritten = job.document;
                }
                waiting.extend(job.done);
            }
            if let Some(document) = unwritten.take() {
                let written =
                    copy_first(&path, &mut uncopied).and_then(|()| write(&path, &document));
                if let Err(err) = written {
                    log::warn!("could not write {}: {err}", path.display());
                    unwritten = Some(document);
                }
            }
            for done in waiting {
                let _ = done.send(());
            }
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// The copies made of files that couldn't be read in full, in `dir`.
    fn copies(dir: &Path) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.to_string_lossy().contains(".unreadable-"))
            .collect();
        found.sort();
        found
    }

    fn numbers(bytes: &[u8]) -> Option<Parsed<Vec<u32>>> {
        let mut file = object(bytes, Path::new("n.json"))?;
        Some(entries(&mut file, "numbers"))
    }

    /// "Not found" is only a file that isn't there when a folder above it is.
    #[test]
    fn a_place_that_is_away_is_not_an_empty_one() {
        let not_found = || io::Error::from(io::ErrorKind::NotFound);
        let file = Path::new("/drive/folder/file.json");
        assert!(!reachable(file, |_| Err(not_found())), "the drive is away");
        assert!(
            reachable(file, |folder| if folder == Path::new("/drive") {
                Ok(())
            } else {
                Err(not_found())
            }),
            "its folder was deleted"
        );
        assert!(
            !reachable(file, |_| Err(io::ErrorKind::TimedOut.into())),
            "no answer"
        );
        assert!(!reachable(Path::new("file.json"), |_| Ok(())));
    }

    /// No file, one that can't be read now, one that is broken and one that is broken in part are
    /// four different things.
    #[test]
    fn a_file_that_cant_be_read_is_an_error_and_a_broken_one_is_copied() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("n.json");
        let missing = read(&path, numbers).unwrap();
        assert!(missing.first && !missing.uncopied && missing.value.is_empty());
        // A folder in its place can be read as little as a file another program holds.
        std::fs::create_dir(&path).unwrap();
        assert!(read(&path, numbers).is_err());
        std::fs::remove_dir(&path).unwrap();
        assert!(copies(dir.path()).is_empty());

        std::fs::write(&path, b"\xEF\xBB\xBF{\"numbers\": [1, 2]}").unwrap();
        let whole = read(&path, numbers).unwrap();
        assert_eq!(whole.value, [1, 2]);
        assert!(!whole.first && !whole.uncopied);
        assert!(copies(dir.path()).is_empty(), "understood in full");

        for (broken, kept) in [
            (r#"{"numbers": [1, "two", 3]}"#, vec![1, 3]),
            (r#"{"numbers": 3}"#, Vec::new()),
            ("[1, 2]", Vec::new()),
            ("{\"numbers\": [1", Vec::new()),
        ] {
            std::fs::write(&path, broken).unwrap();
            let read = read(&path, numbers).unwrap();
            assert_eq!(read.value, kept, "{broken}");
            assert!(!read.first && !read.uncopied);
            let copies = copies(dir.path());
            assert_eq!(copies.len(), 1, "{broken}");
            assert_eq!(std::fs::read_to_string(&copies[0]).unwrap(), broken);
            std::fs::remove_file(&copies[0]).unwrap();
        }
    }

    /// A file is read once it can be, however often it takes, and only one that can't be for some
    /// time is told of.
    #[test]
    fn reading_goes_on_until_it_works() {
        let tries = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&tries);
        let quick = read_on_thread("test-load", move |_| {
            match counted.fetch_add(1, Ordering::SeqCst) {
                0 | 1 => Err(io::ErrorKind::PermissionDenied.into()),
                n => Ok(n),
            }
        });
        assert!(matches!(quick.steps.recv(), Ok(Step::Read(2))));

        let held = Arc::new(parking_lot::Mutex::new(true));
        let holder = Arc::clone(&held);
        let slow = read_on_thread("test-load", move |long| {
            if *holder.lock() {
                Err(io::ErrorKind::PermissionDenied.into())
            } else {
                Ok(long)
            }
        });
        assert!(matches!(slow.steps.recv(), Ok(Step::Unreadable)));
        *held.lock() = false;
        let _ = slow.again().try_send(());
        assert!(matches!(slow.steps.recv(), Ok(Step::Read(true))));
        assert!(slow.steps.recv().is_err(), "nothing after it was read");
    }

    /// Sends `job` and waits until it is over.
    fn send(writer: &flume::Sender<Job<Vec<u32>>>, document: Option<Vec<u32>>) {
        let (done, over) = flume::bounded(1);
        let job = Job {
            document,
            first: None,
            done: Some(done),
        };
        assert!(writer.send(job).is_ok());
        over.recv().unwrap();
    }

    /// What couldn't be written is tried again the next time anything is saved.
    #[test]
    fn a_failed_write_is_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("n.json");
        std::fs::create_dir(&path).unwrap();
        let writer = start_writer::<Vec<u32>>("test", path.clone(), false);
        send(&writer, Some(vec![1, 2]));
        assert!(path.is_dir(), "can't be written");
        std::fs::remove_dir(&path).unwrap();
        send(&writer, None);
        let written: Vec<u32> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written, [1, 2]);
    }

    /// A broken file that couldn't be copied aside isn't written over until it can be.
    #[test]
    fn a_broken_file_is_not_written_over_before_it_is_copied() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("n.json");
        std::fs::create_dir(&path).unwrap();
        let broken = understood(&path, Some(b"{ broken"), numbers);
        assert!(broken.uncopied, "a folder can't be copied as a file");
        let writer = start_writer::<Vec<u32>>("test", path.clone(), broken.uncopied);
        send(&writer, Some(vec![1]));
        assert!(path.is_dir());
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, b"{ broken").unwrap();
        send(&writer, None);
        let copies = copies(dir.path());
        assert_eq!(copies.len(), 1);
        assert_eq!(std::fs::read(&copies[0]).unwrap(), b"{ broken");
        let written: Vec<u32> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written, [1]);
    }
}
