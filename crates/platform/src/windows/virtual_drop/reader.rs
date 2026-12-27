// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The thread that talks to the program dropped files come from (#456).
//!
//! Every call into the source runs here: getting an item's contents, reading its stream, saving
//! its storage, ending a drop that finishes later. The worker writing the files only asks and
//! waits for the answers, watching Cancel meanwhile. A source that never answers (a remote
//! control program whose stream waits for its network) can't hold the copy: the worker stops
//! waiting, and once the source has been slow or reads have grown, Cancel also interrupts the
//! call (`CoCancelCall`, which ends a call into another process or apartment on the caller's
//! side). The thread then ends by itself once its call returns, and releases what it holds
//! there.
//!
//! Streams are read a little at a time at first and in bigger pieces while the source keeps up
//! ([`ChunkSize`]), and one read ahead of the writing, so local sources (zip folders, Outlook)
//! copy at least as fast as before and slow ones aren't asked for more than they give at once.
//! A bigger read that doesn't come back within [`RECOVER_AFTER`] is given up on, and the stream
//! is read on from where it started in small reads ([`Link::watch`]).
//!
//! A paste reads the clipboard on a thread that also writes the files, and some sources only
//! answer that thread while saying any thread may call them: Splashtop's virtual files fail with
//! `RPC_E_WRONG_THREAD` anywhere else (#1324). So for a paste, the thread first checks that it
//! can call the source ([`reach`]). When it can't, it hands the source back, and the paste's
//! thread calls the source itself ([`Link::here`]) while the files are written on another, which
//! still watches Cancel.

use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::Win32::Foundation::{
    E_ABORT, E_UNEXPECTED, HANDLE, RPC_E_CALL_CANCELED, RPC_E_WRONG_THREAD, RPC_S_CALLPENDING,
};
use windows::Win32::System::Com::{
    CoCancelCall, CoDisableCallCancellation, CoEnableCallCancellation, CoTaskMemFree,
    CoWaitForMultipleHandles, IDataObject, IStream, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
    TYMED_HGLOBAL,
};
use windows::Win32::System::Threading::{CreateEventW, GetThreadId, SetEvent, WaitForSingleObject};
use windows::core::{AgileReference, HRESULT, Owned, PCWSTR, w};

use super::{
    AsyncOperation, CHUNK, ComThread, Contents, Fetched, Item, Source, Stop, contents,
    current_thread, listed_files, query, registered, write_storage,
};

/// The first read asked of a stream. NetEase UU Remote answers reads this big, where a 1 MiB
/// read never came back (#456).
pub(super) const FIRST_CHUNK: usize = 64 << 10;
/// Reads asked before the first answer comes back: the next piece is read while the last one
/// is written.
pub(super) const AHEAD: usize = 2;
/// A read at least this fast (bytes a second) keeps up: the source has the data at hand.
const KEEPING_UP: u128 = 64 << 20;
/// Reads in a row that keep up before reads double.
const STREAK: u32 = 4;
/// A read this slow halves the reads.
const SLOW: Duration = Duration::from_millis(250);
/// How often a wait looks at Cancel, in milliseconds.
const POLL_MS: u32 = 50;
/// How long a cancelled copy waits for the thread to let go before leaving it behind.
const GRACE: Duration = Duration::from_millis(500);
/// A read this slow makes the thread's later calls cancellable. Not from the start: Windows makes
/// cancellable calls into other processes on the same computer slower (File Explorer's zip
/// folders, Outlook), which only matters next to fast reads.
const CANCELLABLE_AFTER: Duration = Duration::from_millis(50);
/// A read bigger than [`FIRST_CHUNK`] that takes this long is given up on: the source may never
/// answer reads that big (#456). Well above [`SLOW`], so a source that is only slow isn't.
const RECOVER_AFTER: Duration = Duration::from_secs(3);

/// How much to ask of a stream at a time.
///
/// Starts at [`FIRST_CHUNK`] and doubles, up to [`CHUNK`], after [`STREAK`] full reads in a row
/// that ran at [`KEEPING_UP`] or faster: a source reading from its own disk or memory gets there
/// within a few megabytes, so it pays for as few calls as before. A source that answers more
/// slowly (one round trip over the network a read) stays at small reads, where a call costs
/// nothing next to the wait. A read slower than [`SLOW`] halves the size again, and the reads of
/// that drop never grow after it; nor after a read that was given up on ([`ChunkSize::pin`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ChunkSize {
    size: usize,
    /// Reads of the current size in a row that kept up.
    streak: u32,
    /// A read of the drop was slow or given up on: no more growing.
    settled: bool,
}

