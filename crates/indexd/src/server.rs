// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The service's pipe server: accepts only allowed users, one thread per connection.
//!
//! - The pipe ACL grants only SYSTEM and the users named at install (read and write data, no
//!   creating instances). The first instance uses `FILE_FLAG_FIRST_PIPE_INSTANCE`, so startup
//!   fails if someone already squatted on the name.
//! - Local clients only. Each client is identified (identification only, never acting with its
//!   rights) to decide which profiles' changes it may receive ([`crate::changes::Privacy`]).
//! - Exits after a period without connections (the service is demand-started).

use parking_lot::Mutex;
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::proto::{self, Agreed, Reply, Request};
use crate::sec::{OwnedHandle, SecurityDescriptor, is_plain_sid, token_user_sid};
use arke_core::journal::Cursor;
use arke_core::wide;
use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Security::{RevertToSelf, SECURITY_ATTRIBUTES, TOKEN_QUERY};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_READ,
    FILE_SHARE_MODE, FILE_WRITE_DATA, FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, ImpersonateNamedPipeClient,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, PeekNamedPipe,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, OpenThreadToken, SetEvent,
};
use windows::Win32::UI::Shell::{GetProfilesDirectoryW, GetUserProfileDirectoryW};
use windows::core::{PCWSTR, PWSTR};

use crate::changes::{Cached, Privacy, to_changes};
use crate::removal::Lent;
use crate::usn::{ReadError, Volume, Wait, Waiter};

/// While reading the MFT for a listing, how often to look whether the client is still there.
const CLIENT_CHECK: Duration = Duration::from_millis(100);
/// Max concurrent connections (one per drive from Arke, plus short cursor queries).
const MAX_CLIENTS: usize = 16;
/// Journal poll interval when there are no new changes and waiting reads aren't available.
const POLL: Duration = Duration::from_millis(300);
/// A waiting read that keeps waking with nothing to read this many times in a row means it
/// doesn't really wait here; poll instead.
const MAX_EMPTY_WAKES: u32 = 3;
/// Ping interval when there are no changes.
const PING: Duration = Duration::from_secs(10);
/// Buffer size for one journal read.
const READ_BUF: usize = 64 * 1024;
/// Max items and approximate bytes per listing batch (a message is capped at 16 MB).
const LIST_BATCH: usize = 50_000;
const LIST_BATCH_BYTES: usize = 8 * 1024 * 1024;

pub(crate) struct Config {
    /// SIDs allowed to connect.
    pub(crate) allowed: Vec<String>,
    pub(crate) pipe_name: String,
    /// Exit after this long without connections; `None` never exits (console mode).
    pub(crate) idle: Option<Duration>,
    /// Also grant the account running the server full pipe access. Needed in console mode and
    /// tests, which don't run as SYSTEM and otherwise can't create the next pipe instance.
    pub(crate) owner_access: bool,
}

pub(crate) struct Server {
    config: Config,
    stop: AtomicBool,
    active: AtomicUsize,
    last_active: Mutex<Instant>,
    /// Only one MFT read at a time (heavy on disk and memory).
    listing: Mutex<()>,
    /// Set on stop, waking journal followers blocked in a waiting read.
    stop_event: Option<OwnedHandle>,
    /// Tests only: profile folders of identified clients.
    #[cfg(test)]
    seen_profiles: Mutex<Vec<Option<PathBuf>>>,
}

impl Server {
    pub(crate) fn new(config: Config) -> Arc<Self> {
        Arc::new(Self {
            config,
            stop: AtomicBool::new(false),
            listing: Mutex::new(()),
            // SAFETY: plain unnamed manual-reset event, closed by OwnedHandle.
            stop_event: unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
                .ok()
                .map(OwnedHandle),
            active: AtomicUsize::new(0),
            last_active: Mutex::new(Instant::now()),
            #[cfg(test)]
            seen_profiles: Mutex::new(Vec::new()),
        })
    }

