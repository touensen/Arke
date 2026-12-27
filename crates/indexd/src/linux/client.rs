// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke's side on Linux: connects to the service's socket and implements
//! [`arke_core::journal::Journal`].
//!
//! - Not installed, or not running: no position, so Arke watches folders itself.
//! - Checks that root is at the other end: only root can make the socket where it is, but a
//!   service that isn't running leaves its folder for systemd to remove.
//! - Every step has a timeout: a stuck service only stops live updates, it never hangs Arke.

use std::io;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use arke_core::journal::{Cursor, Journal, JournalCallback, JournalEvent};

use super::privacy;
use crate::proto::{self, Reply, Request, SOCKET_PATH};

/// The longest wait for the service to take a request or answer one, a disk's position included
/// (following a disk the first time mounts and marks it).
const TIMEOUT: Duration = Duration::from_secs(15);

/// Whether the service is installed (its systemd unit is there).
pub fn installed() -> bool {
    Path::new(super::install::UNIT_PATH).exists()
}

/// Whether the system's configuration, not Arke, says whether the service runs: on NixOS, whose
/// `/etc` is built from that configuration, `programs.arke.searchService` of Arke's flake.
pub fn from_config() -> bool {
    super::install::nixos()
}

/// The running service's version, which it writes down as it starts: Arke compares it with its
/// own. `None` when it never ran.
pub fn installed_version() -> Option<String> {
    let text = std::fs::read_to_string(Path::new(super::STATE_DIR).join("version")).ok()?;
    let version = text.trim();
    (!version.is_empty()).then(|| version.to_string())
}

/// Whose home folders the service lists without contents: none, as it lists nothing (Arke walks
/// the disks itself), and it hides changes in folders the user can't list.
pub fn profiles() -> Option<arke_core::dirsize::Profiles> {
    None
}

/// The service's journal of the disks' changes.
#[derive(Clone, Debug)]
pub struct ServiceJournal {
    socket: PathBuf,
}

impl Default for ServiceJournal {
    fn default() -> Self {
        Self::new()
    }
}

impl ServiceJournal {
    /// The installed service's (in development, `ARKE_INDEXD_SOCKET`'s).
    pub fn new() -> Self {
        let custom = cfg!(debug_assertions)
            .then(|| std::env::var_os("ARKE_INDEXD_SOCKET"))
            .flatten();
        Self {
            socket: custom.map_or_else(|| PathBuf::from(SOCKET_PATH), PathBuf::from),
        }
    }

    /// For Windows' sake: Linux's service lists nothing, so there's no listing to slow down.
    #[must_use]
    pub const fn background(self, _on: bool) -> Self {
        self
    }

    /// The service listening on `socket` (tests).
    pub fn at(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    /// Connects and agrees on the protocol version ([`proto::answer`]); a service of version 1
    /// hangs up on the newer Hello without a word, and is asked again with the one it knows.
    fn session(&self) -> io::Result<UnixStream> {
        match self.hello_on(false) {
            Ok(stream) => Ok(stream),
            Err(err) if err.kind() != io::ErrorKind::PermissionDenied => self.hello_on(true),
            Err(err) => Err(err),
        }
    }

    /// Connects and sends the Hello (of version 1 when `legacy`).
    fn hello_on(&self, legacy: bool) -> io::Result<UnixStream> {
        let mut stream = UnixStream::connect(&self.socket)?;
        let server = privacy::peer(&stream)?;
        // SAFETY: no arguments.
        let me = unsafe { libc::geteuid() };
        if server.uid != 0 && server.uid != me {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("the index service's socket is uid {}'s", server.uid),
            ));
        }
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        let hello = proto::hello(legacy, proto::CAPS);
        send(&mut stream, &hello)?;
        let reply = receive(&mut stream)?;
        match proto::agreed(&hello, &reply) {
            Some(_) => Ok(stream),
            None => Err(io::Error::other(format!(
                "index service version mismatch: {reply:?}"
            ))),
        }
    }
}

fn send(stream: &mut UnixStream, req: &Request) -> io::Result<()> {
    proto::write_frame(stream, &req.encode())
}

fn receive(stream: &mut UnixStream) -> io::Result<Reply> {
    let frame = proto::read_frame(stream)?;
    Reply::decode(&frame).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad reply"))
}

impl Journal for ServiceJournal {
    fn cursor(&self, root: &Path) -> Option<Cursor> {
        let mut stream = self.session().ok()?;
        send(
            &mut stream,
            &Request::Cursor {
                root: root.to_path_buf(),
            },
        )
        .ok()?;
        match receive(&mut stream).ok()? {
            Reply::Cursor(cursor) => cursor,
            _ => None,
        }
    }

    fn follow(
        &self,
        root: &Path,
        from: Cursor,
        on_event: JournalCallback,
    ) -> io::Result<Box<dyn Send>> {
        let mut stream = self.session()?;
        send(
            &mut stream,
            &Request::Follow {
                root: root.to_path_buf(),
                from,
            },
        )?;
        // The service pings every 30 seconds while nothing changes: waiting twice as long
        // without a word means it's stuck.
        stream.set_read_timeout(Some(Duration::from_secs(90)))?;
        let stopped = Arc::new(AtomicBool::new(false));
        let guard = FollowGuard {
            stream: stream.try_clone()?,
            stopped: Arc::clone(&stopped),
        };
        std::thread::Builder::new()
            .name("arke-indexd-follow".into())
            .spawn(move || {
                loop {
                    let reply = receive(&mut stream);
                    if stopped.load(Ordering::Relaxed) {
                        return;
                    }
                    let event = match reply {
                        Ok(Reply::Changes { changes, cursor }) => {
                            JournalEvent::Changed { changes, cursor }
                        }
                        Ok(Reply::CaughtUp) => JournalEvent::CaughtUp,
                        Ok(Reply::Ping) => continue,
                        // Lost, or an unknown reply: changes may be missed.
                        Ok(_) => {
                            on_event(JournalEvent::Lost);
                            return;
                        }
                        // The service stopped or restarted; its journal is saved on a clean stop,
                        // so following again from the last position may miss nothing.
                        Err(_) => {
                            on_event(JournalEvent::Disconnected);
                            return;
                        }
                    };
                    on_event(event);
                }
            })?;
        Ok(Box::new(guard))
    }
}

/// Stops following on drop: shutting the socket ends the reader's wait.
struct FollowGuard {
    stream: UnixStream,
    stopped: Arc<AtomicBool>,
}

impl Drop for FollowGuard {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}
