// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! [`Portable`] over Windows Portable Devices (#292): the WPD API, Windows' own interface to
//! phones and cameras over MTP. See `mtp.rs` for what it does and doesn't do, and `wpd/change.rs`
//! for the changes (#737).
//!
//! WPD is COM. Everything runs on one thread of its own in the multithreaded apartment: MTP
//! does one thing at a time anyway, and the opened devices and the object ids learnt so far live
//! there. Callers hand it jobs and wait with a timeout ([`STEP_TIMEOUT`]); a file comes back in
//! chunks, each with its own timeout ([`CHUNK_TIMEOUT`]), so a big video isn't cut short and a
//! stuck device doesn't hang the caller. A file written goes the other way, chunk by chunk.
//!
//! Windows' MTP driver can stall for minutes: it reads everything on the phone again (after
//! certain changes) and answers nothing else meanwhile. [`Pulse`] notes when the driver last
//! answered, so a stall is told apart from a big folder ([`Wpd::stalled`]). Arke runs this in a
//! process of its own (`phone_host.rs`, [`Wpd::patient`]), which waits as long as the driver
//! does: a process ended while a request is with the driver leaves the driver stuck until the
//! phone is plugged in again.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use arke_core::wide;
use parking_lot::Mutex;
use windows::Win32::Devices::PortableDevices::{
    E_WPD_DEVICE_NOT_OPEN, IPortableDevice, IPortableDeviceContent, IPortableDeviceKeyCollection,
    IPortableDeviceManager, IPortableDeviceProperties, IPortableDeviceValues, PortableDeviceFTM,
    PortableDeviceKeyCollection, PortableDeviceManager, PortableDeviceValues,
    WPD_CLIENT_DESIRED_ACCESS, WPD_CLIENT_NAME, WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE,
    WPD_CONTENT_TYPE_FOLDER, WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT, WPD_DEVICE_OBJECT_ID,
    WPD_FUNCTIONAL_CATEGORY_STORAGE, WPD_FUNCTIONAL_OBJECT_CATEGORY, WPD_OBJECT_CONTENT_TYPE,
    WPD_OBJECT_DATE_MODIFIED, WPD_OBJECT_ID, WPD_OBJECT_NAME, WPD_OBJECT_ORIGINAL_FILE_NAME,
    WPD_OBJECT_SIZE, WPD_RESOURCE_DEFAULT, WPD_RESOURCE_THUMBNAIL,
};
use windows::Win32::Foundation::{E_ACCESSDENIED, FILETIME, GENERIC_READ, PROPERTYKEY, SYSTEMTIME};
use windows::Win32::Storage::FileSystem::SECURITY_IMPERSONATION;
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    IStream, STGM_READ,
};
use windows::Win32::System::Variant::VT_DATE;
use windows::core::{GUID, HRESULT, PCWSTR, PWSTR};

use crate::error::{RemoteError, RemoteResult};
use crate::hub::TransferSink;
use crate::mtp::{
    Access, Commands, Device, DeviceInfo, NewFile, Object, Portable, STALL_AFTER, WriteFailure,
    child_path, device_key, is_portable, segments,
};

/// One request to a device: listing a big folder over MTP can take a minute, after
/// [`bulk::SILENCE`] on a device that doesn't answer when asked for all of it at once.
const STEP_TIMEOUT: Duration = Duration::from_secs(60 + bulk::SILENCE.as_secs());
/// One chunk of a file.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(30);
/// Children asked for at a time while listing.
const BATCH: usize = 64;
/// The most read of the thumbnail a device has for a file; they are some tens of KB.
const MAX_THUMBNAIL: u64 = 4 * 1024 * 1024;

mod bulk;
mod change;

/// MTP response 0x2009 (invalid object handle) as WPD hands it over. Some devices answer it for an
/// object they listed, when asked for its file name or id; they do answer for the rest.
const INVALID_OBJECT_HANDLE: HRESULT = HRESULT(0x8004_2009_u32.cast_signed());

/// Whether a failed property read is worth asking again with fewer properties.
fn retry_plainer(code: HRESULT) -> bool {
    code == INVALID_OBJECT_HANDLE
}

/// Devices that went away: unplugged, or the phone left "File transfer".
const GONE: [HRESULT; 4] = [
    E_WPD_DEVICE_NOT_OPEN,
    // ERROR_DEVICE_NOT_CONNECTED, ERROR_GEN_FAILURE, ERROR_NOT_FOUND
    HRESULT(0x8007_048F_u32.cast_signed()),
    HRESULT(0x8007_001F_u32.cast_signed()),
    HRESULT(0x8007_0490_u32.cast_signed()),
];

type Job = Box<dyn FnOnce(&mut State) + Send>;

/// How often a wait for the WPD thread looks whether its caller gave up.
const POLL: Duration = Duration::from_millis(250);

/// The WPD backend; cheap to share, the work happens on its thread.
pub struct Wpd {
    jobs: flume::Sender<Job>,
    /// Jobs handed over and not yet done.
    in_flight: Arc<AtomicUsize>,
    /// What the WPD thread is waiting for now.
    pulse: Arc<Pulse>,
    /// The opened devices' interfaces, to withdraw what waits on them ([`Wpd::give_up`]).
    handles: Arc<Mutex<HashMap<String, Handles>>>,
    /// Set by [`Wpd::close`]: jobs not begun yet touch no device.
    closing: Arc<AtomicBool>,
    /// How long a caller waits for one request, and for one chunk of a file.
    wait: Duration,
    chunk_wait: Duration,
}

impl Wpd {
    /// Starts the WPD thread. Touches no device until asked.
    pub fn new() -> Self {
        Self::start(STEP_TIMEOUT, CHUNK_TIMEOUT)
    }

    /// As [`Self::new`], but a caller waits up to `wait` for each request and each chunk: for a
    /// process that serves Arke and outlasts a stalled driver (`phone_host.rs`), where Arke
    /// itself says how long it waits.
    pub fn patient(wait: Duration) -> Self {
        Self::start(wait, wait)
    }

    fn start(wait: Duration, chunk_wait: Duration) -> Self {
        let (jobs, rx) = flume::unbounded::<Job>();
        let in_flight = Arc::new(AtomicUsize::new(0));
        let pulse = Arc::new(Pulse::default());
        let handles = Arc::new(Mutex::new(HashMap::new()));
        let closing = Arc::new(AtomicBool::new(false));
        let shared = (
            Arc::clone(&pulse),
            Arc::clone(&handles),
            Arc::clone(&closing),
        );
        let done = Arc::clone(&in_flight);
        let spawned = std::thread::Builder::new()
            .name("wpd".into())
            .spawn(move || {
                // SAFETY: first COM call on this thread, which stays in the MTA for its life.
                let joined = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                if let Err(err) = joined.ok() {
                    log::warn!("portable devices: cannot join the MTA: {err}");
                    return;
                }
                let (pulse, handles, closing) = shared;
                let mut state = State {
                    pulse,
                    handles,
                    closing,
                    ..State::default()
                };
                for job in rx {
                    job(&mut state);
                    if done.fetch_sub(1, Ordering::AcqRel) == 1 {
                        // Quiet now: whoever waits for that is told.
                        state.pulse.poke();
                    }
                }
            });
        if let Err(err) = spawned {
            log::warn!("portable devices: cannot start the thread: {err}");
        }
        Self {
            jobs,
            in_flight,
            pulse,
            handles,
            closing,
            wait,
            chunk_wait,
        }
    }

