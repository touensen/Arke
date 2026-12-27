// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! FTP client: the part of RFC 959 and its usual extensions that a file manager needs, on plain
//! sockets. No encryption: the user is told before the first connection that the password and the
//! contents are not (see [`Login::check`]).
//!
//! Passive mode only: EPSV, then PASV when the server has no EPSV. The data connection always goes
//! to the host the control connection is on, whatever address the server announces (a server behind
//! a router announces its private one, and a hostile one could name a third host).
//!
//! Folders are read with MLSD when the server has it (FEAT), else LIST in the Unix and the DOS
//! layouts ([`listing`]). Names are UTF-8 when valid, else in the encoding of the system's
//! language or GBK ([`choose_encoding`]), and are written back the way they were read
//! ([`Session::wire`]).
//!
//! What a server says never reaches a command or a path unchecked: names with a CR, LF, NUL, `/` or
//! `\` are left out of listings, a path with `..` is refused, and replies and listings are read
//! within limits ([`Tuning`]). Every wait is a timeout, and polls the cancel check ten times a
//! second.

mod listing;

use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use arke_core::{Entry, EntryKind};
use encoding_rs::Encoding;
use parking_lot::Mutex;

use self::listing::{Item, Kind};
use crate::error::{RemoteError, RemoteResult};

/// Asks whether to stop; polled while waiting, so a cancel is felt within a tenth of a second.
pub(crate) type Cancel<'a> = &'a dyn Fn() -> bool;

/// How long a blocked read or write waits before the cancel check and the clock are looked at.
const POLL: Duration = Duration::from_millis(100);
/// A transfer's block.
const CHUNK: usize = 64 * 1024;
/// A multi-line reply with more lines than this is a server gone wrong.
const MAX_REPLY_LINES: usize = 200;
/// Items taken from one listing.
const MAX_ENTRIES: usize = 200_000;
/// Links of one folder looked into to tell folders from files (each costs a round trip).
const MAX_LINK_CHECKS: usize = 40;
/// A connection idle for longer is asked NOOP before it is used again.
const REUSE_AFTER: Duration = Duration::from_secs(10);
/// Idle connections kept per server.
const MAX_IDLE: usize = 2;
/// The wait for a reply that only settles a connection (NOOP, the end of an early closed transfer).
const SETTLE: Duration = Duration::from_secs(5);

/// The waits and limits, apart so that tests can make them short.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tuning {
    /// Connecting a socket.
    pub(crate) connect: Duration,
    /// A control reply.
    pub(crate) reply: Duration,
    /// Data that does not come (or go) while a transfer runs.
    pub(crate) data: Duration,
    /// Most bytes read for one listing.
    pub(crate) max_listing: usize,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            reply: Duration::from_secs(30),
            data: Duration::from_secs(30),
            max_listing: 32 * 1024 * 1024,
        }
    }
}

/// Who signs in to which server.
pub(crate) struct Login {
    /// `host` or `host:port`, for messages.
    pub(crate) shown: String,
    pub(crate) host: String,
    pub(crate) port: u16,
    /// `None` signs in as `anonymous`.
    pub(crate) user: Option<String>,
    pub(crate) password: Option<String>,
    /// The user allowed sending everything unencrypted to this location.
    pub(crate) allow_insecure: bool,
}

impl Login {
    /// Before any connection: nothing goes out unencrypted, password and contents alike, except
    /// where the user allowed it (or to this computer), and a user without a password is asked
    /// for one.
    fn check(&self) -> RemoteResult<()> {
        if !self.allow_insecure && !crate::dav::is_loopback(&self.host) {
            return Err(RemoteError::Insecure);
        }
        if self.user.is_some() && self.password.is_none() {
            return Err(RemoteError::NeedsLogin);
        }
        Ok(())
    }

    fn refused(&self) -> RemoteError {
        if self.user.is_some() {
            RemoteError::LoginFailed
        } else {
            RemoteError::NeedsLogin
        }
    }
}

/// One reply of the server.
struct Reply {
    code: u16,
    /// The text of each line, without the code; a multi-line reply's middle lines as they came.
    lines: Vec<String>,
}

impl Reply {
    const fn class(&self) -> u16 {
        self.code / 100
    }

    /// What it says, on one line and fit to show: no control characters, not too long.
    fn text(&self) -> String {
        let joined: Vec<&str> = self
            .lines
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        joined
            .join(" ")
            .chars()
            .filter(|c| !c.is_control())
            .take(160)
            .collect()
    }
}

/// What an error reply with no hint in its words means.
#[derive(Clone, Copy)]
enum Unknown {
    /// The item isn't there (a read, a delete, a rename).
    NotFound,
    /// Something else: show what the server said.
    Server,
}

/// The error for a reply that is not what the command wanted. Servers word their refusals in their
/// own ways (and answer 550 for both a missing and a protected item), so the words decide first.
fn failure(reply: &Reply, unknown: Unknown) -> RemoteError {
    let text = reply.text();
    let lower = text.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| lower.contains(word));
    let missing = has(&[
        "no such",
        "not found",
        "not exist",
        "doesn't exist",
        "cannot find",
        "can't find",
    ]);
    let taken = has(&["exists", "already"]);
    let refused = has(&[
        "permission",
        "denied",
        "not allowed",
        "forbidden",
        "read-only",
        "read only",
        "access",
    ]);
    match reply.code {
        // Closing, the transfer aborted, or no longer signed in: the connection is no use.
        421 | 426 | 530 => RemoteError::Lost,
        _ if missing => RemoteError::NotFound,
        _ if taken => RemoteError::Exists,
        _ if refused => RemoteError::Denied,
        450 | 550 | 551 if matches!(unknown, Unknown::NotFound) => RemoteError::NotFound,
        code => RemoteError::Server(format!("{code} {text}").trim().to_owned()),
    }
}

/// `reply` when its code is one of `ok`, else the error for it.
fn check(reply: Reply, ok: &[u16], unknown: Unknown) -> RemoteResult<Reply> {
    if ok.contains(&reply.code) {
        Ok(reply)
    } else {
        Err(failure(&reply, unknown))
    }
}

/// What a reply to a command that asks about one item says about whether it is there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Verdict {
    /// The command's success code: it is.
    Found,
    /// 450, 550, 551 (RFC 959: the file is unavailable or unknown): it isn't.
    Missing,
    /// Another refusal (500 to 504: not understood, not in this form, not implemented; 553 and
    /// the like): nothing is said about the item.
    Unsure,
}

/// `reply` read as an answer to "is it there?"; `found` are the codes that say it is. A server
/// that is closing or wants a sign-in, or an unexpected reply, is an error, not an answer.
fn verdict(reply: &Reply, found: &[u16]) -> RemoteResult<Verdict> {
    match reply.code {
        code if found.contains(&code) => Ok(Verdict::Found),
        450 | 550 | 551 => Ok(Verdict::Missing),
        code if code / 100 == 5 && code != 530 => Ok(Verdict::Unsure),
        _ => Err(failure(reply, Unknown::Server)),
    }
}

/// The item an MLST reply (RFC 3659: the facts of one item in the line after the first) is about
/// `arg`. Only a line whose name is the last part of `arg` counts, so a server that gives the
/// listing of the folder, or the facts of something else, does not make a missing item exist.
fn mlst_item(reply: &Reply, arg: &[u8]) -> Option<Item> {
    let last = |name: &[u8]| -> Vec<u8> {
        let trimmed = name.strip_suffix(b"/").unwrap_or(name);
        let at = trimmed
            .iter()
            .rposition(|b| *b == b'/')
            .map_or(0, |at| at + 1);
        trimmed[at..].to_vec()
    };
    let wanted = last(arg);
    reply
        .lines
        .iter()
        .skip(1)
        .filter_map(|line| listing::parse_mlsd(line.strip_prefix(' ').unwrap_or(line).as_bytes()))
        .find(|item| last(&item.name) == wanted)
}

/// The code of a reply's first (or last) line, and whether more lines follow (`NNN-`).
fn status_of(line: &[u8]) -> Option<(u16, bool)> {
    let digits = line.get(..3)?;
    if !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let code = digits
        .iter()
        .fold(0u16, |acc, digit| acc * 10 + u16::from(digit - b'0'));
    if !(100..600).contains(&code) {
        return None;
    }
    match line.get(3) {
        None | Some(b' ') => Some((code, false)),
        Some(b'-') => Some((code, true)),
        Some(_) => None,
    }
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The command line for `verb` and its argument (none when empty), with the line end. An argument
/// with a CR, LF or NUL would end the command and start another one, so it is refused (a name
/// from a server can have any bytes).
fn command_line(verb: &str, arg: &[u8]) -> RemoteResult<Vec<u8>> {
    let mut line = verb.as_bytes().to_vec();
    if !arg.is_empty() {
        if arg.iter().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
            return Err(RemoteError::Server("invalid characters in a name".into()));
        }
        line.push(b' ');
        for &byte in arg {
            line.push(byte);
            // The control connection speaks Telnet: its escape byte is doubled.
            if byte == 0xFF {
                line.push(0xFF);
            }
        }
    }
    line.extend_from_slice(b"\r\n");
    Ok(line)
}

/// The port of an EPSV reply, `(|||6446|)`: nothing else may be in it, as the host is always the
/// one the control connection is on.
fn parse_epsv(text: &str) -> Option<u16> {
    let inner = text.split_once('(')?.1.split_once(')')?.0;
    let delimiter = inner.chars().next()?;
    if delimiter.is_ascii_alphanumeric() {
        return None;
    }
    let parts: Vec<&str> = inner.split(delimiter).collect();
    if parts.len() != 5 || [0, 1, 2, 4].iter().any(|&at| !parts[at].is_empty()) {
        return None;
    }
    parts[3].parse::<u16>().ok().filter(|port| *port != 0)
}

/// The port of a PASV reply, `(192,168,1,5,19,137)`: the address is not taken (see the module
/// docs), the six numbers only have to be there.
fn parse_pasv(text: &str) -> Option<u16> {
    let numbers: Vec<u32> = text
        .split(|c: char| !c.is_ascii_digit())
        .filter(|word| !word.is_empty())
        .map(|word| word.parse().unwrap_or(u32::MAX))
        .collect();
    let last = numbers.get(numbers.len().checked_sub(6)?..)?;
    if last.iter().any(|n| *n > 255) {
        return None;
    }
    u16::try_from(last[4] * 256 + last[5])
        .ok()
        .filter(|port| *port != 0)
}

/// Whether a name read from a listing names one item of its folder.
fn is_plain(name: &str) -> bool {
    crate::hub::plain_name(name) && !name.contains(['\r', '\n'])
}

/// A name as the server sent it: UTF-8 when it is, else in `encoding`, else as readable as it can
/// be.
fn decode_name(bytes: &[u8], encoding: Option<&'static Encoding>) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    match encoding.map(|encoding| encoding.decode_without_bom_handling(bytes)) {
        Some((text, false)) => text.into_owned(),
        _ => lossy(bytes),
    }
}

