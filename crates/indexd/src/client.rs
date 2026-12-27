// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke's side: connects to the background service and implements [`arke_core::journal::Journal`].
//!
//! - If the service isn't running, asks the system to start it (install granted this user that
//!   right). Not installed means unsupported.
//! - Connects with `SECURITY_IDENTIFICATION`, so the service can't act as Arke's user.
//! - Checks that the pipe's server is the service itself (matching PID), not a squatter that
//!   created the same name first.
//! - Every step has a timeout: a stuck service only disables live updates, it never hangs Arke.

use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use arke_core::journal::{Cursor, Journal, JournalCallback, JournalEvent, ListSink};
use arke_core::wide;
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_SERVICE_ALREADY_RUNNING, GENERIC_READ,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_MODE, FILE_WRITE_DATA, OPEN_EXISTING, ReadFile,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows::Win32::System::IO::CancelIoEx;
use windows::Win32::System::Pipes::{GetNamedPipeServerProcessId, WaitNamedPipeW};
use windows::Win32::System::Services::{
    OpenSCManagerW, OpenServiceW, QueryServiceStatusEx, SC_HANDLE, SC_MANAGER_CONNECT,
    SC_STATUS_PROCESS_INFO, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START,
    SERVICE_STATUS_PROCESS, StartServiceW,
};
use windows::core::{Owned, PCWSTR};

use crate::proto::{self, Agreed, Reply, Request};
use crate::sec::OwnedHandle;

/// Timeout for connecting, including asking the system to start the service.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Wait for the first listing batch. The service reads the whole MFT first, which takes a while
/// for large volumes on spinning disks.
const LIST_FIRST_TIMEOUT: Duration = Duration::from_secs(180);
/// Wait for each later batch.
const LIST_NEXT_TIMEOUT: Duration = Duration::from_secs(30);
/// While waiting for a batch, how often the sink is asked (with an empty batch) whether it still
/// wants the listing, so a caller that has stopped needn't wait for the service to read the MFT.
const LIST_ASK_EVERY: Duration = Duration::from_millis(100);

/// In development, connect to a service run with `arke-indexd console` (`ARKE_INDEXD_PIPE`).
/// Ignored in release so nobody can redirect Arke to another pipe; the server isn't verified then.
fn dev_pipe() -> Option<String> {
    if cfg!(debug_assertions) {
        std::env::var("ARKE_INDEXD_PIPE").ok()
    } else {
        None
    }
}

/// A service or service control manager handle, closed on drop.
struct Service(Owned<SC_HANDLE>);

fn open_service(access: u32) -> Option<Service> {
    // SAFETY: asks for connect access only.
    let manager = unsafe { OpenSCManagerW(None, None, SC_MANAGER_CONNECT) }.ok()?;
    // SAFETY: OpenSCManagerW returned a new handle that only this function holds.
    let manager = unsafe { Owned::new(manager) };
    let name = wide(proto::SERVICE_NAME);
    // SAFETY: name is NUL-terminated and valid for the call; manager is a valid handle.
    let service = unsafe { OpenServiceW(*manager, PCWSTR(name.as_ptr()), access) }.ok()?;
    // SAFETY: OpenServiceW returned a new handle that only the returned Service holds.
    Some(Service(unsafe { Owned::new(service) }))
}

/// Whether the background service is installed (asks the system, doesn't connect).
pub fn installed() -> bool {
    open_service(SERVICE_QUERY_STATUS).is_some()
}

/// Version of the installed service's program (`ProductVersion` of the copy in Program Files);
/// `None` if it can't be read (missing file, no version). The copy is made at install and isn't
/// replaced when Arke updates, so Arke compares this with its own version.
pub fn installed_version() -> Option<String> {
    product_version(&crate::install::install_path()?)
}