    /// Hands `job` to the WPD thread; false when that thread couldn't start.
    fn send(&self, job: Job) -> bool {
        self.in_flight.fetch_add(1, Ordering::AcqRel);
        if self.jobs.send(job).is_err() {
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
            return false;
        }
        true
    }

    /// Runs `job` on the WPD thread and waits for it, [`STEP_TIMEOUT`] (or the patient wait) at
    /// most.
    fn run<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut State) -> RemoteResult<T> + Send + 'static,
    ) -> RemoteResult<T> {
        let (tx, rx) = flume::bounded(1);
        let sent = self.send(Box::new(move |state| {
            let _ = tx.send(job(state));
        }));
        if !sent {
            // The WPD thread couldn't start.
            return Err(RemoteError::DeviceGone);
        }
        rx.recv_timeout(self.wait)
            .unwrap_or(Err(RemoteError::DeviceSilent))
    }

    /// From now on requests not begun yet are refused ([`RemoteError::Cancelled`]) without
    /// touching a device: the process is ending, and only what is with the driver is waited for.
    pub fn close(&self) {
        self.closing.store(true, Ordering::Release);
    }

    /// Whether nothing is with the driver or waiting for the WPD thread.
    pub fn quiet(&self) -> bool {
        self.in_flight.load(Ordering::Acquire) == 0
    }

    /// From now on `poke` is sent when [`Portable::stalled`] may have changed other than by time
    /// passing (a request begins, or one that was stalled answers or ends) and when the last job
    /// is done ([`Self::quiet`]). What changes by time alone is [`Self::stall_due`]. So the caller
    /// can sleep instead of asking every so often.
    pub fn watch_stalls(&self, poke: flume::Sender<()>) {
        *self.pulse.poke.lock() = Some(poke);
    }

    /// When a request that waits on the driver now counts as stalled if the driver stays silent;
    /// `None` when none waits on it (or it already counts).
    pub fn stall_due(&self) -> Option<Instant> {
        self.pulse.due()
    }

    /// Closes the opened devices, after what was handed over before: the driver is told this
    /// process is done with them, rather than finding out when it ends.
    pub fn release_devices(&self) {
        let _ = self.send(Box::new(|state| {
            state.handles.lock().clear();
            state.open.clear();
        }));
    }
}

/// What the WPD thread is waiting for: which device's request is under way, and since when the
/// driver has not answered. Not counted: the time it waits for the caller (the next piece of a
/// file being written, or room for the last one read).
#[derive(Default)]
pub(crate) struct Pulse {
    /// The device, and when the driver last answered (`None`: waiting for the caller).
    busy: Mutex<Option<(String, Option<Instant>)>>,
    /// When the requests waiting on the device were withdrawn ([`Wpd::give_up`]), until the one
    /// under way returns.
    withdrawn: Mutex<Option<Instant>>,
    /// Told when [`Self::stalled`] may have changed other than by time ([`Wpd::watch_stalls`]).
    poke: Mutex<Option<flume::Sender<()>>>,
}

impl Pulse {
    /// A request to `device` begins.
    fn begin(&self, device: &str) {
        *self.busy.lock() = Some((device.to_owned(), Some(Instant::now())));
        // The first deadline is for whoever sleeps until one.
        self.poke();
    }

    /// The driver answered; waiting on it again from now.
    pub(crate) fn beat(&self) {
        let changes = self.busy.lock().as_mut().is_some_and(|(_, since)| {
            // Pokes only when the waiting changes meaning: a stalled device answers, or the wait
            // starts again after the caller's. An answer in time just moves the deadline later,
            // which whoever sleeps until it finds out when it comes.
            let changes = since.is_none_or(|at| at.elapsed() >= STALL_AFTER);
            *since = Some(Instant::now());
            changes
        });
        if changes {
            self.poke();
        }
    }

    /// Waiting for the caller, not the driver, until the next [`Self::beat`].
    pub(crate) fn pause(&self) {
        let was_stalled = self
            .busy
            .lock()
            .as_mut()
            .and_then(|(_, since)| since.take())
            .is_some_and(|at| at.elapsed() >= STALL_AFTER);
        if was_stalled {
            self.poke();
        }
    }

    /// The request is done.
    fn end(&self) {
        let was_stalled = self
            .busy
            .lock()
            .take()
            .and_then(|(_, since)| since)
            .is_some_and(|at| at.elapsed() >= STALL_AFTER);
        if was_stalled {
            self.poke();
        }
    }

    /// Tells whoever [`Wpd::watch_stalls`] was given that [`Self::stalled`] may have changed.
    fn poke(&self) {
        if let Some(poke) = self.poke.lock().as_ref() {
            // Ignored: a poke is already waiting when the queue is full.
            let _ = poke.try_send(());
        }
    }

    /// When a request that waits on the driver now will count as stalled, if the driver stays
    /// silent; `None` when none waits on it, or it already does.
    fn due(&self) -> Option<Instant> {
        let (_, since) = self.busy.lock().clone()?;
        let due = since? + STALL_AFTER;
        (Instant::now() < due).then_some(due)
    }

    /// Whether a request to `device` has waited on the driver for [`STALL_AFTER`].
    fn stalled(&self, device: &str) -> bool {
        matches!(&*self.busy.lock(), Some((busy, Some(since)))
            if busy == device && since.elapsed() >= STALL_AFTER)
    }
}

/// An opened device's interfaces, kept beside it so another thread can withdraw what waits on
/// them: a call to the driver blocks the thread that made it.
#[derive(Clone)]
struct Handles {
    device: IPortableDevice,
    content: IPortableDeviceContent,
    properties: IPortableDeviceProperties,
}

// SAFETY: the interfaces live in the multithreaded apartment, where any thread of it may call
// them; the only thread they are sent to joins the MTA before it does ([`Wpd::give_up`]).
unsafe impl Send for Handles {}

impl Handles {
    /// Asks the driver to withdraw what is waiting on the device, through each interface a
    /// request may be waiting on, and logs what each said.
    fn cancel(&self) {
        // SAFETY: a COM call from a thread in the MTA, where the interface lives.
        let device = unsafe { self.device.Cancel() };
        // SAFETY: as above.
        let content = unsafe { self.content.Cancel() };
        // SAFETY: as above.
        let properties = unsafe { self.properties.Cancel() };
        let said = |result: &windows::core::Result<()>| match result {
            Ok(()) => "S_OK".to_owned(),
            Err(err) => format!("{:?} {}", err.code(), err.message()),
        };
        log::info!(
            "portable device: requests withdrawn; device {}, content {}, properties {}",
            said(&device),
            said(&content),
            said(&properties)
        );
    }
}

impl Default for Wpd {
    fn default() -> Self {
        Self::new()
    }
}

