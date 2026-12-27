// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The resident Arke's socket, and the processes it deals with.
//!
//! The first Arke serves a Unix domain socket; later launches connect to it, send one request and
//! read the reply (what they say is the app's, `crates/app/src/instance.rs`). One socket per user,
//! per Arke (the folder its settings are in, so a portable copy or a test's profile is an Arke of
//! its own, as on Windows) and per display (as Windows keys its pipe by session):
//! `$XDG_RUNTIME_DIR/arke/arke[-dbg]-<key>.sock`, or `/tmp/arke-<uid>/...` without a runtime
//! folder. The folder is used only when it is this user's and closed to everyone else, and only
//! processes of this user are served (`SO_PEERCRED`).
//!
//! Which process serves it is settled by a lock file held as long as it does: of two Arkes
//! starting together one gets it and binds the socket (atomic: a second bind fails), and a socket
//! left by a crashed Arke, which refuses connections, is replaced only under it.
//!
//! On the socket, each part is framed by its length: a request is the activation token its sender
//! was started with (empty when none), then the message; the reply is one frame.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The longest request message read: Windows' 128 KiB pipe messages, with room for the paths of
/// a large selection.
const MAX_REQUEST_BYTES: usize = 1024 * 1024;
/// The longest activation token read (they are short ids).
const MAX_TOKEN_BYTES: usize = 4096;
/// The longest reply read (an API `state` reply can list many selected paths).
const MAX_REPLY_BYTES: usize = 256 * 1024 * 1024;
/// How long the resident Arke waits on a client's request or for its reply to be taken, so that
/// a stuck client can't hold up the ones after it.
const SERVER_IO_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a client waits on the socket at most. The app gives up much earlier and leaves the
/// exchange on its helper thread; this ends that thread.
const CLIENT_IO_TIMEOUT: Duration = Duration::from_secs(60);

// ─── Where the socket is

/// The folder Arke's sockets go in: `arke` in `$XDG_RUNTIME_DIR`, else `/tmp/arke-<uid>`. Made
/// when missing (mode 0700); an error when it isn't a folder of this user's closed to everyone
/// else, so nothing is ever served from or sent to a place another user controls.
pub fn socket_dir() -> io::Result<PathBuf> {
    let uid = euid();
    let dir = socket_dir_for(std::env::var_os("XDG_RUNTIME_DIR"), Path::new("/tmp"), uid);
    make_private_dir(&dir, uid)?;
    Ok(dir)
}

/// [`socket_dir`]'s choice from `$XDG_RUNTIME_DIR`'s value. A relative one counts as unset, as
/// the XDG spec says.
fn socket_dir_for(runtime: Option<OsString>, tmp: &Path, uid: u32) -> PathBuf {
    match runtime.map(PathBuf::from).filter(|dir| dir.is_absolute()) {
        Some(runtime) => runtime.join("arke"),
        None => tmp.join(format!("arke-{uid}")),
    }
}

/// Makes `dir` unless it exists, then checks it is private to `uid`.
fn make_private_dir(dir: &Path, uid: u32) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }
    // Not followed: a link someone else put there must not lead elsewhere.
    let meta = fs::symlink_metadata(dir)?;
    check_private(meta.file_type().is_dir(), meta.uid(), meta.mode(), uid)
}

/// Whether a folder of owner `owner` and mode `mode` is private to `uid`: a real folder (not a
/// link), owned by `uid`, that no group or other user may enter, list or change.
fn check_private(is_dir: bool, owner: u32, mode: u32, uid: u32) -> io::Result<()> {
    if !is_dir {
        return Err(io::Error::other("not a folder"));
    }
    if owner != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("owned by user {owner}, not {uid}"),
        ));
    }
    if mode & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("open to other users (mode {:o})", mode & 0o777),
        ));
    }
    Ok(())
}

/// The display this process's windows open on: `$WAYLAND_DISPLAY`, else `$DISPLAY`, as GPUI
/// picks them.
pub fn display() -> Option<OsString> {
    ["WAYLAND_DISPLAY", "DISPLAY"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|value| !value.is_empty())
}