/// `ProductVersion` from a program's version resource, in the first language it declares (system
/// programs are often localized), else US English.
pub fn product_version(path: &Path) -> Option<String> {
    use windows::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    };
    let name: Vec<u16> = arke_core::wide(path);
    // SAFETY: name is NUL-terminated and valid for the call.
    let size = unsafe { GetFileVersionInfoSizeW(PCWSTR(name.as_ptr()), None) };
    if size == 0 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    // SAFETY: name is NUL-terminated; the buffer is as large as the system asked for.
    unsafe { GetFileVersionInfoW(PCWSTR(name.as_ptr()), None, size, data.as_mut_ptr().cast()) }
        .ok()?;
    // A value as UTF-16 units (copied, the buffer has no alignment guarantee); `len` counts
    // characters for strings and bytes for the translation table, so both read `len` units at
    // most and stop at the buffer's end.
    let query = |key: &str| -> Option<Vec<u16>> {
        let key = wide(key);
        let mut value: *mut std::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        // SAFETY: data holds the version resource read above; key is NUL-terminated; the out
        // pointers are valid for the call.
        let found = unsafe {
            VerQueryValueW(
                data.as_ptr().cast(),
                PCWSTR(key.as_ptr()),
                &raw mut value,
                &raw mut len,
            )
        }
        .as_bool();
        if !found || value.is_null() || len == 0 {
            return None;
        }
        let start = value.cast_const().cast::<u8>();
        let base = data.as_ptr();
        // SAFETY: the value VerQueryValueW points to lives inside `data`, so both pointers are in
        // the same allocation.
        let offset = unsafe { start.offset_from(base) };
        let available = data.len().saturating_sub(offset.max(0).cast_unsigned());
        let units = (len as usize).min(available / 2);
        Some(
            (0..units)
                .map(|i| {
                    // SAFETY: `units` stops at the end of `data`, so both bytes are inside it,
                    // read before it's dropped.
                    unsafe { start.wrapping_add(i * 2).cast::<u16>().read_unaligned() }
                })
                .collect(),
        )
    };
    // Pairs of (language, code page), each a u16.
    let block = query(r"\VarFileInfo\Translation")
        .filter(|pair| pair.len() >= 2)
        .map_or_else(
            || "040904B0".to_owned(),
            |pair| format!("{:04X}{:04X}", pair[0], pair[1]),
        );
    let chars = query(&format!(r"\StringFileInfo\{block}\ProductVersion"))?;
    let text = String::from_utf16_lossy(&chars);
    Some(text.trim_end_matches('\0').to_owned()).filter(|t| !t.is_empty())
}

/// The service's PID, if it's running.
fn service_pid(service: &Service) -> Option<u32> {
    let mut status = SERVICE_STATUS_PROCESS::default();
    let mut needed = 0u32;
    // SAFETY: the bytes of `status`, a plain struct that any bytes are valid for.
    let buffer = unsafe {
        std::slice::from_raw_parts_mut(
            (&raw mut status).cast::<u8>(),
            size_of::<SERVICE_STATUS_PROCESS>(),
        )
    };
    // SAFETY: the out buffer is a SERVICE_STATUS_PROCESS of the right size, valid for the call.
    unsafe {
        QueryServiceStatusEx(
            *service.0,
            SC_STATUS_PROCESS_INFO,
            Some(buffer),
            &raw mut needed,
        )
    }
    .ok()?;
    (status.dwCurrentState == SERVICE_RUNNING && status.dwProcessId != 0)
        .then_some(status.dwProcessId)
}

#[derive(Debug)]
enum ConnectError {
    /// The service isn't installed.
    NotInstalled,
    Failed,
}

fn try_open(name: &[u16]) -> windows::core::Result<OwnedHandle> {
    // SAFETY: name is NUL-terminated and valid for the call. Asks for read and write data only,
    // not the right to create pipe instances.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            GENERIC_READ.0 | FILE_WRITE_DATA.0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            None,
        )
    }?;
    Ok(OwnedHandle(handle))
}