impl Portable for Wpd {
    fn devices(&self) -> RemoteResult<Vec<Device>> {
        self.run(State::devices)
    }

    fn list(&self, device: &str, path: &str) -> RemoteResult<Vec<Object>> {
        let (device, path) = (device.to_owned(), path.to_owned());
        self.run(move |state| {
            state.on(&device, |open| {
                let parent = open.resolve(&path)?;
                let at_root = segments(&path).is_empty();
                let children = open.children(&parent, &path)?;
                Ok(children
                    .into_iter()
                    // The device root also lists functional objects that hold no files.
                    .filter(|o| !at_root || o.storage)
                    .map(|o| o.object)
                    .collect())
            })
        })
    }

    fn stat(&self, device: &str, path: &str) -> RemoteResult<Object> {
        let (device, path) = (device.to_owned(), path.to_owned());
        self.run(move |state| {
            state.on(&device, |open| {
                let names = segments(&path);
                let Some((name, parent)) = names.split_last() else {
                    return Ok(Object {
                        name: String::new(),
                        is_folder: true,
                        size: 0,
                        modified: None,
                    });
                };
                let parent_path = format!("/{}", parent.join("/"));
                let parent_id = open.resolve(&parent_path)?;
                open.children(&parent_id, &parent_path)?
                    .into_iter()
                    .find(|o| o.object.name == *name)
                    .map(|o| o.object)
                    .ok_or(RemoteError::NotFound)
            })
        })
    }

    fn thumbnail(&self, device: &str, path: &str) -> RemoteResult<Option<Vec<u8>>> {
        let (device, path) = (device.to_owned(), path.to_owned());
        self.run(move |state| {
            state.on(&device, |open| {
                let id = open.resolve(&path)?;
                let mut picture = Vec::new();
                let read = open.stream(
                    &id,
                    &WPD_RESOURCE_THUMBNAIL,
                    MAX_THUMBNAIL,
                    &mut |mut chunk| {
                        picture.append(&mut chunk);
                        true
                    },
                );
                match read {
                    Ok(()) => Ok((!picture.is_empty()).then_some(picture)),
                    // The device says in its own ways that a file has none.
                    Err(
                        RemoteError::Server(_) | RemoteError::NotFound | RemoteError::Unsupported,
                    ) => Ok(None),
                    Err(err) => Err(err),
                }
            })
        })
    }

    fn read(
        &self,
        device: &str,
        path: &str,
        out: &mut dyn Write,
        max: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<u64> {
        // The WPD thread reads and hands chunks over; dropping the receiver (cancel, timeout)
        // stops it at its next chunk.
        let (tx, rx) = flume::bounded::<RemoteResult<Vec<u8>>>(4);
        let (device, path) = (device.to_owned(), path.to_owned());
        let sent = self.send(Box::new(move |state| {
            let streamed = state.on(&device, |open| {
                let id = open.resolve(&path)?;
                open.stream(&id, &WPD_RESOURCE_DEFAULT, max, &mut |chunk| {
                    tx.send(Ok(chunk)).is_ok()
                })
            });
            if let Err(err) = streamed {
                let _ = tx.send(Err(err));
            }
        }));
        if !sent {
            return Err(RemoteError::DeviceGone);
        }
        let mut copied = 0u64;
        loop {
            match wait_on(&rx, self.chunk_wait, &|| sink.cancelled()) {
                Waited::Got(Ok(chunk)) => {
                    out.write_all(&chunk)?;
                    copied += chunk.len() as u64;
                    sink.add_bytes(chunk.len() as u64);
                }
                Waited::Got(Err(err)) => return Err(err),
                Waited::Ended => return Ok(copied),
                Waited::Silent => return Err(RemoteError::DeviceSilent),
                Waited::Cancelled => return Err(RemoteError::Cancelled),
            }
        }
    }

    fn access(&self, device: &str, path: &str) -> RemoteResult<Access> {
        let (device, path) = (device.to_owned(), path.to_owned());
        self.run(move |state| state.on(&device, |open| open.access(&path)))
    }

    fn create_folder(&self, device: &str, path: &str) -> RemoteResult<()> {
        let (device, path) = (device.to_owned(), path.to_owned());
        self.run(move |state| state.on(&device, |open| open.create_folder(&path)))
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
        // This thread reads the file and hands it over in chunks; the WPD thread writes them.
        // Dropping `pieces` before `Piece::End` (cancel, a local read failing) has the WPD thread
        // abandon the file.
        let (pieces, taken) = flume::bounded::<change::Piece>(4);
        let (said, heard) = flume::bounded::<change::Said>(2);
        let (device, path) = (device.to_owned(), path.to_owned());
        let sent = self.send(Box::new(move |state| {
            let written = state.on(&device, |open| Ok(open.write(&path, file, &said, &taken)));
            // Not opened: nothing was begun.
            let ended = written.unwrap_or_else(|err| Err(WriteFailure::before(err)));
            if matches!(&ended, Err(failed) if matches!(failed.error, RemoteError::DeviceGone)) {
                // Opened afresh next time, as `State::on` does for the other requests.
                state.forget_open(&device);
            }
            let _ = said.send(change::Said::Done(ended));
        }));
        if !sent {
            return Err(WriteFailure::before(RemoteError::DeviceGone));
        }
        let cancelled = || sink.cancelled();
        let chunk = match wait_on(&heard, self.wait, &cancelled) {
            Waited::Got(change::Said::Ready(chunk)) => chunk,
            Waited::Got(change::Said::Done(ended)) => return ended,
            // The file may be begun any moment now: what it left is removed as for one begun.
            Waited::Cancelled => return Err(WriteFailure::after(RemoteError::Cancelled)),
            Waited::Ended | Waited::Silent => {
                return Err(WriteFailure::after(RemoteError::DeviceSilent));
            }
        };
        let mut buf = vec![0u8; chunk];
        let mut left = len;
        while left > 0 {
            if sink.cancelled() {
                return Err(WriteFailure::after(RemoteError::Cancelled));
            }
            let want = usize::try_from(left).map_or(chunk, |left| left.min(chunk));
            let n = change::fill(reader, &mut buf[..want])
                .map_err(|e| WriteFailure::after(e.into()))?;
            if n == 0 {
                // Shorter than said: the device is told it ended, and refuses it as incomplete.
                break;
            }
            let piece = change::Piece::Bytes(buf[..n].to_vec());
            match send_on(&pieces, piece, self.chunk_wait, &cancelled) {
                Waited::Got(()) => {}
                Waited::Cancelled => return Err(WriteFailure::after(RemoteError::Cancelled)),
                // The WPD thread stopped, or the device takes nothing; its answer says why.
                Waited::Ended | Waited::Silent => break,
            }
            left -= n as u64;
            sink.add_bytes(n as u64);
        }
        let _ = send_on(&pieces, change::Piece::End, self.chunk_wait, &cancelled);
        drop(pieces);
        match wait_on(&heard, self.wait, &|| false) {
            Waited::Got(change::Said::Done(ended)) => ended,
            Waited::Got(change::Said::Ready(_))
            | Waited::Ended
            | Waited::Silent
            | Waited::Cancelled => Err(WriteFailure::after(RemoteError::DeviceSilent)),
        }
    }

    fn stalled(&self, device: &str) -> bool {
        self.pulse.stalled(device)
    }

    fn give_up(&self, device: &str) {
        let Some(handles) = self.handles.lock().get(device).cloned() else {
            return;
        };
        *self.pulse.withdrawn.lock() = Some(Instant::now());
        // On a thread of its own: the call may block as the driver's other calls do.
        let spawned = std::thread::Builder::new()
            .name("wpd-cancel".into())
            .spawn(move || {
                // SAFETY: first COM call on this new thread, which joins the MTA, where the
                // device's interfaces live.
                let joined = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                if let Err(err) = joined.ok() {
                    log::warn!("portable devices: cannot withdraw requests: {err}");
                    return;
                }
                handles.cancel();
            });
        if let Err(err) = spawned {
            log::warn!("portable devices: cannot withdraw requests: {err}");
        }
    }

    fn delete(&self, device: &str, path: &str) -> RemoteResult<()> {
        let (device, path) = (device.to_owned(), path.to_owned());
        self.run(move |state| state.on(&device, |open| open.delete(&path)))
    }

    fn rename(&self, device: &str, path: &str, name: &str) -> RemoteResult<()> {
        let (device, path, name) = (device.to_owned(), path.to_owned(), name.to_owned());
        self.run(move |state| state.on(&device, |open| open.rename(&path, &name)))
    }

    fn move_into(&self, device: &str, path: &str, folder: &str) -> RemoteResult<()> {
        let (device, path, folder) = (device.to_owned(), path.to_owned(), folder.to_owned());
        self.run(move |state| state.on(&device, |open| open.move_into(&path, &folder)))
    }
}

/// How a wait for the WPD thread ended.
enum Waited<T> {
    Got(T),
    /// The other side is gone.
    Ended,
    /// Nothing within the time allowed.
    Silent,
    /// The caller gave up.
    Cancelled,
}

/// Waits up to `limit` for what `rx` brings, looking every [`POLL`] whether the caller gave up.
fn wait_on<T: 'static>(
    rx: &flume::Receiver<T>,
    limit: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Waited<T> {
    let until = Instant::now() + limit;
    loop {
        if cancelled() {
            return Waited::Cancelled;
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Waited::Silent;
        }
        match rx.recv_timeout(left.min(POLL)) {
            Ok(got) => return Waited::Got(got),
            Err(flume::RecvTimeoutError::Disconnected) => return Waited::Ended,
            Err(flume::RecvTimeoutError::Timeout) => {}
        }
    }
}

/// Sends `item` on `tx`, waiting up to `limit` for room, looking every [`POLL`] whether the
/// caller gave up.
fn send_on<T: Send + 'static>(
    tx: &flume::Sender<T>,
    item: T,
    limit: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Waited<()> {
    let until = Instant::now() + limit;
    let mut item = item;
    loop {
        if cancelled() {
            return Waited::Cancelled;
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Waited::Silent;
        }
        match tx.send_timeout(item, left.min(POLL)) {
            Ok(()) => return Waited::Got(()),
            Err(flume::SendTimeoutError::Disconnected(_)) => return Waited::Ended,
            Err(flume::SendTimeoutError::Timeout(back)) => item = back,
        }
    }
}

/// What lives on the WPD thread.
#[derive(Default)]
struct State {
    manager: Option<IPortableDeviceManager>,
    /// Device key -> PnP id, from the last device list.
    ids: HashMap<String, String>,
    /// Opened devices by key.
    open: HashMap<String, Open>,
    /// Shared with [`Wpd`]: see there.
    pulse: Arc<Pulse>,
    handles: Arc<Mutex<HashMap<String, Handles>>>,
    closing: Arc<AtomicBool>,
}

impl State {
    fn manager(&mut self) -> RemoteResult<IPortableDeviceManager> {
        if let Some(manager) = &self.manager {
            return Ok(manager.clone());
        }
        // SAFETY: plain COM activation on this MTA thread.
        let manager: IPortableDeviceManager =
            unsafe { CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER) }
                .map_err(wpd_error)?;
        self.manager = Some(manager.clone());
        Ok(manager)
    }