impl ChunkSize {
    pub(super) const fn new() -> Self {
        Self {
            size: FIRST_CHUNK,
            streak: 0,
            settled: false,
        }
    }

    /// For the drop's next item: small reads first again, still never growing if settled.
    pub(super) const fn next_item(self) -> Self {
        Self {
            size: FIRST_CHUNK,
            streak: 0,
            settled: self.settled,
        }
    }

    /// A read was given up on: [`FIRST_CHUNK`] from now on.
    pub(super) const fn pin(&mut self) {
        self.size = FIRST_CHUNK;
        self.streak = 0;
        self.settled = true;
    }

    /// The size of the next read.
    pub(super) const fn get(&self) -> usize {
        self.size
    }

    /// Learns from a read of `asked` bytes that gave `got` in `took`. Reads asked before the
    /// size last changed (still on their way when it did) don't make it grow.
    pub(super) fn learn(&mut self, asked: usize, got: usize, took: Duration) {
        if took >= SLOW {
            self.size = (asked / 2).max(FIRST_CHUNK).min(self.size);
            self.streak = 0;
            self.settled = true;
        } else if asked == self.size && !self.settled {
            if got >= asked && keeps_up(asked, took) {
                self.streak += 1;
                if self.streak >= STREAK {
                    self.size = (self.size * 2).min(CHUNK);
                    self.streak = 0;
                }
            } else {
                self.streak = 0;
            }
        }
    }
}

/// Whether `bytes` in `took` is at least [`KEEPING_UP`].
const fn keeps_up(bytes: usize, took: Duration) -> bool {
    took.as_nanos().saturating_mul(KEEPING_UP) <= (bytes as u128).saturating_mul(1_000_000_000)
}

/// What the worker asks of the source's thread.
pub(super) enum Ask {
    /// Get item `n`'s contents ready (an index into the drop's items).
    Open(usize),
    /// Read up to this many bytes of the open stream into the buffer (grown if it is smaller).
    Read(Vec<u8>, usize),
    /// Save the open storage as a compound file here.
    Save(PathBuf),
    /// Tell a source that finishes later how the drop went: the result, and whether it copied.
    End(HRESULT, bool),
    /// List the files a source makes once the drop has returned (`CF_HDROP`), made now.
    List,
}

/// An answer, in the order asked (`End` has none).
pub(super) enum Answer {
    Opened(windows::core::Result<Opened>),
    Read(ReadDone),
    Saved(windows::core::Result<()>),
    Listed(windows::core::Result<Vec<PathBuf>>),
}

/// An item's contents, as far as the worker needs to know.
pub(super) enum Opened {
    /// In memory, handed over.
    Bytes(Vec<u8>),
    /// A stream, read with [`Ask::Read`].
    Stream,
    /// A storage, saved with [`Ask::Save`].
    Storage,
}

/// A read of the open stream.
pub(super) struct ReadDone {
    /// The buffer it was asked with; the bytes read are at its start.
    pub(super) buffer: Vec<u8>,
    /// How many bytes were asked for.
    pub(super) asked: usize,
    /// How many arrived, at most `asked`.
    pub(super) got: usize,
    /// What the stream said: `S_FALSE` at its end, and with some streams before it.
    pub(super) hr: HRESULT,
    /// How long the source took.
    pub(super) took: Duration,
    /// The stream is read [`FIRST_CHUNK`] at a time from now on: a read was given up on.
    pub(super) pinned: bool,
}

impl ReadDone {
    /// A read that wasn't made, or failed before any bytes arrived.
    const fn none(buffer: Vec<u8>, asked: usize, hr: HRESULT) -> Self {
        Self {
            buffer,
            asked,
            got: 0,
            hr,
            took: Duration::ZERO,
            pinned: false,
        }
    }

    /// Whether it gave less than the stream was asked for.
    pub(super) fn short(&self) -> bool {
        let asked = if self.pinned {
            self.asked.min(FIRST_CHUNK)
        } else {
            self.asked
        };
        self.got < asked
    }
}

/// The error for a source thread that is gone (it panicked) or answered out of turn.
pub(super) fn gone() -> Stop {
    Stop::Failed(windows::core::Error::from(E_UNEXPECTED).into())
}