    /// Asks the server to stop (from another thread) by briefly connecting to its own pipe to
    /// wake the accept loop.
    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(event) = &self.stop_event {
            // Logged only: followers blocked in a waiting read then see the stop at their next
            // timeout instead of right away.
            // SAFETY: event is a valid event handle owned by the server.
            let set = unsafe { SetEvent(event.0) };
            if let Err(err) = set {
                log::debug!("could not set the stop event: {err}");
            }
        }
        let name = wide(&self.config.pipe_name);
        // SAFETY: name is NUL-terminated and valid for the call; the handle is closed right away.
        if let Ok(h) = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                FILE_GENERIC_READ.0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        } {
            drop(OwnedHandle(h));
        }
    }

    pub(crate) fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Pipe ACL: SYSTEM gets full access; allowed users only read and write data (they can't
    /// create instances of the pipe).
    fn sddl(&self) -> Option<String> {
        let mut sddl = String::from("D:P(A;;GA;;;SY)");
        if self.config.owner_access {
            let me = crate::sec::current_user_sid()?;
            let _ = write!(sddl, "(A;;GA;;;{me})");
        }
        let user_access = FILE_GENERIC_READ.0 | FILE_WRITE_DATA.0;
        for sid in &self.config.allowed {
            if !is_plain_sid(sid) {
                return None;
            }
            let _ = write!(sddl, "(A;;0x{user_access:x};;;{sid})");
        }
        Some(sddl)
    }

    fn create_instance(&self, sd: &SecurityDescriptor, first: bool) -> Option<OwnedHandle> {
        let name = wide(&self.config.pipe_name);
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0.0,
            bInheritHandle: false.into(),
        };
        let mut mode = PIPE_ACCESS_DUPLEX;
        if first {
            mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        // SAFETY: name is NUL-terminated; attrs and sd are valid for the call.
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(name.as_ptr()),
                mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                MAX_CLIENTS as u32 + 1,
                READ_BUF as u32,
                READ_BUF as u32,
                0,
                Some(&raw const attrs),
            )
        };
        if handle.is_invalid() || handle == INVALID_HANDLE_VALUE {
            log::warn!(
                "cannot create the pipe: {}",
                windows::core::Error::from_thread()
            );
            return None;
        }
        Some(OwnedHandle(handle))
    }

    /// Accepts connections until [`Server::stop`] or the idle timeout.
    pub(crate) fn run(self: &Arc<Self>) -> io::Result<()> {
        let sddl = self
            .sddl()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "bad SID"))?;
        let sd = SecurityDescriptor::from_sddl(&sddl).map_err(io::Error::other)?;
        let mut current = self.create_instance(&sd, true).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "pipe already exists (another server is running?)",
            )
        })?;
        // Without it a demand-started SYSTEM service would run until reboot. Failing instead is
        // safe: the first pipe instance closes, and the next client starts the service again.
        self.watch_idle()?;
        log::info!("listening on {}", self.config.pipe_name);
        loop {
            // SAFETY: current is a valid pipe handle in synchronous mode.
            let connected = unsafe { ConnectNamedPipe(current.0, None) };
            if self.stopped() {
                return Ok(());
            }
            if let Err(err) = connected
                && err.code() != ERROR_PIPE_CONNECTED.to_hresult()
            {
                log::warn!("connect failed: {err}");
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            let next = self
                .create_instance(&sd, false)
                .ok_or_else(|| io::Error::other("cannot create the next pipe instance"))?;
            let pipe = std::mem::replace(&mut current, next);
            if self.active.fetch_add(1, Ordering::SeqCst) >= MAX_CLIENTS {
                self.active.fetch_sub(1, Ordering::SeqCst);
                log::warn!("too many clients");
                continue;
            }
            let server = Arc::clone(self);
            let spawned = std::thread::Builder::new()
                .name("indexd-client".into())
                .spawn(move || {
                    if let Err(err) = server.serve(&pipe) {
                        log::debug!("client ended: {err}");
                    }
                    // Logged only: the client is done either way, and the handle is closed when
                    // `pipe` drops.
                    // SAFETY: pipe is a valid, connected pipe handle.
                    let flushed = unsafe { FlushFileBuffers(pipe.0) };
                    if let Err(err) = flushed {
                        log::debug!("pipe flush failed: {err}");
                    }
                    // SAFETY: pipe is a valid, connected pipe handle.
                    let disconnected = unsafe { DisconnectNamedPipe(pipe.0) };
                    if let Err(err) = disconnected {
                        log::debug!("pipe disconnect failed: {err}");
                    }
                    *server.last_active.lock() = Instant::now();
                    server.active.fetch_sub(1, Ordering::SeqCst);
                });
            if spawned.is_err() {
                self.active.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    /// Starts the thread that stops the server after `config.idle` without clients.
    ///
    /// Fails when the thread can't be started.
    fn watch_idle(self: &Arc<Self>) -> io::Result<()> {
        let Some(idle) = self.config.idle else {
            return Ok(());
        };
        let weak = Arc::downgrade(self);
        let spawned = std::thread::Builder::new()
            .name("indexd-idle".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(15));
                    let Some(server) = weak.upgrade() else {
                        return;
                    };
                    if server.stopped() {
                        return;
                    }
                    let quiet = server.active.load(Ordering::SeqCst) == 0
                        && server.last_active.lock().elapsed() >= idle;
                    if quiet {
                        log::info!("idle, stopping");
                        server.stop();
                        return;
                    }
                }
            });
        // Detached: the thread ends on its own once the server stops or is gone.
        spawned.map(drop).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!("cannot start the idle timeout thread: {err}"),
            )
        })
    }

    fn serve(&self, pipe: &OwnedHandle) -> io::Result<()> {
        let mut io = PipeIo(pipe);
        // The client can only be identified after data has been read from the pipe.
        let hello = read_request(&mut io)?;
        let client = identify(pipe).ok_or_else(|| io::Error::other("cannot identify client"))?;
        if !self.config.allowed.contains(&client.sid) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "not allowed",
            ));
        }
        #[cfg(test)]
        self.seen_profiles.lock().push(client.profile.clone());
        if client.profile.is_none() {
            log::warn!("cannot find the profile folder of {}", client.sid);
        }
        let privacy = Privacy {
            profiles: profiles_dir(),
            mine: client.profile,
            everything: false,
        };
        // With no version both speak still send ours so the client knows, then disconnect.
        let (reply, agreed) = proto::answer(&hello, proto::CAPS);
        write_reply(&mut io, &reply)?;
        let Some(agreed) = agreed else {
            return Ok(());
        };
        loop {
            match read_request(&mut io)? {
                Request::Cursor { root } => {
                    let cursor = Volume::open(&root)
                        .and_then(|v| v.query())
                        .ok()
                        .map(|d| Cursor {
                            journal: d.id,
                            usn: d.next,
                        });
                    write_reply(&mut io, &Reply::Cursor(cursor))?;
                }
                Request::Follow { root, from } => {
                    return self.follow(&mut io, &root, from, &privacy, agreed);
                }
                Request::List { root, background } => {
                    return self.list(&mut io, &root, background, &privacy);
                }
                Request::Hello { .. } => return Ok(()),
            }
        }
    }

    /// Reads the MFT and sends the whole root listing in batches, minus other users' profiles.
    fn list(
        &self,
        io: &mut PipeIo,
        root: &Path,
        background: bool,
        privacy: &Privacy,
    ) -> io::Result<()> {
        let _one = self.listing.lock();
        // A client that has given up (Arke counted the folder another way, the window closed)
        // closes the pipe: stop reading instead of reading the whole MFT for nobody.
        let checked = std::cell::Cell::new(Instant::now());
        let gone = || {
            if checked.get().elapsed() < CLIENT_CHECK {
                return false;
            }
            checked.set(Instant::now());
            io.client_gone()
        };
        let mut table =
            match crate::mft::read_volume(root, background, &|| self.stopped() || gone()) {
                Ok(table) => table,
                Err(why) => {
                    log::info!("{}: cannot list the MFT: {why}", root.display());
                    // The protocol carries the reason as text.
                    return write_reply(io, &Reply::ListFailed(why.to_string()));
                }
            };
        let mut batch = Vec::with_capacity(LIST_BATCH);
        let mut bytes = 0usize;
        let mut failed = None;
        let complete = crate::mft::listing(&mut table, root, privacy, |item| {
            bytes += item.name.len() + 32;
            batch.push(item);
            if batch.len() >= LIST_BATCH || bytes >= LIST_BATCH_BYTES {
                bytes = 0;
                if let Err(err) = write_reply(io, &Reply::Listing(std::mem::take(&mut batch))) {
                    failed = Some(err);
                    return false;
                }
            }
            !self.stopped()
        });
        drop(table);
        if let Some(err) = failed {
            return Err(err);
        }
        if !complete {
            return Ok(());
        }
        if !batch.is_empty() {
            write_reply(io, &Reply::Listing(batch))?;
        }
        write_reply(io, &Reply::ListDone)
    }

    /// Sends changes from `from`; once caught up, waits for new ones (a waiting journal read,
    /// woken by the file system; polling where that isn't available). A folder renamed or moved
    /// goes as one change with its old path when the client takes that ([`Agreed::renames`]).
    ///
    /// Ends with an error once Windows wants the drive to itself ([`Lent`]). The client sees the
    /// connection end and follows again from the last position it got, which misses nothing if
    /// the drive stayed after all.
    fn follow(
        &self,
        io: &mut PipeIo,
        root: &Path,
        from: Cursor,
        privacy: &Privacy,
        agreed: Agreed,
    ) -> io::Result<()> {
        let Ok(volume) = Volume::open(root) else {
            return write_reply(io, &Reply::Lost);
        };
        let Ok(data) = volume.query() else {
            return write_reply(io, &Reply::Lost);
        };
        if from.journal != data.id || from.usn < data.first || from.usn > data.next {
            return write_reply(io, &Reply::Lost);
        }
        let mut usn = from.usn;
        let mut caught_up = false;
        let mut last_sent = Instant::now();
        let mut buf = vec![0u8; READ_BUF];
        let waiter = self.stop_event.as_ref().and_then(|_| {
            Waiter::open(root)
                .inspect_err(|err| {
                    log::info!("{}: no waiting reads, polling: {err}", root.display());
                })
                .ok()
        });
        let on = volume.handle();
        let drive = Lent::new(Followed { volume, waiter }, on)?;
        if let Err(err) = drive.registered() {
            log::info!("{}: not told before a removal: {err}", root.display());
        }
        let asked_back = || {
            log::info!("{}: let go, Windows wants the drive", root.display());
            io::Error::other("the drive is wanted back")
        };
        let mut resolve = Cached::new(|frn| drive.with(|f| f.volume.path_of(frn)).flatten());
        let mut empty_wakes = 0u32;
        loop {
            if self.stopped() {
                return Ok(());
            }
            let read = drive
                .with(|f| f.volume.read(data.id, usn, &mut buf))
                .ok_or_else(asked_back)?;
            let (next, records) = match read {
                Ok(batch) => batch,
                Err(ReadError::Lost) => return write_reply(io, &Reply::Lost),
                Err(ReadError::Io(err)) => {
                    write_reply(io, &Reply::Lost)?;
                    return Err(io::Error::other(err));
                }
            };
            if records.is_empty() || next <= usn {
                if !caught_up {
                    caught_up = true;
                    write_reply(io, &Reply::CaughtUp)?;
                    last_sent = Instant::now();
                } else if last_sent.elapsed() >= PING {
                    write_reply(io, &Reply::Ping)?;
                    last_sent = Instant::now();
                }
                // Wake for the next ping at the latest (it also notices a gone client).
                let left = PING
                    .saturating_sub(last_sent.elapsed())
                    .max(Duration::from_millis(50));
                let at = Cursor {
                    journal: data.id,
                    usn,
                };
                self.rest(&drive, root, at, left, &mut empty_wakes)
                    .ok_or_else(asked_back)?;
                continue;
            }
            empty_wakes = 0;
            usn = next;
            let changes = to_changes(&records, &mut resolve, privacy, agreed.renames());
            // Let go halfway through these: some have no path, so they are read again later.
            if drive.with(|_| ()).is_none() {
                return Err(asked_back());
            }
            if !changes.is_empty() {
                write_reply(
                    io,
                    &Reply::Changes {
                        changes,
                        cursor: Cursor {
                            journal: data.id,
                            usn,
                        },
                    },
                )?;
                last_sent = Instant::now();
            }
        }
    }

    /// Sleeps until there may be records past `at`, for at most `limit`. `None` once the drive is
    /// wanted back. `empty_wakes` counts the times in a row that this returned too early.
    fn rest(
        &self,
        drive: &Lent<Followed>,
        root: &Path,
        at: Cursor,
        limit: Duration,
        empty_wakes: &mut u32,
    ) -> Option<()> {
        let woke = drive.with(|f| {
            let (waiter, stop) = f.waiter.as_ref().zip(self.stop_event.as_ref())?;
            Some(waiter.wait(at.journal, at.usn, limit, &[stop.0, drive.asked()]))
        })?;
        // Waking with nothing to read, or a failed wait, counts against the waiter; one poll
        // interval is slept after a failure so it can't spin.
        let failed = match woke {
            Some(Ok(Wait::Ready)) => None,
            Some(Ok(Wait::TimedOut | Wait::Stopped)) => {
                *empty_wakes = 0;
                return Some(());
            }
            Some(Err(err)) => {
                std::thread::sleep(POLL);
                Some(err)
            }
            None => {
                std::thread::sleep(POLL);
                return Some(());
            }
        };
        *empty_wakes += 1;
        if *empty_wakes > MAX_EMPTY_WAKES {
            match failed {
                Some(err) => log::info!(
                    "{}: waiting reads keep failing, polling: {err}",
                    root.display()
                ),
                None => log::info!("{}: waiting reads return early, polling", root.display()),
            }
            drive.with(|f| f.waiter = None)?;
        }
        Some(())
    }
}