    fn devices(&mut self) -> RemoteResult<Vec<Device>> {
        let manager = self.manager()?;
        let mut ids = Vec::new();
        // The two-call pattern: count, then that many ids, each freed after copying.
        // SAFETY: a COM call on the WPD thread.
        unsafe { manager.RefreshDeviceList() }.map_err(wpd_error)?;
        let mut count = 0u32;
        // SAFETY: a null buffer only asks for the count, written to a valid out pointer.
        unsafe { manager.GetDevices(std::ptr::null_mut(), &raw mut count) }.map_err(wpd_error)?;
        let mut raw = vec![PWSTR::null(); count as usize];
        // SAFETY: `raw` has room for `count` ids; the out pointer is valid.
        unsafe { manager.GetDevices(raw.as_mut_ptr(), &raw mut count) }.map_err(wpd_error)?;
        for id in raw.into_iter().take(count as usize) {
            // SAFETY: each id is a NUL-terminated string the call allocated.
            if let Ok(text) = unsafe { id.to_string() } {
                ids.push(text);
            }
            // SAFETY: the id was allocated with CoTaskMemAlloc for this caller and is not used
            // after this.
            unsafe { CoTaskMemFree(Some(id.0.cast_const().cast())) };
        }
        let mut out = Vec::new();
        self.ids.clear();
        for id in ids {
            // Disk volumes WPD also lists are drives, shown under This PC already (#437).
            if !is_portable(&DeviceInfo { pnp_id: id.clone() }) {
                continue;
            }
            let friendly = Told::FriendlyName.of(&manager, &id);
            // Of the first name alone, so that favorites keep leading to the device.
            let key = device_key(friendly.as_deref().unwrap_or(&id), &id);
            // Some phones give none (#2956).
            let name = friendly
                .or_else(|| Told::Description.of(&manager, &id))
                .or_else(|| Told::Manufacturer.of(&manager, &id))
                // The hub has a word for it, in the language used.
                .unwrap_or_default();
            self.ids.insert(key.clone(), id);
            out.push(Device { key, name });
        }
        // Devices gone since are closed.
        self.open.retain(|key, _| out.iter().any(|d| d.key == *key));
        self.handles
            .lock()
            .retain(|key, _| out.iter().any(|d| d.key == *key));
        Ok(out)
    }

    /// Closes the device `key`; the next request opens it afresh.
    fn forget_open(&mut self, key: &str) {
        self.handles.lock().remove(key);
        self.open.remove(key);
    }

