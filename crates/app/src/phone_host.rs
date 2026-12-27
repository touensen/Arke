// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Phones and other portable devices are reached from a process of their own, `arke.exe
//! --phone-host`, which runs the WPD backend (`arke_remote::wpd`). Arke's side is [`PhoneHost`],
//! the [`Portable`] the remote hub is given on Windows.
//!
//! Windows' MTP driver can stall for minutes: after certain changes it reads everything on the
//! phone again and answers nothing else meanwhile, and a new connection waits too. A process
//! ended while one of its requests is with the driver leaves the driver stuck: the device is gone
//! until it is plugged in again (seen with a Pixel 8 Pro). Hence:
//!
//! - The host is never killed, nor put in the job that ends helpers with Arke. When Arke goes
//!   (quits, crashes or is ended) the host's input ends: it refuses what it hadn't begun,
//!   withdraws what waits on the driver ([`Portable::give_up`]), waits until what is with the
//!   driver comes back ([`GIVE_UP`] at most), closes the devices and exits.
//! - Arke waits as long as the driver may take ([`GIVE_UP`]) instead of a minute. The host tells
//!   Arke which devices are stalled ([`Answer::Stalled`]), so a folder's tab says so
//!   (`explorer/held_up.rs`) and can be left; nothing else in Arke waits for the device.
//! - The list of devices is read in Arke's own process: it asks Windows, not a device, and is
//!   read at every start. The host starts with the first request to a device.
//! - A host with nothing to do for [`IDLE`] says so ([`Answer::Bye`]) and exits; what it hadn't
//!   begun by then goes to the next host.
//! - Its log lines go to Arke's log, among them what the driver said to a withdrawal.
//!
//! Transport: `host_pipe.rs`, as the other hosts. A file's bytes go as they are, in frames of
//! [`PIECE`] bytes at most; a file written goes at most [`WINDOW`] pieces ahead of what the host
//! took. A thumbnail, some tens of KB, goes as hex in its answer.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use arke_core::format::{from_hex, hex};
use arke_remote::mtp::{Access, Device, Errand, NewFile, Object, Portable, Waiting, WriteFailure};
use arke_remote::{RemoteError, RemoteResult, TransferSink};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::host_pipe::{self, Incoming, Out};

/// Starts arke.exe as the phone host only: no window, no tray, no settings.
pub(crate) const HOST_ARG: &str = "--phone-host";
/// The longest the driver is waited for on one request: it took 13 minutes to read a full phone
/// again.
const GIVE_UP: Duration = Duration::from_mins(30);
/// Arke waits a little longer than the host, which answers once it gives up.
const ARKE_WAITS: Duration = Duration::from_secs(30 * 60 + 30);
/// A host with nothing to do for this long exits.
#[cfg(not(test))]
const IDLE: Duration = Duration::from_mins(5);
#[cfg(test)]
const IDLE: Duration = Duration::from_millis(1500);
/// After the host failed to start, how long before trying again.
const SPAWN_COOLDOWN: Duration = Duration::from_secs(60);
/// How often a request that waits for the host looks whether its caller gave up. The caller's
/// `cancelled` is a question, not an event, so it is asked while the request is under way, never
/// while the host or Arke is idle.
const POLL: Duration = Duration::from_millis(250);
/// Bytes of a file in one message.
#[cfg(not(test))]
const PIECE: usize = 256 * 1024;
/// Small in tests, so a few kilobytes take several pieces and fill the window.
#[cfg(test)]
const PIECE: usize = 1024;
/// Pieces of a file written that may be on their way to the host at once.
const WINDOW: usize = 4;

// ───────────────────────── The wire ─────────────────────────

/// A request to the host; `id` names it in the answers, and in the pieces of a file written.
#[derive(Debug, Serialize, Deserialize)]
struct Ask {
    id: u64,
    what: What,
}

#[derive(Debug, Serialize, Deserialize)]
enum What {
    List {
        device: String,
        path: String,
    },
    Stat {
        device: String,
        path: String,
    },
    Thumbnail {
        device: String,
        path: String,
    },
    Access {
        device: String,
        path: String,
    },
    CreateFolder {
        device: String,
        path: String,
    },
    Delete {
        device: String,
        path: String,
    },
    Rename {
        device: String,
        path: String,
        name: String,
    },
    MoveInto {
        device: String,
        path: String,
        folder: String,
    },
    Read {
        device: String,
        path: String,
        max: u64,
    },
    Write {
        device: String,
        path: String,
        len: u64,
        /// The original's last change, which the copy keeps.
        modified: Option<SystemTime>,
    },
    /// The file of write `id` was all sent (its pieces come in frames).
    End,
    /// Arke stopped waiting for request `id`.
    Cancel,
    /// The user left a folder of the stalled device: withdraw what only looks at it.
    GiveUp {
        device: String,
    },
}

impl What {
    /// The device a request is for; `None` for what goes with another request.
    fn device(&self) -> Option<&str> {
        match self {
            Self::List { device, .. }
            | Self::Stat { device, .. }
            | Self::Thumbnail { device, .. }
            | Self::Access { device, .. }
            | Self::CreateFolder { device, .. }
            | Self::Delete { device, .. }
            | Self::Rename { device, .. }
            | Self::MoveInto { device, .. }
            | Self::Read { device, .. }
            | Self::Write { device, .. } => Some(device),
            Self::End | Self::Cancel | Self::GiveUp { .. } => None,
        }
    }

    /// Whether it only looks at the device.
    fn errand(&self) -> Errand {
        match self {
            Self::List { .. }
            | Self::Stat { .. }
            | Self::Thumbnail { .. }
            | Self::Access { .. } => Errand::Look,
            _ => Errand::Work,
        }
    }
}

/// What the host says: the answer to request `id`, or unasked (`id` 0).
#[derive(Debug, Serialize, Deserialize)]
struct Said {
    id: u64,
    what: Answer,
}

#[derive(Debug, Serialize, Deserialize)]
enum Answer {
    Objects(Vec<Item>),
    Object(Item),
    /// A thumbnail, as hex.
    Picture(Option<String>),
    Access(Allows),
    Done,
    /// The file was read (its pieces came in frames): this many bytes.
    Read(u64),
    /// The write is begun: pieces may come.
    Ready,
    /// The host took a piece of the file written: room for another.
    Took,
    /// The file was written: the size the device has for it.
    Written(u64),
    Failed {
        error: Why,
        /// A write: the file was begun, part of it may be on the device.
        begun: bool,
    },
    /// Unasked: the devices that are stalled now ([`Portable::stalled`]).
    Stalled(Vec<String>),
    /// Unasked: a line of the host's log.
    Note(String),
    /// Unasked: the host leaves, idle; it begins nothing more.
    Bye,
}