/// The one of `candidates` that reads most of `names` (those that aren't UTF-8), the first of
/// equals; `None` when none reads any. A single-byte code page takes nearly any bytes, but those
/// it has no letter for come out as C1 controls, which is not reading them.
fn choose_encoding(
    names: &[&[u8]],
    candidates: [Option<&'static Encoding>; 2],
) -> Option<&'static Encoding> {
    let reads = |name: &[u8], encoding: &'static Encoding| {
        let (text, had_errors) = encoding.decode_without_bom_handling(name);
        !had_errors && !text.chars().any(|c| matches!(c, '\u{80}'..='\u{9f}'))
    };
    let mut best = None;
    let mut most = 0;
    for encoding in candidates.into_iter().flatten() {
        let count = names.iter().filter(|name| reads(name, encoding)).count();
        if count > most {
            (best, most) = (Some(encoding), count);
        }
    }
    best
}

/// An absolute path as the bytes of a command, in UTF-8 or in `encoding`. Nothing that is not a
/// path gets through: no line end or NUL, no `..`, nothing relative (which a server would take
/// from its own working folder, or for an option when it starts with a `-`).
fn encode_path(path: &str, encoding: Option<&'static Encoding>) -> RemoteResult<Vec<u8>> {
    if !path.starts_with('/')
        || path.split('/').any(|part| part == "..")
        || path.contains(['\r', '\n', '\0'])
    {
        return Err(RemoteError::Server("invalid characters in a name".into()));
    }
    if let Some(encoding) = encoding
        && !path.is_ascii()
    {
        let (bytes, _, unmappable) = encoding.encode(path);
        if unmappable {
            return Err(RemoteError::Server(
                "the server can't take this name in its encoding".into(),
            ));
        }
        return Ok(bytes.into_owned());
    }
    Ok(path.as_bytes().to_vec())
}

/// `name` in the folder `parent` (`/` or a path without a trailing slash).
fn join(parent: &str, name: &str) -> String {
    format!("{}/{name}", parent.trim_end_matches('/'))
}

/// A name for a file being uploaded, beside the file's final one: the upload goes there first.
pub(crate) fn temp_path(path: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{parent}/.arke-{}-{n}.part", std::process::id())
}