    /// Runs `f` on the opened device `key`, opening it first; a device that went away is
    /// forgotten so the next request opens it afresh. Noted in the [`Pulse`] while it runs.
    fn on<T>(
        &mut self,
        key: &str,
        f: impl FnOnce(&mut Open) -> RemoteResult<T>,
    ) -> RemoteResult<T> {
        if self.closing.load(Ordering::Acquire) {
            return Err(RemoteError::Cancelled);
        }
        self.pulse.begin(key);
        let result = self.on_begun(key, f);
        self.pulse.end();
        let withdrawn = self.pulse.withdrawn.lock().take();
        if let Some(withdrawn) = withdrawn {
            // What the driver did with a request it was asked to withdraw ([`Wpd::give_up`]).
            log::info!(
                "portable device: the request under way when they were withdrawn ended {} ms \
                 later: {}",
                withdrawn.elapsed().as_millis(),
                result
                    .as_ref()
                    .err()
                    .map_or_else(|| "done".to_owned(), |e| format!("{e:?}"))
            );
        }
        result
    }

    fn on_begun<T>(
        &mut self,
        key: &str,
        f: impl FnOnce(&mut Open) -> RemoteResult<T>,
    ) -> RemoteResult<T> {
        if !self.open.contains_key(key) {
            if !self.ids.contains_key(key) {
                self.devices()?;
            }
            let id = self.ids.get(key).ok_or(RemoteError::DeviceGone)?.clone();
            let opened = Open::new(&id, Arc::clone(&self.pulse))?;
            self.handles.lock().insert(key.to_owned(), opened.handles());
            self.open.insert(key.to_owned(), opened);
        }
        let open = self.open.get_mut(key).ok_or(RemoteError::DeviceGone)?;
        let result = f(open);
        if matches!(result, Err(RemoteError::DeviceGone)) {
            self.forget_open(key);
        }
        result
    }
}

/// What Windows tells of a device without opening it.
#[derive(Clone, Copy)]
enum Told {
    FriendlyName,
    Description,
    Manufacturer,
}

impl Told {
    /// Of the device `id`; `None` when there is nothing to read.
    fn of(self, manager: &IPortableDeviceManager, id: &str) -> Option<String> {
        let id = wide(id);
        let id = PCWSTR(id.as_ptr());
        let mut len = 0u32;
        // The two-call pattern: the length, then a buffer of the size asked for.
        // SAFETY: `id` is NUL-terminated and outlives the call; a null buffer only asks for the
        // length.
        unsafe { self.ask(manager, id, PWSTR::null(), &raw mut len) }.ok()?;
        let mut buf = vec![0u16; len as usize + 1];
        // SAFETY: `id` is NUL-terminated and outlives the call; `buf` has room for `len`
        // characters.
        unsafe { self.ask(manager, id, PWSTR(buf.as_mut_ptr()), &raw mut len) }.ok()?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let text = String::from_utf16_lossy(&buf[..end]);
        (!text.trim().is_empty()).then(|| text.trim().to_owned())
    }

    /// # Safety
    /// `id` is NUL-terminated, and `text` is null or has room for `len` characters.
    unsafe fn ask(
        self,
        manager: &IPortableDeviceManager,
        id: PCWSTR,
        text: PWSTR,
        len: *mut u32,
    ) -> windows::core::Result<()> {
        match self {
            // SAFETY: as the caller promises.
            Self::FriendlyName => unsafe { manager.GetDeviceFriendlyName(id, text, len) },
            // SAFETY: as above.
            Self::Description => unsafe { manager.GetDeviceDescription(id, text, len) },
            // SAFETY: as above.
            Self::Manufacturer => unsafe { manager.GetDeviceManufacturer(id, text, len) },
        }
    }
}

/// A child object as listed.
struct Child {
    id: String,
    object: Object,
    /// A storage (what the device root holds).
    storage: bool,
}

/// An opened device.
struct Open {
    device: IPortableDevice,
    content: IPortableDeviceContent,
    properties: IPortableDeviceProperties,
    keys: IPortableDeviceKeyCollection,
    /// `keys` without the file name and id, for the objects a device fails to answer `keys` for.
    plain_keys: IPortableDeviceKeyCollection,
    /// Whether a folder's properties are asked for at once ([`bulk`]); not once that failed.
    bulk: bool,
    /// Object ids by path, learnt while listing.
    ids: HashMap<String, String>,
    /// The folders whose items `ids` has all of, as last listed: a name not among them is free.
    listed: HashSet<String>,
    /// The commands the device has for changes, once asked.
    commands: Option<Commands>,
    /// Told each time the driver answers ([`Pulse::beat`]).
    pulse: Arc<Pulse>,
}