/// Connects. `custom` is a development or test pipe name (no service, server not verified).
fn connect(custom: Option<&str>) -> Result<OwnedHandle, ConnectError> {
    let service = match custom {
        Some(_) => None,
        None => Some(
            open_service(SERVICE_QUERY_STATUS | SERVICE_START).ok_or(ConnectError::NotInstalled)?,
        ),
    };
    let name = wide(custom.unwrap_or(proto::PIPE_NAME));
    let started = Instant::now();
    let mut asked_to_start = false;
    // What it waited for, logged when it gives up (Arke then watches instead, #1389).
    let mut waiting: &str;
    let pipe = loop {
        match try_open(&name) {
            Ok(pipe) => break pipe,
            Err(err) if err.code() == ERROR_PIPE_BUSY.to_hresult() => {
                waiting = "a free pipe instance";
                // Ignored: the loop tries to open the pipe again either way, until the timeout.
                // SAFETY: name is NUL-terminated and valid for the call.
                let _ = unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), 1000) };
            }
            Err(err) if err.code() == ERROR_FILE_NOT_FOUND.to_hresult() => {
                waiting = "the service to start";
                // Service not running: ask the system to start it (once), then wait for the pipe.
                if let Some(service) = &service
                    && !asked_to_start
                {
                    asked_to_start = true;
                    // SAFETY: service is a valid handle with SERVICE_START access; no arguments.
                    if let Err(err) = unsafe { StartServiceW(*service.0, None) }
                        && err.code() != ERROR_SERVICE_ALREADY_RUNNING.to_hresult()
                    {
                        log::warn!("could not start the Arke index service: {err}");
                        return Err(ConnectError::Failed);
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(err) => {
                log::warn!("could not connect to the Arke index service: {err}");
                return Err(ConnectError::Failed);
            }
        }
        if started.elapsed() > CONNECT_TIMEOUT {
            log::warn!(
                "Arke index service: gave up after {} s waiting for {waiting}",
                CONNECT_TIMEOUT.as_secs()
            );
            return Err(ConnectError::Failed);
        }
    };
    // The other end of the pipe must be the service.
    if let Some(service) = &service {
        let mut server = 0u32;
        // SAFETY: pipe is a valid pipe handle; server is a valid out pointer.
        let ok = unsafe { GetNamedPipeServerProcessId(pipe.0, &raw mut server) }.is_ok();
        if !ok || service_pid(service) != Some(server) {
            log::warn!("Arke index service pipe was not created by the service; not using it");
            return Err(ConnectError::Failed);
        }
    }
    Ok(pipe)
}

/// Pipe reader and writer.
struct PipeIo<'a>(&'a OwnedHandle);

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

fn send(pipe: &OwnedHandle, req: &Request) -> io::Result<()> {
    proto::write_frame(&mut PipeIo(pipe), &req.encode())
}

fn receive(pipe: &OwnedHandle) -> io::Result<Reply> {
    let frame = proto::read_frame(&mut PipeIo(pipe))?;
    Reply::decode(&frame).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad reply"))
}

/// The service hung up on the newer Hello without answering (one of version 1, which can't read
/// it): later connections open with the Hello of version 1 straight away. Cleared when a
/// connection to it ends ([`JournalEvent::Disconnected`]): the service may have been updated.
static LEGACY_SERVICE: AtomicBool = AtomicBool::new(false);

/// Connects and agrees on the protocol version and what both sides can do
/// ([`proto::answer`]). A service of version 1 hangs up on the newer Hello without a word: the
/// connection is opened again with the Hello it knows.
fn session(custom: Option<&str>) -> Option<(OwnedHandle, Agreed)> {
    let legacy = LEGACY_SERVICE.load(Ordering::Relaxed);
    log::debug!(
        "index service: connecting (Hello of version {})",
        if legacy { 1 } else { proto::VERSION }
    );
    match hello_on(connect(custom).ok()?, legacy) {
        Ok(session) => Some(session),
        Err(err) if !legacy => {
            log::debug!("index service: no answer to the newer Hello ({err}), asking in version 1");
            let session = hello_on(connect(custom).ok()?, true)
                .inspect_err(|err| log::warn!("Arke index service didn't answer: {err}"))
                .ok()?;
            log::info!("Arke index service speaks version 1 only: {err}");
            LEGACY_SERVICE.store(true, Ordering::Relaxed);
            Some(session)
        }
        Err(err) => {
            log::warn!("Arke index service didn't answer: {err}");
            None
        }
    }
}