/// The name (without extension) of the socket of the Arke whose settings are in `config_dir`,
/// for windows on `display`: `arke[-dbg]-<16 hex digits>`, short enough for any socket folder
/// (a socket's path holds 107 bytes at most). A debug build is an Arke of its own, as on Windows.
pub fn socket_name(debug: bool, config_dir: Option<&Path>, display: Option<&OsStr>) -> String {
    use arke_core::hash::{fnv1a, fnv1a_more};
    let config = config_dir.map_or(&b""[..], |dir| dir.as_os_str().as_bytes());
    let display = display.map_or(&b""[..], OsStrExt::as_bytes);
    // A NUL between them, which neither holds, so no two pairs hash the same bytes.
    let key = fnv1a_more(fnv1a_more(fnv1a(config), b"\0"), display);
    let profile = if debug { "-dbg" } else { "" };
    format!("arke{profile}-{key:016x}")
}

/// Where one Arke's socket is, and the lock file saying which process serves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    socket: PathBuf,
    lock: PathBuf,
}

/// Why [`Endpoint::connect`] reached no one.
#[derive(Debug)]
pub enum Unreachable {
    /// No Arke serves the socket: there is none, or a crashed one left it.
    NoServer,
    /// One may, but connecting failed, or it runs as another user.
    Failed(io::Error),
}

impl Endpoint {
    /// This user's endpoint for the Arke whose settings are in `config_dir`, on this process's
    /// display. An error when there is no private folder for it ([`socket_dir`]).
    pub fn for_user(debug: bool, config_dir: Option<&Path>) -> io::Result<Self> {
        let dir = socket_dir()?;
        let name = socket_name(debug, config_dir, display().as_deref());
        Ok(Self::in_dir(&dir, &name))
    }

    /// The endpoint `name` in `dir` (tests use a temp folder).
    pub fn in_dir(dir: &Path, name: &str) -> Self {
        Self {
            socket: dir.join(format!("{name}.sock")),
            lock: dir.join(format!("{name}.lock")),
        }
    }

    /// The socket's path.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Becomes the process serving this endpoint: `None` when another one does.
    pub fn listen(&self) -> io::Result<Option<Listener>> {
        // Left in place when the listener goes: removing it would let a process that opened it
        // just before lock a file no one else sees.
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&self.lock)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Ok(None),
            Err(fs::TryLockError::Error(err)) => return Err(err),
        }
        let socket = match UnixListener::bind(&self.socket) {
            Ok(socket) => socket,
            Err(err) if err.kind() == io::ErrorKind::AddrInUse => {
                match UnixStream::connect(&self.socket) {
                    // Served, though the lock was free: an Arke that holds no lock. Its server
                    // sees a connection without a request, which it ignores.
                    Ok(_) => return Ok(None),
                    // Left by an Arke that crashed: no one listens on it any more.
                    Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => {
                        log::info!("replacing a stale socket {}", self.socket.display());
                        fs::remove_file(&self.socket)?;
                        UnixListener::bind(&self.socket)?
                    }
                    Err(err) => return Err(err),
                }
            }
            Err(err) => return Err(err),
        };
        let id = fs::symlink_metadata(&self.socket)
            .ok()
            .map(|meta| (meta.dev(), meta.ino()));
        Ok(Some(Listener {
            socket,
            _lock: lock,
            path: self.socket.clone(),
            id,
        }))
    }

    /// Connects to the process serving this endpoint, checking it is this user's.
    pub fn connect(&self) -> Result<Connection, Unreachable> {
        let stream = match UnixStream::connect(&self.socket) {
            Ok(stream) => stream,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                return Err(Unreachable::NoServer);
            }
            Err(err) => return Err(Unreachable::Failed(err)),
        };
        let peer = peer(&stream).map_err(Unreachable::Failed)?;
        let uid = euid();
        if peer.uid != uid {
            return Err(Unreachable::Failed(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("the socket is served by user {}, not {uid}", peer.uid),
            )));
        }
        // Logged only: without them the app's own timeout still ends the wait for it.
        for set in [
            stream.set_read_timeout(Some(CLIENT_IO_TIMEOUT)),
            stream.set_write_timeout(Some(CLIENT_IO_TIMEOUT)),
        ] {
            if let Err(err) = set {
                log::debug!("resident socket: no client timeout: {err}");
            }
        }
        Ok(Connection {
            stream,
            peer_pid: peer.pid,
        })
    }

    /// Whether a process serves this endpoint. Connects and hangs up at once; the server sees a
    /// connection without a request, which it ignores.
    pub fn exists(&self) -> bool {
        UnixStream::connect(&self.socket).is_ok()
    }
}