impl Open {
    fn new(pnp_id: &str, pulse: Arc<Pulse>) -> RemoteResult<Self> {
        // Where only reading is allowed, asking for more is refused: then it is opened for that
        // (#2960), as Microsoft's page on `IPortableDevice::Open` says to.
        let device = Self::connect(pnp_id, false)
            .or_else(|refused| {
                if refused.code() != E_ACCESSDENIED {
                    return Err(refused);
                }
                log::info!("portable device: refused, opening it to read only");
                Self::connect(pnp_id, true)
            })
            .inspect_err(|error| log::warn!("portable device: couldn't open it: {error:?}"))
            .map_err(wpd_error)?;
        pulse.beat();
        // SAFETY: a COM call on the WPD thread.
        let content = unsafe { device.Content() }.map_err(wpd_error)?;
        // SAFETY: a COM call on the WPD thread.
        let properties = unsafe { content.Properties() }.map_err(wpd_error)?;
        // SAFETY: plain COM activation on the WPD thread.
        let keys: IPortableDeviceKeyCollection =
            unsafe { CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER) }
                .map_err(wpd_error)?;
        // SAFETY: plain COM activation on the WPD thread.
        let plain_keys: IPortableDeviceKeyCollection =
            unsafe { CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER) }
                .map_err(wpd_error)?;
        for key in [
            WPD_OBJECT_ID,
            WPD_OBJECT_ORIGINAL_FILE_NAME,
            WPD_OBJECT_NAME,
            WPD_OBJECT_CONTENT_TYPE,
            WPD_OBJECT_SIZE,
            WPD_OBJECT_DATE_MODIFIED,
            WPD_FUNCTIONAL_OBJECT_CATEGORY,
        ] {
            // SAFETY: a COM call on the WPD thread; key outlives it.
            unsafe { keys.Add(&raw const key) }.map_err(wpd_error)?;
            if key != WPD_OBJECT_ID && key != WPD_OBJECT_ORIGINAL_FILE_NAME {
                // SAFETY: a COM call on the WPD thread; key outlives it.
                unsafe { plain_keys.Add(&raw const key) }.map_err(wpd_error)?;
            }
        }
        // SAFETY: a static NUL-terminated string.
        let root = unsafe { WPD_DEVICE_OBJECT_ID.to_string() }.unwrap_or_default();
        log::info!("portable device opened");
        Ok(Self {
            device,
            content,
            properties,
            keys,
            plain_keys,
            bulk: true,
            ids: HashMap::from([("/".to_owned(), root)]),
            listed: HashSet::new(),
            commands: None,
            pulse,
        })
    }

    /// The device `pnp_id`, opened to be read and written, or only read (`reads`).
    fn connect(pnp_id: &str, reads: bool) -> windows::core::Result<IPortableDevice> {
        let id = wide(pnp_id);
        // SAFETY: plain COM activation on the WPD thread.
        let device: IPortableDevice =
            unsafe { CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER) }?;
        // SAFETY: plain COM activation on the WPD thread.
        let client: IPortableDeviceValues =
            unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER) }?;
        // SAFETY: a COM call on the WPD thread; the key and the string are static.
        unsafe { client.SetStringValue(&WPD_CLIENT_NAME, windows::core::w!("Arke")) }?;
        // Some drivers act as the user who asks, and refuse who doesn't let them.
        // SAFETY: a COM call on the WPD thread; the key is static.
        unsafe {
            client.SetUnsignedIntegerValue(
                &WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE,
                SECURITY_IMPERSONATION.0,
            )
        }?;
        if reads {
            // SAFETY: as above.
            unsafe { client.SetUnsignedIntegerValue(&WPD_CLIENT_DESIRED_ACCESS, GENERIC_READ.0) }?;
        }
        // SAFETY: a COM call on the WPD thread; id is NUL-terminated and outlives it.
        unsafe { device.Open(PCWSTR(id.as_ptr()), &client) }?;
        Ok(device)
    }

    /// Its interfaces, for another thread to withdraw what waits on them.
    fn handles(&self) -> Handles {
        Handles {
            device: self.device.clone(),
            content: self.content.clone(),
            properties: self.properties.clone(),
        }
    }

    /// The object id at `path`, listing the folders above it that weren't listed yet.
    fn resolve(&mut self, path: &str) -> RemoteResult<String> {
        let names = segments(path);
        let mut at = "/".to_owned();
        let mut id = self.ids.get(&at).cloned().ok_or(RemoteError::NotFound)?;
        for name in names {
            let next = if at == "/" {
                format!("/{name}")
            } else {
                format!("{at}/{name}")
            };
            if !self.ids.contains_key(&next) {
                self.children(&id, &at)?;
            }
            id = self.ids.get(&next).cloned().ok_or(RemoteError::NotFound)?;
            at = next;
        }
        Ok(id)
    }

    /// The children of the object `parent` (at `path`), remembering their ids.
    fn children(&mut self, parent: &str, path: &str) -> RemoteResult<Vec<Child>> {
        let started = Instant::now();
        let parent_w = wide(parent);
        let mut ids = Vec::new();
        // SAFETY: a COM call on the WPD thread; parent_w is NUL-terminated and outlives it.
        let objects = unsafe { self.content.EnumObjects(0, PCWSTR(parent_w.as_ptr()), None) }
            .map_err(wpd_error)?;
        loop {
            let mut batch = [PWSTR::null(); BATCH];
            let mut fetched = 0u32;
            // SAFETY: a COM call on the WPD thread; batch has room for BATCH ids.
            let hr = unsafe { objects.Next(&mut batch, &raw mut fetched) };
            self.pulse.beat();
            for id in batch.iter().take(fetched as usize) {
                // SAFETY: each id is a NUL-terminated string the call allocated.
                if let Ok(text) = unsafe { id.to_string() } {
                    ids.push(text);
                }
                // SAFETY: the id was allocated with CoTaskMemAlloc for this caller and is not
                // used after this.
                unsafe { CoTaskMemFree(Some(id.0.cast_const().cast())) };
            }
            hr.ok().map_err(wpd_error)?;
            if (fetched as usize) < BATCH {
                break;
            }
        }
        let enumerated = started.elapsed();
        let mut bulk = if self.bulk && ids.len() >= bulk::WORTH_IT {
            bulk::children(&self.properties, &self.keys, &ids, &self.pulse).unwrap_or_else(|| {
                // Not asked again on this device.
                self.bulk = false;
                HashMap::new()
            })
        } else {
            HashMap::new()
        };
        let (count, at_once) = (ids.len(), bulk.len());
        let mut out = Vec::with_capacity(count);
        let mut seen = HashSet::new();
        for id in ids {
            let child = if let Some(child) = bulk.remove(&id) {
                child
            } else {
                let child = self.child(&id)?;
                self.pulse.beat();
                let Some(child) = child else {
                    continue;
                };
                child
            };
            let full = child_path(path, &child.object.name);
            // Two objects of one name (MTP allows it): the first one is the one shown. An id
            // learnt before is replaced: the object may have been made anew on the device.
            if seen.insert(full.clone()) {
                self.ids.insert(full, child.id.clone());
            }
            out.push(child);
        }
        // What was in the folder and isn't now (changed on the device itself) is forgotten, with
        // what was in it: the listing is what the device holds.
        self.forget_gone(path, &seen);
        self.listed.insert(path.to_owned());
        if count >= bulk::WORTH_IT {
            // Timings and counts only, so a report of a slow phone says which part was slow.
            log::info!(
                "portable device: {count} objects listed in {} ms (ids {} ms, {at_once} at once)",
                started.elapsed().as_millis(),
                enumerated.as_millis()
            );
        }
        Ok(out)
    }

    /// One object's properties; `None` for what isn't a file, folder or storage.
    fn child(&self, id: &str) -> RemoteResult<Option<Child>> {
        let id_w = wide(id);
        let id_ptr = PCWSTR(id_w.as_ptr());
        // SAFETY: a COM call on the WPD thread; id_w is NUL-terminated and outlives it.
        let values = unsafe { self.properties.GetValues(id_ptr, &self.keys) }
            .or_else(|err| {
                if !retry_plainer(err.code()) {
                    return Err(err);
                }
                // The id came from the device's own listing, and child_from falls back to the
                // object's name, so both keys can go. Only asked after the failure.
                // SAFETY: a COM call on the WPD thread; id_w outlives it.
                unsafe { self.properties.GetValues(id_ptr, &self.plain_keys) }
            })
            .map_err(wpd_error)?;
        Ok(child_from(id, &values))
    }

    /// Reads the object `id` (or another `resource` of it, its thumbnail) and hands it to `chunk`
    /// piece by piece, at most `max` bytes; stops when `chunk` returns `false`.
    fn stream(
        &self,
        id: &str,
        resource: &PROPERTYKEY,
        max: u64,
        chunk: &mut dyn FnMut(Vec<u8>) -> bool,
    ) -> RemoteResult<()> {
        let id_w = wide(id);
        // SAFETY: a COM call on the WPD thread.
        let resources = unsafe { self.content.Transfer() }.map_err(wpd_error)?;
        let mut optimal = 0u32;
        let mut stream: Option<IStream> = None;
        // SAFETY: a COM call on the WPD thread; id_w is NUL-terminated and outlives it, and the
        // out pointers are valid.
        unsafe {
            resources.GetStream(
                PCWSTR(id_w.as_ptr()),
                resource,
                STGM_READ.0,
                &raw mut optimal,
                &raw mut stream,
            )
        }
        .map_err(wpd_error)?;
        let stream = stream.ok_or(RemoteError::NotFound)?;
        let size = (optimal as usize).clamp(64 * 1024, 1024 * 1024);
        let mut left = max;
        while left > 0 {
            let mut buf = vec![0u8; size.min(usize::try_from(left).unwrap_or(size))];
            let mut read = 0u32;
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            // SAFETY: a COM call on the WPD thread into a buffer of `len` bytes.
            unsafe { stream.Read(buf.as_mut_ptr().cast(), len, Some(&raw mut read)) }
                .ok()
                .map_err(wpd_error)?;
            if read == 0 {
                break;
            }
            buf.truncate(read as usize);
            left -= u64::from(read);
            // Waiting for room for the chunk is waiting for the caller, not the driver.
            self.pulse.pause();
            let taken = chunk(buf);
            self.pulse.beat();
            if !taken {
                return Err(RemoteError::Cancelled);
            }
        }
        Ok(())
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // Ignored: the device is let go of either way, and nothing is left to do.
        // SAFETY: closes the device this struct opened.
        let _ = unsafe { self.device.Close() };
    }
}