fn is_timeout(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

fn lost(err: &io::Error) -> RemoteError {
    log::info!("ftp: connection lost: {err}");
    RemoteError::Lost
}

/// What a socket is waited for.
#[derive(Clone, Copy)]
enum Ready {
    ToRead,
    ToWrite,
}

/// Makes `stream` one for [`read_polled`] and [`write_polled`]: a read or write that can't go on
/// comes back instead of blocking.
///
/// On Windows never with a timeout: a send that timed out may still have gone out, and sending it
/// again put the same bytes into the file twice (#2927); a read that timed out may have lost what
/// it took. There a call takes what it can at once, and [`wait`] waits for more.
#[cfg(windows)]
fn set_polled(stream: &TcpStream) -> io::Result<()> {
    stream.set_nonblocking(true)
}

/// See the Windows one. Here a call that timed out has moved nothing, so it waits itself.
#[cfg(not(windows))]
fn set_polled(stream: &TcpStream) -> io::Result<()> {
    stream.set_read_timeout(Some(POLL))?;
    stream.set_write_timeout(Some(POLL))
}

/// Waits until `stream` is ready, [`POLL`] at most.
#[cfg(windows)]
fn wait(stream: &TcpStream, ready: Ready) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket as _;

    use windows::Win32::Networking::WinSock::{FD_SET, SOCKET, SOCKET_ERROR, TIMEVAL, select};

    let socket = usize::try_from(stream.as_raw_socket()).map_err(io::Error::other)?;
    let mut set = FD_SET {
        fd_count: 1,
        ..FD_SET::default()
    };
    set.fd_array[0] = SOCKET(socket);
    let limit = TIMEVAL {
        tv_sec: 0,
        tv_usec: i32::try_from(POLL.as_micros()).map_err(io::Error::other)?,
    };
    let set: *mut FD_SET = &raw mut set;
    let (incoming, outgoing) = match ready {
        Ready::ToRead => (Some(set), None),
        Ready::ToWrite => (None, Some(set)),
    };
    // SAFETY: the set and the limit live through the call, and the socket is open: `stream` is
    // borrowed.
    let result = unsafe { select(0, incoming, outgoing, None, Some(&raw const limit)) };
    if result == SOCKET_ERROR {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// See the Windows one: the read or write itself has waited.
#[cfg(not(windows))]
#[expect(clippy::unnecessary_wraps, reason = "as on Windows, where it can fail")]
const fn wait(_stream: &TcpStream, _ready: Ready) -> io::Result<()> {
    Ok(())
}

/// Reads some bytes (0 at the end of the stream), waiting `idle` at most for the first of them and
/// asking `cancel` every [`POLL`].
fn read_polled(
    stream: &mut TcpStream,
    buf: &mut [u8],
    cancel: Cancel<'_>,
    idle: Duration,
) -> RemoteResult<usize> {
    let started = Instant::now();
    loop {
        if cancel() {
            return Err(RemoteError::Cancelled);
        }
        match stream.read(buf) {
            Ok(n) => return Ok(n),
            Err(err) if is_timeout(&err) => {
                if started.elapsed() > idle {
                    return Err(RemoteError::Timeout);
                }
                wait(stream, Ready::ToRead).map_err(|e| lost(&e))?;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(lost(&err)),
        }
    }
}

/// Writes all of `data`, giving up when nothing could be written for `idle`.
fn write_polled(
    stream: &mut TcpStream,
    mut data: &[u8],
    cancel: Cancel<'_>,
    idle: Duration,
) -> RemoteResult<()> {
    let mut moved = Instant::now();
    while !data.is_empty() {
        if cancel() {
            return Err(RemoteError::Cancelled);
        }
        match stream.write(data) {
            Ok(0) => return Err(RemoteError::Lost),
            Ok(n) => {
                data = &data[n..];
                moved = Instant::now();
            }
            Err(err) if is_timeout(&err) => {
                if moved.elapsed() > idle {
                    return Err(RemoteError::Timeout);
                }
                wait(stream, Ready::ToWrite).map_err(|e| lost(&e))?;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(lost(&err)),
        }
    }
    Ok(())
}

/// Where a control connection is in a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Between commands: it can be used again.
    Ready,
    /// A transfer was started and its end not read: replies would come out of step.
    Busy,
    /// Not to be used again.
    Broken,
}

/// What FEAT said.
#[expect(clippy::struct_excessive_bools, reason = "one for each command")]
#[derive(Clone, Copy, Default)]
struct Features {
    /// MLST and MLSD.
    mlst: bool,
    /// Names are UTF-8 (offered, and `OPTS UTF8 ON` took).
    utf8: bool,
    /// MDTM, a file's time in UTC.
    mdtm: bool,
    /// MFMT, which sets it.
    mfmt: bool,
    /// The server says its names are GBK (some phones' servers do).
    gbk: bool,
}

impl Features {
    fn parse(lines: &[String]) -> Self {
        let mut features = Self::default();
        for line in lines {
            let line = line.trim().to_ascii_uppercase();
            if line.starts_with("MLST") {
                features.mlst = true;
            } else if line == "UTF8" {
                features.utf8 = true;
            } else if line == "MDTM" {
                features.mdtm = true;
            } else if line == "MFMT" {
                features.mfmt = true;
            } else if line == "GBK" {
                features.gbk = true;
            }
        }
        features
    }
}

/// How a server's `SIZE` answers, as found out about a file its listing showed (#2722).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SizeAnswers {
    /// Right about a whole path: its "missing" is believed.
    Paths,
    /// Right only about a bare name, asked in the file's folder.
    Names,
    /// Not to be believed: the folder's listing is asked.
    Never,
}

/// What a server's connections have found out about it.
#[derive(Default)]
struct Learned {
    /// The encoding of the names it has that aren't UTF-8 ([`Session::wire`]).
    names: OnceLock<&'static Encoding>,
    size: OnceLock<SizeAnswers>,
}

/// A signed in control connection.
pub(crate) struct Session {
    stream: TcpStream,
    /// Bytes of the control connection read and not used yet.
    inbox: Vec<u8>,
    /// The server's address: where every data connection goes.
    peer: IpAddr,
    shown: String,
    tuning: Tuning,
    features: Features,
    /// EPSV is tried until a server says it has none.
    epsv: bool,
    state: State,
    last_used: Instant,
    /// The encoding of the system's language, for names that aren't UTF-8.
    system: Option<&'static Encoding>,
    /// Shared by the server's connections.
    learned: Arc<Learned>,
    /// How far east of UTC the times LIST gives are, in seconds, once known ([`Self::right_times`]).
    zone: Option<i64>,
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.state != State::Broken {
            let _ = self.stream.write_all(b"QUIT\r\n");
        }
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

impl Session {
    /// Connects and signs in.
    fn connect(
        login: &Login,
        tuning: Tuning,
        cancel: Cancel<'_>,
        system: Option<&'static Encoding>,
        learned: Arc<Learned>,
    ) -> RemoteResult<Self> {
        login.check()?;
        if cancel() {
            return Err(RemoteError::Cancelled);
        }
        let addrs = resolve(&login.host, login.port, tuning.connect)?;
        let stream = addrs.iter().find_map(|addr| {
            TcpStream::connect_timeout(addr, tuning.connect)
                .inspect_err(|e| log::info!("ftp: can't connect to {addr}: {e}"))
                .ok()
        });
        let Some(stream) = stream else {
            return Err(RemoteError::Unreachable(login.shown.clone()));
        };
        let peer = stream.peer_addr().map_err(|e| lost(&e))?.ip();
        let _ = stream.set_nodelay(true);
        set_polled(&stream)?;
        let mut session = Self {
            stream,
            inbox: Vec::new(),
            peer,
            shown: login.shown.clone(),
            tuning,
            features: Features::default(),
            epsv: true,
            state: State::Ready,
            last_used: Instant::now(),
            system,
            learned,
            zone: None,
        };
        session.sign_in(login, cancel)?;
        Ok(session)
    }

    fn sign_in(&mut self, login: &Login, cancel: Cancel<'_>) -> RemoteResult<()> {
        let mut hello = self.read_reply(cancel)?;
        if hello.code == 120 {
            hello = self.read_reply(cancel)?;
        }
        match hello.code {
            // Ready for a new user.
            220 => self.log_in(login, cancel)?,
            // A server with no accounts says at once that nobody needs to sign in (RFC 959 knows
            // no such greeting, but it is how they say it): USER and PASS would only confuse it.
            230 => {}
            _ => {
                return Err(RemoteError::Server(format!(
                    "{} {}",
                    hello.code,
                    hello.text()
                )));
            }
        }
        self.set_up(cancel)
    }

    /// USER and PASS, as far as the server wants them.
    fn log_in(&mut self, login: &Login, cancel: Cancel<'_>) -> RemoteResult<()> {
        let user = login.user.as_deref().unwrap_or("anonymous");
        let mut reply = self.command(cancel, "USER", user.as_bytes())?;
        if reply.code == 331 || reply.code == 332 {
            let password = login.password.as_deref().unwrap_or("anonymous@");
            reply = self.command(cancel, "PASS", password.as_bytes())?;
        }
        match reply.code {
            230 | 202 => Ok(()),
            530 | 331 => Err(login.refused()),
            332 => Err(RemoteError::Server("the server wants an account".into())),
            _ => Err(failure(&reply, Unknown::Server)),
        }
    }

    /// What every signed in connection is asked: the server's features, binary mode, UTF-8.
    fn set_up(&mut self, cancel: Cancel<'_>) -> RemoteResult<()> {
        let features = self.command(cancel, "FEAT", b"")?;
        if features.code == 211 {
            self.features = Features::parse(&features.lines);
        }
        let reply = self.command(cancel, "TYPE", b"I")?;
        check(reply, &[200], Unknown::Server)?;
        if self.features.utf8 {
            let reply = self.command(cancel, "OPTS", b"UTF8 ON")?;
            self.features.utf8 = reply.class() == 2;
        }
        Ok(())
    }

    /// One line of the control connection, without its line end.
    fn read_line(&mut self, cancel: Cancel<'_>, limit: Duration) -> RemoteResult<Vec<u8>> {
        loop {
            if let Some(end) = self.inbox.iter().position(|b| *b == b'\n') {
                let mut line: Vec<u8> = self.inbox.drain(..=end).collect();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(line);
            }
            if self.inbox.len() > listing::MAX_LINE {
                self.state = State::Broken;
                return Err(RemoteError::Server("the server's reply is too long".into()));
            }
            let mut buf = [0u8; 1024];
            let n = read_polled(&mut self.stream, &mut buf, cancel, limit)?;
            if n == 0 {
                return Err(RemoteError::Lost);
            }
            self.inbox.extend_from_slice(&buf[..n]);
        }
    }

    fn read_reply(&mut self, cancel: Cancel<'_>) -> RemoteResult<Reply> {
        let limit = self.tuning.reply;
        let first = self.read_line(cancel, limit)?;
        let Some((code, multi)) = status_of(&first) else {
            self.state = State::Broken;
            return Err(RemoteError::Server(
                "unexpected reply from the server".into(),
            ));
        };
        let mut lines = vec![lossy(first.get(4..).unwrap_or_default())];
        if multi {
            // Up to the line that has the same code and a space after it.
            loop {
                if lines.len() > MAX_REPLY_LINES {
                    self.state = State::Broken;
                    return Err(RemoteError::Server("the server's reply is too long".into()));
                }
                let line = self.read_line(cancel, limit)?;
                let last =
                    line.get(..3) == first.get(..3) && matches!(line.get(3), None | Some(b' '));
                lines.push(lossy(
                    line.get(4..).filter(|_| last).unwrap_or(line.as_slice()),
                ));
                if last {
                    break;
                }
            }
        }
        if code == 421 {
            self.state = State::Broken;
        }
        Ok(Reply { code, lines })
    }

    fn command(&mut self, cancel: Cancel<'_>, verb: &str, arg: &[u8]) -> RemoteResult<Reply> {
        let line = command_line(verb, arg)?;
        write_polled(&mut self.stream, &line, cancel, self.tuning.reply)?;
        self.read_reply(cancel)
    }

    /// Whether the server still answers.
    fn ping(&mut self, cancel: Cancel<'_>) -> bool {
        let saved = self.tuning.reply;
        self.tuning.reply = saved.min(SETTLE);
        let alive = self
            .command(cancel, "NOOP", b"")
            .is_ok_and(|reply| reply.class() == 2);
        self.tuning.reply = saved;
        alive
    }

    /// `path` as the bytes to put in a command ([`encode_path`]), in the encoding the server's
    /// names are in: the one a listing with names that weren't UTF-8 was read with, where the
    /// server was not told to use UTF-8.
    fn wire(&self, path: &str) -> RemoteResult<Vec<u8>> {
        let encoding = self.learned.names.get().copied();
        encode_path(path, encoding.filter(|_| !self.features.utf8))
    }

    /// The encoding for the names of a listing that aren't UTF-8: the server's, once one was
    /// chosen (names listed earlier were read with it), else the best of the system's and GBK,
    /// GBK first where the server says so.
    fn names_encoding(&self, items: &[Item]) -> Option<&'static Encoding> {
        if let Some(known) = self.learned.names.get() {
            return Some(*known);
        }
        let others: Vec<&[u8]> = items
            .iter()
            .map(|item| item.name.as_slice())
            .filter(|name| std::str::from_utf8(name).is_err())
            .collect();
        let gbk = Some(encoding_rs::GBK);
        let candidates = if self.features.gbk {
            [gbk, self.system]
        } else {
            [self.system, gbk]
        };
        let chosen = choose_encoding(&others, candidates)?;
        // A server told to use UTF-8 is sent UTF-8 still: a stray name doesn't change that.
        if !self.features.utf8 {
            let _ = self.learned.names.set(chosen);
        }
        Some(chosen)
    }

    /// A passive data connection to the server.
    fn open_data(&mut self, cancel: Cancel<'_>) -> RemoteResult<TcpStream> {
        let mut port = None;
        if self.epsv {
            let reply = self.command(cancel, "EPSV", b"")?;
            if reply.code == 229 {
                port = Some(parse_epsv(&reply.text()).ok_or_else(bad_passive)?);
            } else if reply.class() == 5 {
                self.epsv = false;
            } else {
                return Err(failure(&reply, Unknown::Server));
            }
        }
        let port = if let Some(port) = port {
            port
        } else {
            if !self.peer.is_ipv4() {
                return Err(RemoteError::Server("the server has no EPSV".into()));
            }
            let reply = self.command(cancel, "PASV", b"")?;
            let reply = check(reply, &[227], Unknown::Server)?;
            parse_pasv(&reply.text()).ok_or_else(bad_passive)?
        };
        let addr = SocketAddr::new(self.peer, port);
        let stream = TcpStream::connect_timeout(&addr, self.tuning.connect).map_err(|e| {
            log::info!("ftp: no data connection to {addr}: {e}");
            RemoteError::Unreachable(self.shown.clone())
        })?;
        let _ = stream.set_nodelay(true);
        set_polled(&stream)?;
        Ok(stream)
    }

    /// Starts a transfer (`RETR`, `STOR`, `LIST`...): the data connection, and the command that
    /// the server must answer with its go-ahead. Until [`Self::finish`] reads the end of it, the
    /// connection is busy.
    fn begin(
        &mut self,
        cancel: Cancel<'_>,
        verb: &str,
        arg: &[u8],
        unknown: Unknown,
    ) -> RemoteResult<TcpStream> {
        self.state = State::Busy;
        let started = self.open_data(cancel).and_then(|data| {
            let reply = self.command(cancel, verb, arg)?;
            check(reply, &[125, 150], unknown)?;
            Ok(data)
        });
        // A server that said no is in step as before.
        if matches!(
            started,
            Err(RemoteError::NotFound
                | RemoteError::Denied
                | RemoteError::Exists
                | RemoteError::Server(_))
        ) {
            self.state = State::Ready;
        }
        started
    }

    /// The end of a transfer: the server's word that it is complete.
    fn finish(&mut self, cancel: Cancel<'_>) -> RemoteResult<()> {
        let reply = self.read_reply(cancel)?;
        self.state = State::Ready;
        check(reply, &[226, 250], Unknown::Server).map(|_| ())
    }

    /// After a transfer closed early: the server answers it one way or another; when it doesn't
    /// soon, the connection is given up.
    fn settle(&mut self, cancel: Cancel<'_>) {
        let saved = self.tuning.reply;
        self.tuning.reply = saved.min(SETTLE);
        if self.read_reply(cancel).is_ok() {
            self.state = State::Ready;
        }
        self.tuning.reply = saved;
    }

    /// What `path` is, or `None` when there is nothing there. This is the one place that asks the
    /// server whether something exists (stat, a name that is taken, a rename's target, the file an
    /// upload goes over), and every reply goes through [`verdict`]: 550 is "not there", the success
    /// code is "there", and any other refusal (a command the server doesn't know or doesn't take in
    /// this form) says nothing, so the next, independent way of asking decides.
    fn probe(&mut self, path: &str, cancel: Cancel<'_>) -> RemoteResult<Option<Item>> {
        if path == "/" {
            return Ok(Some(folder()));
        }
        let arg = self.wire(path)?;
        if self.features.mlst {
            let reply = self.command(cancel, "MLST", &arg)?;
            match verdict(&reply, &[250])? {
                Verdict::Missing => return Ok(None),
                Verdict::Found => {
                    // The line of the item asked about; a server that answers with the listing of
                    // the folder (or with no line) has not told anything about it.
                    if let Some(item) = mlst_item(&reply, &arg) {
                        return Ok(Some(item));
                    }
                }
                Verdict::Unsure => {}
            }
        }
        // A folder can be entered; a file has a size.
        if self.is_dir(path, cancel)? {
            return Ok(Some(folder()));
        }
        // A server found not to take a path in SIZE (#2722) is not asked that way again.
        match self.learned.size.get() {
            Some(SizeAnswers::Names) => return self.probe_by_name(path, cancel),
            Some(SizeAnswers::Never) => return self.probe_in_parent(path, cancel),
            Some(SizeAnswers::Paths) | None => {}
        }
        let reply = self.command(cancel, "SIZE", &arg)?;
        match verdict(&reply, &[213])? {
            Verdict::Found => {
                let _ = self.learned.size.set(SizeAnswers::Paths);
                let modified = self.modified(&arg, cancel)?;
                Ok(Some(file(&reply, modified)))
            }
            Verdict::Missing if self.learned.size.get().is_some() => Ok(None),
            Verdict::Missing => self.check_missing(path, cancel),
            // Nothing else to ask: the folder's listing is all there is.
            Verdict::Unsure => self.probe_in_parent(path, cancel),
        }
    }

    /// What `SIZE` says about `arg`.
    fn ask_size(&mut self, arg: &[u8], cancel: Cancel<'_>) -> RemoteResult<Verdict> {
        let reply = self.command(cancel, "SIZE", arg)?;
        verdict(&reply, &[213])
    }

    /// [`Self::probe`] on a server whose `SIZE` takes only a bare name: asked in the folder, which
    /// spares listing it for every name that isn't there (an upload asks about each file).
    fn probe_by_name(&mut self, path: &str, cancel: Cancel<'_>) -> RemoteResult<Option<Item>> {
        if !self.is_dir(parent_of(path), cancel)? {
            return Ok(None);
        }
        let arg = self.wire(path)?;
        let name = arg.rsplit(|b| *b == b'/').next().unwrap_or_default();
        let reply = self.command(cancel, "SIZE", name)?;
        match verdict(&reply, &[213])? {
            Verdict::Missing => return Ok(None),
            Verdict::Found => {
                if let Some(modified) = self.modified(name, cancel)? {
                    return Ok(Some(file(&reply, Some(modified))));
                }
            }
            Verdict::Unsure => {}
        }
        self.probe_in_parent(path, cancel)
    }

    /// `SIZE` says there is nothing at `path`, on a server not yet known to be right about that:
    /// the folder's listing decides, and `SIZE` is asked about a file it shows, to learn whether
    /// to believe it from now on (#2722).
    fn check_missing(&mut self, path: &str, cancel: Cancel<'_>) -> RemoteResult<Option<Item>> {
        let parent = parent_of(path);
        let items = match self.list_items(parent, cancel) {
            Ok(items) => items,
            // No folder, or one that may not be listed: what SIZE said stands.
            Err(RemoteError::NotFound | RemoteError::Denied | RemoteError::Server(_))
                if self.state == State::Ready =>
            {
                return Ok(None);
            }
            Err(err) => return Err(err),
        };
        if let Some((_, shown)) = items.iter().find(|(_, item)| item.kind == Kind::File) {
            let mut arg = self.wire(parent)?;
            if !arg.ends_with(b"/") {
                arg.push(b'/');
            }
            arg.extend_from_slice(&shown.name);
            let answers = match self.ask_size(&arg, cancel)? {
                Verdict::Found => SizeAnswers::Paths,
                // Listing left the client in the folder.
                Verdict::Missing if self.ask_size(&shown.name, cancel)? == Verdict::Found => {
                    SizeAnswers::Names
                }
                Verdict::Missing | Verdict::Unsure => SizeAnswers::Never,
            };
            let _ = self.learned.size.set(answers);
        }
        let name = path.rsplit('/').next().unwrap_or_default();
        Ok(items
            .into_iter()
            .find(|(listed, _)| listed == name)
            .map(|(_, item)| item))
    }

    fn probe_in_parent(&mut self, path: &str, cancel: Cancel<'_>) -> RemoteResult<Option<Item>> {
        let name = path.rsplit('/').next().unwrap_or_default();
        let items = match self.list_items(parent_of(path), cancel) {
            Ok(items) => items,
            // No folder, so nothing in it.
            Err(RemoteError::NotFound) => return Ok(None),
            Err(err) => return Err(err),
        };
        Ok(items
            .into_iter()
            .find(|(listed, _)| listed == name)
            .map(|(_, item)| item))
    }

    fn modified(&mut self, arg: &[u8], cancel: Cancel<'_>) -> RemoteResult<Option<SystemTime>> {
        let reply = self.command(cancel, "MDTM", arg)?;
        Ok(reply
            .lines
            .first()
            .filter(|_| reply.code == 213)
            .and_then(|line| listing::parse_fact_time(line)))
    }

    /// Dates the item at `path`, on a server that has `MFMT`; the others can't be asked.
    pub(crate) fn set_modified(
        &mut self,
        path: &str,
        time: SystemTime,
        cancel: Cancel<'_>,
    ) -> RemoteResult<()> {
        if !self.features.mfmt {
            return Ok(());
        }
        let Some(stamp) = listing::fact_time(time) else {
            return Ok(());
        };
        let mut arg = stamp.into_bytes();
        arg.push(b' ');
        arg.extend(self.wire(path)?);
        let reply = self.command(cancel, "MFMT", &arg)?;
        check(reply, &[213], Unknown::Server).map(|_| ())
    }

    /// Whether the server can enter `path`.
    fn is_dir(&mut self, path: &str, cancel: Cancel<'_>) -> RemoteResult<bool> {
        let arg = self.wire(path)?;
        let reply = self.command(cancel, "CWD", &arg)?;
        Ok(verdict(&reply, &[250, 200])? == Verdict::Found)
    }

    /// Whether the link at `path` leads to a folder; a link that can't be told is a file.
    fn link_is_dir(&mut self, path: &str, cancel: Cancel<'_>) -> RemoteResult<bool> {
        match self.is_dir(path, cancel) {
            Err(err @ (RemoteError::Lost | RemoteError::Timeout | RemoteError::Cancelled)) => {
                Err(err)
            }
            other => Ok(other.unwrap_or(false)),
        }
    }

    /// The items of a folder, named in text and fit to be one item of it.
    fn list_items(&mut self, path: &str, cancel: Cancel<'_>) -> RemoteResult<Vec<(String, Item)>> {
        // Into the folder first, then a listing of where we are: some servers answer
        // `LIST <path>` with the folder itself instead of what is in it (#2467). Where this
        // leaves the connection doesn't matter, as every other command names a whole path.
        let arg = self.wire(path)?;
        let reply = self.command(cancel, "CWD", &arg)?;
        check(reply, &[250, 200], Unknown::NotFound)?;
        let verb = if self.features.mlst { "MLSD" } else { "LIST" };
        let bytes = self.collect(cancel, verb, b"")?;
        let now = SystemTime::now();
        let mlst = self.features.mlst;
        let parsed: Vec<Item> = listing::lines(&bytes)
            .filter_map(|line| {
                if mlst {
                    listing::parse_mlsd(line)
                } else {
                    listing::parse_list(line, now)
                }
            })
            .collect();
        let encoding = self.names_encoding(&parsed);
        let mut items = Vec::new();
        for item in parsed {
            let name = decode_name(&item.name, encoding);
            if !is_plain(&name) {
                log::debug!("ftp: {}: skipped an item listed as {name:?}", self.shown);
                continue;
            }
            items.push((name, item));
            if items.len() >= MAX_ENTRIES {
                break;
            }
        }
        if !self.features.mlst {
            self.right_times(path, &mut items, cancel)?;
        }
        Ok(items)
    }

    /// Makes the times LIST gave the moments they stand for. It writes them by the server's clock
    /// and doesn't say in which zone that is, but MDTM answers in UTC: asked once per connection,
    /// for the newest file of the first folder with one, the difference is the zone. A server
    /// without MDTM is taken to be in this PC's zone, as most people's are.
    fn right_times(
        &mut self,
        folder: &str,
        items: &mut [(String, Item)],
        cancel: Cancel<'_>,
    ) -> RemoteResult<()> {
        if self.zone.is_none() && self.features.mdtm {
            let timed = items.iter().filter_map(|(name, item)| {
                let listed = item.modified.filter(|time| listing::has_clock(*time))?;
                (item.kind == listing::Kind::File).then_some((listed, name))
            });
            let newest = timed.max().and_then(|(listed, name)| {
                let path = format!("{}/{name}", folder.trim_end_matches('/'));
                Some((listed, self.wire(&path).ok()?))
            });
            if let Some((listed, arg)) = newest {
                let utc = self.modified(&arg, cancel)?;
                self.zone = utc.and_then(|utc| listing::zone_between(listed, utc));
                // No use asking again.
                self.features.mdtm = self.zone.is_some();
            }
        }
        for (_, item) in items {
            item.modified = item.modified.map(|listed| match self.zone {
                Some(east) => listing::moved_west(listed, east),
                None => listing::by_this_pcs_clock(listed),
            });
        }
        Ok(())
    }

    /// What a command that sends its answer on the data connection sent, all of it.
    fn collect(&mut self, cancel: Cancel<'_>, verb: &str, arg: &[u8]) -> RemoteResult<Vec<u8>> {
        let mut data = self.begin(cancel, verb, arg, Unknown::NotFound)?;
        let mut out = Vec::new();
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = read_polled(&mut data, &mut buf, cancel, self.tuning.data)?;
            if n == 0 {
                break;
            }
            if out.len() + n > self.tuning.max_listing {
                return Err(RemoteError::Server("the listing is too large".into()));
            }
            out.extend_from_slice(&buf[..n]);
        }
        drop(data);
        self.finish(cancel)?;
        Ok(out)
    }

    fn entry(
        &mut self,
        item: &Item,
        name: String,
        path: &str,
        cancel: Cancel<'_>,
    ) -> RemoteResult<Entry> {
        let kind = match item.kind {
            Kind::File => EntryKind::File,
            Kind::Dir => EntryKind::Dir,
            Kind::Link => EntryKind::Link {
                is_dir: self.link_is_dir(path, cancel)?,
            },
        };
        let size = if kind == EntryKind::File {
            item.size
        } else {
            0
        };
        Ok(Entry::new(name, kind, size, item.modified, 0))
    }

    /// Lists a folder.
    pub(crate) fn list(&mut self, path: &str, cancel: Cancel<'_>) -> RemoteResult<Vec<Entry>> {
        let items = self.list_items(path, cancel)?;
        let mut entries = Vec::with_capacity(items.len());
        let mut links = 0;
        for (name, item) in items {
            let child = join(path, &name);
            let entry = if item.kind == Kind::Link {
                links += 1;
                let is_dir = links <= MAX_LINK_CHECKS && self.link_is_dir(&child, cancel)?;
                Entry::new(name, EntryKind::Link { is_dir }, 0, item.modified, 0)
            } else {
                self.entry(&item, name, &child, cancel)?
            };
            entries.push(entry);
        }
        Ok(entries)
    }

    /// One item.
    pub(crate) fn stat(&mut self, path: &str, cancel: Cancel<'_>) -> RemoteResult<Entry> {
        let item = self.probe(path, cancel)?.ok_or(RemoteError::NotFound)?;
        let name = path.rsplit('/').next().unwrap_or_default().to_owned();
        self.entry(&item, name, path, cancel)
    }

    /// Up to `len` bytes from the start of a file.
    pub(crate) fn read_head(
        &mut self,
        path: &str,
        len: u64,
        cancel: Cancel<'_>,
    ) -> RemoteResult<Vec<u8>> {
        let arg = self.wire(path)?;
        let want = usize::try_from(len).unwrap_or(usize::MAX);
        let mut data = self.begin(cancel, "RETR", &arg, Unknown::NotFound)?;
        let mut out = Vec::new();
        let mut buf = vec![0u8; CHUNK];
        while out.len() < want {
            let n = read_polled(&mut data, &mut buf, cancel, self.tuning.data)?;
            if n == 0 {
                break;
            }
            let take = n.min(want - out.len());
            out.extend_from_slice(&buf[..take]);
        }
        let whole = out.len() < want;
        drop(data);
        if whole {
            self.finish(cancel)?;
        } else {
            self.settle(cancel);
        }
        Ok(out)
    }

    /// Downloads a file into `out`; `progress` gets the bytes of each block.
    pub(crate) fn download(
        &mut self,
        path: &str,
        out: &mut dyn Write,
        cancel: Cancel<'_>,
        progress: &mut dyn FnMut(u64),
    ) -> RemoteResult<()> {
        let arg = self.wire(path)?;
        let mut data = self.begin(cancel, "RETR", &arg, Unknown::NotFound)?;
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = read_polled(&mut data, &mut buf, cancel, self.tuning.data)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            progress(u64::try_from(n).unwrap_or(u64::MAX));
        }
        drop(data);
        self.finish(cancel)
    }

    /// The size the server has for the file just uploaded to `path` (`arg` on the wire), as far as
    /// one question tells: `None` when it doesn't say.
    fn stored_size(
        &mut self,
        path: &str,
        arg: &[u8],
        cancel: Cancel<'_>,
    ) -> RemoteResult<Option<u64>> {
        let arg = match self.learned.size.get() {
            Some(SizeAnswers::Never) => return Ok(None),
            Some(SizeAnswers::Names) => {
                if !self.is_dir(parent_of(path), cancel)? {
                    return Ok(None);
                }
                arg.rsplit(|b| *b == b'/').next().unwrap_or_default()
            }
            Some(SizeAnswers::Paths) | None => arg,
        };
        let reply = self.command(cancel, "SIZE", arg)?;
        Ok(reply
            .lines
            .first()
            .filter(|_| reply.code == 213)
            .and_then(|line| line.trim().parse().ok()))
    }

    /// Uploads what `reader` gives to `path`, which the server creates or empties first. A file
    /// that has another size there than what was sent is [`RemoteError::Incomplete`]; the caller
    /// removes it.
    pub(crate) fn store(
        &mut self,
        path: &str,
        reader: &mut dyn Read,
        cancel: Cancel<'_>,
        progress: &mut dyn FnMut(u64),
    ) -> RemoteResult<()> {
        let arg = self.wire(path)?;
        let mut data = self.begin(cancel, "STOR", &arg, Unknown::Server)?;
        let mut buf = vec![0u8; CHUNK];
        let mut sent = 0;
        loop {
            if cancel() {
                return Err(RemoteError::Cancelled);
            }
            let n = match reader.read(&mut buf) {
                Ok(n) => n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err.into()),
            };
            if n == 0 {
                break;
            }
            write_polled(&mut data, &buf[..n], cancel, self.tuning.data)?;
            let n = u64::try_from(n).unwrap_or(u64::MAX);
            sent += n;
            progress(n);
        }
        // Closing the connection is how the server learns the file is complete.
        let _ = data.shutdown(Shutdown::Write);
        drop(data);
        self.finish(cancel)?;
        match self.stored_size(path, &arg, cancel)? {
            Some(size) if size != sent => {
                log::warn!("ftp: sent {sent} bytes, the server has {size}");
                Err(RemoteError::Incomplete)
            }
            _ => Ok(()),
        }
    }

    /// Creates a folder.
    pub(crate) fn mkdir(&mut self, path: &str, cancel: Cancel<'_>) -> RemoteResult<()> {
        let arg = self.wire(path)?;
        let reply = self.command(cancel, "MKD", &arg)?;
        if reply.class() == 2 {
            return Ok(());
        }
        // Few servers say that the name is taken in words that can be told from other refusals.
        match self.probe(path, cancel) {
            Ok(Some(_)) => Err(RemoteError::Exists),
            _ => Err(failure(&reply, Unknown::Server)),
        }
    }

    /// Deletes a file.
    pub(crate) fn remove_file(&mut self, path: &str, cancel: Cancel<'_>) -> RemoteResult<()> {
        let arg = self.wire(path)?;
        let reply = self.command(cancel, "DELE", &arg)?;
        check(reply, &[250, 200], Unknown::NotFound).map(|_| ())
    }

    /// Deletes an empty folder.
    pub(crate) fn remove_dir(&mut self, path: &str, cancel: Cancel<'_>) -> RemoteResult<()> {
        let arg = self.wire(path)?;
        let reply = self.command(cancel, "RMD", &arg)?;
        check(reply, &[250, 200], Unknown::NotFound).map(|_| ())
    }

    /// Renames or moves; never replaces an item (a server may, so it is asked first).
    pub(crate) fn rename(&mut self, from: &str, to: &str, cancel: Cancel<'_>) -> RemoteResult<()> {
        if self.probe(to, cancel)?.is_some() {
            return Err(RemoteError::Exists);
        }
        self.move_to(from, to, cancel)
    }

    fn move_to(&mut self, from: &str, to: &str, cancel: Cancel<'_>) -> RemoteResult<()> {
        let (a, b) = (self.wire(from)?, self.wire(to)?);
        let reply = self.command(cancel, "RNFR", &a)?;
        check(reply, &[350], Unknown::NotFound)?;
        let reply = self.command(cancel, "RNTO", &b)?;
        check(reply, &[250], Unknown::Server).map(|_| ())
    }

    /// Puts `temp`, a finished upload, in the place of `to`: the file that was there goes first,
    /// if the server won't rename over it.
    pub(crate) fn replace(&mut self, temp: &str, to: &str, cancel: Cancel<'_>) -> RemoteResult<()> {
        match self.move_to(temp, to, cancel) {
            Err(err @ (RemoteError::Server(_) | RemoteError::Denied | RemoteError::Exists)) => {
                if self.probe(to, cancel)?.is_none() {
                    return Err(err);
                }
                self.remove_file(to, cancel)?;
                self.move_to(temp, to, cancel)
            }
            other => other,
        }
    }
}