/// Holding it makes this process the one serving its endpoint.
pub struct Listener {
    socket: UnixListener,
    /// Locked as long as this process serves the socket.
    _lock: File,
    path: PathBuf,
    /// The socket file's device and inode, to remove it on drop only while it is still this one.
    id: Option<(u64, u64)>,
}

impl Listener {
    /// Waits for the next connection from a process of this user. Others' are closed and logged.
    pub fn accept(&self) -> io::Result<Connection> {
        let uid = euid();
        loop {
            let (stream, _) = self.socket.accept()?;
            let peer = match peer(&stream) {
                Ok(peer) => peer,
                Err(err) => {
                    log::warn!("resident socket: no peer credentials: {err}");
                    continue;
                }
            };
            if peer.uid != uid {
                log::warn!(
                    "resident socket: refused a connection from user {} (pid {})",
                    peer.uid,
                    peer.pid
                );
                continue;
            }
            // Logged only: without them a stuck client holds up the next ones, nothing worse.
            for set in [
                stream.set_read_timeout(Some(SERVER_IO_TIMEOUT)),
                stream.set_write_timeout(Some(SERVER_IO_TIMEOUT)),
            ] {
                if let Err(err) = set {
                    log::debug!("resident socket: no server timeout: {err}");
                }
            }
            return Ok(Connection {
                stream,
                peer_pid: peer.pid,
            });
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let still_ours = fs::symlink_metadata(&self.path)
            .ok()
            .map(|meta| (meta.dev(), meta.ino()))
            == self.id;
        if self.id.is_some() && still_ours {
            // Ignored: a socket left behind is replaced by the next Arke anyway.
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// A request read from a client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Incoming {
    /// The activation token the client was started with, for the window the request opens.
    pub token: Option<String>,
    /// The message.
    pub message: Vec<u8>,
}

/// One connection between the resident Arke and a client, either end.
pub struct Connection {
    stream: UnixStream,
    peer_pid: u32,
}

impl Connection {
    /// The process at the other end.
    pub fn peer_pid(&self) -> Option<u32> {
        (self.peer_pid != 0).then_some(self.peer_pid)
    }

    /// Sends a request (client).
    pub fn send_request(&mut self, token: Option<&str>, message: &[u8]) -> io::Result<()> {
        let mut out = Vec::with_capacity(8 + message.len());
        write_frame(&mut out, token.unwrap_or_default().as_bytes())?;
        write_frame(&mut out, message)?;
        self.stream.write_all(&out)
    }

    /// Reads the reply to the request sent (client).
    pub fn read_reply(&mut self) -> io::Result<Vec<u8>> {
        read_frame(&mut self.stream, MAX_REPLY_BYTES)?
            .ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
    }

    /// Reads a client's request (server); `None` when it hung up without sending one, as
    /// [`Endpoint::exists`] does.
    pub fn read_request(&mut self) -> io::Result<Option<Incoming>> {
        read_request_from(&mut self.stream)
    }

    /// Answers the request read (server).
    pub fn reply(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut out = Vec::with_capacity(4 + bytes.len());
        write_frame(&mut out, bytes)?;
        self.stream.write_all(&out)
    }
}

/// [`Connection::read_request`] from `from`.
fn read_request_from(from: &mut impl Read) -> io::Result<Option<Incoming>> {
    let Some(token) = read_frame(from, MAX_TOKEN_BYTES)? else {
        return Ok(None);
    };
    let message = read_frame(from, MAX_REQUEST_BYTES)?
        .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
    let token = String::from_utf8(token)
        .ok()
        .filter(|token| !token.is_empty());
    Ok(Some(Incoming { token, message }))
}

// ─── Framing

/// Writes `bytes` as one frame: their length (32 bits, little-endian), then them.
pub fn write_frame(to: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    let len = u32::try_from(bytes.len())
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
    to.write_all(&len.to_le_bytes())?;
    to.write_all(bytes)
}

/// Reads one frame of at most `max` bytes; `None` when `from` ends before it starts.
pub fn read_frame(from: &mut impl Read, max: usize) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0u8; 4];
    let mut got = 0;
    while got < header.len() {
        match from.read(&mut header[got..]) {
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => got += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    // 32 bits fit in a `usize` on the 64-bit systems Arke runs on.
    let len = u32::from_le_bytes(header) as usize;
    if len > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("a frame of {len} bytes, over the {max} allowed"),
        ));
    }
    // Read as it comes rather than allocated from the header up front.
    let mut body = Vec::new();
    from.take(len as u64).read_to_end(&mut body)?;
    if body.len() != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(body))
}