/// What following a drive's journal holds open on it.
struct Followed {
    volume: Volume,
    waiter: Option<Waiter>,
}

struct Client {
    sid: String,
    profile: Option<PathBuf>,
}

/// Identifies the user on the other end of the pipe, reverting to the service's own identity
/// right away.
fn identify(pipe: &OwnedHandle) -> Option<Client> {
    // SAFETY: pipe is a valid, connected pipe handle.
    unsafe { ImpersonateNamedPipeClient(pipe.0) }.ok()?;
    let mut token = HANDLE::default();
    // SAFETY: no arguments; the pseudo handle of this thread needs no closing.
    let thread = unsafe { GetCurrentThread() };
    // SAFETY: this thread is impersonating the client; asks for query access only and opens
    // the token as the service itself (OpenAsSelf).
    let opened = unsafe { OpenThreadToken(thread, TOKEN_QUERY, true, &raw mut token) };
    // SAFETY: plain Win32 call. If reverting fails we must not continue, since the thread would
    // still carry the client's identity.
    if unsafe { RevertToSelf() }.is_err() {
        std::process::abort();
    }
    opened.ok()?;
    let token = OwnedHandle(token);
    let sid = token_user_sid(token.0)?;
    let profile = user_profile(token.0);
    Some(Client { sid, profile })
}