/// A string among an object's properties, `None` when missing or empty.
fn text_value(values: &IPortableDeviceValues, key: &PROPERTYKEY) -> Option<String> {
    // SAFETY: a COM call on the thread that got the values.
    let raw = unsafe { values.GetStringValue(key) }.ok()?;
    // SAFETY: a NUL-terminated string the call allocated.
    let text = unsafe { raw.to_string() }.ok();
    // SAFETY: the string was allocated with CoTaskMemAlloc for this caller and is not used after
    // this.
    unsafe { CoTaskMemFree(Some(raw.0.cast_const().cast())) };
    text.filter(|t| !t.is_empty())
}

/// The object `id` with these properties; `None` for what isn't a file, folder or storage.
fn child_from(id: &str, values: &IPortableDeviceValues) -> Option<Child> {
    // SAFETY: a COM call on the thread that got the values.
    let kind: GUID = unsafe { values.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE) }.unwrap_or_default();
    let functional = kind == WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT;
    let storage = functional && {
        // SAFETY: a COM call on the thread that got the values.
        let category = unsafe { values.GetGuidValue(&WPD_FUNCTIONAL_OBJECT_CATEGORY) };
        category.is_ok_and(|c| c == WPD_FUNCTIONAL_CATEGORY_STORAGE)
    };
    if functional && !storage {
        return None;
    }
    let name = text_value(values, &WPD_OBJECT_ORIGINAL_FILE_NAME)
        .or_else(|| text_value(values, &WPD_OBJECT_NAME))?;
    let is_folder = storage || kind == WPD_CONTENT_TYPE_FOLDER;
    let size = if is_folder {
        0
    } else {
        // SAFETY: a COM call on the thread that got the values.
        unsafe { values.GetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE) }.unwrap_or(0)
    };
    // SAFETY: a COM call on the thread that got the values.
    let modified = unsafe { values.GetValue(&WPD_OBJECT_DATE_MODIFIED) }
        .ok()
        .and_then(|mut value| {
            // SAFETY: every PROPVARIANT the call returns is the tagged variant.
            let tagged = unsafe { &value.Anonymous.Anonymous };
            let date = (tagged.vt == VT_DATE).then(|| {
                // SAFETY: a VT_DATE value holds a date.
                unsafe { tagged.Anonymous.date }
            });
            // Ignored: the date is copied out already, and nothing is left to do.
            // SAFETY: value is the PROPVARIANT the call filled in, cleared once.
            let _ = unsafe { PropVariantClear(&raw mut value) };
            date.and_then(ole_date)
        });
    Some(Child {
        id: id.to_owned(),
        object: Object {
            name,
            is_folder,
            size,
            modified,
        },
        storage,
    })
}

/// The device is full: MTP's "store full" (0x200C) as WPD hands it over, and Windows'
/// `ERROR_DISK_FULL`, `ERROR_HANDLE_DISK_FULL`.
const FULL: [HRESULT; 3] = [
    HRESULT(0x8004_200C_u32.cast_signed()),
    HRESULT(0x8007_0070_u32.cast_signed()),
    HRESULT(0x8007_0027_u32.cast_signed()),
];

/// The device won't change this: MTP's "store read-only" (0x200E), and Windows'
/// `ERROR_WRITE_PROTECT`.
const WRITE_PROTECTED: [HRESULT; 2] = [
    HRESULT(0x8004_200E_u32.cast_signed()),
    HRESULT(0x8007_0013_u32.cast_signed()),
];

/// The device won't let this object go or change: MTP's "object write-protected" (0x200D) and
/// "access denied" (0x200F).
const OBJECT_PROTECTED: [HRESULT; 2] = [
    HRESULT(0x8004_200D_u32.cast_signed()),
    HRESULT(0x8004_200F_u32.cast_signed()),
];

/// The device has no such command: MTP's "operation not supported" (0x2005), `E_NOTIMPL` and
/// `ERROR_NOT_SUPPORTED`.
const NOT_SUPPORTED: [HRESULT; 3] = [
    HRESULT(0x8004_2005_u32.cast_signed()),
    HRESULT(0x8000_4001_u32.cast_signed()),
    HRESULT(0x8007_0032_u32.cast_signed()),
];

/// A name taken: Windows' `ERROR_FILE_EXISTS`, `ERROR_ALREADY_EXISTS`.
const TAKEN: [HRESULT; 2] = [
    HRESULT(0x8007_0050_u32.cast_signed()),
    HRESULT(0x8007_00B7_u32.cast_signed()),
];

/// A request withdrawn ([`Wpd::give_up`]): Windows' `ERROR_CANCELLED`, `ERROR_OPERATION_ABORTED`.
const CANCELLED: [HRESULT; 2] = [
    HRESULT(0x8007_04C7_u32.cast_signed()),
    HRESULT(0x8007_03E3_u32.cast_signed()),
];

/// A WPD failure as what the user should know.
fn wpd_error(err: windows::core::Error) -> RemoteError {
    let code = err.code();
    if CANCELLED.contains(&code) {
        return RemoteError::Cancelled;
    }
    if code == E_ACCESSDENIED {
        RemoteError::Locked
    } else if GONE.contains(&code) {
        RemoteError::DeviceGone
    } else if FULL.contains(&code) {
        RemoteError::NoSpace
    } else if WRITE_PROTECTED.contains(&code) {
        RemoteError::ReadOnly
    } else if OBJECT_PROTECTED.contains(&code) {
        RemoteError::Denied
    } else if NOT_SUPPORTED.contains(&code) {
        RemoteError::Unsupported
    } else if TAKEN.contains(&code) {
        RemoteError::Exists
    } else {
        RemoteError::Server(err.message())
    }
}

/// An OLE date (days since 1899-12-30, local time, as WPD gives dates) as a point in time.
pub(crate) fn ole_date(days: f64) -> Option<SystemTime> {
    if !days.is_finite() || days < 1.0 {
        return None;
    }
    let local = ole_to_systemtime(days)?;
    let mut utc = SYSTEMTIME::default();
    let mut file = FILETIME::default();
    // SAFETY: a plain conversion between stack values.
    unsafe {
        windows::Win32::System::Time::TzSpecificLocalTimeToSystemTime(
            None,
            &raw const local,
            &raw mut utc,
        )
    }
    .ok()?;
    // SAFETY: a plain conversion between stack values.
    unsafe { windows::Win32::System::Time::SystemTimeToFileTime(&raw const utc, &raw mut file) }
        .ok()?;
    let ticks = (u64::from(file.dwHighDateTime) << 32) | u64::from(file.dwLowDateTime);
    // Before 1970 counts as unknown, as it always did.
    arke_core::time::system_time_from_filetime(ticks).filter(|t| *t >= SystemTime::UNIX_EPOCH)
}