/// An auto-reset event, closed on drop.
struct Signal(Owned<HANDLE>);

// SAFETY: an event handle may be set, waited on and closed from any thread.
unsafe impl Send for Signal {}
// SAFETY: as above; setting and waiting need no exclusive access.
unsafe impl Sync for Signal {}

impl Signal {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: an unnamed auto-reset event.
        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }?;
        // SAFETY: CreateEventW returned a new handle that only this Signal holds.
        Ok(Self(unsafe { Owned::new(event) }))
    }

    fn set(&self) {
        // Ignored: a set that fails only leaves the waiter to its POLL_MS timeout.
        // SAFETY: the event lives as long as this.
        let _ = unsafe { SetEvent(*self.0) };
    }

    /// Waits until set, at most `ms` milliseconds. On a single-threaded apartment, COM calls
    /// into it are handled meanwhile: the source's objects may live there (a paste reads the
    /// clipboard on one), and the source's thread may be calling them.
    fn wait(&self, ms: u32) {
        // SAFETY: waits on a live handle.
        let waited = unsafe { CoWaitForMultipleHandles(0, ms, &[*self.0]) };
        if let Err(e) = waited
            && e.code() != RPC_S_CALLPENDING
        {
            // COM isn't set up on this thread: a plain wait. Its result is ignored: callers look
            // again after it, whether it was set or timed out.
            // SAFETY: waits on a live handle.
            let _ = unsafe { WaitForSingleObject(*self.0, ms) };
        }
    }
}

/// What the worker and the source's thread share.
struct Shared {
    /// Set after each answer, and when the thread is done.
    signal: Signal,
    /// Set after each ask, when the source's thread waits for asks while handling messages: the
    /// thread that took the drop ([`Link::here`]), whose single-threaded apartment mustn't block.
    asked: Option<Signal>,
    /// The worker stopped waiting (Cancel): reads and saves still asked aren't made.
    stop: AtomicBool,
    /// The thread has let go of everything and is ending.
    done: AtomicBool,
    /// The log said a read is slow ([`Link::watch`]).
    slow_said: AtomicBool,
    /// The read being made.
    reading: Mutex<Reading>,
}

impl Shared {
    /// For a source called by a thread of the link's own, or by the thread that took the drop
    /// (`owner`).
    fn new(owner: bool) -> std::io::Result<Self> {
        Ok(Self {
            signal: Signal::new()?,
            asked: if owner { Some(Signal::new()?) } else { None },
            stop: AtomicBool::new(false),
            done: AtomicBool::new(false),
            slow_said: AtomicBool::new(false),
            reading: Mutex::new(Reading::default()),
        })
    }
}

/// The read the source thread is making, for the worker's [`Link::watch`].
#[derive(Default)]
struct Reading {
    /// When it started and its size.
    current: Option<(Instant, usize)>,
    /// The worker gave up on it (cancelled it to read on in small pieces).
    given_up: bool,
}

/// The worker's end: asks, waits for answers while watching Cancel, and lets go.
pub(super) struct Link {
    asks: Option<flume::Sender<Ask>>,
    answers: flume::Receiver<Answer>,
    /// Whether the thread can call the source, when it was started to check ([`Link::reached`]).
    reached: Option<flume::Receiver<Option<Source>>>,
    shared: Arc<Shared>,
    caller: Caller,
    /// For `CoCancelCall`: the thread calling the source. No other thread can have this id while
    /// `caller` holds its handle, or while it serves the link ([`Serving::run`]).
    thread_id: u32,
}

/// The thread that calls the source.
enum Caller {
    /// The link's own; `None` once joined.
    Spawned(Option<JoinHandle<()>>),
    /// The thread that took the drop ([`Link::here`]), which outlives the link.
    Owner,
}