/// The addresses of a host name. The system's lookup has no time limit of its own, so it runs on a
/// thread that is left behind when it takes longer than `limit`.
fn resolve(host: &str, port: u16, limit: Duration) -> RemoteResult<Vec<SocketAddr>> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let (tx, rx) = flume::bounded(1);
    let name = host.to_owned();
    let spawned = std::thread::Builder::new()
        .name("ftp-resolve".into())
        .spawn(move || {
            let found: io::Result<Vec<SocketAddr>> = (name.as_str(), port)
                .to_socket_addrs()
                .map(Iterator::collect);
            let _ = tx.send(found);
        });
    if let Err(err) = spawned {
        log::warn!("ftp: no thread to look up {host}: {err}");
        return Err(RemoteError::NoSuchHost(host.to_owned()));
    }
    match rx.recv_timeout(limit) {
        Ok(Ok(addrs)) => Ok(addrs),
        Ok(Err(err)) => {
            log::info!("ftp: {host} not found: {err}");
            Err(RemoteError::NoSuchHost(host.to_owned()))
        }
        Err(_) => Err(RemoteError::Timeout),
    }
}

fn bad_passive() -> RemoteError {
    RemoteError::Server("the server's passive reply makes no sense".into())
}

/// The folder an absolute path is in.
fn parent_of(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some((parent, _)) if !parent.is_empty() => parent,
        _ => "/",
    }
}