/// An [`Object`] on the wire.
#[derive(Debug, Serialize, Deserialize)]
struct Item {
    name: String,
    is_folder: bool,
    size: u64,
    modified: Option<SystemTime>,
}

impl From<&Object> for Item {
    fn from(o: &Object) -> Self {
        Self {
            name: o.name.clone(),
            is_folder: o.is_folder,
            size: o.size,
            modified: o.modified,
        }
    }
}

impl From<Item> for Object {
    fn from(i: Item) -> Self {
        Self {
            name: i.name,
            is_folder: i.is_folder,
            size: i.size,
            modified: i.modified,
        }
    }
}

/// An [`Access`] on the wire.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one per kind of change, as Access has them"
)]
struct Allows {
    create: bool,
    delete: bool,
    rename: bool,
    moves: bool,
    free: Option<u64>,
}

impl From<Access> for Allows {
    fn from(a: Access) -> Self {
        Self {
            create: a.create,
            delete: a.delete,
            rename: a.rename,
            moves: a.moves,
            free: a.free,
        }
    }
}

impl From<Allows> for Access {
    fn from(a: Allows) -> Self {
        Self {
            create: a.create,
            delete: a.delete,
            rename: a.rename,
            moves: a.moves,
            free: a.free,
        }
    }
}

/// A [`RemoteError`] on the wire: the ones a device gives, the rest by their words.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Why {
    NotFound,
    Denied,
    Exists,
    Cancelled,
    ReadOnly,
    Unsupported,
    NoSpace,
    Incomplete,
    Locked,
    DeviceGone,
    DeviceSilent,
    Timeout,
    Lost,
    Other(String),
}

impl Why {
    fn of(error: &RemoteError) -> Self {
        match error {
            RemoteError::NotFound => Self::NotFound,
            RemoteError::Denied => Self::Denied,
            RemoteError::Exists => Self::Exists,
            RemoteError::Cancelled => Self::Cancelled,
            RemoteError::ReadOnly => Self::ReadOnly,
            RemoteError::Unsupported => Self::Unsupported,
            RemoteError::NoSpace => Self::NoSpace,
            RemoteError::Incomplete => Self::Incomplete,
            RemoteError::Locked => Self::Locked,
            RemoteError::DeviceGone => Self::DeviceGone,
            RemoteError::DeviceSilent => Self::DeviceSilent,
            RemoteError::Timeout => Self::Timeout,
            RemoteError::Lost => Self::Lost,
            RemoteError::Server(reason) => Self::Other(reason.clone()),
            other => Self::Other(other.to_string()),
        }
    }
}

impl From<Why> for RemoteError {
    fn from(why: Why) -> Self {
        match why {
            Why::NotFound => Self::NotFound,
            Why::Denied => Self::Denied,
            Why::Exists => Self::Exists,
            Why::Cancelled => Self::Cancelled,
            Why::ReadOnly => Self::ReadOnly,
            Why::Unsupported => Self::Unsupported,
            Why::NoSpace => Self::NoSpace,
            Why::Incomplete => Self::Incomplete,
            Why::Locked => Self::Locked,
            Why::DeviceGone => Self::DeviceGone,
            Why::DeviceSilent => Self::DeviceSilent,
            Why::Timeout => Self::Timeout,
            Why::Lost => Self::Lost,
            Why::Other(reason) => Self::Server(reason),
        }
    }
}

fn failed(error: RemoteError) -> Answer {
    Answer::Failed {
        error: Why::of(&error),
        begun: false,
    }
}

/// An answer that isn't the one asked for.
fn unexpected(answer: Answer) -> RemoteError {
    match answer {
        Answer::Failed { error, .. } => error.into(),
        other => RemoteError::Server(format!("the phone helper answered {other:?}")),
    }
}

// ───────────────────────── Host side ─────────────────────────

/// What the host serves from: the WPD backend, or a stand-in in tests.
trait Served: Portable {
    /// Requests not begun yet are refused from now on.
    fn close(&self) {}
    /// Whether nothing is with the driver any more.
    fn quiet(&self) -> bool {
        true
    }
    /// Closes the opened devices.
    fn release(&self) {}
    /// From now on `poke` is sent whenever [`Portable::stalled`] may have changed other than by
    /// the time passing: a request begins, or one that was stalled answers or ends. What changes
    /// by time alone is [`Self::stall_due`].
    fn watch_stalls(&self, poke: flume::Sender<()>) {
        let _ = poke;
    }
    /// When a request that is not stalled yet will count as stalled if the driver stays silent;
    /// `None` when no request waits on the driver.
    fn stall_due(&self) -> Option<Instant> {
        None
    }
}

impl Served for arke_remote::wpd::Wpd {
    fn close(&self) {
        Self::close(self);
    }
    fn quiet(&self) -> bool {
        Self::quiet(self)
    }
    fn watch_stalls(&self, poke: flume::Sender<()>) {
        Self::watch_stalls(self, poke);
    }
    fn stall_due(&self) -> Option<Instant> {
        Self::stall_due(self)
    }
    fn release(&self) {
        self.release_devices();
    }
}

/// Entry point of `arke.exe --phone-host`: serves Arke until its input ends, or none came for
/// [`IDLE`].
pub(crate) fn run() {
    crate::platform::sys::keep_stdio_private();
    host_pipe::notes::install();
    let devices = Arc::new(arke_remote::wpd::Wpd::patient(GIVE_UP));
    serve(devices, std::io::stdin(), std::io::stdout(), IDLE);
}

/// Sends what the host says.
#[derive(Clone)]
struct Sayer(flume::Sender<Out>);

impl Sayer {
    fn say(&self, id: u64, what: Answer) {
        if let Ok(mut line) = serde_json::to_string(&Said { id, what }) {
            line.push('\n');
            let _ = self.0.send(Out::Line(line));
        }
    }

    /// A piece of the file read for request `id`, in a frame.
    fn bytes(&self, id: u64, bytes: Vec<u8>) {
        let _ = self.0.send(Out::Bytes { id, bytes });
    }
}

/// The requests under way in the host.
#[derive(Default)]
struct Ledger {
    /// Told when a request begins or is done, so the host's loop looks again ([`serve`]).
    poke: Option<flume::Sender<()>>,
    waiting: Waiting,
    /// Whether each was given up on.
    cancels: HashMap<u64, Arc<AtomicBool>>,
    /// The pieces of each file being written (`None`: the end).
    writes: HashMap<u64, flume::Sender<Option<Vec<u8>>>>,
    /// The host leaves: nothing more is begun.
    leaving: bool,
}