/// Sends the Hello (of version 1 when `legacy`) and reads what both use from the answer.
fn hello_on(pipe: OwnedHandle, legacy: bool) -> io::Result<(OwnedHandle, Agreed)> {
    let hello = proto::hello(legacy, proto::CAPS);
    send(&pipe, &hello)?;
    let reply = receive(&pipe)?;
    match proto::agreed(&hello, &reply) {
        Some(agreed) => {
            log::debug!("index service: Hello answered, using {agreed:?}");
            Ok((pipe, agreed))
        }
        None => Err(io::Error::other(format!("version mismatch: {reply:?}"))),
    }
}

/// Runs `f` on a helper thread and waits at most `timeout`. If the service hangs, the helper is
/// left behind and the caller moves on.
fn with_timeout<T: Send + 'static>(
    timeout: Duration,
    f: impl FnOnce() -> Option<T> + Send + 'static,
) -> Option<T> {
    let (tx, rx) = flume::bounded(1);
    std::thread::Builder::new()
        .name("arke-indexd-client".into())
        .spawn(move || {
            let _ = tx.send(f());
        })
        .ok()?;
    rx.recv_timeout(timeout).ok().flatten()
}

/// [`with_timeout`] that also asks `wanted` every [`LIST_ASK_EVERY`] whether the answer is still
/// wanted: `Err(Interrupted)` at once when it isn't, so a caller that has stopped needn't wait
/// for the service to start or answer.
fn with_timeout_while<T: Send + 'static>(
    timeout: Duration,
    wanted: &mut dyn FnMut() -> bool,
    f: impl FnOnce() -> Option<T> + Send + 'static,
) -> io::Result<Option<T>> {
    let (tx, rx) = flume::bounded(1);
    std::thread::Builder::new()
        .name("arke-indexd-client".into())
        .spawn(move || {
            let _ = tx.send(f());
        })?;
    let started = Instant::now();
    loop {
        match rx.recv_timeout(LIST_ASK_EVERY.min(timeout.saturating_sub(started.elapsed()))) {
            Ok(answer) => return Ok(answer),
            Err(flume::RecvTimeoutError::Timeout) if started.elapsed() < timeout => {
                if !wanted() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
            }
            Err(_) => return Ok(None),
        }
    }
}

/// Which profile folders the service lists without their contents: every one in the profiles
/// folder but this user's own and Public (the service's privacy rule).
pub fn profiles() -> Option<arke_core::dirsize::Profiles> {
    Some(arke_core::dirsize::Profiles {
        dir: crate::server::profiles_dir()?,
        mine: std::env::var_os("USERPROFILE").map(std::path::PathBuf::from),
    })
}

/// Reads the USN journal through the background service.
#[derive(Default)]
pub struct ServiceJournal {
    /// Development or test pipe; `None` means the installed service.
    custom: Option<String>,
    /// Ask the service to read the MFT at very low I/O priority (see [`Request::List`]).
    background: bool,
}

impl ServiceJournal {
    /// Uses the installed service (or `ARKE_INDEXD_PIPE` in debug builds).
    pub fn new() -> Self {
        Self {
            custom: dev_pipe(),
            background: false,
        }
    }

    /// Lists at very low I/O priority. Only for a rescan with an older index to show, and only
    /// against a service that knows the flag (an older one rejects the request).
    #[must_use]
    pub const fn background(mut self, on: bool) -> Self {
        self.background = on;
        self
    }

    /// Connects to the named pipe (tests only; no service, server not verified).
    #[cfg(debug_assertions)]
    pub fn at(pipe: &str) -> Self {
        Self {
            custom: Some(pipe.to_string()),
            background: false,
        }
    }
}