fn read_wide_path(f: impl Fn(PWSTR, *mut u32) -> bool) -> Option<PathBuf> {
    let mut len = 0u32;
    // Ignored: without a buffer the call fails by design; it only reports the length needed,
    // and `len` is checked below.
    let _ = f(PWSTR::null(), &raw mut len);
    if len == 0 || len > 32 * 1024 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    if !f(PWSTR(buf.as_mut_ptr()), &raw mut len) {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..end])))
}

fn user_profile(token: HANDLE) -> Option<PathBuf> {
    read_wide_path(|buf, len| {
        // SAFETY: token is a valid token; buf is null or holds at least *len u16s; len is valid.
        unsafe { GetUserProfileDirectoryW(token, Some(buf), len) }.is_ok()
    })
}

pub(crate) fn profiles_dir() -> Option<PathBuf> {
    read_wide_path(|buf, len| {
        // SAFETY: buf is null or holds at least *len u16s; len is a valid pointer.
        unsafe { GetProfilesDirectoryW(Some(buf), len) }.is_ok()
    })
}

struct PipeIo<'a>(&'a OwnedHandle);

impl PipeIo<'_> {
    /// Whether the client has closed its end of the pipe.
    fn client_gone(&self) -> bool {
        // SAFETY: valid pipe handle; nothing is read, it only asks what is waiting.
        unsafe { PeekNamedPipe(self.0.0, None, 0, None, None, None) }.is_err()
    }
}