/// A file as `SIZE` (and `MDTM`) tell it.
fn file(size: &Reply, modified: Option<SystemTime>) -> Item {
    Item {
        name: Vec::new(),
        kind: Kind::File,
        size: size
            .lines
            .first()
            .and_then(|line| line.trim().parse().ok())
            .unwrap_or(0),
        modified,
    }
}

/// What the server's root, or any folder known only by being enterable, is.
const fn folder() -> Item {
    Item {
        name: Vec::new(),
        kind: Kind::Dir,
        size: 0,
        modified: None,
    }
}

/// One server (scheme, user, host and port): its idle connections, and what has been learned of
/// it.
pub(crate) struct Server {
    idle: Mutex<Vec<Session>>,
    learned: Arc<Learned>,
    /// The encoding of the system's language.
    system: Option<&'static Encoding>,
    /// A finished upload could not be renamed into place: the next ones go to their own name.
    direct: AtomicBool,
    tuning: Tuning,
}

impl Server {
    pub(crate) fn new(tuning: Tuning, system: Option<&'static Encoding>) -> Self {
        Self {
            idle: Mutex::default(),
            learned: Arc::default(),
            system,
            direct: AtomicBool::new(false),
            tuning,
        }
    }

    /// Whether uploads go straight to their name, because this server won't rename.
    pub(crate) fn uploads_direct(&self) -> bool {
        self.direct.load(Ordering::Relaxed)
    }

    pub(crate) fn upload_direct(&self) {
        self.direct.store(true, Ordering::Relaxed);
    }

    fn checkout(&self, login: &Login, cancel: Cancel<'_>) -> RemoteResult<(Session, bool)> {
        login.check()?;
        loop {
            let candidate = self.idle.lock().pop();
            let Some(mut session) = candidate else {
                let learned = Arc::clone(&self.learned);
                let fresh = Session::connect(login, self.tuning, cancel, self.system, learned)?;
                return Ok((fresh, false));
            };
            if session.last_used.elapsed() > REUSE_AFTER && !session.ping(cancel) {
                log::info!("ftp: {}: an idle connection had dropped", login.shown);
                continue;
            }
            return Ok((session, true));
        }
    }

    fn checkin(&self, mut session: Session) {
        session.last_used = Instant::now();
        let mut idle = self.idle.lock();
        if idle.len() < MAX_IDLE {
            idle.push(session);
        }
    }