impl Journal for ServiceJournal {
    fn cursor(&self, root: &Path) -> Option<Cursor> {
        let root = root.to_path_buf();
        let custom = self.custom.clone();
        let asked = root.display().to_string();
        let answer = with_timeout(CONNECT_TIMEOUT * 2, move || {
            let (pipe, _) = session(custom.as_deref())?;
            log::debug!(
                "index service: asking the journal position of {}",
                root.display()
            );
            send(&pipe, &Request::Cursor { root }).ok()?;
            let reply = receive(&pipe);
            log::debug!("index service: journal position answer: {reply:?}");
            match reply.ok()? {
                Reply::Cursor(cursor) => cursor,
                _ => None,
            }
        });
        if answer.is_none() {
            log::debug!("index service: no journal position for {asked} (no answer, or none)");
        }
        answer
    }

    fn list(&self, root: &Path, sink: ListSink) -> io::Result<()> {
        let root = root.to_path_buf();
        let custom = self.custom.clone();
        let background = self.background;
        // Connecting may wait for the service to start: the sink is asked meanwhile too. A pipe
        // that comes after it gave up is dropped, which tells the service nobody is listening.
        let pipe = with_timeout_while(CONNECT_TIMEOUT * 2, &mut || sink(Vec::new()), move || {
            let (pipe, _) = session(custom.as_deref())?;
            send(&pipe, &Request::List { root, background }).ok()?;
            Some(pipe)
        })?
        .ok_or_else(|| io::Error::other("Arke index service unavailable"))?;
        // Receive on another thread so a stuck service times out here (falling back to a walk)
        // instead of stalling the index build.
        let pipe = Arc::new(pipe);
        // Leaving early (stopped, timed out) cancels the pending read: the reader thread then
        // ends and closes the pipe, and the service stops reading the MFT for nobody. Dropping
        // the receiver alone left the thread waiting in ReadFile until the first batch.
        let _cancel = ListGuard(Arc::clone(&pipe));
        let (tx, rx) = flume::bounded::<io::Result<Reply>>(4);
        std::thread::Builder::new()
            .name("arke-indexd-list".into())
            .spawn(move || {
                loop {
                    let reply = receive(&pipe);
                    let last = !matches!(reply, Ok(Reply::Listing(_)));
                    // Receiver gone (cancelled, timed out): close the pipe, the service stops when
                    // it can't send.
                    if tx.send(reply).is_err() || last {
                        return;
                    }
                }
            })?;
        let mut timeout = LIST_FIRST_TIMEOUT;
        loop {
            let waiting = std::time::Instant::now();
            let reply = loop {
                match rx.recv_timeout(LIST_ASK_EVERY.min(timeout)) {
                    Ok(reply) => break reply,
                    Err(flume::RecvTimeoutError::Timeout) if waiting.elapsed() < timeout => {
                        // Stopped: `ListGuard` cancels the read, so the service stops reading.
                        if !sink(Vec::new()) {
                            return Err(io::ErrorKind::Interrupted.into());
                        }
                    }
                    Err(flume::RecvTimeoutError::Timeout) => {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "index service timed out",
                        ));
                    }
                    Err(flume::RecvTimeoutError::Disconnected) => {
                        return Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "index service connection closed",
                        ));
                    }
                }
            }?;
            timeout = LIST_NEXT_TIMEOUT;
            match reply {
                Reply::Listing(items) => {
                    if !sink(items) {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                }
                Reply::ListDone => return Ok(()),
                Reply::ListFailed(why) => {
                    return Err(io::Error::new(io::ErrorKind::Unsupported, why));
                }
                other => return Err(io::Error::other(format!("unexpected reply {other:?}"))),
            }
        }
    }

    fn follow(
        &self,
        root: &Path,
        from: Cursor,
        on_event: JournalCallback,
    ) -> io::Result<Box<dyn Send>> {
        let root = root.to_path_buf();
        let custom = self.custom.clone();
        let pipe = with_timeout(CONNECT_TIMEOUT * 2, move || {
            // Changes come as this side reads them whatever was agreed: the service sends only
            // what both can do.
            let (pipe, _) = session(custom.as_deref())?;
            log::debug!("index service: following {} from {from:?}", root.display());
            send(&pipe, &Request::Follow { root, from }).ok()?;
            Some(pipe)
        })
        .ok_or_else(|| io::Error::other("Arke index service unavailable"))?;
        let follow = Arc::new(Follow {
            pipe,
            stopped: AtomicBool::new(false),
        });
        let reader = Arc::clone(&follow);
        std::thread::Builder::new()
            .name("arke-indexd-follow".into())
            .spawn(move || {
                loop {
                    let reply = receive(&reader.pipe);
                    if reader.stopped.load(Ordering::Relaxed) {
                        return;
                    }
                    let event = match reply {
                        Ok(Reply::Changes { changes, cursor }) => {
                            JournalEvent::Changed { changes, cursor }
                        }
                        Ok(Reply::CaughtUp) => {
                            log::debug!("index service: caught up with the journal");
                            JournalEvent::CaughtUp
                        }
                        Ok(Reply::Ping) => continue,
                        // Unknown reply: changes may be missed.
                        Ok(_) => {
                            on_event(JournalEvent::Lost);
                            return;
                        }
                        // The service stopped or is being updated; the journal itself goes on, so
                        // following again from the last position misses nothing (#343). The one
                        // that comes back may speak a newer version.
                        Err(_) => {
                            LEGACY_SERVICE.store(false, Ordering::Relaxed);
                            on_event(JournalEvent::Disconnected);
                            return;
                        }
                    };
                    let lost = event == JournalEvent::Lost;
                    on_event(event);
                    if lost {
                        return;
                    }
                }
            })?;
        Ok(Box::new(FollowGuard(follow)))
    }
}