impl Ledger {
    /// A request to `device` begins.
    fn begin(&mut self, device: &str, id: u64, errand: Errand) {
        self.waiting.add(device, id, errand);
        self.poked();
    }

    fn done(&mut self, id: u64) {
        self.waiting.remove(id);
        self.cancels.remove(&id);
        self.writes.remove(&id);
        self.poked();
    }

    /// The host's loop looks again: what it waits for may have changed.
    fn poked(&self) {
        if let Some(poke) = &self.poke {
            // Ignored: a poke is already waiting when the queue is full.
            let _ = poke.try_send(());
        }
    }

    /// Arke is gone: everything under way is given up on.
    fn cancel_all(&mut self) {
        self.leaving = true;
        for flag in self.cancels.values() {
            flag.store(true, Ordering::Release);
        }
        self.writes.clear();
    }
}

/// Serves requests from `input` until it ends, or until nothing came for `idle`; then waits for
/// what is with the driver ([`finish`]).
fn serve<R, W>(devices: Arc<dyn Served>, input: R, output: W, idle: Duration)
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let (out_tx, writer) = host_pipe::start_writer(output, "phone-host-out");
    let say = Sayer(out_tx.clone());
    host_pipe::notes::send_with({
        let say = say.clone();
        move |text| say.say(0, Answer::Note(text))
    });
    // What the loop below sleeps on: a poke wakes it when a request begins or is done, when a
    // stall may have begun or ended, and when Arke's input ends.
    let (poke, poked) = flume::bounded::<()>(1);
    let ledger = Arc::new(Mutex::new(Ledger {
        poke: Some(poke.clone()),
        ..Ledger::default()
    }));
    devices.watch_stalls(poke.clone());
    let input_ended = Arc::new(AtomicBool::new(false));
    let reading = {
        let (devices, ledger, say, input_ended) = (
            Arc::clone(&devices),
            Arc::clone(&ledger),
            say.clone(),
            Arc::clone(&input_ended),
        );
        std::thread::Builder::new()
            .name("phone-host-in".into())
            .spawn(move || {
                host_pipe::each_incoming::<Ask, _>(input, |incoming| {
                    match incoming {
                        Incoming::Message(ask) => take(&devices, &ledger, &say, ask),
                        // A piece of a file being written.
                        Incoming::Bytes { id, bytes } => {
                            if let Some(pieces) = ledger.lock().writes.get(&id) {
                                let _ = pieces.send(Some(bytes));
                            }
                        }
                    }
                    true
                });
                input_ended.store(true, Ordering::Release);
                let _ = poke.try_send(());
            })
    };
    if let Err(err) = reading {
        log::warn!("phone host: cannot read requests: {err}");
        input_ended.store(true, Ordering::Release);
    }
    let mut stalled: Vec<String> = Vec::new();
    let mut busy_at = Instant::now();
    loop {
        let mut now: Vec<String> = ledger.lock().waiting.devices();
        now.retain(|device| devices.stalled(device));
        now.sort();
        if now != stalled {
            say.say(0, Answer::Stalled(now.clone()));
            stalled = now;
        }
        if input_ended.load(Ordering::Acquire) {
            break;
        }
        if !ledger.lock().waiting.is_empty() || !devices.quiet() {
            busy_at = Instant::now();
        } else if busy_at.elapsed() >= idle {
            // Decided under the ledger's lock, which every request is taken under: one that
            // comes after this is never begun, and Arke gives it to the next host.
            let leave = {
                let mut ledger = ledger.lock();
                let leave = ledger.waiting.is_empty();
                ledger.leaving = leave;
                leave
            };
            if leave {
                say.say(0, Answer::Bye);
                break;
            }
        }
        // Asleep until something changes: a poke, or the time a stall would begin, or the time
        // the host has been idle long enough to leave. Nothing is looked at in between.
        let wake_at = devices
            .stall_due()
            .map_or(busy_at + idle, |due| due.min(busy_at + idle));
        if poked.recv_deadline(wake_at).is_ok() {
            // A request began or ended: that is not idle.
            busy_at = Instant::now();
        }
    }
    finish(&*devices, &ledger, &poked);
    host_pipe::notes::stop();
    let _ = out_tx.send(Out::End);
    if let Some(writer) = writer {
        let _ = writer.join();
    }
}

/// Takes one line from Arke.
fn take(devices: &Arc<dyn Served>, ledger: &Arc<Mutex<Ledger>>, say: &Sayer, ask: Ask) {
    let id = ask.id;
    match ask.what {
        What::End => {
            if let Some(pieces) = ledger.lock().writes.get(&id) {
                let _ = pieces.send(None);
            }
        }
        What::Cancel => {
            let mut ledger = ledger.lock();
            if let Some(flag) = ledger.cancels.get(&id) {
                flag.store(true, Ordering::Release);
            }
            // A write waiting for its next piece stops at once.
            ledger.writes.remove(&id);
        }
        What::GiveUp { device } => {
            // Withdrawing what waits on the device would also cut short a transfer or a change.
            if ledger.lock().waiting.all_looks(&device) {
                log::info!("portable device: left while stalled, withdrawing what waits on it");
                devices.give_up(&device);
            } else {
                log::info!("portable device: left while stalled; a transfer or change waits too");
            }
        }
        what => {
            let Some(device) = what.device().map(str::to_owned) else {
                return;
            };
            let cancelled = Arc::new(AtomicBool::new(false));
            let pieces = {
                let mut ledger = ledger.lock();
                if ledger.leaving {
                    // Never begun: Arke asks the next host.
                    return;
                }
                ledger.begin(&device, id, what.errand());
                ledger.cancels.insert(id, Arc::clone(&cancelled));
                let pieces = matches!(what, What::Write { .. }).then(|| {
                    let (tx, rx) = flume::unbounded();
                    ledger.writes.insert(id, tx);
                    rx
                });
                drop(ledger);
                pieces
            };
            let (devices, ledger_for_job, say_for_job) =
                (Arc::clone(devices), Arc::clone(ledger), say.clone());
            let spawned = std::thread::Builder::new()
                .name("phone-host-ask".into())
                .spawn(move || {
                    let said = answer(&*devices, id, what, &cancelled, pieces, &say_for_job);
                    say_for_job.say(id, said);
                    ledger_for_job.lock().done(id);
                });
            if let Err(err) = spawned {
                say.say(id, failed(RemoteError::Server(err.to_string())));
                ledger.lock().done(id);
            }
        }
    }
}

