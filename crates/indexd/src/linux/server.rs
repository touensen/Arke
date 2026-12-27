// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The socket Arke connects to, and one thread per connection.
//!
//! - Anyone may connect (the socket is open to all); only the users [`Service::allows`] get an
//!   answer, the rest are hung up on.
//! - A connection's thread takes on its user's identity at once ([`privacy::become_peer`]), and
//!   sends only changes in folders that user could list, and only those on the disk asked about,
//!   within the folder asked about: not those under another disk mounted inside it, as Arke's
//!   own walk doesn't cross into one.
//! - Listing a whole disk from the service (Windows reads the MFT) has no Linux counterpart: Arke
//!   walks the disk itself.

use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use arke_core::journal::{Change, Cursor};

use super::changelog::Since;
use super::privacy::{self, Sight};
use super::service::Service;
use crate::proto::{self, Reply, Request};

/// The most changes in one message.
const BATCH: usize = 2048;
/// How often a follower that has nothing to send makes sure Arke is still there.
const PING_EVERY: Duration = Duration::from_secs(30);
/// The longest wait for Arke's next request, and for Arke to take a message.
const IO_TIMEOUT: Duration = Duration::from_secs(60);
/// The most connections at once: Arke has one per disk followed, plus a few asking.
const CONNECTIONS_MAX: usize = 64;

/// Listens on the socket, serving each connection on a thread of its own.
pub(crate) fn listen(service: Arc<Service>) -> io::Result<()> {
    let path = service.config.socket();
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))?;
    let open = Arc::new(AtomicUsize::new(0));
    std::thread::Builder::new()
        .name("socket".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                if open.fetch_add(1, Ordering::Relaxed) >= CONNECTIONS_MAX {
                    open.fetch_sub(1, Ordering::Relaxed);
                    continue;
                }
                let service = Arc::clone(&service);
                let counted = Arc::clone(&open);
                let spawned =
                    std::thread::Builder::new()
                        .name("connection".into())
                        .spawn(move || {
                            if let Err(err) = serve(&service, stream) {
                                log::debug!("connection ended: {err}");
                            }
                            counted.fetch_sub(1, Ordering::Relaxed);
                        });
                if spawned.is_err() {
                    open.fetch_sub(1, Ordering::Relaxed);
                }
            }
        })?;
    Ok(())
}

fn send(stream: &mut UnixStream, reply: &Reply) -> io::Result<()> {
    proto::write_frame(stream, &reply.encode())
}

fn receive(stream: &mut UnixStream) -> io::Result<Request> {
    let frame = proto::read_frame(stream)?;
    Request::decode(&frame).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad request"))
}

fn serve(service: &Service, mut stream: UnixStream) -> io::Result<()> {
    let peer = privacy::peer(&stream)?;
    if !service.allows(peer.uid) {
        log::info!("uid {} isn't one of the service's users", peer.uid);
        return Ok(());
    }
    // From here on this thread opens and checks files as the user.
    privacy::become_peer(&peer)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let hello = receive(&mut stream)?;
    if !matches!(hello, Request::Hello { .. }) {
        return Ok(());
    }
    // The changes kept here don't pair a folder's old and new paths: nothing beyond version 2's
    // Hello is offered.
    let (reply, agreed) = proto::answer(&hello, 0);
    send(&mut stream, &reply)?;
    if agreed.is_none() {
        return Ok(());
    }
    loop {
        match receive(&mut stream)? {
            Request::Hello { .. } => return Ok(()),
            Request::Cursor { root } => {
                send(&mut stream, &Reply::Cursor(service.cursor(&root)))?;
            }
            Request::Follow { root, from } => return follow(service, &mut stream, &root, from),
            Request::List { .. } => {
                send(
                    &mut stream,
                    &Reply::ListFailed("Linux has no file table to read".into()),
                )?;
            }
        }
    }
}

/// Sends the changes after `from`, says when they're all sent, then sends new ones as they
/// come, until Arke hangs up or the journal starts anew.
///
/// The mount `root` is on when following starts is its boundary. Once that changes (the disk at
/// `root` was unmounted, or one was mounted there), Arke loses its place: what it indexed there
/// is another disk's now, and it walks it again and asks for that disk's position.
fn follow(service: &Service, stream: &mut UnixStream, root: &Path, from: Cursor) -> io::Result<()> {
    let Some(volume) = service.volume_of(root) else {
        return send(stream, &Reply::Lost);
    };
    let Some(boundary) = service.mounts().of(root).map(|m| m.point.clone()) else {
        return send(stream, &Reply::Lost);
    };
    let moved = || service.mounts().of(root).map(|m| &m.point) != Some(&boundary);
    let mut sight = Sight::default();
    let mut at = from;
    let mut caught_up = false;
    loop {
        let next = {
            let mut log = volume.log.lock();
            loop {
                // Told on every mount and unmount too.
                if moved() {
                    break Some(Since::Lost);
                }
                match log.since(at, BATCH) {
                    Since::Changes(changes, _) if changes.is_empty() && caught_up => {
                        if volume.changed.wait_for(&mut log, PING_EVERY).timed_out() {
                            break None;
                        }
                    }
                    since => break Some(since),
                }
            }
        };
        match next {
            None => send(stream, &Reply::Ping)?,
            Some(Since::Lost) => return send(stream, &Reply::Lost),
            Some(Since::Changes(changes, cursor)) => {
                let last = changes.len() < BATCH;
                let mounts = service.mounts();
                let changes: Vec<Change> = changes
                    .into_iter()
                    .filter(|c| {
                        c.path.starts_with(root)
                            && mounts.of(&c.path).map(|m| &m.point) == Some(&boundary)
                            && sight.sees(&c.path)
                    })
                    .collect();
                if cursor != at {
                    send(stream, &Reply::Changes { changes, cursor })?;
                }
                at = cursor;
                if last && !caught_up {
                    caught_up = true;
                    send(stream, &Reply::CaughtUp)?;
                }
            }
        }
    }
}