struct Follow {
    pipe: OwnedHandle,
    stopped: AtomicBool,
}

/// Cancels a listing's pending read on drop (harmless once the reader has finished).
struct ListGuard(Arc<OwnedHandle>);

impl Drop for ListGuard {
    fn drop(&mut self) {
        // Ignored: it fails when no read is pending (the reader has finished), which is fine.
        // SAFETY: the handle is kept alive by the Arc; cancels all pending I/O on it.
        let _ = unsafe { CancelIoEx(self.0.0, None) };
    }
}

/// Stops following on drop by cancelling the pending read, which ends the reader thread.
struct FollowGuard(Arc<Follow>);

impl Drop for FollowGuard {
    fn drop(&mut self) {
        self.0.stopped.store(true, Ordering::Relaxed);
        // Ignored: it fails when no read is pending (the reader has ended), which is fine.
        // SAFETY: pipe is a valid handle kept alive by the Arc; cancels all pending I/O on it.
        let _ = unsafe { CancelIoEx(self.0.pipe.0, None) };
    }
}

#[cfg(test)]
mod list_tests {
    use super::*;

    /// A listing given up while still connecting (no service answers on the pipe) ends at once,
    /// not after the connect timeout.
    #[test]
    fn giving_up_while_connecting_ends_the_listing() {
        let pipe = format!(r"\\.\pipe\arke-indexd-test.nobody.{}", std::process::id());
        let journal = ServiceJournal::at(&pipe);
        let started = Instant::now();
        let listed = journal.list(Path::new(r"C:\"), &mut |_| false);
        assert_eq!(listed.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }
}

#[cfg(test)]
mod version_tests {
    use super::product_version;
    use std::path::Path;

    /// Windows' own programs carry a version: it reads back. A missing file has none.
    #[test]
    fn reads_a_programs_version() {
        let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let notepad = Path::new(&system).join(r"System32\notepad.exe");
        let version = product_version(&notepad).expect("notepad.exe has a version");
        assert!(
            version.chars().next().is_some_and(|c| c.is_ascii_digit()),
            "{version}"
        );
        assert_eq!(product_version(Path::new(r"C:\no\such\arke.exe")), None);
    }
}