    /// Runs `op` on a signed in connection, a new one when none is idle. With `retry`, an
    /// operation that finds a connection reused after a pause dropped is run again on a new one
    /// (never one that sent or received data: `op` may have done part of its work).
    pub(crate) fn run<T>(
        &self,
        login: &Login,
        cancel: Cancel<'_>,
        retry: bool,
        mut op: impl FnMut(&mut Session) -> RemoteResult<T>,
    ) -> RemoteResult<T> {
        for attempt in 0..2 {
            let (mut session, reused) = self.checkout(login, cancel)?;
            let result = op(&mut session);
            let broken = matches!(
                result,
                Err(RemoteError::Lost
                    | RemoteError::Timeout
                    | RemoteError::Cancelled
                    | RemoteError::Local(_))
            );
            if !broken && session.state == State::Ready {
                self.checkin(session);
            }
            match result {
                Err(RemoteError::Lost) if retry && reused && attempt == 0 => {
                    log::info!("ftp: {}: connection dropped, reconnecting", login.shown);
                }
                other => return other,
            }
        }
        Err(RemoteError::Lost)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::testing::{PASSWORD, USER};
    use crate::testing_ftp::{
        FtpHandle, FtpOptions, Greeting, Hostile, ListFormat, MlstMissing, serve_ftp,
    };

    fn never() -> bool {
        false
    }

    /// A server over a folder of its own, and a client for it.
    struct Fixture {
        root: PathBuf,
        _guard: tempfile::TempDir,
        server: Server,
        login: Login,
        handle: FtpHandle,
    }

    fn quick() -> Tuning {
        Tuning {
            connect: Duration::from_secs(2),
            reply: Duration::from_secs(5),
            data: Duration::from_secs(5),
            max_listing: 1024 * 1024,
        }
    }

    fn fixture(options: FtpOptions, tuning: Tuning) -> Fixture {
        let guard = tempfile::Builder::new()
            .prefix("arke-ftp-")
            .tempdir()
            .unwrap();
        let root = guard.path().to_path_buf();
        let handle = serve_ftp(root.clone(), options);
        let login = Login {
            shown: format!("127.0.0.1:{}", handle.port),
            host: "127.0.0.1".into(),
            port: handle.port,
            user: Some(USER.into()),
            password: Some(PASSWORD.into()),
            allow_insecure: false,
        };
        Fixture {
            root,
            _guard: guard,
            server: Server::new(tuning, None),
            login,
            handle,
        }
    }

    impl Fixture {
        fn run<T>(&self, op: impl FnMut(&mut Session) -> RemoteResult<T>) -> RemoteResult<T> {
            self.server.run(&self.login, &never, true, op)
        }

        fn list(&self, path: &str) -> RemoteResult<Vec<Entry>> {
            self.run(|s| s.list(path, &never))
        }

        fn names(&self, path: &str) -> Vec<String> {
            let mut names: Vec<String> = self
                .list(path)
                .unwrap()
                .iter()
                .map(|e| e.name.to_string())
                .collect();
            names.sort();
            names
        }
    }

    fn options(format: ListFormat) -> FtpOptions {
        FtpOptions {
            format,
            ..FtpOptions::default()
        }
    }

    const FORMATS: [ListFormat; 3] = [ListFormat::Mlsd, ListFormat::Unix, ListFormat::Dos];

    #[test]
    fn passive_replies_give_a_port_and_nothing_else() {
        assert_eq!(
            parse_pasv("Entering Passive Mode (192,168,1,5,19,137)."),
            Some(19 * 256 + 137)
        );
        assert_eq!(parse_pasv("Entering Passive Mode 10,0,0,1,4,1"), Some(1025));
        for bad in [
            "(1,2,3,4,0,0)",
            "(1,2,3,4,300,5)",
            "(1,2,3,4,5)",
            "no numbers",
            "",
        ] {
            assert_eq!(parse_pasv(bad), None, "{bad:?}");
        }
        assert_eq!(
            parse_epsv("Entering Extended Passive Mode (|||6446|)"),
            Some(6446)
        );
        assert_eq!(parse_epsv("(!!!2121!)"), Some(2121));
        for bad in [
            "(|1|1.2.3.4|6446|)",
            "(|||0|)",
            "(|||99999|)",
            "(a||6446|)",
            "(|||6446)",
            "6446",
        ] {
            assert_eq!(parse_epsv(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn reply_lines_have_a_code_and_say_if_more_follow() {
        assert_eq!(status_of(b"220 hello"), Some((220, false)));
        assert_eq!(status_of(b"220"), Some((220, false)));
        assert_eq!(status_of(b"211-Features:"), Some((211, true)));
        let bad: [&[u8]; 6] = [b"22", b"abc", b"220hello", b"099 low", b"600 high", b""];
        for line in bad {
            assert_eq!(status_of(line), None, "{line:?}");
        }
    }

    /// What a server says can't end a command and begin another, or point out of the folder.
    #[test]
    fn nothing_that_is_not_a_name_is_put_in_a_command() {
        assert_eq!(
            command_line("RETR", b"/a b.txt").unwrap(),
            b"RETR /a b.txt\r\n"
        );
        assert_eq!(command_line("NOOP", b"").unwrap(), b"NOOP\r\n");
        assert_eq!(command_line("CWD", b"/\xff").unwrap(), b"CWD /\xff\xff\r\n");
        let bad: [&[u8]; 4] = [b"/a\r\nDELE /b", b"/a\nx", b"/a\rx", b"/a\0"];
        for arg in bad {
            assert!(command_line("RETR", arg).is_err(), "{arg:?}");
        }
        assert_eq!(encode_path("/a/b c", None).unwrap(), b"/a/b c");
        for bad in [
            "/a/../b",
            "/..",
            "..",
            "a/b",
            "-rf",
            "/a\r\nDELE /b",
            "/a\0",
            "",
        ] {
            assert!(encode_path(bad, None).is_err(), "{bad:?}");
        }
        // 报告 in GBK, only where the server's names are.
        let gbk = Some(encoding_rs::GBK);
        assert_eq!(
            encode_path("/报告", gbk).unwrap(),
            [b'/', 0xb1, 0xa8, 0xb8, 0xe6]
        );
        assert_eq!(encode_path("/报告", None).unwrap(), "/报告".as_bytes());
        assert_eq!(encode_path("/abc", gbk).unwrap(), b"/abc");
    }

    #[test]
    fn names_that_are_not_utf8_are_read_by_the_systems_encoding_or_gbk() {
        use encoding_rs::{BIG5, GBK, WINDOWS_1251, WINDOWS_1252};
        let gbk: &[u8] = &[0xb1, 0xa8, 0xb8, 0xe6];
        assert_eq!(decode_name("報告".as_bytes(), Some(GBK)), "報告");
        assert_eq!(decode_name(gbk, Some(GBK)), "报告");
        assert_eq!(decode_name(b"plain", None), "plain");
        assert!(!decode_name(&[0x80, 0xff, 0xfe], Some(GBK)).is_empty());

        let russian = WINDOWS_1251.encode("Привет").0;
        let chosen = |name: &[u8], system| choose_encoding(&[name], [system, Some(GBK)]);
        assert_eq!(chosen(&russian, Some(WINDOWS_1251)), Some(WINDOWS_1251));
        let traditional = BIG5.encode("繁體").0;
        assert_eq!(chosen(&traditional, Some(BIG5)), Some(BIG5));
        // No system encoding to go by, or one that has no letter for a byte: GBK.
        assert_eq!(chosen(gbk, None), Some(GBK));
        let lead = GBK.encode("丂").0;
        assert_eq!(lead[0], 0x81);
        assert_eq!(chosen(&lead, Some(WINDOWS_1252)), Some(GBK));
        // A server that says GBK is taken at its word.
        assert_eq!(
            choose_encoding(&[gbk], [Some(GBK), Some(WINDOWS_1252)]),
            Some(GBK)
        );
    }

    /// Names in the code page of the system's language (#2678) are read as that and written back
    /// as that.
    #[test]
    fn names_in_the_systems_code_page_are_read_and_written_back_in_it() {
        let mut fx = fixture(
            FtpOptions {
                encoding: Some(encoding_rs::WINDOWS_1251),
                ..options(ListFormat::Unix)
            },
            quick(),
        );
        fx.server = Server::new(quick(), Some(encoding_rs::WINDOWS_1251));
        std::fs::write(fx.root.join("Привет.txt"), b"hello").unwrap();
        assert_eq!(fx.names("/"), ["Привет.txt"]);
        assert_eq!(fx.run(|s| s.stat("/Привет.txt", &never)).unwrap().size, 5);
        fx.run(|s| s.rename("/Привет.txt", "/Новый.txt", &never))
            .unwrap();
        fx.run(|s| s.mkdir("/Папка", &never)).unwrap();
        assert!(fx.root.join("Новый.txt").is_file());
        assert!(fx.root.join("Папка").is_dir());
    }

    /// A server whose SIZE refuses a path with a slash in it (#2722) still has its files, and the
    /// folder is not listed again for each name that isn't there.
    #[test]
    fn a_server_that_takes_only_bare_names_in_size_has_its_files() {
        let fx = fixture(
            FtpOptions {
                size_bare_only: true,
                ..options(ListFormat::Unix)
            },
            quick(),
        );
        std::fs::create_dir(fx.root.join("docs")).unwrap();
        std::fs::write(fx.root.join("docs").join("b.txt"), b"123").unwrap();
        let file = fx.run(|s| s.stat("/docs/b.txt", &never)).unwrap();
        assert_eq!((file.kind, file.size), (EntryKind::File, 3));
        let listings = || {
            let commands = fx.handle.commands();
            commands.iter().filter(|c| c.starts_with("LIST")).count()
        };
        let before = listings();
        for name in ["/docs/new1", "/docs/new2", "/gone/new3"] {
            assert!(matches!(
                fx.run(|s| s.stat(name, &never)),
                Err(RemoteError::NotFound)
            ));
        }
        assert_eq!(fx.run(|s| s.stat("/docs/b.txt", &never)).unwrap().size, 3);
        assert_eq!(listings(), before);
    }

    /// A server whose SIZE is right about a path is believed once that was seen.
    #[test]
    fn a_missing_name_is_listed_for_only_until_size_has_proved_right() {
        let fx = fixture(options(ListFormat::Unix), quick());
        std::fs::write(fx.root.join("a.txt"), b"a").unwrap();
        for name in ["/new1", "/new2", "/new3"] {
            assert!(matches!(
                fx.run(|s| s.stat(name, &never)),
                Err(RemoteError::NotFound)
            ));
        }
        let commands = fx.handle.commands();
        let listings = commands.iter().filter(|c| c.starts_with("LIST"));
        assert_eq!(listings.count(), 1, "{commands:?}");
    }

    #[test]
    fn refusals_are_told_by_their_words_then_by_the_command() {
        let reply = |code, text: &str| Reply {
            code,
            lines: vec![text.to_owned()],
        };
        let of = |code, text: &str, unknown| failure(&reply(code, text), unknown);
        assert!(matches!(
            of(550, "No such file or directory.", Unknown::Server),
            RemoteError::NotFound
        ));
        assert!(matches!(
            of(550, "/x does not exist", Unknown::Server),
            RemoteError::NotFound
        ));
        assert!(matches!(
            of(550, "File exists", Unknown::NotFound),
            RemoteError::Exists
        ));
        assert!(matches!(
            of(550, "Permission denied.", Unknown::NotFound),
            RemoteError::Denied
        ));
        assert!(matches!(
            of(550, "Delete operation failed.", Unknown::NotFound),
            RemoteError::NotFound
        ));
        match of(550, "Create directory operation failed.", Unknown::Server) {
            RemoteError::Server(text) => assert_eq!(text, "550 Create directory operation failed."),
            other => panic!("{other:?}"),
        }
        for code in [421, 426, 530] {
            assert!(matches!(
                of(code, "bye", Unknown::Server),
                RemoteError::Lost
            ));
        }
        // What the server says is shown cleaned and cut.
        let long = format!("\x1b[31mred\u{7} {}", "x".repeat(500));
        match of(552, &long, Unknown::Server) {
            RemoteError::Server(text) => {
                assert!(text.chars().all(|c| !c.is_control()), "{text:?}");
                assert!(text.chars().count() <= 170, "{}", text.len());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_password_is_not_sent_unencrypted_unless_allowed() {
        let login = |host: &str, user: Option<&str>, password: Option<&str>, allow: bool| Login {
            shown: host.to_owned(),
            host: host.to_owned(),
            port: 21,
            user: user.map(str::to_owned),
            password: password.map(str::to_owned),
            allow_insecure: allow,
        };
        assert!(matches!(
            login("10.0.0.5", Some("u"), Some("pw"), false).check(),
            Err(RemoteError::Insecure)
        ));
        assert!(
            login("10.0.0.5", Some("u"), Some("pw"), true)
                .check()
                .is_ok()
        );
        assert!(
            login("127.0.0.1", Some("u"), Some("pw"), false)
                .check()
                .is_ok()
        );
        assert!(
            login("localhost", Some("u"), Some("pw"), false)
                .check()
                .is_ok()
        );
        // Allowed, but no password yet: asked for.
        assert!(matches!(
            login("10.0.0.5", Some("u"), None, true).check(),
            Err(RemoteError::NeedsLogin)
        ));
        // Anonymous has no password to hide, but the contents are as open: the same asking.
        assert!(matches!(
            login("10.0.0.5", None, None, false).check(),
            Err(RemoteError::Insecure)
        ));
        assert!(login("10.0.0.5", None, None, true).check().is_ok());
        assert!(login("127.0.0.1", None, None, false).check().is_ok());
        // Nothing is even tried: no server is there, and it still says so at once.
        let server = Server::new(quick(), None);
        let started = Instant::now();
        let result = server.run(
            &login("10.0.0.5", Some("u"), Some("pw"), false),
            &never,
            true,
            |s| s.list("/", &never),
        );
        assert!(matches!(result, Err(RemoteError::Insecure)));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn lists_in_every_layout_with_spaces_unicode_and_times() {
        for format in FORMATS {
            let fx = fixture(options(format), quick());
            std::fs::create_dir(fx.root.join("docs")).unwrap();
            std::fs::write(fx.root.join("a b.txt"), b"12345").unwrap();
            std::fs::write(fx.root.join("報告.txt"), b"123").unwrap();
            let mut entries = fx.list("/").unwrap();
            entries.sort_by(|a, b| a.name.cmp(&b.name));
            let got: Vec<(String, EntryKind, u64)> = entries
                .iter()
                .map(|e| (e.name.to_string(), e.kind, e.size))
                .collect();
            assert_eq!(
                got,
                [
                    ("a b.txt".to_owned(), EntryKind::File, 5),
                    ("docs".to_owned(), EntryKind::Dir, 0),
                    ("報告.txt".to_owned(), EntryKind::File, 3),
                ],
                "{format:?}"
            );
            assert!(entries.iter().all(|e| e.modified.is_some()), "{format:?}");
            assert!(fx.list("/missing").is_err(), "{format:?}");
        }
    }

    /// A server that answers `LIST <path>` with the folder itself (#2467): the folder is gone
    /// into first, so what is in it is listed, also below it and with names that need care.
    #[test]
    fn a_server_that_lists_a_path_as_itself_shows_the_folders_contents() {
        for format in FORMATS {
            let fx = fixture(
                FtpOptions {
                    list_self: true,
                    ..options(format)
                },
                quick(),
            );
            let inner = fx.root.join("my docs").join("報告");
            std::fs::create_dir_all(&inner).unwrap();
            std::fs::write(inner.join("a.txt"), b"a").unwrap();
            assert_eq!(fx.names("/my docs"), ["報告"], "{format:?}");
            assert_eq!(fx.names("/my docs/報告"), ["a.txt"], "{format:?}");
            assert_eq!(fx.names("/"), ["my docs"], "{format:?}");
            assert!(matches!(fx.list("/missing"), Err(RemoteError::NotFound)));
        }
    }

    #[test]
    fn a_link_to_a_folder_is_told_from_one_to_a_file() {
        for format in [ListFormat::Mlsd, ListFormat::Unix] {
            let fx = fixture(
                FtpOptions {
                    link: true,
                    ..options(format)
                },
                quick(),
            );
            std::fs::create_dir(fx.root.join("docs")).unwrap();
            let entries = fx.list("/").unwrap();
            let link = entries.iter().find(|e| &*e.name == "shortcut").unwrap();
            assert_eq!(link.kind, EntryKind::Link { is_dir: true }, "{format:?}");
        }
    }

    /// LIST gives times by the server's clock (here eight hours ahead of UTC: 15:45), MDTM in UTC
    /// (07:45). The moment shown is the same either way, for folders too, and MDTM is asked once.
    #[test]
    fn listed_times_are_the_servers_clock() {
        let options = FtpOptions {
            mdtm: Some("20240115074530"),
            ..options(ListFormat::Dos)
        };
        let fx = fixture(options, quick());
        std::fs::create_dir(fx.root.join("docs")).unwrap();
        std::fs::write(fx.root.join("docs").join("b.txt"), b"1").unwrap();
        std::fs::write(fx.root.join("a.txt"), b"12345").unwrap();
        let moment = listing::parse_fact_time("20240115074500").unwrap();
        let (root, docs) = fx
            .run(|s| Ok((s.list("/", &never)?, s.list("/docs", &never)?)))
            .unwrap();
        for entry in root.iter().chain(&docs) {
            assert_eq!(entry.modified, Some(moment), "{}", entry.name);
        }
        let commands = fx.handle.commands();
        let asked = commands.iter().filter(|c| c.starts_with("MDTM"));
        assert_eq!(asked.count(), 1, "{commands:?}");
    }

    #[test]
    fn stats_with_and_without_mlst_and_size() {
        let cases = [
            options(ListFormat::Mlsd),
            options(ListFormat::Unix),
            FtpOptions {
                no_size: true,
                ..options(ListFormat::Dos)
            },
        ];
        for case in cases {
            let fx = fixture(case, quick());
            std::fs::create_dir(fx.root.join("docs")).unwrap();
            std::fs::write(fx.root.join("a b.txt"), b"12345").unwrap();
            let file = fx.run(|s| s.stat("/a b.txt", &never)).unwrap();
            assert_eq!(
                (&*file.name, file.kind, file.size),
                ("a b.txt", EntryKind::File, 5)
            );
            let dir = fx.run(|s| s.stat("/docs", &never)).unwrap();
            assert_eq!(dir.kind, EntryKind::Dir);
            let root = fx.run(|s| s.stat("/", &never)).unwrap();
            assert_eq!(root.kind, EntryKind::Dir);
            assert!(matches!(
                fx.run(|s| s.stat("/missing", &never)),
                Err(RemoteError::NotFound)
            ));
        }
    }

    /// A server with no accounts answers the connection with 230 (#2071): nothing is sent to sign
    /// in, and the folder is read. A greeting of several lines is one reply.
    #[test]
    fn a_greeting_that_is_already_signed_in_skips_the_sign_in() {
        for greeting in [Greeting::SignedIn, Greeting::Multiline, Greeting::Normal] {
            let fx = fixture(
                FtpOptions {
                    greeting,
                    ..options(ListFormat::Mlsd)
                },
                quick(),
            );
            std::fs::write(fx.root.join("a.txt"), b"hi").unwrap();
            assert_eq!(fx.names("/"), ["a.txt"], "{greeting:?}");
            let signed_in = fx
                .handle
                .commands()
                .iter()
                .any(|c| c.starts_with("USER") || c.starts_with("PASS"));
            assert_eq!(signed_in, greeting != Greeting::SignedIn, "{greeting:?}");
        }
    }

    /// Whatever a server answers for an item that is not there (550, 501, nothing, or the
    /// entries of the folder), it is missing, and what is there is found (#2074): a new file
    /// can be written, one that exists is told from it.
    #[test]
    fn an_item_that_is_not_there_is_not_found_whatever_the_server_says() {
        let styles = [
            None,
            Some(MlstMissing::Syntax),
            Some(MlstMissing::Empty),
            Some(MlstMissing::ParentListing),
        ];
        for mlst_missing in styles {
            let fx = fixture(
                FtpOptions {
                    mlst_missing,
                    ..options(ListFormat::Mlsd)
                },
                quick(),
            );
            std::fs::create_dir(fx.root.join("docs")).unwrap();
            std::fs::write(fx.root.join("other.apk"), b"12345").unwrap();
            let missing = fx.run(|s| s.stat("/new.apk", &never));
            assert!(
                matches!(missing, Err(RemoteError::NotFound)),
                "{mlst_missing:?}: {missing:?}"
            );
            let missing = fx.run(|s| s.stat("/docs/new.apk", &never));
            assert!(
                matches!(missing, Err(RemoteError::NotFound)),
                "{mlst_missing:?}: {missing:?}"
            );
            let file = fx.run(|s| s.stat("/other.apk", &never)).unwrap();
            assert_eq!((file.kind, file.size), (EntryKind::File, 5));
            let dir = fx.run(|s| s.stat("/docs", &never)).unwrap();
            assert_eq!(dir.kind, EntryKind::Dir);
            let mut data: &[u8] = b"apk";
            fx.run(|s| s.store("/new.apk", &mut data, &never, &mut |_| {}))
                .unwrap();
            assert_eq!(fx.run(|s| s.stat("/new.apk", &never)).unwrap().size, 3);
        }
    }

    /// Names in GBK are read as that and written back as that: the server only knows its bytes.
    #[test]
    fn gbk_names_are_read_and_written_back_in_gbk() {
        let fx = fixture(
            FtpOptions {
                encoding: Some(encoding_rs::GBK),
                ..options(ListFormat::Unix)
            },
            quick(),
        );
        std::fs::write(fx.root.join("报告.txt"), b"hello").unwrap();
        assert_eq!(fx.names("/"), ["报告.txt"]);
        assert_eq!(fx.run(|s| s.stat("/报告.txt", &never)).unwrap().size, 5);
        let mut out = Vec::new();
        fx.run(|s| {
            out.clear();
            s.download("/报告.txt", &mut out, &never, &mut |_| {})
        })
        .unwrap();
        assert_eq!(out, b"hello");
        fx.run(|s| s.rename("/报告.txt", "/新建.txt", &never))
            .unwrap();
        assert!(fx.root.join("新建.txt").is_file());
        fx.run(|s| s.mkdir("/文件夹", &never)).unwrap();
        assert!(fx.root.join("文件夹").is_dir());
        assert_eq!(fx.names("/"), ["文件夹", "新建.txt"]);
    }

    #[test]
    fn utf8_servers_are_asked_for_utf8_and_get_it() {
        let fx = fixture(options(ListFormat::Unix), quick());
        std::fs::write(fx.root.join("報告.txt"), b"x").unwrap();
        assert_eq!(fx.names("/"), ["報告.txt"]);
        assert!(fx.handle.commands().iter().any(|c| c == "OPTS UTF8 ON"));
    }

    #[test]
    fn downloads_uploads_and_the_head_of_a_file() {
        let fx = fixture(options(ListFormat::Mlsd), quick());
        let big: Vec<u8> = (0..300_000u32)
            .map(|n| u8::try_from(n % 251).unwrap())
            .collect();
        std::fs::write(fx.root.join("big.bin"), &big).unwrap();
        let mut got = Vec::new();
        let mut counted = 0;
        fx.run(|s| {
            got.clear();
            counted = 0;
            s.download("/big.bin", &mut got, &never, &mut |n| counted += n)
        })
        .unwrap();
        assert_eq!(got, big);
        assert_eq!(counted, 300_000);
        assert_eq!(
            fx.run(|s| s.read_head("/big.bin", 10, &never)).unwrap(),
            &big[..10]
        );
        assert!(matches!(
            fx.run(|s| s.read_head("/missing", 10, &never)),
            Err(RemoteError::NotFound)
        ));
        // The head left the connection in step: the same one lists next.
        assert_eq!(fx.names("/"), ["big.bin"]);
        let users = fx
            .handle
            .commands()
            .iter()
            .filter(|c| c.starts_with("USER"))
            .count();
        assert_eq!(users, 1, "one connection did all of it");
        let mut data: &[u8] = &big;
        fx.run(|s| s.store("/copy.bin", &mut data, &never, &mut |_| {}))
            .unwrap();
        assert_eq!(std::fs::read(fx.root.join("copy.bin")).unwrap(), big);
    }

    /// A server that stops reading for a while gets each byte once (#2927): on Windows a send that
    /// had timed out was sent again, though it had gone out.
    #[test]
    fn an_upload_to_a_server_that_pauses_arrives_as_it_was() {
        let fx = fixture(
            FtpOptions {
                pauses: true,
                // So that the size isn't what tells.
                no_size: true,
                ..options(ListFormat::Unix)
            },
            quick(),
        );
        // No two blocks are alike.
        let big: Vec<u8> = (0..2_000_000u32).flat_map(u32::to_le_bytes).collect();
        let mut data: &[u8] = &big;
        fx.run(|s| s.store("/big.bin", &mut data, &never, &mut |_| {}))
            .unwrap();
        let got = std::fs::read(fx.root.join("big.bin")).unwrap();
        assert_eq!(got.len(), big.len());
        assert!(got == big, "the same length, but not the same bytes");
    }

    #[test]
    fn an_upload_of_another_size_than_was_sent_is_not_taken_for_whole() {
        for size_bare_only in [false, true] {
            let fx = fixture(
                FtpOptions {
                    loses_data: true,
                    size_bare_only,
                    ..options(ListFormat::Unix)
                },
                quick(),
            );
            std::fs::write(fx.root.join("other.txt"), b"other").unwrap();
            // Teaches the client how this server's SIZE is to be asked.
            assert!(matches!(
                fx.run(|s| s.stat("/new.bin", &never)),
                Err(RemoteError::NotFound)
            ));
            let big = vec![7u8; 20_000];
            let mut data: &[u8] = &big;
            let stored = fx.run(|s| s.store("/new.bin", &mut data, &never, &mut |_| {}));
            assert!(
                matches!(stored, Err(RemoteError::Incomplete)),
                "{size_bare_only}: {stored:?}"
            );
            // The connection is in step, and used again.
            assert_eq!(fx.names("/"), ["new.bin", "other.txt"]);
        }
    }

    #[test]
    fn a_name_that_is_taken_is_not_replaced() {
        for format in [ListFormat::Mlsd, ListFormat::Unix] {
            let fx = fixture(options(format), quick());
            std::fs::write(fx.root.join("a.txt"), b"a").unwrap();
            std::fs::write(fx.root.join("b.txt"), b"b").unwrap();
            std::fs::create_dir(fx.root.join("docs")).unwrap();
            // The test server renames over a name, as most do: the client asks first.
            assert!(matches!(
                fx.run(|s| s.rename("/a.txt", "/b.txt", &never)),
                Err(RemoteError::Exists)
            ));
            assert!(matches!(
                fx.run(|s| s.rename("/a.txt", "/docs", &never)),
                Err(RemoteError::Exists)
            ));
            assert_eq!(std::fs::read(fx.root.join("b.txt")).unwrap(), b"b");
            fx.run(|s| s.rename("/a.txt", "/c.txt", &never)).unwrap();
            assert_eq!(fx.names("/"), ["b.txt", "c.txt", "docs"]);
            assert!(matches!(
                fx.run(|s| s.rename("/gone.txt", "/d.txt", &never)),
                Err(RemoteError::NotFound)
            ));
            // The server words a taken folder name as any refusal.
            assert!(matches!(
                fx.run(|s| s.mkdir("/docs", &never)),
                Err(RemoteError::Exists)
            ));
            fx.run(|s| s.mkdir("/new", &never)).unwrap();
            fx.run(|s| s.remove_dir("/new", &never)).unwrap();
            fx.run(|s| s.remove_file("/c.txt", &never)).unwrap();
            assert!(matches!(
                fx.run(|s| s.remove_file("/c.txt", &never)),
                Err(RemoteError::NotFound)
            ));
        }
    }

    #[test]
    fn a_finished_upload_replaces_the_file_it_goes_over() {
        for no_overwrite in [false, true] {
            let fx = fixture(
                FtpOptions {
                    no_overwrite,
                    ..options(ListFormat::Mlsd)
                },
                quick(),
            );
            std::fs::write(fx.root.join("a.txt"), b"old").unwrap();
            std::fs::write(fx.root.join("part"), b"new contents").unwrap();
            // A server that won't rename over a name has the old file removed first.
            fx.run(|s| s.replace("/part", "/a.txt", &never)).unwrap();
            assert_eq!(
                std::fs::read(fx.root.join("a.txt")).unwrap(),
                b"new contents",
                "{no_overwrite}"
            );
            assert!(!fx.root.join("part").exists());
        }
        let temp = temp_path("/dir/a.txt");
        assert!(
            temp.starts_with("/dir/.arke-") && temp.strip_suffix(".part").is_some(),
            "{temp}"
        );
        assert_ne!(temp, temp_path("/dir/a.txt"));
        assert!(temp_path("/a.txt").starts_with("/.arke-"));
    }

    #[test]
    fn a_wrong_password_or_no_account_says_so() {
        let fx = fixture(options(ListFormat::Mlsd), quick());
        let wrong = Login {
            password: Some("nope".into()),
            ..clone_login(&fx.login)
        };
        let server = Server::new(quick(), None);
        assert!(matches!(
            server.run(&wrong, &never, true, |s| s.list("/", &never)),
            Err(RemoteError::LoginFailed)
        ));
        let anonymous = Login {
            user: None,
            password: None,
            ..clone_login(&fx.login)
        };
        assert!(matches!(
            server.run(&anonymous, &never, true, |s| s.list("/", &never)),
            Err(RemoteError::NeedsLogin)
        ));
        let open = fixture(
            FtpOptions {
                anonymous: true,
                ..options(ListFormat::Mlsd)
            },
            quick(),
        );
        std::fs::write(open.root.join("x"), b"1").unwrap();
        let guest = Login {
            user: None,
            password: None,
            ..clone_login(&open.login)
        };
        assert_eq!(
            server
                .run(&guest, &never, true, |s| s.list("/", &never))
                .unwrap()
                .len(),
            1
        );
    }

    fn clone_login(login: &Login) -> Login {
        Login {
            shown: login.shown.clone(),
            host: login.host.clone(),
            port: login.port,
            user: login.user.clone(),
            password: login.password.clone(),
            allow_insecure: login.allow_insecure,
        }
    }

    #[test]
    fn a_dropped_control_connection_is_replaced() {
        let fx = fixture(options(ListFormat::Mlsd), quick());
        std::fs::write(fx.root.join("a.txt"), b"a").unwrap();
        assert_eq!(fx.names("/"), ["a.txt"]);
        fx.handle.drop_connections();
        // An operation that can be run again is, on a new connection.
        assert_eq!(fx.names("/"), ["a.txt"]);
        fx.handle.drop_connections();
        // One that can't (it may have moved data) says so, and the next one works.
        let lost = fx
            .server
            .run(&fx.login, &never, false, |s| s.list("/", &never));
        assert!(matches!(lost, Err(RemoteError::Lost)));
        assert_eq!(fx.names("/"), ["a.txt"]);
    }

    #[test]
    fn a_connection_idle_for_long_is_asked_before_it_is_used() {
        let fx = fixture(options(ListFormat::Mlsd), quick());
        assert!(fx.names("/").is_empty());
        let mut idle = fx.server.idle.lock().pop().unwrap();
        idle.last_used = Instant::now()
            .checked_sub(REUSE_AFTER + Duration::from_secs(1))
            .unwrap();
        fx.server.idle.lock().push(idle);
        assert!(fx.names("/").is_empty());
        assert!(fx.handle.commands().iter().any(|c| c == "NOOP"));
        // Dropped meanwhile: the NOOP finds out, and a new connection is made without a failure.
        fx.handle.drop_connections();
        let mut idle = fx.server.idle.lock().pop().unwrap();
        idle.last_used = Instant::now()
            .checked_sub(REUSE_AFTER + Duration::from_secs(1))
            .unwrap();
        fx.server.idle.lock().push(idle);
        let listed = fx
            .server
            .run(&fx.login, &never, false, |s| s.list("/", &never));
        assert!(listed.is_ok());
    }

    #[test]
    fn a_data_connection_that_stalls_times_out() {
        let fx = fixture(
            FtpOptions {
                stall_data: true,
                ..options(ListFormat::Unix)
            },
            Tuning {
                data: Duration::from_millis(400),
                reply: Duration::from_secs(1),
                ..quick()
            },
        );
        std::fs::write(fx.root.join("a.txt"), b"a").unwrap();
        let started = Instant::now();
        assert!(matches!(fx.list("/"), Err(RemoteError::Timeout)));
        let mut out = Vec::new();
        let download = fx.run(|s| s.download("/a.txt", &mut out, &never, &mut |_| {}));
        assert!(
            matches!(download, Err(RemoteError::Timeout)),
            "{download:?}"
        );
        let mut data: &[u8] = b"x";
        let upload = fx.run(|s| s.store("/new.txt", &mut data, &never, &mut |_| {}));
        assert!(matches!(upload, Err(RemoteError::Timeout)), "{upload:?}");
        assert!(started.elapsed() < Duration::from_secs(10));
        // The connection that stalled is not used again.
        assert!(fx.server.idle.lock().is_empty());
    }

    #[test]
    fn cancel_stops_a_transfer_at_once() {
        let fx = fixture(
            FtpOptions {
                slow: true,
                ..options(ListFormat::Mlsd)
            },
            quick(),
        );
        // 100 blocks of 4 KiB, 20 ms apart: two seconds if left alone.
        std::fs::write(fx.root.join("big.bin"), vec![7u8; 400_000]).unwrap();
        let stop = AtomicBool::new(false);
        let cancel = || stop.load(Ordering::SeqCst);
        let started = Instant::now();
        let mut out = Vec::new();
        let result = fx.server.run(&fx.login, &cancel, false, |s| {
            s.download("/big.bin", &mut out, &cancel, &mut |_| {
                stop.store(true, Ordering::SeqCst);
            })
        });
        assert!(matches!(result, Err(RemoteError::Cancelled)), "{result:?}");
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "{:?}",
            started.elapsed()
        );
        assert!(!out.is_empty() && out.len() < 400_000);
        assert!(
            fx.server.idle.lock().is_empty(),
            "a cut off connection is not kept"
        );
        // Cancelled before it began: nothing is even connected.
        let result = fx
            .server
            .run(&fx.login, &|| true, false, |s| s.list("/", &never));
        assert!(matches!(result, Err(RemoteError::Cancelled)));
    }

    /// A source that gives a few blocks and then says stop.
    struct Blocks<'a>(&'a AtomicBool, u8);

    impl Read for Blocks<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.1 += 1;
            if self.1 > 2 {
                self.0.store(true, Ordering::SeqCst);
            }
            buf[..4].fill(b'z');
            Ok(4)
        }
    }

    #[test]
    fn an_upload_that_is_cancelled_ends_its_connection() {
        let fx = fixture(options(ListFormat::Mlsd), quick());
        let stop = AtomicBool::new(false);
        let cancel = || stop.load(Ordering::SeqCst);
        let mut reader = Blocks(&stop, 0);
        let result = fx.server.run(&fx.login, &cancel, false, |s| {
            s.store("/part", &mut reader, &cancel, &mut |_| {})
        });
        assert!(matches!(result, Err(RemoteError::Cancelled)), "{result:?}");
        assert!(fx.server.idle.lock().is_empty());
    }

    #[test]
    fn names_that_are_paths_are_not_in_a_listing() {
        for format in [ListFormat::Mlsd, ListFormat::Unix, ListFormat::Dos] {
            let fx = fixture(
                FtpOptions {
                    hostile: Some(Hostile::EvilNames),
                    ..options(format)
                },
                quick(),
            );
            assert_eq!(fx.names("/"), ["ok.txt"], "{format:?}");
        }
    }

    #[test]
    fn a_passive_reply_cannot_send_the_client_elsewhere() {
        // PASV names another host: the data goes to the server's own.
        let fx = fixture(
            FtpOptions {
                no_epsv: true,
                hostile: Some(Hostile::PasvElsewhere),
                ..options(ListFormat::Unix)
            },
            quick(),
        );
        std::fs::write(fx.root.join("a.txt"), b"a").unwrap();
        assert_eq!(fx.names("/"), ["a.txt"]);
        assert!(fx.handle.commands().iter().any(|c| c == "PASV"));
        // A port that is not one.
        for no_epsv in [false, true] {
            let fx = fixture(
                FtpOptions {
                    no_epsv,
                    hostile: Some(Hostile::BadPasv),
                    ..options(ListFormat::Unix)
                },
                quick(),
            );
            assert!(
                matches!(fx.list("/"), Err(RemoteError::Server(_))),
                "{no_epsv}"
            );
        }
    }

    #[test]
    fn a_server_that_talks_without_end_is_refused() {
        for hostile in [Hostile::HugeReply, Hostile::EndlessReply] {
            let fx = fixture(
                FtpOptions {
                    hostile: Some(hostile),
                    ..options(ListFormat::Unix)
                },
                quick(),
            );
            let started = Instant::now();
            assert!(
                matches!(fx.list("/"), Err(RemoteError::Server(_))),
                "{hostile:?}"
            );
            assert!(started.elapsed() < Duration::from_secs(3), "{hostile:?}");
        }
        let fx = fixture(
            FtpOptions {
                hostile: Some(Hostile::HugeListing),
                ..options(ListFormat::Mlsd)
            },
            Tuning {
                max_listing: 100_000,
                ..quick()
            },
        );
        assert!(matches!(fx.list("/"), Err(RemoteError::Server(_))));
    }

    #[test]
    fn a_server_that_is_not_there_is_unreachable() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let login = Login {
            shown: format!("127.0.0.1:{port}"),
            host: "127.0.0.1".into(),
            port,
            user: Some("u".into()),
            password: Some("p".into()),
            allow_insecure: false,
        };
        let result = Server::new(quick(), None).run(&login, &never, true, |s| s.list("/", &never));
        assert!(matches!(result, Err(RemoteError::Unreachable(_))));
    }
}