/// Does request `id` and says how it went.
fn answer(
    devices: &dyn Served,
    id: u64,
    what: What,
    cancelled: &Arc<AtomicBool>,
    pieces: Option<flume::Receiver<Option<Vec<u8>>>>,
    say: &Sayer,
) -> Answer {
    let done = |result: RemoteResult<()>| result.map_or_else(failed, |()| Answer::Done);
    match what {
        What::List { device, path } => devices.list(&device, &path).map_or_else(failed, |o| {
            Answer::Objects(o.iter().map(Item::from).collect())
        }),
        What::Stat { device, path } => devices
            .stat(&device, &path)
            .map_or_else(failed, |o| Answer::Object(Item::from(&o))),
        What::Thumbnail { device, path } => devices
            .thumbnail(&device, &path)
            .map_or_else(failed, |p| Answer::Picture(p.map(|bytes| hex(&bytes)))),
        What::Access { device, path } => devices
            .access(&device, &path)
            .map_or_else(failed, |a| Answer::Access(a.into())),
        What::CreateFolder { device, path } => done(devices.create_folder(&device, &path)),
        What::Delete { device, path } => done(devices.delete(&device, &path)),
        What::Rename { device, path, name } => done(devices.rename(&device, &path, &name)),
        What::MoveInto {
            device,
            path,
            folder,
        } => done(devices.move_into(&device, &path, &folder)),
        What::Read { device, path, max } => {
            let mut out = Chunks {
                id,
                say: say.clone(),
            };
            let sink = Flag(Arc::clone(cancelled));
            devices
                .read(&device, &path, &mut out, max, &sink)
                .map_or_else(failed, Answer::Read)
        }
        What::Write {
            device,
            path,
            len,
            modified,
        } => {
            let Some(pieces) = pieces else {
                return failed(RemoteError::Unsupported);
            };
            say.say(id, Answer::Ready);
            let mut reader = Pieces {
                from: pieces,
                id,
                say: say.clone(),
                held: Vec::new(),
                at: 0,
            };
            let sink = Flag(Arc::clone(cancelled));
            let file = NewFile { len, modified };
            match devices.write(&device, &path, &mut reader, file, &sink) {
                Ok(size) => Answer::Written(size),
                Err(WriteFailure { error, begun }) => Answer::Failed {
                    error: Why::of(&error),
                    begun,
                },
            }
        }
        What::End | What::Cancel | What::GiveUp { .. } => failed(RemoteError::Unsupported),
    }
}

/// Arke is gone, or the host leaves: what wasn't begun is refused, what waits on the driver is
/// withdrawn, and what is with it is waited for, so the driver is never left with a request of a
/// process that ended. Then the devices are closed.
fn finish(devices: &dyn Served, ledger: &Mutex<Ledger>, poked: &flume::Receiver<()>) {
    devices.close();
    let waiting = {
        let mut ledger = ledger.lock();
        ledger.cancel_all();
        ledger.waiting.devices()
    };
    for device in &waiting {
        devices.give_up(device);
    }
    let until = Instant::now() + GIVE_UP;
    while !(ledger.lock().waiting.is_empty() && devices.quiet()) {
        if Instant::now() >= until {
            log::warn!("phone host: a request is still with the driver; leaving it");
            break;
        }
        // Poked when a request is done and when the backend has nothing left to do.
        let _ = poked.recv_deadline(until);
    }
    devices.release();
    let until = Instant::now() + Duration::from_secs(5);
    while !devices.quiet() && Instant::now() < until {
        let _ = poked.recv_deadline(until);
    }
}

/// A request's cancel, as a transfer looks at it.
struct Flag(Arc<AtomicBool>);

impl TransferSink for Flag {
    fn cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
    fn add_bytes(&self, _: u64) {}
}

/// Sends a file read to Arke, piece by piece.
struct Chunks {
    id: u64,
    say: Sayer,
}

