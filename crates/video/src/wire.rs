// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Lines that carry file descriptors, over a Unix stream socket (Linux): the host's output is
//! one, and the descriptor of a ring of frames ([`crate::ring`]) goes with the `opened` or
//! `resized` line that names it (`SCM_RIGHTS`). The kernel puts each descriptor in Arke's process
//! as it receives the line, so a host that dies after sending leaves nothing half handed over.
//!
//! The descriptors are attached to a line's first bytes and arrive no later than its last, and
//! lines arrive in order, so [`Receiver`] keeps those it gets in order and hands them to the lines
//! that name them, first come first served.

use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd as _, BorrowedFd, FromRawFd as _, OwnedFd, RawFd};

/// Most descriptors one line may carry.
pub const MAX_FDS: usize = 8;
/// A longer line isn't one of the protocol's: it is dropped.
const MAX_LINE: usize = 1 << 20;

/// Sends `bytes` (one line or more) on `socket`, with `fds` attached. Never raises `SIGPIPE`; a
/// socket whose reader is gone fails with `EPIPE`. Not a socket: `ENOTSOCK`, before anything is
/// sent.
pub fn send(socket: BorrowedFd<'_>, bytes: &[u8], fds: &[RawFd]) -> io::Result<()> {
    if fds.len() > MAX_FDS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "too many descriptors for one line",
        ));
    }
    let mut sent = 0;
    // The descriptors go with the first part; if the socket takes only part of the line, the
    // rest follows without them.
    let mut attach = fds;
    while sent < bytes.len() {
        match send_part(socket.as_raw_fd(), &bytes[sent..], attach) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                sent += n;
                attach = &[];
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Room for the control message of [`MAX_FDS`] descriptors (and more, so a host that sends too
/// many gets its line refused rather than its descriptors cut), aligned as `cmsghdr` must be.
#[repr(C, align(8))]
struct ControlSpace([u8; 256]);

/// One `sendmsg`: what of `bytes` went.
fn send_part(socket: RawFd, bytes: &[u8], fds: &[RawFd]) -> io::Result<usize> {
    let mut iov = libc::iovec {
        iov_base: bytes.as_ptr().cast_mut().cast(),
        iov_len: bytes.len(),
    };
    let mut space = ControlSpace([0; 256]);
    // SAFETY: `msghdr` is plain data, for which all zeroes (null pointers, zero lengths) is a
    // valid value; musl's has private padding fields, hence zeroed rather than a literal.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &raw mut iov;
    msg.msg_iovlen = 1;
    if !fds.is_empty() {
        let data_len = std::mem::size_of_val(fds) as u32;
        // SAFETY: arithmetic on its argument only.
        let room = unsafe { libc::CMSG_SPACE(data_len) };
        debug_assert!(room as usize <= space.0.len());
        msg.msg_control = space.0.as_mut_ptr().cast();
        msg.msg_controllen = room as _;
        // SAFETY: `msg` has a control buffer of `room` bytes, enough for one header.
        let header = unsafe { libc::CMSG_FIRSTHDR(&raw const msg) };
        if header.is_null() {
            return Err(io::Error::other("no room for the descriptors"));
        }
        // SAFETY: arithmetic on its argument only.
        let len = unsafe { libc::CMSG_LEN(data_len) };
        // SAFETY: `header` points to the start of `space`, aligned and large enough for a
        // `cmsghdr` (CMSG_FIRSTHDR checked the room).
        unsafe {
            header.write(libc::cmsghdr {
                cmsg_len: len as _,
                cmsg_level: libc::SOL_SOCKET,
                cmsg_type: libc::SCM_RIGHTS,
            });
        }
        // SAFETY: `header` is the valid header just written.
        let data = unsafe { libc::CMSG_DATA(header) };
        // SAFETY: CMSG_SPACE(data_len) bytes were reserved from the header on, so `data_len`
        // bytes fit after it; the source is `fds` itself and the two don't overlap.
        unsafe {
            std::ptr::copy_nonoverlapping(fds.as_ptr().cast::<u8>(), data, data_len as usize);
        }
    }
    // SAFETY: `msg` points to `iov` (over `bytes`) and to `space`, all alive for the call.
    let n = unsafe { libc::sendmsg(socket, &raw const msg, libc::MSG_NOSIGNAL) };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}

/// A length as the C library's type for it, whichever that is (glibc and musl differ).
fn length<T: TryInto<U>, U: Default>(n: T) -> U {
    n.try_into().unwrap_or_default()
}

/// Reads lines from a socket, with the descriptors that came with them.
pub struct Receiver {
    socket: OwnedFd,
    /// Bytes read and not yet returned as lines.
    pending: Vec<u8>,
    /// Descriptors received and not yet taken, in order.
    fds: VecDeque<OwnedFd>,
    /// The other side closed the socket.
    ended: bool,
}

impl Receiver {
    /// Reads from `socket`.
    pub fn new(socket: OwnedFd) -> Self {
        Self {
            socket,
            pending: Vec::new(),
            fds: VecDeque::new(),
            ended: false,
        }
    }

    /// The next line, without its line break; `None` once the other side closed the socket (a
    /// last line without a break is dropped: the writer died in it). Waits for it.
    pub fn next_line(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            if let Some(end) = self.pending.iter().position(|&b| b == b'\n') {
                let mut line: Vec<u8> = self.pending.drain(..=end).collect();
                line.pop();
                return Ok(Some(line));
            }
            if self.ended {
                return Ok(None);
            }
            if self.pending.len() > MAX_LINE {
                // Not a line of the protocol: skip it to its end.
                self.pending.clear();
            }
            self.receive()?;
        }
    }

    /// The first `count` descriptors received and not taken yet (fewer if fewer came).
    pub fn take_fds(&mut self, count: usize) -> Vec<OwnedFd> {
        let count = count.min(self.fds.len());
        self.fds.drain(..count).collect()
    }

    /// One `recvmsg`: its bytes go to `pending`, its descriptors to `fds`.
    fn receive(&mut self) -> io::Result<()> {
        let mut buf = [0u8; 16 * 1024];
        let mut iov = libc::iovec {
            iov_base: buf.as_mut_ptr().cast(),
            iov_len: buf.len(),
        };
        let mut space = ControlSpace([0; 256]);
        // SAFETY: as in `send_part`, all zeroes is a valid `msghdr`.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &raw mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = space.0.as_mut_ptr().cast();
        msg.msg_controllen = length(space.0.len());
        let n = loop {
            // SAFETY: `msg` points to `iov` (over `buf`) and to `space`, alive for the call.
            // CLOEXEC: the descriptors mustn't leak into programs Arke starts later.
            let n = unsafe {
                libc::recvmsg(
                    self.socket.as_raw_fd(),
                    &raw mut msg,
                    libc::MSG_CMSG_CLOEXEC,
                )
            };
            if n >= 0 {
                break n as usize;
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        };
        self.take_control(&msg);
        if n == 0 {
            self.ended = true;
        }
        self.pending.extend_from_slice(&buf[..n]);
        Ok(())
    }

    /// Keeps the descriptors of `msg`'s control messages.
    fn take_control(&mut self, msg: &libc::msghdr) {
        // SAFETY: `msg` is the header `recvmsg` just filled in, its control buffer alive.
        let mut header = unsafe { libc::CMSG_FIRSTHDR(msg) };
        while !header.is_null() {
            // SAFETY: a non-null header CMSG_FIRSTHDR or CMSG_NXTHDR gave lies within the
            // control buffer, as the kernel wrote it.
            let cmsg = unsafe { header.read_unaligned() };
            if cmsg.cmsg_level == libc::SOL_SOCKET && cmsg.cmsg_type == libc::SCM_RIGHTS {
                // SAFETY: arithmetic on its argument only.
                let empty = unsafe { libc::CMSG_LEN(0) } as usize;
                let count =
                    length::<_, usize>(cmsg.cmsg_len).saturating_sub(empty) / size_of::<RawFd>();
                // SAFETY: `header` is a valid header of this control buffer.
                let data = unsafe { libc::CMSG_DATA(header) }.cast::<RawFd>();
                for i in 0..count {
                    let at = data.wrapping_add(i);
                    // SAFETY: the kernel wrote `count` descriptors after the header, within
                    // `cmsg_len`; they needn't be aligned.
                    let fd = unsafe { at.read_unaligned() };
                    // SAFETY: the kernel just put this descriptor in this process for this
                    // message; nothing else owns it.
                    self.fds.push_back(unsafe { OwnedFd::from_raw_fd(fd) });
                }
            }
            // SAFETY: `msg` and `header` as above; the next header, or null after the last.
            header = unsafe { libc::CMSG_NXTHDR(msg, header) };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::os::fd::AsFd as _;
    use std::os::unix::net::UnixStream;

    use super::*;

    fn pair() -> (UnixStream, Receiver) {
        let (a, b) = UnixStream::pair().unwrap();
        (a, Receiver::new(OwnedFd::from(b)))
    }

    /// Lines come back one by one, and the descriptors sent with one are taken in order, open
    /// on files that are the ones sent.
    #[test]
    fn descriptors_travel_with_their_lines() {
        let (tx, mut rx) = pair();
        let a = file_with(b"first");
        let b = file_with(b"second");
        send(tx.as_fd(), b"one\n", &[]).unwrap();
        send(tx.as_fd(), b"two\n", &[a.as_raw_fd(), b.as_raw_fd()]).unwrap();
        drop((a, b));
        drop(tx);
        assert_eq!(rx.next_line().unwrap().unwrap(), b"one");
        assert_eq!(rx.next_line().unwrap().unwrap(), b"two");
        let fds = rx.take_fds(2);
        assert_eq!(fds.len(), 2);
        let read = |fd: OwnedFd| {
            let mut file = std::fs::File::from(fd);
            let mut text = String::new();
            std::io::Seek::rewind(&mut file).unwrap();
            std::io::Read::read_to_string(&mut file, &mut text).unwrap();
            text
        };
        let mut fds = fds.into_iter();
        assert_eq!(read(fds.next().unwrap()), "first");
        assert_eq!(read(fds.next().unwrap()), "second");
        assert!(rx.take_fds(1).is_empty());
        assert_eq!(rx.next_line().unwrap(), None);
    }

    /// A line split over several writes, and several lines in one, read the same.
    #[test]
    fn lines_are_found_whatever_the_writes() {
        let (mut tx, mut rx) = pair();
        tx.write_all(b"ab").unwrap();
        tx.write_all(b"c\nde\nf").unwrap();
        tx.write_all(b"g\n").unwrap();
        tx.write_all(b"unfinished").unwrap();
        drop(tx);
        assert_eq!(rx.next_line().unwrap().unwrap(), b"abc");
        assert_eq!(rx.next_line().unwrap().unwrap(), b"de");
        assert_eq!(rx.next_line().unwrap().unwrap(), b"fg");
        assert_eq!(rx.next_line().unwrap(), None);
    }

    /// Received descriptors don't leak into programs started later.
    #[test]
    fn received_descriptors_close_on_exec() {
        let (tx, mut rx) = pair();
        let file = file_with(b"x");
        send(tx.as_fd(), b"x\n", &[file.as_raw_fd()]).unwrap();
        rx.next_line().unwrap();
        let fd = rx.take_fds(1).pop().unwrap();
        // SAFETY: reads the flags of a descriptor this test owns.
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
        assert_ne!(flags & libc::FD_CLOEXEC, 0);
    }

    /// Too many descriptors for one line, and a peer that isn't a socket, fail before sending.
    #[test]
    fn what_cant_be_sent_fails() {
        let (tx, _rx) = pair();
        let many = [tx.as_raw_fd(); MAX_FDS + 1];
        assert_eq!(
            send(tx.as_fd(), b"x\n", &many).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        let file = file_with(b"");
        let err = send(file.as_fd(), b"x\n", &[]).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ENOTSOCK));
    }

    /// An unnamed temporary file with `text` in it.
    fn file_with(text: &[u8]) -> std::fs::File {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(text).unwrap();
        file
    }
}