// ─── Peers and processes

/// This process's effective user.
fn euid() -> u32 {
    // SAFETY: no arguments; it always succeeds.
    unsafe { libc::geteuid() }
}

/// The process and user at the other end of a Unix socket, as the kernel saw them connect.
struct Peer {
    pid: u32,
    uid: u32,
}

fn peer(stream: &UnixStream) -> io::Result<Peer> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = libc::socklen_t::try_from(size_of::<libc::ucred>())
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
    // SAFETY: the descriptor is an open socket; `cred` and `len` are valid for writing during
    // the call, and `len` is `cred`'s size.
    let got = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast::<libc::c_void>(),
            &raw mut len,
        )
    };
    if got != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Peer {
        pid: u32::try_from(cred.pid).unwrap_or(0),
        uid: cred.uid,
    })
}

/// The program the process `pid` runs, from `/proc/<pid>/exe`; `None` when it can't be read (no
/// such process, or another user's). A program replaced while it runs (by an update) is named by
/// its path, without the kernel's ` (deleted)` mark.
pub fn process_exe(pid: u32) -> Option<PathBuf> {
    let exe = fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    match without_deleted_mark(&exe) {
        Some(path) if !exe.exists() => Some(path.to_path_buf()),
        _ => Some(exe),
    }
}

/// `exe` without the ` (deleted)` the kernel adds to the link of a program whose file is gone.
fn without_deleted_mark(exe: &Path) -> Option<&Path> {
    exe.as_os_str()
        .as_bytes()
        .strip_suffix(b" (deleted)")
        .map(|path| Path::new(OsStr::from_bytes(path)))
}

/// `pid` as the kernel's type, when it names one process (0 and negative ids name groups).
fn pid_t(pid: u32) -> Option<libc::pid_t> {
    libc::pid_t::try_from(pid).ok().filter(|&pid| pid > 0)
}

/// Whether the process `pid` still runs: it exists (another user's too) and hasn't ended
/// waiting to be reaped.
pub fn process_running(pid: u32) -> bool {
    let Some(pid_t) = pid_t(pid) else {
        return false;
    };
    // SAFETY: signal 0 sends nothing; it only checks that the process exists.
    let exists = unsafe { libc::kill(pid_t, 0) } == 0
        || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    exists && !is_zombie(pid)
}

/// Whether the process `pid` has ended and waits to be reaped.
fn is_zombie(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| stat_state(&stat))
        == Some('Z')
}

/// The state letter of a `/proc/<pid>/stat` line: after the program name in parentheses, which
/// may itself hold spaces and parentheses.
fn stat_state(stat: &str) -> Option<char> {
    stat.rsplit_once(')')?.1.trim_start().chars().next()
}