impl Link {
    /// Starts the thread, which takes `source` (and its items' contents) over. With `check`, it
    /// first makes sure it can call the source, and hands it back if it can't
    /// ([`Link::reached`]).
    pub(super) fn start(
        items: Vec<Item>,
        format: u16,
        source: Source,
        check: bool,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared::new(false)?);
        let (asks, asked) = flume::unbounded();
        let (answer, answers) = flume::unbounded();
        let (tell, reached) = if check {
            let (tell, reached) = flume::bounded(1);
            (Some(tell), Some(reached))
        } else {
            (None, None)
        };
        let thread = std::thread::Builder::new()
            .name("virtual drop source".into())
            .spawn({
                let shared = Arc::clone(&shared);
                move || {
                    serve(
                        items,
                        format,
                        source,
                        &asked,
                        &answer,
                        &shared,
                        Mode::Spawned(tell),
                    );
                }
            })?;
        // SAFETY: the handle of a thread that hasn't been joined, held open by `thread`.
        let thread_id = unsafe { GetThreadId(HANDLE(thread.as_raw_handle())) };
        Ok(Self {
            asks: Some(asks),
            answers,
            reached,
            shared,
            caller: Caller::Spawned(Some(thread)),
            thread_id,
        })
    }

    /// A link to this thread, the one that took the drop, for a source no other thread can call
    /// (#1324). This thread runs the [`Serving`]; the link goes to the thread that writes.
    pub(super) fn here() -> std::io::Result<(Self, Serving)> {
        let shared = Arc::new(Shared::new(true)?);
        let (asks, asked) = flume::unbounded();
        let (answer, answers) = flume::unbounded();
        let link = Self {
            asks: Some(asks),
            answers,
            reached: None,
            shared: Arc::clone(&shared),
            caller: Caller::Owner,
            thread_id: current_thread(),
        };
        let serving = Serving {
            asks: asked,
            answers: answer,
            shared,
        };
        Ok((link, serving))
    }

    /// Asks; `false` if the thread is gone.
    pub(super) fn ask(&self, ask: Ask) -> bool {
        let sent = self
            .asks
            .as_ref()
            .is_some_and(|asks| asks.send(ask).is_ok());
        if let Some(asked) = &self.shared.asked {
            asked.set();
        }
        sent
    }

    /// Whether the thread can call the source, once it has made sure (started with `check`;
    /// `None` without). `Some` hands the source back: only the thread that took the drop can
    /// call it, and the link's thread is ending.
    pub(super) fn reached(&self, cancel: &AtomicBool) -> Result<Option<Source>, Stop> {
        match &self.reached {
            Some(reached) => self.wait_for(reached, cancel),
            None => Ok(None),
        }
    }

    /// The next answer. Cancel ends the wait, and interrupts the call the thread is making.
    pub(super) fn answer(&self, cancel: &AtomicBool) -> Result<Answer, Stop> {
        self.wait_for(&self.answers, cancel)
    }

    /// The next message from the source's thread on `from`. Cancel ends the wait, and interrupts
    /// the call the thread is making.
    fn wait_for<T: 'static>(
        &self,
        from: &flume::Receiver<T>,
        cancel: &AtomicBool,
    ) -> Result<T, Stop> {
        loop {
            match from.try_recv() {
                Ok(message) => return Ok(message),
                Err(flume::TryRecvError::Disconnected) => return Err(gone()),
                Err(flume::TryRecvError::Empty) => {}
            }
            if cancel.load(Ordering::Relaxed) {
                self.interrupt();
                return Err(Stop::Cancelled);
            }
            self.watch();
            self.shared.signal.wait(POLL_MS);
        }
    }

    /// Gives up on a read bigger than [`FIRST_CHUNK`] that hasn't come back within
    /// [`RECOVER_AFTER`]: a source may hang on reads bigger than it can carry (#456). The call
    /// is cancelled (bigger reads are always cancellable), and the thread reads on from where it
    /// started, [`FIRST_CHUNK`] at a time.
    fn watch(&self) {
        if self.finished() {
            return;
        }
        let mut reading = self.shared.reading.lock();
        // Said once a drop: a source that stalls shows in the log, not only as a job that waits
        // (#1705). It is waited for all the same, as File Explorer waits; Cancel ends it.
        if let Some((since, _)) = reading.current
            && since.elapsed() >= super::SLOW_SOURCE
            && !self.shared.slow_said.swap(true, Ordering::Relaxed)
        {
            log::info!(
                "a read of a file from the program it comes from hasn't come back in {:?}; \
                 waiting for it (Cancel stops it)",
                super::SLOW_SOURCE
            );
        }
        if let Some((since, len)) = reading.current
            && len > FIRST_CHUNK
            && since.elapsed() >= RECOVER_AFTER
            && !reading.given_up
        {
            reading.given_up = true;
            // Under the lock: the thread can't have moved on to another read.
            cancel_call(self.thread_id);
        }
        drop(reading);
    }

    /// Stops the thread's work: what is still asked isn't done, and a call into another
    /// process or apartment returns now (`RPC_E_CALL_CANCELED`). A call into an object of its
    /// own apartment can't be interrupted; the worker leaves it running.
    fn interrupt(&self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if !self.finished() {
            cancel_call(self.thread_id);
        }
    }

    /// Whether the source's thread has let go of everything (or, its own, ended or was joined).
    fn finished(&self) -> bool {
        self.shared.done.load(Ordering::Acquire)
            || match &self.caller {
                Caller::Spawned(thread) => thread.as_ref().is_none_or(JoinHandle::is_finished),
                Caller::Owner => false,
            }
    }

    /// Lets the thread go: waits for it to release what it holds. Once the copy is cancelled,
    /// waits at most [`GRACE`], then leaves the thread to end by itself when the source answers.
    pub(super) fn close(mut self, cancel: &AtomicBool) {
        drop(self.asks.take());
        if let Some(asked) = &self.shared.asked {
            // Wakes the thread that took the drop to see that nothing more is asked.
            asked.set();
        }
        let mut cancelled: Option<Instant> = None;
        while !self.finished() {
            if cancel.load(Ordering::Relaxed) {
                if cancelled.get_or_insert_with(Instant::now).elapsed() >= GRACE {
                    log::warn!("the source of dropped files doesn't answer; leaving it behind");
                    return;
                }
                self.interrupt();
            } else {
                self.watch();
            }
            self.shared.signal.wait(POLL_MS);
        }
        if let Caller::Spawned(thread) = &mut self.caller
            && let Some(thread) = thread.take()
        {
            // A panic was logged by the panic hook.
            let _ = thread.join();
        }
    }
}