impl Read for PipeIo<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut read = 0u32;
        // SAFETY: buf is valid and writable for the call; read is a valid out pointer; sync handle.
        unsafe { ReadFile(self.0.0, Some(buf), Some(&raw mut read), None) }
            .map_err(io::Error::other)?;
        Ok(read as usize)
    }
}

impl Write for PipeIo<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut written = 0u32;
        // SAFETY: buf is valid for the call; written is a valid out pointer; sync handle.
        unsafe { WriteFile(self.0.0, Some(buf), Some(&raw mut written), None) }
            .map_err(io::Error::other)?;
        Ok(written as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn read_request(io: &mut PipeIo) -> io::Result<Request> {
    let frame = proto::read_frame(io)?;
    Request::decode(&frame).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad request"))
}

fn write_reply(io: &mut PipeIo, reply: &Reply) -> io::Result<()> {
    proto::write_frame(io, &reply.encode())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::ServiceJournal;
    use crate::sec::current_user_sid;
    use arke_core::journal::{Journal, JournalEvent};

    fn test_pipe(tag: &str) -> String {
        format!(r"\\.\pipe\arke-indexd-test.{tag}.{}", std::process::id())
    }

    fn start(tag: &str, allowed: Vec<String>, owner_access: bool) -> (Arc<Server>, String) {
        let _ = env_logger::builder().is_test(true).try_init();
        let pipe_name = test_pipe(tag);
        let server = Server::new(Config {
            allowed,
            pipe_name: pipe_name.clone(),
            idle: None,
            owner_access,
        });
        let running = Arc::clone(&server);
        let (tx, rx) = flume::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send(running.run().map_err(|e| e.to_string()));
        });
        if let Ok(result) = rx.recv_timeout(Duration::from_millis(300)) {
            panic!("server did not start: {result:?}");
        }
        // Wait for the pipe to appear.
        let name = wide(&pipe_name);
        let started = Instant::now();
        // SAFETY: name is NUL-terminated and valid for the call.
        while !unsafe { windows::Win32::System::Pipes::WaitNamedPipeW(PCWSTR(name.as_ptr()), 50) }
            .as_bool()
        {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "pipe did not appear"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        (server, pipe_name)
    }

    /// Needs no admin rights: exercises the pipe, ACL, identification and protocol. Without
    /// access to the volume the server reports unsupported or lost.
    #[test]
    fn allowed_user_talks_to_the_server() {
        let me = current_user_sid().unwrap();
        let (server, pipe) = start("ok", vec![me], true);
        let journal = ServiceJournal::at(&pipe);
        let cursor = journal.cursor(Path::new(r"C:\"));
        let elevated = cursor.is_some();
        assert_eq!(
            journal.cursor(Path::new(r"\\server\share\")),
            None,
            "only drive roots are accepted"
        );
        // Identification alone must still yield the profile folder, otherwise the privacy filter
        // would drop the user's own changes.
        let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
        let seen = server.seen_profiles.lock().clone();
        assert!(!seen.is_empty());
        assert!(
            seen.iter().all(|p| p.as_deref() == Some(home.as_path())),
            "{seen:?}"
        );
        let privacy = Privacy {
            profiles: profiles_dir(),
            mine: seen[0].clone(),
            everything: false,
        };
        assert!(privacy.allows(&home.join(r"Desktop\a.txt")));

        // MFT listing: without admin it's unsupported (Arke walks instead); with admin the
        // user's own profile shows up.
        let mut found_home = false;
        let listed = journal.list(Path::new(r"C:\"), &mut |batch| {
            found_home |= batch.iter().any(|l| l.name.eq_ignore_ascii_case("Users"));
            true
        });
        if elevated {
            assert!(listed.is_ok() && found_home, "{listed:?}");
        } else {
            assert_eq!(listed.unwrap_err().kind(), io::ErrorKind::Unsupported);
        }
        assert_eq!(
            journal
                .list(Path::new(r"\\server\share\"), &mut |_| true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Unsupported
        );

        // Unknown journal position: reported as lost right away.
        let (tx, rx) = flume::unbounded();
        let _guard = journal
            .follow(
                Path::new(r"C:\"),
                Cursor { journal: 1, usn: 0 },
                Box::new(move |e| {
                    let _ = tx.send(e);
                }),
            )
            .unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            JournalEvent::Lost
        );

        // When the tests run elevated, also check that following works.
        if let Some(cursor) = cursor.filter(|_| elevated) {
            let (tx, rx) = flume::unbounded();
            let _guard = journal
                .follow(
                    Path::new(r"C:\"),
                    cursor,
                    Box::new(move |e| {
                        let _ = tx.send(e);
                    }),
                )
                .unwrap();
            let first = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(matches!(
                first,
                JournalEvent::Changed { .. } | JournalEvent::CaughtUp
            ));
        }
        server.stop();
    }

    /// A listing stops reading the MFT once the client has closed the pipe.
    #[test]
    fn a_closed_client_is_noticed() {
        let name = wide(test_pipe("gone"));
        // SAFETY: name is NUL-terminated; default security.
        let server = OwnedHandle(unsafe {
            CreateNamedPipeW(
                PCWSTR(name.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                4096,
                4096,
                0,
                None,
            )
        });
        assert!(!server.0.is_invalid());
        // SAFETY: name is NUL-terminated and valid for the call.
        let client = OwnedHandle(
            unsafe {
                CreateFileW(
                    PCWSTR(name.as_ptr()),
                    FILE_GENERIC_READ.0 | FILE_WRITE_DATA.0,
                    FILE_SHARE_MODE(0),
                    None,
                    OPEN_EXISTING,
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    None,
                )
            }
            .unwrap(),
        );
        assert!(!PipeIo(&server).client_gone());
        drop(client);
        assert!(PipeIo(&server).client_gone());
    }

    #[test]
    fn other_users_cannot_connect() {
        // Only SYSTEM allowed: the current user can't connect (the ACL rejects it before any
        // protocol).
        let (server, pipe) = start("deny", vec!["S-1-5-18".into()], false);
        let name = wide(&pipe);
        // SAFETY: name is NUL-terminated and valid for the call.
        let opened = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                FILE_GENERIC_READ.0 | FILE_WRITE_DATA.0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };
        let err = opened
            .map(OwnedHandle)
            .err()
            .expect("connection should be refused");
        assert_eq!(
            err.code(),
            windows::Win32::Foundation::ERROR_ACCESS_DENIED.to_hresult()
        );
        assert_eq!(ServiceJournal::at(&pipe).cursor(Path::new(r"C:\")), None);
        // Nor can it squat on the same pipe name.
        assert!(
            Server::new(Config {
                allowed: vec![current_user_sid().unwrap()],
                pipe_name: pipe,
                idle: None,
                owner_access: true,
            })
            .run()
            .is_err()
        );
        server.stop();
    }

    /// Serves one connection as a service of version 1 (0.8 to 0.14) does: a first message
    /// other than the Hello of version 1, byte for byte, ends the connection without a word;
    /// then a journal position, and following, which says it caught up and stays open.
    fn serve_as_version_1(pipe: &OwnedHandle) {
        let mut io = PipeIo(pipe);
        let Ok(first) = proto::read_frame(&mut io) else {
            return;
        };
        if first != [0, 1, 0, 0, 0] {
            return;
        }
        if proto::write_frame(&mut io, &[0, 1, 0, 0, 0]).is_err() {
            return;
        }
        while let Ok(frame) = proto::read_frame(&mut io) {
            let reply = match Request::decode(&frame) {
                Some(Request::Cursor { .. }) => Reply::Cursor(Some(Cursor {
                    journal: 7,
                    usn: 100,
                })),
                Some(Request::Follow { .. }) => Reply::CaughtUp,
                _ => return,
            };
            if write_reply(&mut io, &reply).is_err() {
                return;
            }
        }
    }

    /// A service of version 1 on pipe `name`: one thread per connection, as many as come.
    fn start_version_1(name: &str) {
        let name = wide(name);
        std::thread::spawn(move || {
            loop {
                // SAFETY: name is NUL-terminated; default security.
                let pipe = OwnedHandle(unsafe {
                    CreateNamedPipeW(
                        PCWSTR(name.as_ptr()),
                        PIPE_ACCESS_DUPLEX,
                        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                        8,
                        4096,
                        4096,
                        0,
                        None,
                    )
                });
                // SAFETY: pipe is a valid pipe handle in synchronous mode.
                let connected = unsafe { ConnectNamedPipe(pipe.0, None) };
                if let Err(err) = connected
                    && err.code() != ERROR_PIPE_CONNECTED.to_hresult()
                {
                    return;
                }
                std::thread::spawn(move || {
                    serve_as_version_1(&pipe);
                    // SAFETY: pipe is a valid pipe handle; what the client hasn't read is
                    // dropped with the connection, as the old service's end of one did.
                    let _ = unsafe { DisconnectNamedPipe(pipe.0) };
                });
            }
        });
    }

    /// This Arke with a service of version 1, as at a start that resumes a saved index: the
    /// journal position (the newer Hello refused, asked again in version 1), then following,
    /// which catches up; later connections go straight to version 1 and answer at once.
    #[test]
    fn a_version_1_service_is_followed_after_the_older_hello() {
        let pipe = test_pipe("v1");
        start_version_1(&pipe);
        let journal = ServiceJournal::at(&pipe);
        let root = Path::new(r"C:\");
        let cursor = journal.cursor(root).expect("a journal position");
        assert_eq!(
            cursor,
            Cursor {
                journal: 7,
                usn: 100
            }
        );
        let (tx, rx) = flume::unbounded();
        let guard = journal
            .follow(
                root,
                cursor,
                Box::new(move |e| {
                    let _ = tx.send(e);
                }),
            )
            .expect("following");
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            JournalEvent::CaughtUp
        );
        let started = Instant::now();
        assert_eq!(journal.cursor(root), Some(cursor));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        drop(guard);
    }

    /// The whole index over a service of version 1, as on a PC that updated Arke but not the
    /// service: built once, then started again from the saved index and its log with a journal
    /// position. It follows the journal, an exclusion set then is brought in line, and it doesn't
    /// stay updating.
    #[test]
    fn an_index_resumes_over_a_version_1_service() {
        use arke_core::entry::{Entry, EntryKind};
        use arke_core::fake::FakeFs;
        use arke_core::index_query::Clock;
        use arke_core::index_service::{IndexOptions, IndexService};

        let pipe = test_pipe("v1-resume");
        start_version_1(&pipe);
        let fs = FakeFs::new();
        fs.insert_dir(
            r"C:\data\hot",
            vec![Entry::new("hot-report.txt", EntryKind::File, 1, None, 0)],
        );
        fs.insert_dir(
            r"C:\keep",
            vec![Entry::new("keep-report.txt", EntryKind::File, 1, None, 0)],
        );
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("index.bin");
        let opts = || IndexOptions {
            roots: vec![PathBuf::from(r"C:\")],
            drives: Vec::new(),
            cache: Some(cache.clone()),
            threads: 2,
            thread_init: Arc::new(|| {}),
            refresh_after: Duration::ZERO,
            journal: Some(Arc::new(ServiceJournal::at(&pipe)) as Arc<dyn Journal>),
            can_build: Arc::new(|| true),
            skip_build_dirs: false,
            passive: false,
            excluded: Vec::new(),
            defaults: arke_core::index::DefaultExclusions::default(),
            max_items: None,
            incremental: false,
            private_bytes: || None,
            searches: Arc::default(),
        };
        let start =
            || IndexService::start(Arc::clone(&fs) as Arc<dyn arke_core::fs::Fs>, opts(), || {});
        let wait = |what: &str, ok: &dyn Fn() -> bool| {
            let started = Instant::now();
            while !ok() {
                assert!(
                    started.elapsed() < Duration::from_secs(30),
                    "timeout: {what}"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let settled = |svc: &IndexService| {
            let status = svc.status();
            status.count.is_some() && status.scanning.is_none() && status.live
        };
        let found = |svc: &IndexService, query: &str| -> Vec<String> {
            svc.search(query, Clock::default(), 10, false)
                .into_iter()
                .map(|hit| hit.path.display().to_string())
                .collect()
        };
        {
            let svc = start();
            wait("built and following", &|| settled(&svc));
            svc.save_changes();
        }
        assert!(
            dir.path().join("index.delta").exists(),
            "a log to resume with"
        );
        let svc = start();
        wait("resumed and following", &|| settled(&svc));
        assert_eq!(svc.rebuilds(), 0, "resumed, not rebuilt");
        svc.set_excluded(vec![PathBuf::from(r"C:\data\hot")]);
        wait("the exclusion brought in line", &|| {
            found(&svc, "hot-report").is_empty()
        });
        assert_eq!(found(&svc, "keep-report"), [r"C:\keep\keep-report.txt"]);
        assert!(svc.status().scanning.is_none());
    }

    #[test]
    fn rejects_sids_that_would_rewrite_the_rules() {
        let server = Server::new(Config {
            allowed: vec!["S-1-5-18)(A;;GA;;;WD".into()],
            pipe_name: test_pipe("sddl"),
            idle: None,
            owner_access: false,
        });
        assert!(server.run().is_err());
    }
}