/// Waits up to `timeout` for the process `pid` to end; returns at once when there is no such
/// process. Waits on a pidfd; on kernels before 5.3, which have none, looks every 50 ms.
pub fn wait_for_process(pid: u32, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    if let Some(pidfd) = pidfd(pid) {
        let mut poll = libc::pollfd {
            fd: pidfd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let ms = libc::c_int::try_from(left.as_millis()).unwrap_or(libc::c_int::MAX);
            // SAFETY: `poll` is one valid pollfd, writable during the call.
            let ready = unsafe { libc::poll(&raw mut poll, 1, ms) };
            // Ended, timed out or failed: the caller goes on the same way.
            if ready >= 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return;
            }
        }
    }
    while process_running(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A descriptor that becomes readable when the process `pid` ends.
fn pidfd(pid: u32) -> Option<OwnedFd> {
    let pid = pid_t(pid)?;
    let flags: libc::c_uint = 0;
    // SAFETY: pidfd_open takes a pid and flags, no pointers; it returns a new descriptor or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, flags) };
    let fd = libc::c_int::try_from(fd).ok().filter(|&fd| fd >= 0)?;
    // SAFETY: the call returned a new descriptor that nothing else owns.
    Some(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_dir_is_in_the_runtime_folder_or_a_private_one_in_tmp() {
        let tmp = Path::new("/tmp");
        assert_eq!(
            socket_dir_for(Some("/run/user/1000".into()), tmp, 1000),
            Path::new("/run/user/1000/arke")
        );
        assert_eq!(socket_dir_for(None, tmp, 1000), Path::new("/tmp/arke-1000"));
        // A relative value counts as unset.
        assert_eq!(
            socket_dir_for(Some("run/user".into()), tmp, 7),
            Path::new("/tmp/arke-7")
        );
    }

    #[test]
    fn only_a_private_folder_of_this_user_is_used() {
        assert!(check_private(true, 1000, 0o40700, 1000).is_ok());
        assert!(
            check_private(true, 1000, 0o40750, 1000).is_err(),
            "group may enter"
        );
        assert!(
            check_private(true, 1000, 0o40707, 1000).is_err(),
            "others may enter"
        );
        assert!(
            check_private(true, 0, 0o40700, 1000).is_err(),
            "another user's"
        );
        assert!(
            check_private(false, 1000, 0o120700, 1000).is_err(),
            "a link"
        );
    }

    #[test]
    fn makes_a_private_folder_and_rejects_an_open_one() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let uid = euid();
        let made = dir.path().join("arke-made");
        make_private_dir(&made, uid).unwrap();
        assert_eq!(fs::metadata(&made).unwrap().mode() & 0o777, 0o700);
        // Again, now that it exists.
        make_private_dir(&made, uid).unwrap();
        let open = dir.path().join("arke-open");
        fs::create_dir(&open).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(make_private_dir(&open, uid).is_err());
        // A link to a private folder isn't one.
        let link = dir.path().join("arke-link");
        std::os::unix::fs::symlink(&made, &link).unwrap();
        assert!(make_private_dir(&link, uid).is_err());
    }

    #[test]
    fn each_arke_and_display_has_its_own_socket() {
        let home = Path::new("/home/a/.config/arke");
        let portable = Path::new("/opt/Arke/data");
        let wayland = OsStr::new("wayland-0");
        let name = socket_name(false, Some(home), Some(wayland));
        assert!(
            name.starts_with("arke-") && name.len() == "arke-".len() + 16,
            "{name}"
        );
        // The same every time: later launches find it.
        assert_eq!(name, socket_name(false, Some(home), Some(wayland)));
        assert_ne!(name, socket_name(false, Some(portable), Some(wayland)));
        assert_ne!(name, socket_name(false, Some(home), Some(OsStr::new(":0"))));
        assert_ne!(name, socket_name(false, Some(home), None));
        assert!(socket_name(true, Some(home), Some(wayland)).starts_with("arke-dbg-"));
        // Short enough for a socket path in any runtime folder.
        let path = Endpoint::in_dir(Path::new("/run/user/4294967294/arke"), &name);
        assert!(path.socket().as_os_str().len() < 100);
    }

    #[test]
    fn frames_round_trip() {
        let mut out = Vec::new();
        write_frame(&mut out, b"token").unwrap();
        write_frame(&mut out, b"").unwrap();
        write_frame(&mut out, "測試".as_bytes()).unwrap();
        assert_eq!(&out[..4], &5u32.to_le_bytes());
        let mut from = out.as_slice();
        assert_eq!(read_frame(&mut from, 64).unwrap(), Some(b"token".to_vec()));
        assert_eq!(read_frame(&mut from, 64).unwrap(), Some(Vec::new()));
        assert_eq!(
            read_frame(&mut from, 64).unwrap(),
            Some("測試".as_bytes().to_vec())
        );
        // Ended cleanly between frames.
        assert_eq!(read_frame(&mut from, 64).unwrap(), None);
    }

    #[test]
    fn broken_and_oversized_frames_are_errors() {
        let mut out = Vec::new();
        write_frame(&mut out, b"0123456789").unwrap();
        // Cut in the header, and in the body.
        assert!(read_frame(&mut &out[..2], 64).is_err());
        assert!(read_frame(&mut &out[..8], 64).is_err());
        // Longer than allowed: refused before it is read.
        let err = read_frame(&mut out.as_slice(), 4).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn requests_carry_their_token() {
        let mut out = Vec::new();
        write_frame(&mut out, b"launcher-token").unwrap();
        write_frame(&mut out, b"open").unwrap();
        write_frame(&mut out, b"").unwrap();
        write_frame(&mut out, b"quit").unwrap();
        let mut from = out.as_slice();
        assert_eq!(
            read_request_from(&mut from).unwrap(),
            Some(Incoming {
                token: Some("launcher-token".to_owned()),
                message: b"open".to_vec(),
            })
        );
        assert_eq!(
            read_request_from(&mut from).unwrap(),
            Some(Incoming {
                token: None,
                message: b"quit".to_vec(),
            })
        );
        assert_eq!(read_request_from(&mut from).unwrap(), None);
        // A token without its message.
        let mut cut = Vec::new();
        write_frame(&mut cut, b"t").unwrap();
        assert!(read_request_from(&mut cut.as_slice()).is_err());
    }

    #[test]
    fn one_listener_serves_and_a_stale_socket_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = Endpoint::in_dir(dir.path(), "arke-test");
        assert!(matches!(endpoint.connect(), Err(Unreachable::NoServer)));
        assert!(!endpoint.exists());

        let listener = endpoint.listen().unwrap().unwrap();
        // Only one process (here: one handle) serves it.
        assert!(endpoint.listen().unwrap().is_none());
        assert!(endpoint.exists());
        // The check whether it is served comes as a connection without a request.
        let mut probe = listener.accept().unwrap();
        assert_eq!(probe.read_request().unwrap(), None);

        let server = std::thread::spawn(move || {
            let mut connection = listener.accept().unwrap();
            let incoming = connection.read_request().unwrap().unwrap();
            connection.reply(b"\x01").unwrap();
            (incoming, connection.peer_pid(), listener)
        });
        let mut client = endpoint.connect().unwrap();
        assert_eq!(client.peer_pid(), Some(std::process::id()));
        client.send_request(Some("tok"), b"hello").unwrap();
        assert_eq!(client.read_reply().unwrap(), b"\x01");
        let (incoming, pid, listener) = server.join().unwrap();
        assert_eq!(incoming.token.as_deref(), Some("tok"));
        assert_eq!(incoming.message, b"hello");
        assert_eq!(pid, Some(std::process::id()));

        // A crashed Arke leaves its socket, which refuses connections; the next one replaces it.
        let stale = UnixListener::bind(dir.path().join("arke-stale.sock")).unwrap();
        drop(stale);
        let stale = Endpoint::in_dir(dir.path(), "arke-stale");
        assert!(stale.socket().exists());
        assert!(matches!(stale.connect(), Err(Unreachable::NoServer)));
        assert!(stale.listen().unwrap().is_some());

        // Dropped, the listener takes its socket with it and frees the lock.
        drop(listener);
        assert!(!endpoint.socket().exists());
        assert!(endpoint.listen().unwrap().is_some());
    }

    #[test]
    fn processes_are_told_apart() {
        let me = std::process::id();
        assert!(process_running(me));
        assert_eq!(process_exe(me), std::env::current_exe().ok());
        assert!(!process_running(0));
        assert!(!process_running(u32::MAX));
        assert_eq!(process_exe(u32::MAX), None);
        // A process that ended is waited for at once, and no longer runs once reaped.
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        let started = Instant::now();
        wait_for_process(pid, Duration::from_secs(5));
        assert!(started.elapsed() < Duration::from_secs(4));
        // Ended but not reaped: no longer running.
        assert!(!process_running(pid));
        child.wait().unwrap();
        // No such process: returns at once.
        let started = Instant::now();
        wait_for_process(u32::MAX, Duration::from_secs(5));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn reads_the_state_after_the_program_name() {
        assert_eq!(stat_state("42 (arke) S 1 42"), Some('S'));
        assert_eq!(stat_state("42 (a) b) (c) Z 1 42"), Some('Z'));
        assert_eq!(stat_state("garbage"), None);
    }

    #[test]
    fn a_replaced_program_is_named_by_its_path() {
        assert_eq!(
            without_deleted_mark(Path::new("/usr/bin/arke (deleted)")),
            Some(Path::new("/usr/bin/arke"))
        );
        assert_eq!(without_deleted_mark(Path::new("/usr/bin/arke")), None);
    }
}