/// The source's side of a [`Link::here`], run by the thread that made it.
pub(super) struct Serving {
    asks: flume::Receiver<Ask>,
    answers: flume::Sender<Answer>,
    shared: Arc<Shared>,
}

impl Serving {
    /// Answers the link's asks on this thread until it lets go, then releases everything here.
    /// Takes as long as the source's last call: Cancel interrupts a call into another process
    /// or apartment, but not one into an object of this thread's.
    pub(super) fn run(self, items: Vec<Item>, format: u16, source: Source) {
        serve(
            items,
            format,
            source,
            &self.asks,
            &self.answers,
            &self.shared,
            Mode::Owner,
        );
    }
}

/// Cancels the call thread `id` is making into another process or apartment, if any. Callers
/// name the source thread while its handle is held open, or while it serves the link (see
/// [`Link`]), or their own thread while it holds them (`CancelsCalls`), so the id is no other
/// thread's.
pub(super) fn cancel_call(id: u32) {
    // Ignored: it fails when the thread isn't calling out, and then there is nothing to cancel.
    // SAFETY: plain call; fails harmlessly when the thread isn't calling out.
    let _ = unsafe { CoCancelCall(id, 0) };
    #[cfg(test)]
    super::tests::cancel_call(id);
}

/// Which thread [`serve`] runs on.
enum Mode {
    /// The link's own. With a sender, it first makes sure it can call the source ([`reach`]),
    /// says so, and hands the source back if it can't.
    Spawned(Option<flume::Sender<Option<Source>>>),
    /// The thread that took the drop ([`Link::here`]).
    Owner,
}

/// The source thread: answers asks until the worker lets go, then releases everything here.
fn serve(
    items: Vec<Item>,
    format: u16,
    source: Source,
    asks: &flume::Receiver<Ask>,
    answers: &flume::Sender<Answer>,
    shared: &Shared,
    mode: Mode,
) {
    {
        let owner = matches!(mode, Mode::Owner);
        // The thread that took the drop has its apartment set up already.
        let _com = (!owner).then(ComThread::init);
        let source = match mode {
            Mode::Spawned(Some(tell)) => checked(source, &tell, shared),
            Mode::Spawned(None) | Mode::Owner => Some(source),
        };
        if let Some(source) = source {
            let mut server = Server::new(items, format, source);
            if owner {
                // The thread that took the drop can't be left behind when the source stops
                // answering, so Cancel has to be able to interrupt its calls from the first. What
                // that costs (calls into other processes made slower) only goes to sources no
                // other thread can call.
                server.cancellable = enable_cancellation();
            }
            while let Some(ask) = next_ask(asks, shared) {
                if let Some(answer) = server.handle(ask, shared) {
                    // Nobody waits any more (cancelled): the answer goes with the buffer.
                    let _ = answers.send(answer);
                }
                shared.signal.set();
            }
            let cancellable = server.cancellable;
            drop(server);
            if cancellable {
                // Ignored: nothing depends on it; the thread ends right after, or (the one that
                // took the drop) makes no more calls that would be cancelled.
                // SAFETY: pairs with `enable_cancellation`, on this thread.
                let _ = unsafe { CoDisableCallCancellation(None) };
            }
        }
    }
    shared.done.store(true, Ordering::Release);
    shared.signal.set();
}