impl Write for Chunks {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        for piece in buf.chunks(PIECE) {
            self.say.bytes(self.id, piece.to_vec());
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A file written, as its pieces come from Arke; each one taken makes room for another.
struct Pieces {
    /// Where the pieces come from; `None` ends the file.
    from: flume::Receiver<Option<Vec<u8>>>,
    id: u64,
    say: Sayer,
    held: Vec<u8>,
    at: usize,
}

impl Read for Pieces {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.at == self.held.len() {
            match self.from.recv() {
                Ok(Some(piece)) => {
                    self.say.say(self.id, Answer::Took);
                    self.held = piece;
                    self.at = 0;
                }
                Ok(None) => return Ok(0),
                Err(_) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "Arke stopped sending the file",
                    ));
                }
            }
        }
        let n = (self.held.len() - self.at).min(buf.len());
        buf[..n].copy_from_slice(&self.held[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

// ───────────────────────── Arke side ─────────────────────────

/// What Arke and the thread that reads the host's answers share.
#[derive(Default)]
struct Shared {
    /// Who waits for the answers to each request.
    waiters: Mutex<HashMap<u64, flume::Sender<Got>>>,
    /// The devices the host said are stalled.
    stalled: Mutex<Vec<String>>,
    /// The host said it leaves: what it hadn't begun may go to the next one.
    bye: AtomicBool,
    /// The host ended.
    ended: AtomicBool,
}

/// What came for a request: an answer, or a piece of the file read.
enum Got {
    Answer(Answer),
    Bytes(Vec<u8>),
}

/// A running host.
struct Link {
    pid: u32,
    /// To the host's input. Dropped with the link, which ends the input: the host then finishes
    /// what it has and exits by itself.
    out: flume::Sender<Out>,
    shared: Arc<Shared>,
}

impl Link {
    fn say(&self, id: u64, what: What) {
        if let Ok(mut line) = serde_json::to_string(&Ask { id, what }) {
            line.push('\n');
            let _ = self.out.send(Out::Line(line));
        }
    }

    /// A piece of the file of write `id`, in a frame.
    fn bytes(&self, id: u64, bytes: Vec<u8>) {
        let _ = self.out.send(Out::Bytes { id, bytes });
    }

    /// Nobody waits for request `id` any more.
    fn forget(&self, id: u64) {
        self.shared.waiters.lock().remove(&id);
    }
}

/// How a wait for the host ended.
enum Heard {
    Answer(Answer),
    /// A piece of the file read.
    Bytes(Vec<u8>),
    /// The host ended.
    Ended,
    /// No answer in [`ARKE_WAITS`]: the host is told the request was given up on.
    Silent,
    /// The caller gave up: the host is told.
    Cancelled,
}

/// Waits for the next answer to request `id`, looking every [`POLL`] whether the caller gave up.
fn wait(
    link: &Link,
    id: u64,
    answers: &flume::Receiver<Got>,
    cancelled: &dyn Fn() -> bool,
) -> Heard {
    let until = Instant::now() + ARKE_WAITS;
    loop {
        if cancelled() {
            link.say(id, What::Cancel);
            link.forget(id);
            return Heard::Cancelled;
        }
        match answers.recv_timeout(POLL) {
            Ok(Got::Answer(answer)) => return Heard::Answer(answer),
            Ok(Got::Bytes(bytes)) => return Heard::Bytes(bytes),
            Err(flume::RecvTimeoutError::Disconnected) => return Heard::Ended,
            Err(flume::RecvTimeoutError::Timeout) if Instant::now() >= until => {
                link.say(id, What::Cancel);
                link.forget(id);
                return Heard::Silent;
            }
            Err(flume::RecvTimeoutError::Timeout) => {}
        }
    }
}

/// Phones and other portable devices, through the host (see the module docs).
pub(crate) struct PhoneHost {
    /// Reads the list of devices in this process: it asks Windows, not a device.
    lister: Arc<dyn Portable>,
    link: Mutex<Option<Arc<Link>>>,
    next_id: AtomicU64,
    /// Until when not to try starting a host again.
    blocked_until: Mutex<Option<Instant>>,
}

impl PhoneHost {
    /// Touches no device, and starts no host until a device is asked for something.
    pub(crate) fn new() -> Self {
        Self::with_lister(Arc::new(arke_remote::wpd::Wpd::new()))
    }

    fn with_lister(lister: Arc<dyn Portable>) -> Self {
        Self {
            lister,
            link: Mutex::new(None),
            next_id: AtomicU64::new(0),
            blocked_until: Mutex::new(None),
        }
    }

    /// The running host, started when there is none.
    fn link(&self) -> RemoteResult<Arc<Link>> {
        let mut link = self.link.lock();
        if let Some(running) = link
            .as_ref()
            .filter(|l| !l.shared.ended.load(Ordering::Acquire))
        {
            return Ok(Arc::clone(running));
        }
        if self
            .blocked_until
            .lock()
            .is_some_and(|t| Instant::now() < t)
        {
            return Err(RemoteError::Server("the phone helper can't start".into()));
        }
        let started = Instant::now();
        match spawn() {
            Ok(running) => {
                log::info!(
                    "phone host {} started in {} ms",
                    running.pid,
                    started.elapsed().as_millis()
                );
                let running = Arc::new(running);
                *link = Some(Arc::clone(&running));
                drop(link);
                Ok(running)
            }
            Err(err) => {
                drop(link);
                log::warn!(
                    "phone host can't start: {err} (code {})",
                    crate::platform::os_code(&err)
                );
                *self.blocked_until.lock() = Some(Instant::now() + SPAWN_COOLDOWN);
                Err(RemoteError::Server(err.to_string()))
            }
        }
    }

    /// Sends a request; the host, its number, and where its answers come.
    fn send(&self, what: What) -> RemoteResult<(Arc<Link>, u64, flume::Receiver<Got>)> {
        let link = self.link()?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = flume::unbounded();
        link.shared.waiters.lock().insert(id, tx);
        // Ended just now: the waiters were let go before this one came.
        if link.shared.ended.load(Ordering::Acquire) {
            link.forget(id);
        }
        link.say(id, what);
        Ok((link, id, rx))
    }

    /// One request and its one answer. A request the host hadn't begun when it left is asked
    /// again of the next host; one it may have done part of is asked again only if it only looks.
    fn ask(&self, errand: Errand, what: &dyn Fn() -> What) -> RemoteResult<Answer> {
        for attempt in 0..2 {
            let (link, id, answers) = self.send(what())?;
            match wait(&link, id, &answers, &|| false) {
                Heard::Answer(answer) => {
                    link.forget(id);
                    return Ok(answer);
                }
                Heard::Bytes(_) => {
                    link.say(id, What::Cancel);
                    link.forget(id);
                    return Err(RemoteError::Server("the phone helper sent bytes".into()));
                }
                Heard::Silent => return Err(RemoteError::DeviceSilent),
                Heard::Cancelled => return Err(RemoteError::Cancelled),
                Heard::Ended => {
                    let again = link.shared.bye.load(Ordering::Acquire)
                        || (errand == Errand::Look && attempt == 0);
                    if !again {
                        return Err(RemoteError::Lost);
                    }
                }
            }
        }
        Err(RemoteError::Lost)
    }

    /// The host's process (tests).
    #[cfg(test)]
    fn pid(&self) -> Option<u32> {
        self.link
            .lock()
            .as_ref()
            .filter(|l| !l.shared.ended.load(Ordering::Acquire))
            .map(|l| l.pid)
    }
}

/// Starts a host: not in the job that ends helpers with Arke, and at normal priority, as files are
/// copied through it.
fn spawn() -> std::io::Result<Link> {
    const STAND_IN: host_pipe::StandIn = host_pipe::StandIn {
        test: "phone_host::tests::host_child",
        env: "ARKE_PHONE_HOST_CHILD",
    };
    // ARKE_TEST_HOST_BLOCKED simulates a machine that blocks child processes.
    if std::env::var_os("ARKE_TEST_HOST_BLOCKED").is_some() {
        return Err(std::io::Error::other("blocked (test)"));
    }
    let mut command = host_pipe::host_command(&[HOST_ARG], &STAND_IN)?;
    let mut child = crate::platform::sys::without_console(&mut command).spawn()?;
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(std::io::Error::other("no pipes to the phone host"));
    };
    // Ends, closing the host's input, once the link is dropped.
    let (out, _writer) = host_pipe::start_writer(stdin, "phone-host-write");
    let shared = Arc::new(Shared::default());
    let heard = Arc::clone(&shared);
    let gone = Arc::clone(&shared);
    let to_waiter = move |id: u64, got: Got| {
        if let Some(waiter) = heard.waiters.lock().get(&id) {
            let _ = waiter.send(got);
        }
    };
    let stalled_now = Arc::clone(&shared);
    host_pipe::on_incoming(
        stdout,
        "phone-host-read",
        move |incoming: Incoming<Said>| {
            match incoming {
                Incoming::Bytes { id, bytes } => to_waiter(id, Got::Bytes(bytes)),
                Incoming::Message(said) => match said.what {
                    Answer::Note(text) => log::info!("phone host: {text}"),
                    Answer::Stalled(devices) => *stalled_now.stalled.lock() = devices,
                    Answer::Bye => stalled_now.bye.store(true, Ordering::Release),
                    what => to_waiter(said.id, Got::Answer(what)),
                },
            }
            true
        },
        move || {
            gone.ended.store(true, Ordering::Release);
            gone.stalled.lock().clear();
            // Everyone still waiting hears that it ended.
            gone.waiters.lock().clear();
        },
    )?;
    Ok(Link {
        pid: child.id(),
        out,
        shared,
    })
}

/// Reads until `buf` is full or `reader` ends; the bytes read.
fn fill(reader: &mut dyn Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match reader.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// How a write ended, from the host's last answer.
fn written(link: &Link, id: u64, answer: Answer) -> Result<u64, WriteFailure> {
    link.forget(id);
    match answer {
        Answer::Written(size) => Ok(size),
        Answer::Failed { error, begun } => Err(WriteFailure {
            error: error.into(),
            begun,
        }),
        other => Err(WriteFailure::after(unexpected(other))),
    }
}

impl Portable for PhoneHost {
    fn devices(&self) -> RemoteResult<Vec<Device>> {
        self.lister.devices()
    }

    fn list(&self, device: &str, path: &str) -> RemoteResult<Vec<Object>> {
        let what = || What::List {
            device: device.to_owned(),
            path: path.to_owned(),
        };
        match self.ask(Errand::Look, &what)? {
            Answer::Objects(items) => Ok(items.into_iter().map(Object::from).collect()),
            other => Err(unexpected(other)),
        }
    }

    fn stat(&self, device: &str, path: &str) -> RemoteResult<Object> {
        let what = || What::Stat {
            device: device.to_owned(),
            path: path.to_owned(),
        };
        match self.ask(Errand::Look, &what)? {
            Answer::Object(item) => Ok(item.into()),
            other => Err(unexpected(other)),
        }
    }

    fn thumbnail(&self, device: &str, path: &str) -> RemoteResult<Option<Vec<u8>>> {
        let what = || What::Thumbnail {
            device: device.to_owned(),
            path: path.to_owned(),
        };
        match self.ask(Errand::Look, &what)? {
            Answer::Picture(picture) => Ok(picture.and_then(|text| from_hex(&text))),
            other => Err(unexpected(other)),
        }
    }

    fn read(
        &self,
        device: &str,
        path: &str,
        out: &mut dyn Write,
        max: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<u64> {
        let cancelled = || sink.cancelled();
        for attempt in 0..2 {
            let (link, id, answers) = self.send(What::Read {
                device: device.to_owned(),
                path: path.to_owned(),
                max,
            })?;
            let mut copied = 0u64;
            loop {
                match wait(&link, id, &answers, &cancelled) {
                    Heard::Bytes(bytes) => {
                        if let Err(err) = out.write_all(&bytes) {
                            link.say(id, What::Cancel);
                            link.forget(id);
                            return Err(err.into());
                        }
                        copied += bytes.len() as u64;
                        sink.add_bytes(bytes.len() as u64);
                    }
                    Heard::Answer(Answer::Read(_)) => {
                        link.forget(id);
                        return Ok(copied);
                    }
                    Heard::Answer(other) => {
                        link.forget(id);
                        return Err(unexpected(other));
                    }
                    Heard::Cancelled => return Err(RemoteError::Cancelled),
                    Heard::Silent => return Err(RemoteError::DeviceSilent),
                    Heard::Ended => {
                        // Read again from the start only when nothing came yet.
                        let again = copied == 0
                            && (link.shared.bye.load(Ordering::Acquire) || attempt == 0);
                        if !again {
                            return Err(RemoteError::Lost);
                        }
                        break;
                    }
                }
            }
        }
        Err(RemoteError::Lost)
    }

    fn access(&self, device: &str, path: &str) -> RemoteResult<Access> {
        let what = || What::Access {
            device: device.to_owned(),
            path: path.to_owned(),
        };
        match self.ask(Errand::Look, &what)? {
            Answer::Access(allows) => Ok(allows.into()),
            other => Err(unexpected(other)),
        }
    }

    fn create_folder(&self, device: &str, path: &str) -> RemoteResult<()> {
        let what = || What::CreateFolder {
            device: device.to_owned(),
            path: path.to_owned(),
        };
        match self.ask(Errand::Work, &what)? {
            Answer::Done => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    fn write(
        &self,
        device: &str,
        path: &str,
        reader: &mut dyn Read,
        file: NewFile,
        sink: &dyn TransferSink,
    ) -> Result<u64, WriteFailure> {
        let len = file.len;
        let cancelled = || sink.cancelled();
        // Begun once the host says it is ready; a host that left before that never had it.
        let mut begun = None;
        for attempt in 0..2 {
            let (link, id, answers) = self
                .send(What::Write {
                    device: device.to_owned(),
                    path: path.to_owned(),
                    len,
                    modified: file.modified,
                })
                .map_err(WriteFailure::before)?;
            match wait(&link, id, &answers, &cancelled) {
                Heard::Answer(Answer::Ready) => {
                    begun = Some((link, id, answers));
                    break;
                }
                Heard::Answer(other) => return written(&link, id, other),
                Heard::Bytes(_) => {
                    link.say(id, What::Cancel);
                    link.forget(id);
                    return Err(WriteFailure::after(RemoteError::Server(
                        "the phone helper sent bytes".into(),
                    )));
                }
                Heard::Cancelled => return Err(WriteFailure::before(RemoteError::Cancelled)),
                // It may still begin the file.
                Heard::Silent => return Err(WriteFailure::after(RemoteError::DeviceSilent)),
                Heard::Ended if attempt == 0 && link.shared.bye.load(Ordering::Acquire) => {}
                Heard::Ended => return Err(WriteFailure::before(RemoteError::Lost)),
            }
        }
        let Some((link, id, answers)) = begun else {
            return Err(WriteFailure::before(RemoteError::Lost));
        };
        let stop = |error: RemoteError| -> Result<u64, WriteFailure> {
            link.say(id, What::Cancel);
            link.forget(id);
            Err(WriteFailure::after(error))
        };
        let mut buf = vec![0u8; PIECE];
        let mut left = len;
        let mut ahead = 0usize;
        while left > 0 {
            if sink.cancelled() {
                return stop(RemoteError::Cancelled);
            }
            while ahead >= WINDOW {
                match wait(&link, id, &answers, &cancelled) {
                    Heard::Answer(Answer::Took) => ahead -= 1,
                    Heard::Answer(other) => return written(&link, id, other),
                    Heard::Bytes(_) => {
                        return stop(RemoteError::Server("the phone helper sent bytes".into()));
                    }
                    Heard::Cancelled => return Err(WriteFailure::after(RemoteError::Cancelled)),
                    Heard::Silent => return Err(WriteFailure::after(RemoteError::DeviceSilent)),
                    Heard::Ended => return Err(WriteFailure::after(RemoteError::Lost)),
                }
            }
            let want = usize::try_from(left).map_or(PIECE, |left| left.min(PIECE));
            let n = match fill(reader, &mut buf[..want]) {
                Ok(n) => n,
                Err(err) => return stop(err.into()),
            };
            if n == 0 {
                // Shorter than said: the device is told it ended, and refuses it as incomplete.
                break;
            }
            link.bytes(id, buf[..n].to_vec());
            ahead += 1;
            left -= n as u64;
            sink.add_bytes(n as u64);
        }
        link.say(id, What::End);
        loop {
            match wait(&link, id, &answers, &|| false) {
                Heard::Answer(Answer::Took) => {}
                Heard::Answer(other) => return written(&link, id, other),
                Heard::Silent | Heard::Cancelled | Heard::Bytes(_) => {
                    return Err(WriteFailure::after(RemoteError::DeviceSilent));
                }
                Heard::Ended => return Err(WriteFailure::after(RemoteError::Lost)),
            }
        }
    }

    fn delete(&self, device: &str, path: &str) -> RemoteResult<()> {
        let what = || What::Delete {
            device: device.to_owned(),
            path: path.to_owned(),
        };
        match self.ask(Errand::Work, &what)? {
            Answer::Done => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    fn rename(&self, device: &str, path: &str, name: &str) -> RemoteResult<()> {
        let what = || What::Rename {
            device: device.to_owned(),
            path: path.to_owned(),
            name: name.to_owned(),
        };
        match self.ask(Errand::Work, &what)? {
            Answer::Done => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    fn move_into(&self, device: &str, path: &str, folder: &str) -> RemoteResult<()> {
        let what = || What::MoveInto {
            device: device.to_owned(),
            path: path.to_owned(),
            folder: folder.to_owned(),
        };
        match self.ask(Errand::Work, &what)? {
            Answer::Done => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    /// As the host last said; memory only.
    fn stalled(&self, device: &str) -> bool {
        self.link.lock().as_ref().is_some_and(|link| {
            !link.shared.ended.load(Ordering::Acquire)
                && link.shared.stalled.lock().iter().any(|d| d == device)
        })
    }

    /// Told to the host, if one runs; it withdraws only what looks (`Waiting::all_looks`).
    fn give_up(&self, device: &str) {
        let link = self.link.lock().clone();
        if let Some(link) = link {
            link.say(
                0,
                What::GiveUp {
                    device: device.to_owned(),
                },
            );
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use arke_remote::NoProgress;
    use arke_remote::testing_mtp::{FakeDevices, Node};

    use super::*;

    const PHONE: &str = "phone";

    fn plugged() -> FakeDevices {
        let devices = FakeDevices::default();
        devices.plug(
            PHONE,
            "Phone",
            Node::folder([(
                "Internal",
                Node::folder([
                    ("DCIM", Node::folder([("a.jpg", Node::file(b"jpeg bytes"))])),
                    ("Download", Node::folder([])),
                    ("hang", Node::folder([])),
                    ("slow", Node::folder([("b.txt", Node::file(b"b"))])),
                ]),
            )]),
        );
        devices
    }

    /// The devices the host process serves from in tests: a fake phone whose `/Internal/hang`
    /// stalls until given up on (as a withdrawn request returns) and whose `/Internal/slow`
    /// takes a moment to list.
    struct StandInDevices {
        devices: FakeDevices,
        stalled: AtomicBool,
        given_up: AtomicBool,
        poke: Mutex<Option<flume::Sender<()>>>,
    }

    impl Portable for StandInDevices {
        fn devices(&self) -> RemoteResult<Vec<Device>> {
            self.devices.devices()
        }
        fn list(&self, device: &str, path: &str) -> RemoteResult<Vec<Object>> {
            if path == "/Internal/hang" {
                self.stalled.store(true, Ordering::Release);
                self.poke();
                let until = Instant::now() + Duration::from_secs(20);
                while !self.given_up.load(Ordering::Acquire) && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(20));
                }
                self.stalled.store(false, Ordering::Release);
                self.poke();
                return Err(RemoteError::Cancelled);
            }
            if path == "/Internal/slow" {
                std::thread::sleep(Duration::from_millis(1500));
            }
            self.devices.list(device, path)
        }
        fn stat(&self, device: &str, path: &str) -> RemoteResult<Object> {
            self.devices.stat(device, path)
        }
        fn read(
            &self,
            device: &str,
            path: &str,
            out: &mut dyn Write,
            max: u64,
            sink: &dyn TransferSink,
        ) -> RemoteResult<u64> {
            self.devices.read(device, path, out, max, sink)
        }
        fn access(&self, device: &str, path: &str) -> RemoteResult<Access> {
            self.devices.access(device, path)
        }
        fn create_folder(&self, device: &str, path: &str) -> RemoteResult<()> {
            self.devices.create_folder(device, path)
        }
        fn write(
            &self,
            device: &str,
            path: &str,
            reader: &mut dyn Read,
            file: NewFile,
            sink: &dyn TransferSink,
        ) -> Result<u64, WriteFailure> {
            self.devices.write(device, path, reader, file, sink)
        }
        fn delete(&self, device: &str, path: &str) -> RemoteResult<()> {
            self.devices.delete(device, path)
        }
        fn stalled(&self, device: &str) -> bool {
            device == PHONE && self.stalled.load(Ordering::Acquire)
        }
        fn give_up(&self, _device: &str) {
            self.given_up.store(true, Ordering::Release);
        }
    }

    impl StandInDevices {
        /// Tells the host's loop that [`Portable::stalled`] changed, as the real backend does.
        fn poke(&self) {
            if let Some(poke) = self.poke.lock().as_ref() {
                let _ = poke.try_send(());
            }
        }
    }

    impl Served for StandInDevices {
        fn watch_stalls(&self, poke: flume::Sender<()>) {
            *self.poke.lock() = Some(poke);
        }
    }

    /// The host process in tests: the test binary started by `host_pipe::host_command` runs only
    /// this.
    #[test]
    #[ignore = "started by the phone host tests as their host process"]
    #[expect(
        clippy::print_stdout,
        reason = "ends the harness's line so answers start on their own"
    )]
    fn host_child() {
        if std::env::var_os("ARKE_PHONE_HOST_CHILD").is_some() {
            println!();
            let devices = Arc::new(StandInDevices {
                devices: plugged(),
                stalled: AtomicBool::new(false),
                given_up: AtomicBool::new(false),
                poke: Mutex::new(None),
            });
            serve(devices, std::io::stdin(), std::io::stdout(), IDLE);
            std::process::exit(0);
        }
    }

    fn host() -> PhoneHost {
        PhoneHost::with_lister(Arc::new(plugged()))
    }

    fn names(objects: &[Object]) -> Vec<&str> {
        objects.iter().map(|o| o.name.as_str()).collect()
    }

    /// Everything a device is asked goes through the host process and comes back as asked; the
    /// list of devices doesn't start one.
    #[test]
    fn a_device_is_reached_through_the_host() {
        let host = host();
        assert_eq!(host.devices().unwrap().len(), 1);
        assert!(host.pid().is_none(), "the device list starts no host");
        let dcim = host.list(PHONE, "/Internal/DCIM").unwrap();
        assert_eq!(names(&dcim), ["a.jpg"]);
        assert!(host.pid().is_some());
        assert_eq!(host.stat(PHONE, "/Internal/DCIM/a.jpg").unwrap().size, 10);
        let mut bytes = Vec::new();
        let read = host.read(
            PHONE,
            "/Internal/DCIM/a.jpg",
            &mut bytes,
            1 << 20,
            &NoProgress,
        );
        assert_eq!(read.unwrap(), 10);
        assert_eq!(bytes, b"jpeg bytes");
        assert!(host.access(PHONE, "/Internal").unwrap().create);

        // A file bigger than a piece and the window of pieces ahead, every byte value in it, and
        // what looks like a frame or a message: it goes in frames as it is, both ways.
        let mut big = b"\x01bytes 9 9\n{\"id\":3,\"what\":\"Done\"}\n".to_vec();
        big.extend((0..PIECE * (WINDOW + 2) + 7).map(|i| u8::try_from(i % 251).unwrap()));
        let len = big.len() as u64;
        let taken = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        let file = NewFile {
            len,
            modified: Some(taken),
        };
        let size = host
            .write(
                PHONE,
                "/Internal/Download/big.bin",
                &mut &big[..],
                file,
                &NoProgress,
            )
            .unwrap();
        assert_eq!(size, len);
        let mut back = Vec::new();
        host.read(
            PHONE,
            "/Internal/Download/big.bin",
            &mut back,
            u64::MAX,
            &NoProgress,
        )
        .unwrap();
        assert!(back == big, "the file came back as written");

        host.create_folder(PHONE, "/Internal/Download/new").unwrap();
        assert!(matches!(
            host.create_folder(PHONE, "/Internal/Download/new"),
            Err(RemoteError::Exists)
        ));
        host.delete(PHONE, "/Internal/Download/new").unwrap();
        assert!(matches!(
            host.stat(PHONE, "/Internal/Download/new"),
            Err(RemoteError::NotFound)
        ));
        assert!(matches!(
            host.list("other", "/"),
            Err(RemoteError::DeviceGone)
        ));
    }

    /// A stalled device is told to Arke while the request waits; giving up on it reaches the
    /// host, which withdraws it, and the request ends as cancelled. Other devices aren't stalled.
    #[test]
    fn a_stall_is_told_and_giving_up_withdraws_it() {
        let host = Arc::new(host());
        let asking = Arc::clone(&host);
        let listing = std::thread::spawn(move || asking.list(PHONE, "/Internal/hang"));
        let deadline = Instant::now() + Duration::from_secs(10);
        while !host.stalled(PHONE) {
            assert!(Instant::now() < deadline, "the stall wasn't told");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!host.stalled("other"));
        host.give_up(PHONE);
        assert!(matches!(
            listing.join().unwrap(),
            Err(RemoteError::Cancelled)
        ));
        let deadline = Instant::now() + Duration::from_secs(10);
        while host.stalled(PHONE) {
            assert!(Instant::now() < deadline, "still told as stalled");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// When Arke goes while a request is with the device, the host isn't ended with it: it waits
    /// until the request is answered, then exits by itself.
    #[test]
    fn the_host_outlasts_arke_until_its_request_returns() {
        let mut command = host_pipe::host_command(
            &[HOST_ARG],
            &host_pipe::StandIn {
                test: "phone_host::tests::host_child",
                env: "ARKE_PHONE_HOST_CHILD",
            },
        )
        .unwrap();
        let mut child = command.spawn().unwrap();
        let pid = child.id();
        let mut stdin = child.stdin.take().unwrap();
        let answers =
            host_pipe::read_replies::<Said, _>(child.stdout.take().unwrap(), "test-read").unwrap();
        let ask = serde_json::to_string(&Ask {
            id: 1,
            what: What::List {
                device: PHONE.into(),
                path: "/Internal/slow".into(),
            },
        })
        .unwrap();
        writeln!(stdin, "{ask}").unwrap();
        stdin.flush().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        // Arke goes: the host's input ends.
        drop(stdin);
        std::thread::sleep(Duration::from_millis(600));
        assert!(
            crate::platform::sys::process_alive(pid),
            "the host waits for its request"
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while crate::platform::sys::process_alive(pid) {
            assert!(Instant::now() < deadline, "the host didn't exit");
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.wait();
        let listed = loop {
            let said = answers
                .recv_timeout(Duration::from_secs(5))
                .expect("the request was answered");
            if said.id == 1 {
                break said;
            }
        };
        assert!(
            matches!(&listed.what, Answer::Objects(items) if items.len() == 1),
            "{listed:?}"
        );
    }

    /// A host with nothing to do exits; the next request starts another without losing it.
    #[test]
    fn an_idle_host_leaves_and_the_next_request_starts_another() {
        let host = host();
        assert_eq!(names(&host.list(PHONE, "/Internal").unwrap()).len(), 4);
        let first = host.pid().expect("a host");
        let deadline = Instant::now() + Duration::from_secs(10);
        while crate::platform::sys::process_alive(first) {
            assert!(Instant::now() < deadline, "the idle host didn't exit");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(names(&host.list(PHONE, "/Internal").unwrap()).len(), 4);
        assert_ne!(host.pid(), Some(first));
    }

    /// Errors cross the process boundary as what they are.
    #[test]
    fn errors_keep_their_kind_on_the_wire() {
        for error in [
            RemoteError::NotFound,
            RemoteError::Locked,
            RemoteError::DeviceGone,
            RemoteError::DeviceSilent,
            RemoteError::Cancelled,
            RemoteError::NoSpace,
        ] {
            let shown = error.to_string();
            let back: RemoteError = Why::of(&error).into();
            assert_eq!(back.to_string(), shown);
        }
        let back: RemoteError = Why::of(&RemoteError::Server("odd".into())).into();
        assert!(matches!(back, RemoteError::Server(reason) if reason == "odd"));
    }
}