/// A point in time as an OLE date in local time, as WPD takes dates.
pub(crate) fn to_ole_date(time: SystemTime) -> Option<f64> {
    let ticks = arke_core::time::filetime_from_system_time(time)?;
    let file = FILETIME {
        dwLowDateTime: u32::try_from(ticks & 0xFFFF_FFFF).ok()?,
        dwHighDateTime: u32::try_from(ticks >> 32).ok()?,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: plain conversions between stack values.
    unsafe { windows::Win32::System::Time::FileTimeToSystemTime(&raw const file, &raw mut utc) }
        .ok()?;
    // SAFETY: as above.
    unsafe {
        windows::Win32::System::Time::SystemTimeToTzSpecificLocalTime(
            None,
            &raw const utc,
            &raw mut local,
        )
    }
    .ok()?;
    let date = jiff::civil::date(
        i16::try_from(local.wYear).ok()?,
        i8::try_from(local.wMonth).ok()?,
        i8::try_from(local.wDay).ok()?,
    );
    let days = jiff::civil::date(1899, 12, 30)
        .until((jiff::Unit::Day, date))
        .ok()?
        .get_days();
    let seconds =
        u32::from(local.wHour) * 3600 + u32::from(local.wMinute) * 60 + u32::from(local.wSecond);
    Some(f64::from(days) + f64::from(seconds) / 86_400.0)
}

/// The calendar date and time an OLE date stands for.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "days and seconds are checked to be positive and in range"
)]
fn ole_to_systemtime(days: f64) -> Option<SYSTEMTIME> {
    let whole = days.floor();
    let seconds = ((days - whole) * 86_400.0).round() as u32;
    // OLE day 0 is 1899-12-30.
    let date = jiff::civil::date(1899, 12, 30)
        .checked_add(jiff::Span::new().try_days(whole as i64).ok()?)
        .ok()?;
    Some(SYSTEMTIME {
        wYear: u16::try_from(date.year()).ok()?,
        wMonth: u16::from(date.month().cast_unsigned()),
        wDay: u16::from(date.day().cast_unsigned()),
        wHour: u16::try_from((seconds / 3600).min(23)).ok()?,
        wMinute: u16::try_from((seconds / 60) % 60).ok()?,
        wSecond: u16::try_from(seconds % 60).ok()?,
        ..SYSTEMTIME::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ole_dates_become_calendar_dates() {
        // 2026-11-23 12:00 local.
        let t = ole_to_systemtime(46_349.5).unwrap();
        assert_eq!(
            (t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute),
            (2026, 11, 23, 12, 0)
        );
        let t = ole_to_systemtime(25_569.0).unwrap();
        assert_eq!((t.wYear, t.wMonth, t.wDay), (1970, 1, 1));
        // And back: a time given to the device is read back as the same time.
        let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_hours(499_300);
        let back = ole_date(to_ole_date(now).unwrap()).unwrap();
        assert_eq!(back, now);
        assert!(ole_date(0.0).is_none());
        assert!(ole_date(f64::NAN).is_none());
    }

    #[test]
    fn a_locked_phone_and_a_pulled_cable_say_so() {
        assert!(matches!(
            wpd_error(windows::core::Error::from(E_ACCESSDENIED)),
            RemoteError::Locked
        ));
        assert!(matches!(
            wpd_error(windows::core::Error::from(E_WPD_DEVICE_NOT_OPEN)),
            RemoteError::DeviceGone
        ));
    }

    /// A full device, a read-only storage, a protected file, a missing command and a taken name
    /// each say so, in MTP's words as WPD hands them over and in Windows' own.
    #[test]
    fn what_a_device_refuses_says_why() {
        let said = |code: u32| wpd_error(windows::core::Error::from(HRESULT(code.cast_signed())));
        assert!(matches!(said(0x8004_200C), RemoteError::NoSpace));
        assert!(matches!(said(0x8007_0070), RemoteError::NoSpace));
        assert!(matches!(said(0x8004_200E), RemoteError::ReadOnly));
        assert!(matches!(said(0x8004_200D), RemoteError::Denied));
        assert!(matches!(said(0x8004_2005), RemoteError::Unsupported));
        assert!(matches!(said(0x8000_4001), RemoteError::Unsupported));
        assert!(matches!(said(0x8007_00B7), RemoteError::Exists));
        assert!(matches!(said(0x8004_2009), RemoteError::Server(_)));
    }

    /// A request withdrawn says it was cancelled, not that the device failed.
    #[test]
    fn a_withdrawn_request_is_cancelled() {
        let said = |code: u32| wpd_error(windows::core::Error::from(HRESULT(code.cast_signed())));
        assert!(matches!(said(0x8007_04C7), RemoteError::Cancelled));
        assert!(matches!(said(0x8007_03E3), RemoteError::Cancelled));
    }

    /// A device is stalled only while a request to it has waited on the driver; time spent
    /// waiting for the caller doesn't count, and the next answer starts the count again.
    #[test]
    fn a_stall_is_counted_while_the_driver_is_silent() {
        let pulse = Pulse::default();
        assert!(!pulse.stalled("phone"), "nothing under way");
        pulse.begin("phone");
        assert!(!pulse.stalled("phone"), "just begun");
        let long_ago = Instant::now()
            .checked_sub(STALL_AFTER + Duration::from_millis(10))
            .unwrap();
        let silent_since = |pulse: &Pulse, since: Option<Instant>| {
            *pulse.busy.lock() = Some(("phone".to_owned(), since));
        };
        silent_since(&pulse, Some(long_ago));
        assert!(pulse.stalled("phone"));
        assert!(!pulse.stalled("reader"), "another device isn't");
        pulse.beat();
        assert!(!pulse.stalled("phone"), "it answered");
        silent_since(&pulse, Some(long_ago));
        pulse.pause();
        assert!(!pulse.stalled("phone"), "waiting for the caller");
        pulse.end();
        assert!(!pulse.stalled("phone"));
    }

    #[test]
    fn only_an_invalid_object_handle_is_asked_again() {
        assert!(retry_plainer(HRESULT(0x8004_2009_u32.cast_signed())));
        assert!(!retry_plainer(E_ACCESSDENIED));
        assert!(!retry_plainer(E_WPD_DEVICE_NOT_OPEN));
    }

    /// Lists whatever devices this PC has (none on CI); only checks the calls don't fail.
    #[test]
    fn lists_the_devices_on_this_pc() {
        let wpd = Wpd::new();
        let devices = wpd.devices().unwrap();
        for d in &devices {
            assert!(!d.key.is_empty() && !d.name.starts_with('\\'));
        }
    }
}