/// Makes sure this thread can call the source ([`reach`]) and tells the link: `Some(source)`
/// back here if it can, else `None`, the source handed to the link.
fn checked(
    source: Source,
    tell: &flume::Sender<Option<Source>>,
    shared: &Shared,
) -> Option<Source> {
    let source = match reach(&source) {
        Ok(()) => {
            // Nobody waits any more (cancelled): asks won't come either.
            let _ = tell.send(None);
            Some(source)
        }
        Err(e) => {
            log::info!(
                "the source of pasted files only answers the thread that read the clipboard \
                 ({e}); that thread calls it"
            );
            // Nobody waits any more (cancelled): the source is released with the message.
            let _ = tell.send(Some(source));
            None
        }
    };
    shared.signal.set();
    source
}

/// Whether this thread can call the source. `Err` for a source whose objects say any thread may
/// call them but only answer the thread that took the drop (#1324, Splashtop's clipboard:
/// `RPC_E_WRONG_THREAD`). Resolving tells for most; one call that changes nothing (whether the
/// descriptor is offered, or a stream's or storage's size) tells for the rest. Tries the data
/// object of a source that finishes later, or else the first stream or storage handed over.
fn reach(source: &Source) -> windows::core::Result<()> {
    let hr = match source {
        Source::Later { data, .. } => {
            let data = data.resolve()?;
            let ask = query(registered(w!("FileGroupDescriptorW")), -1, TYMED_HGLOBAL);
            // SAFETY: `ask` lives for the call; nothing is handed over.
            unsafe { data.QueryGetData(&raw const ask) }
        }
        Source::Fetched(fetched) => {
            let first = fetched
                .iter()
                .flatten()
                .find(|f| matches!(f, Fetched::Stream(_) | Fetched::Storage(_)));
            let mut stat = STATSTG::default();
            let stated = match first {
                Some(Fetched::Stream(stream)) => {
                    let stream = stream.resolve()?;
                    // SAFETY: `stat` lives for the call; no name is asked for.
                    unsafe { stream.Stat(&raw mut stat, STATFLAG_NONAME) }
                }
                Some(Fetched::Storage(storage)) => {
                    let storage = storage.resolve()?;
                    // SAFETY: `stat` lives for the call; no name is asked for.
                    unsafe { storage.Stat(&raw mut stat, STATFLAG_NONAME.0 as u32) }
                }
                Some(Fetched::Bytes(_) | Fetched::Failed(_)) | None => Ok(()),
            };
            if !stat.pwcsName.is_null() {
                // SAFETY: a name the source allocated all the same, freed once.
                unsafe { CoTaskMemFree(Some(stat.pwcsName.0.cast_const().cast())) };
            }
            HRESULT::from(stated)
        }
    };
    if hr == RPC_E_WRONG_THREAD {
        Err(hr.into())
    } else {
        Ok(())
    }
}

/// The next ask; `None` once the link lets go. The thread that took the drop waits for it
/// handling messages, as its single-threaded apartment must.
fn next_ask(asks: &flume::Receiver<Ask>, shared: &Shared) -> Option<Ask> {
    let Some(asked) = &shared.asked else {
        return asks.recv().ok();
    };
    loop {
        match asks.try_recv() {
            Ok(ask) => return Some(ask),
            Err(flume::TryRecvError::Disconnected) => return None,
            Err(flume::TryRecvError::Empty) => asked.wait(POLL_MS),
        }
    }
}

/// The source's side, on its own thread. Fields drop in order: the open item first, and a drop
/// that finishes later is ended before its data object goes.
struct Server {
    /// The item being read or saved.
    open: Option<Contents>,
    items: Vec<Item>,
    format: u16,
    bodies: Bodies,
    /// The worker can interrupt this thread's calls (`CoEnableCallCancellation`).
    cancellable: bool,
    /// Bytes of the open stream read so far.
    pos: u64,
    /// The open stream was put at its start, so `pos` is where it is.
    from_start: bool,
    /// The open stream is read [`FIRST_CHUNK`] at a time: a read was given up on.
    pinned: bool,
}

enum Bodies {
    /// Read during the drop, one per item (`None` for folders and items already opened).
    Fetched(Vec<Option<Fetched>>),
    /// The source finishes later: asked for each item here.
    Later {
        /// `None` once ended.
        operation: Option<AsyncOperation>,
        resolved: Result<IDataObject, HRESULT>,
        /// Kept for as long as the drop is read, as the source handed it over.
        _data: AgileReference<IDataObject>,
    },
}

impl Server {
    fn new(items: Vec<Item>, format: u16, source: Source) -> Self {
        let bodies = match source {
            Source::Fetched(fetched) => Bodies::Fetched(fetched),
            Source::Later { data, operation } => Bodies::Later {
                operation: Some(operation),
                resolved: data.resolve().map_err(|e| {
                    log::warn!("can't reach a dropped data object from a worker: {e}");
                    e.code()
                }),
                _data: data,
            },
        };
        Self {
            open: None,
            items,
            format,
            bodies,
            cancellable: false,
            pos: 0,
            from_start: false,
            pinned: false,
        }
    }

    fn handle(&mut self, ask: Ask, shared: &Shared) -> Option<Answer> {
        match ask {
            Ask::Open(n) => Some(Answer::Opened(self.open(n))),
            Ask::Read(buffer, len) => Some(Answer::Read(self.read(buffer, len, shared))),
            Ask::Save(path) => Some(Answer::Saved(self.save(&path, shared))),
            Ask::List => Some(Answer::Listed(self.list(shared))),
            Ask::End(hr, ok) => {
                self.open = None;
                if let Bodies::Later { operation, .. } = &mut self.bodies
                    && let Some(operation) = operation.take()
                {
                    operation.end(hr, ok);
                }
                None
            }
        }
    }

    fn open(&mut self, n: usize) -> windows::core::Result<Opened> {
        self.open = None;
        let item = self.items.get(n).ok_or(E_UNEXPECTED)?;
        let got = match &mut self.bodies {
            Bodies::Fetched(fetched) => match fetched.get_mut(n).and_then(Option::take) {
                Some(Fetched::Bytes(bytes)) => Ok(Contents::Bytes(bytes)),
                Some(Fetched::Stream(stream)) => stream.resolve().map(Contents::Stream),
                Some(Fetched::Storage(storage)) => storage.resolve().map(Contents::Storage),
                Some(Fetched::Failed(e)) => Err(e),
                None => Err(E_UNEXPECTED.into()),
            },
            Bodies::Later { resolved, .. } => match resolved {
                Ok(data) => contents(data, self.format, item),
                Err(hr) => Err((*hr).into()),
            },
        }?;
        Ok(match got {
            Contents::Bytes(bytes) => Opened::Bytes(bytes),
            Contents::Stream(stream) => {
                // Some sources leave the stream's position at its end.
                self.from_start = seek_to(&stream, 0).is_ok();
                self.pos = 0;
                self.pinned = false;
                self.open = Some(Contents::Stream(stream));
                Opened::Stream
            }
            Contents::Storage(storage) => {
                self.open = Some(Contents::Storage(storage));
                Opened::Storage
            }
        })
    }

    /// Reads up to `asked` bytes of the open stream ([`FIRST_CHUNK`] at most once pinned). A
    /// bigger read the worker gave up on is made again from where it started, a [`FIRST_CHUNK`]
    /// big, and the stream stays pinned; if it can't be put back there, the item fails.
    fn read(&mut self, mut buffer: Vec<u8>, asked: usize, shared: &Shared) -> ReadDone {
        let stream = match &self.open {
            Some(Contents::Stream(stream)) if !shared.stop.load(Ordering::Relaxed) => {
                stream.clone()
            }
            Some(Contents::Stream(_)) => return ReadDone::none(buffer, asked, E_ABORT),
            _ => return ReadDone::none(buffer, asked, E_UNEXPECTED),
        };
        let len = if self.pinned {
            asked.min(FIRST_CHUNK)
        } else {
            asked
        };
        if len > FIRST_CHUNK && !self.cancellable {
            // The worker may give up on a bigger read, which takes a cancellable call.
            self.cancellable = enable_cancellation();
        }
        if buffer.len() < len {
            buffer.resize(len, 0);
        }
        let (mut got, mut hr, mut took, given_up) = read_once(&stream, &mut buffer, len, shared);
        if given_up && hr == RPC_E_CALL_CANCELED && !shared.stop.load(Ordering::Relaxed) {
            log::info!(
                "a {} KiB read of a dropped file didn't come back in {RECOVER_AFTER:?}; reading \
                 on {} KiB at a time",
                len >> 10,
                FIRST_CHUNK >> 10
            );
            self.pinned = true;
            let back = if self.from_start {
                seek_to(&stream, self.pos)
            } else {
                Err(hr)
            };
            if let Err(e) = back {
                // Where the stream is can't be known: the item fails, and what is still asked
                // of it with it.
                self.open = None;
                return ReadDone::none(buffer, asked, e);
            }
            (got, hr, took, _) = read_once(&stream, &mut buffer, FIRST_CHUNK, shared);
        }
        if took >= CANCELLABLE_AFTER && !self.cancellable {
            self.cancellable = enable_cancellation();
        }
        let got = got.min(len);
        self.pos += got as u64;
        ReadDone {
            buffer,
            asked,
            got,
            hr,
            took,
            pinned: self.pinned,
        }
    }

    /// Asks a source that makes its files once the drop has returned for them. The call lasts as
    /// long as the making (a browser's download), so Cancel has to be able to interrupt it.
    fn list(&mut self, shared: &Shared) -> windows::core::Result<Vec<PathBuf>> {
        if shared.stop.load(Ordering::Relaxed) {
            return Err(E_ABORT.into());
        }
        if !self.cancellable {
            self.cancellable = enable_cancellation();
        }
        let Bodies::Later { resolved, .. } = &self.bodies else {
            return Err(E_UNEXPECTED.into());
        };
        match resolved {
            Ok(data) => listed_files(data),
            Err(hr) => Err((*hr).into()),
        }
    }

    fn save(&mut self, path: &Path, shared: &Shared) -> windows::core::Result<()> {
        let Some(Contents::Storage(storage)) = self.open.take() else {
            return Err(E_UNEXPECTED.into());
        };
        if shared.stop.load(Ordering::Relaxed) {
            return Err(E_ABORT.into());
        }
        let saved = write_storage(path, &storage);
        if shared.stop.load(Ordering::Relaxed) {
            // The worker stopped waiting (Cancel) and couldn't remove the file this held open.
            let _ = std::fs::remove_file(path);
        }
        saved
    }
}

/// One read of `len` bytes (at most the buffer's), published while it runs for the worker's
/// [`Link::watch`]. Also says whether the worker gave up on it meanwhile.
fn read_once(
    stream: &IStream,
    buffer: &mut [u8],
    len: usize,
    shared: &Shared,
) -> (usize, HRESULT, Duration, bool) {
    let len = len.min(buffer.len());
    let started = Instant::now();
    shared.reading.lock().current = Some((started, len));
    let mut got = 0u32;
    // SAFETY: `buffer` has room for `len` bytes; `got` receives the count.
    let hr = unsafe { stream.Read(buffer.as_mut_ptr().cast(), len as u32, Some(&raw mut got)) };
    let took = started.elapsed();
    let given_up = std::mem::take(&mut *shared.reading.lock()).given_up;
    (got as usize, hr, took, given_up)
}

/// Puts a stream at `pos` bytes from its start.
fn seek_to(stream: &IStream, pos: u64) -> Result<(), HRESULT> {
    let pos = i64::try_from(pos).ok().ok_or(E_UNEXPECTED)?;
    // SAFETY: seeking a live stream.
    unsafe { stream.Seek(pos, STREAM_SEEK_SET, None) }.map_err(|e| e.code())
}

/// Makes this thread's calls cancellable (`CoCancelCall`); undone when it ends (`serve`), or when
/// the guard that asked drops (`CancelsCalls`).
pub(super) fn enable_cancellation() -> bool {
    // SAFETY: plain call on this thread, paired in `serve` or `CancelsCalls`.
    unsafe { CoEnableCallCancellation(None) }.is_ok()
}
