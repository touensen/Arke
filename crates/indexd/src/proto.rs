// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Protocol between Arke and `arke-indexd`.
//!
//! A byte stream (Windows: a byte-mode named pipe; Linux: a Unix socket); each message is
//! prefixed with a 4-byte little-endian length. Paths are sent as the system has them: UTF-16 on
//! Windows, bytes on Linux, since names needn't be valid Unicode on either. The first message is
//! always [`Request::Hello`]: each side says the newest version it speaks and, from version 2 on,
//! what it can do ([`CAPS`]). Both then use the older of the two versions and what both can do
//! ([`answer`], [`agreed`]), so an Arke and a service of different releases keep talking without
//! either being updated. A service of version 1 can't read a Hello with capabilities and hangs up
//! without an answer: Arke then opens again with the Hello of version 1 ([`hello`]).
//!
//! Later requests ([`Request::List`]) get new tags without a version bump: an older service
//! doesn't understand them and disconnects, and Arke falls back to its old path.

use std::ffi::OsString;
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::ffi::{OsStrExt, OsStringExt};
#[cfg(windows)]
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use arke_core::journal::{Change, Cursor, Listed};

/// Newest protocol version this side speaks, said in [`Request::Hello`] / [`Reply::Hello`].
/// 1: the first; 2: the Hello carries capabilities ([`CAPS`]).
pub const VERSION: u32 = 2;
/// Oldest version still spoken: a peer of it is talked to in it.
pub const MIN_VERSION: u32 = 1;
/// Capability: changes may carry the folder's old path when it was renamed or moved
/// (a [`Change`]'s `renamed_from`), so Arke moves what it has instead of listing the folder
/// again.
pub const CAP_RENAMES: u64 = 1;
/// Everything this build can read and send. A service sends only what it makes (see
/// [`answer`]): the Linux one doesn't pair renames.
pub const CAPS: u64 = CAP_RENAMES;

/// What both sides of a connection use, agreed in the Hello exchange.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Agreed {
    /// The protocol version.
    pub version: u32,
    /// What both can do ([`CAPS`] bits).
    pub caps: u64,
}

impl Agreed {
    /// Version 1, nothing more: what a peer that predates capabilities speaks.
    pub const LEGACY: Self = Self {
        version: 1,
        caps: 0,
    };

    /// Whether renamed folders come as one change with their old path ([`CAP_RENAMES`]).
    pub const fn renames(self) -> bool {
        self.caps & CAP_RENAMES != 0
    }
}

/// The Hello a client opens with: the newest version and `caps`, or (`legacy`) the bytes of
/// version 1, which every service reads (the one to fall back on when a service hung up on the
/// newer one without answering).
pub const fn hello(legacy: bool, caps: u64) -> Request {
    if legacy {
        Request::Hello {
            version: 1,
            caps: 0,
        }
    } else {
        Request::Hello {
            version: VERSION,
            caps,
        }
    }
}

/// The service's side of the Hello exchange: the reply to `hello` (the first request) from a
/// service that can do `own` ([`CAPS`] bits), and what both use; `None` when there is no version
/// both speak (or it wasn't a Hello): the reply then says the service's newest, and the
/// connection ends after it. A client of version 1 gets the reply of version 1, byte for byte.
pub fn answer(hello: &Request, own: u64) -> (Reply, Option<Agreed>) {
    let refuse = (
        Reply::Hello {
            version: VERSION,
            caps: own & CAPS,
        },
        None,
    );
    let Request::Hello { version, caps } = *hello else {
        return refuse;
    };
    if version < MIN_VERSION {
        return refuse;
    }
    let version = version.min(VERSION);
    let caps = if version >= 2 { caps & own & CAPS } else { 0 };
    let agreed = Agreed { version, caps };
    (Reply::Hello { version, caps }, Some(agreed))
}

/// The client's side: what the service's `reply` to `sent` (a Hello) means, `None` when there is
/// no version both speak. A service may answer with an older version than asked (it speaks only
/// that one), never a newer one.
pub fn agreed(sent: &Request, reply: &Reply) -> Option<Agreed> {
    let Request::Hello { version: asked, .. } = *sent else {
        return None;
    };
    let Reply::Hello { version, caps } = *reply else {
        return None;
    };
    (MIN_VERSION..=asked).contains(&version).then_some(Agreed {
        version,
        caps: if version >= 2 { caps & CAPS } else { 0 },
    })
}
/// Pipe the installed service listens on.
#[cfg(windows)]
pub const PIPE_NAME: &str = r"\\.\pipe\arke-indexd";
/// Windows service name (SCM).
#[cfg(windows)]
pub const SERVICE_NAME: &str = "ArkeIndex";
/// Socket the installed service listens on (systemd's `RuntimeDirectory`).
#[cfg(target_os = "linux")]
pub const SOCKET_PATH: &str = "/run/arke-indexd/socket";
/// Maximum message length.
pub const MAX_FRAME: usize = 16 * 1024 * 1024;

/// Message from Arke to the service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// First message on every connection.
    Hello {
        /// Client's newest version ([`VERSION`]).
        version: u32,
        /// What the client can do ([`CAPS`] bits); sent from version 2 on, 0 before.
        caps: u64,
    },
    /// Current journal position for this root (`C:\`).
    Cursor {
        /// Volume root, e.g. `C:\`.
        root: PathBuf,
    },
    /// Send changes from `from` onward and keep sending; the connection only carries [`Reply`]
    /// after this.
    Follow {
        /// Volume root to follow.
        root: PathBuf,
        /// Resume position (usually saved with the index).
        from: Cursor,
    },
    /// List the whole root from the MFT: several [`Reply::Listing`] batches, then
    /// [`Reply::ListDone`] (or [`Reply::ListFailed`]).
    List {
        /// Volume root to list.
        root: PathBuf,
        /// Read the MFT at very low I/O priority (Arke already has an older index to show, so
        /// the rescan can yield to whatever the user is doing). Sent as a trailing byte only
        /// when set, so a plain request is the same bytes an older service expects.
        background: bool,
    },
}

/// Message from the service to Arke.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// Answer to [`Request::Hello`] ([`answer`]).
    Hello {
        /// The version both use (the service's newest when there is none).
        version: u32,
        /// What both can do; sent from version 2 on, 0 before.
        caps: u64,
    },
    /// `None`: unsupported (not NTFS, no journal, or not a local disk).
    Cursor(Option<Cursor>),
    /// Batch of changed paths while following.
    Changes {
        /// Changed paths in journal order.
        changes: Vec<Change>,
        /// Position after this batch.
        cursor: Cursor,
    },
    /// Backlog replayed; live changes from here on.
    CaughtUp,
    /// Journal gap (deleted, wrapped): the client must rebuild.
    Lost,
    /// Sent periodically when idle so either side notices the other is gone.
    Ping,
    /// One batch of the listing (order described on [`Listed`]).
    Listing(Vec<Listed>),
    /// Listing finished successfully.
    ListDone,
    /// Listing failed (not NTFS, read error).
    ListFailed(String),
}

/// Minimum encoded size of a listing item, used to check counts before trusting them.
const LISTED_MIN: usize = 4 + 4 + 8 + 4 + 1 + 2;

// ─── Encoding

struct Writer(Vec<u8>);

impl Writer {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    #[cfg(windows)]
    fn path(&mut self, p: &std::path::Path) {
        let wide: Vec<u16> = p.as_os_str().encode_wide().collect();
        self.u32(wide.len() as u32);
        for u in wide {
            self.0.extend_from_slice(&u.to_le_bytes());
        }
    }
    #[cfg(unix)]
    fn path(&mut self, p: &std::path::Path) {
        let bytes = p.as_os_str().as_bytes();
        self.u32(bytes.len() as u32);
        self.0.extend_from_slice(bytes);
    }
    fn cursor(&mut self, c: Cursor) {
        self.u64(c.journal);
        self.i64(c.usn);
    }
    /// Short UTF-8 string (up to 64 KB), used for names. MFT names are already UTF-8 by now.
    fn str(&mut self, s: &str) {
        let bytes = &s.as_bytes()[..s.len().min(usize::from(u16::MAX))];
        self.0
            .extend_from_slice(&(bytes.len() as u16).to_le_bytes());
        self.0.extend_from_slice(bytes);
    }
    /// A Hello of either side: tag, version and, from version 2 on, the capabilities (version 1
    /// is the same bytes as before there were any).
    fn hello(&mut self, version: u32, caps: u64) {
        self.u8(0);
        self.u32(version);
        if version >= 2 {
            self.u64(caps);
        }
    }
    fn listed(&mut self, l: &Listed) {
        self.u32(l.parent);
        self.u32(l.attributes);
        self.u64(l.size);
        self.u32(l.mtime);
        self.u8(u8::from(l.link));
        self.str(&l.name);
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*head)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|b| b[0])
    }
    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }
    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_le_bytes)
    }
    fn i64(&mut self) -> Option<i64> {
        self.take().map(i64::from_le_bytes)
    }
    #[cfg(windows)]
    fn path(&mut self) -> Option<PathBuf> {
        let len = self.u32()? as usize;
        let bytes = self.0.get(..len.checked_mul(2)?)?;
        self.0 = &self.0[len * 2..];
        let wide: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect();
        Some(PathBuf::from(OsString::from_wide(&wide)))
    }
    #[cfg(unix)]
    fn path(&mut self) -> Option<PathBuf> {
        let len = self.u32()? as usize;
        let bytes = self.0.get(..len)?;
        self.0 = &self.0[len..];
        Some(PathBuf::from(OsString::from_vec(bytes.to_vec())))
    }
    fn cursor(&mut self) -> Option<Cursor> {
        Some(Cursor {
            journal: self.u64()?,
            usn: self.i64()?,
        })
    }
    fn str(&mut self) -> Option<String> {
        let len = usize::from(u16::from_le_bytes(self.take()?));
        let bytes = self.0.get(..len)?;
        self.0 = &self.0[len..];
        String::from_utf8(bytes.to_vec()).ok()
    }
    /// A Hello's version and capabilities (after its tag); none sent counts as none.
    fn hello(&mut self) -> Option<(u32, u64)> {
        let version = self.u32()?;
        let caps = if self.0.is_empty() { 0 } else { self.u64()? };
        Some((version, caps))
    }
    fn listed(&mut self) -> Option<Listed> {
        Some(Listed {
            parent: self.u32()?,
            attributes: self.u32()?,
            size: self.u64()?,
            mtime: self.u32()?,
            link: self.u8()? != 0,
            name: self.str()?,
        })
    }
    fn end(&self) -> Option<()> {
        self.0.is_empty().then_some(())
    }
}

impl Request {
    /// Serializes to a frame body (without the length prefix).
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer(Vec::new());
        match self {
            Self::Hello { version, caps } => w.hello(*version, *caps),
            Self::Cursor { root } => {
                w.u8(1);
                w.path(root);
            }
            Self::Follow { root, from } => {
                w.u8(2);
                w.path(root);
                w.cursor(*from);
            }
            Self::List { root, background } => {
                w.u8(3);
                w.path(root);
                if *background {
                    w.u8(1);
                }
            }
        }
        w.0
    }

    /// Parses a frame body; `None` for unknown tags, truncation or trailing bytes.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader(bytes);
        let req = match r.u8()? {
            0 => {
                let (version, caps) = r.hello()?;
                Self::Hello { version, caps }
            }
            1 => Self::Cursor { root: r.path()? },
            2 => Self::Follow {
                root: r.path()?,
                from: r.cursor()?,
            },
            3 => {
                let root = r.path()?;
                let background = !r.0.is_empty() && r.u8()? != 0;
                Self::List { root, background }
            }
            _ => return None,
        };
        r.end()?;
        Some(req)
    }
}

impl Reply {
    /// Serializes to a frame body (without the length prefix).
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer(Vec::new());
        match self {
            Self::Hello { version, caps } => w.hello(*version, *caps),
            Self::Cursor(cursor) => {
                w.u8(1);
                match cursor {
                    Some(c) => {
                        w.u8(1);
                        w.cursor(*c);
                    }
                    None => w.u8(0),
                }
            }
            Self::Changes { changes, cursor } => {
                w.u8(2);
                w.cursor(*cursor);
                w.u32(changes.len() as u32);
                // A byte of flags (moved in; renamed, its old path after the path), the path.
                // Version 1 has only the first flag: a renamed change is never sent to a client
                // that didn't say it takes them ([`answer`]).
                for c in changes {
                    let renamed = c.renamed_from.as_deref();
                    w.u8(u8::from(c.moved_in) | (u8::from(renamed.is_some()) << 1));
                    w.path(&c.path);
                    if let Some(from) = renamed {
                        w.path(from);
                    }
                }
            }
            Self::CaughtUp => w.u8(3),
            Self::Lost => w.u8(4),
            Self::Ping => w.u8(5),
            Self::Listing(items) => {
                w.u8(6);
                w.u32(items.len() as u32);
                for item in items {
                    w.listed(item);
                }
            }
            Self::ListDone => w.u8(7),
            Self::ListFailed(why) => {
                w.u8(8);
                w.str(why);
            }
        }
        w.0
    }

    /// Parses a frame body; `None` for unknown tags, truncation, bad counts or trailing bytes.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = Reader(bytes);
        let reply = match r.u8()? {
            0 => {
                let (version, caps) = r.hello()?;
                Self::Hello { version, caps }
            }
            1 => Self::Cursor(match r.u8()? {
                0 => None,
                1 => Some(r.cursor()?),
                _ => return None,
            }),
            2 => {
                let cursor = r.cursor()?;
                let n = r.u32()? as usize;
                // Each change is at least 5 bytes: check the count against the length first.
                if n > r.0.len() / 5 {
                    return None;
                }
                let mut changes = Vec::with_capacity(n);
                for _ in 0..n {
                    let flags = r.u8()?;
                    let path = r.path()?;
                    let renamed_from = if flags & 2 == 0 {
                        None
                    } else {
                        Some(r.path()?)
                    };
                    changes.push(Change {
                        path,
                        moved_in: flags & 1 != 0,
                        renamed_from,
                    });
                }
                Self::Changes { changes, cursor }
            }
            3 => Self::CaughtUp,
            4 => Self::Lost,
            5 => Self::Ping,
            6 => {
                let n = r.u32()? as usize;
                if n > r.0.len() / LISTED_MIN {
                    return None;
                }
                let mut items = Vec::with_capacity(n);
                for _ in 0..n {
                    items.push(r.listed()?);
                }
                Self::Listing(items)
            }
            7 => Self::ListDone,
            8 => Self::ListFailed(r.str()?),
            _ => return None,
        };
        r.end()?;
        Some(reply)
    }
}

/// Writes one message (length plus payload).
pub fn write_frame(w: &mut impl Write, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "frame too large",
        ));
    }
    let mut buf = Vec::with_capacity(4 + payload.len());
    buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    buf.extend_from_slice(payload);
    w.write_all(&buf)?;
    w.flush()
}

/// Reads one message. Returns `UnexpectedEof` when the other side closes.
pub fn read_frame(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_and_replies_round_trip() {
        let cursor = Cursor {
            journal: u64::MAX - 1,
            usn: 9_876_543_210,
        };
        // A lone surrogate is a valid Windows file name but not valid UTF-8; on Linux, a byte that
        // isn't UTF-8.
        #[cfg(windows)]
        let odd = PathBuf::from(OsString::from_wide(&[0x43, 0x3A, 0x5C, 0xD800, 0x42]));
        #[cfg(unix)]
        let odd = PathBuf::from(OsString::from_vec(b"/data/\xFFname".to_vec()));
        let requests = [
            hello(false, CAPS),
            hello(true, CAPS),
            Request::Cursor {
                root: PathBuf::from(r"C:\"),
            },
            Request::Follow {
                root: PathBuf::from(r"D:\"),
                from: cursor,
            },
            Request::List {
                root: PathBuf::from(r"C:\"),
                background: false,
            },
            Request::List {
                root: PathBuf::from(r"D:\"),
                background: true,
            },
        ];
        for req in requests {
            assert_eq!(Request::decode(&req.encode()), Some(req));
        }
        // Non-ASCII on purpose: paths go as the system has them, names as length-prefixed UTF-8.
        let replies = [
            Reply::Hello {
                version: 3,
                caps: CAP_RENAMES,
            },
            Reply::Hello {
                version: 1,
                caps: 0,
            },
            Reply::Cursor(None),
            Reply::Cursor(Some(cursor)),
            Reply::Changes {
                changes: vec![
                    Change::at(r"C:\Users\me\報告.docx", false),
                    Change::at(odd.clone(), true),
                    Change::renamed(r"C:\Users\me\舊", odd),
                ],
                cursor,
            },
            Reply::Changes {
                changes: vec![],
                cursor,
            },
            Reply::CaughtUp,
            Reply::Lost,
            Reply::Ping,
            Reply::Listing(vec![
                Listed {
                    parent: arke_core::journal::LISTED_ROOT,
                    name: "季報告.pdf".into(),
                    attributes: 0x20,
                    size: u64::MAX,
                    mtime: 1_700_000_000,
                    link: false,
                },
                Listed {
                    parent: 0,
                    name: String::new(),
                    attributes: 0x410,
                    size: 0,
                    mtime: 0,
                    link: true,
                },
            ]),
            Reply::Listing(vec![]),
            Reply::ListDone,
            Reply::ListFailed("not NTFS".into()),
        ];
        for reply in replies {
            assert_eq!(Reply::decode(&reply.encode()), Some(reply));
        }
    }

    #[test]
    fn rejects_garbage_and_lies_about_lengths() {
        assert_eq!(Request::decode(&[]), None);
        assert_eq!(Request::decode(&[9]), None);
        // Trailing bytes.
        let mut extra = hello(true, 0).encode();
        extra.push(0);
        assert_eq!(Request::decode(&extra), None);
        // Path length longer than the data.
        assert_eq!(Request::decode(&[1, 0xFF, 0xFF, 0, 0, 0x41, 0]), None);
        // Claims billions of changes.
        let mut lie = vec![2];
        lie.extend_from_slice(&[0; 16]);
        lie.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Reply::decode(&lie), None);
        // Claims a huge listing.
        let mut lie = vec![6];
        lie.extend_from_slice(&1000u32.to_le_bytes());
        lie.extend_from_slice(&[0; 100]);
        assert_eq!(Reply::decode(&lie), None);
    }

    /// The Hello of version 1 as it went on the wire (tag, version).
    const V1_HELLO: [u8; 5] = [0, 1, 0, 0, 0];

    /// What a service of version 1 does with a first message: answers only a Hello it can read
    /// (exactly a tag and a version) with its own version, and goes on only when that matched.
    fn v1_service(bytes: &[u8]) -> Option<(Vec<u8>, bool)> {
        (bytes.len() == 5 && bytes[0] == 0).then(|| (V1_HELLO.to_vec(), bytes == V1_HELLO))
    }

    /// A client and a service of this version use renames; one that can't send them says so.
    #[test]
    fn peers_of_this_version_agree_on_what_both_can_do() {
        let sent = hello(false, CAPS);
        let (reply, theirs) = answer(&Request::decode(&sent.encode()).unwrap(), CAPS);
        let reply = Reply::decode(&reply.encode()).unwrap();
        let mine = agreed(&sent, &reply).unwrap();
        assert_eq!(theirs, Some(mine));
        assert_eq!(mine.version, VERSION);
        assert!(mine.renames());
        // The Linux service pairs no renames.
        let (reply, theirs) = answer(&sent, 0);
        assert!(!theirs.unwrap().renames());
        assert!(!agreed(&sent, &reply).unwrap().renames());
    }

    /// An Arke of version 1 talking to this service: the reply is the bytes it expects, and the
    /// service goes on in version 1 with nothing more.
    #[test]
    fn an_older_arke_gets_the_answer_it_knows() {
        let old = Request::decode(&V1_HELLO).unwrap();
        let (reply, theirs) = answer(&old, CAPS);
        assert_eq!(reply.encode(), V1_HELLO, "what version 1 reads as a match");
        assert_eq!(theirs, Some(Agreed::LEGACY));
    }

    /// This Arke talking to a service of version 1: it hangs up on the newer Hello without an
    /// answer, and the Hello of version 1 it falls back on is the one it knows.
    #[test]
    fn an_older_service_is_talked_to_in_its_version() {
        assert_eq!(
            v1_service(&hello(false, CAPS).encode()),
            None,
            "it can't read it"
        );
        let legacy = hello(true, CAPS);
        let (reply, goes_on) = v1_service(&legacy.encode()).unwrap();
        assert!(goes_on);
        let reply = Reply::decode(&reply).unwrap();
        assert_eq!(agreed(&legacy, &reply), Some(Agreed::LEGACY));
    }

    /// A later Arke (a newer version, capabilities this one doesn't know) gets this version and
    /// only what this one can do; an answer newer than asked, or older than any, is refused.
    #[test]
    fn a_newer_peer_is_talked_to_in_this_version() {
        let later = Request::Hello {
            version: VERSION + 1,
            caps: u64::MAX,
        };
        let (reply, theirs) = answer(&later, CAPS);
        assert_eq!(
            theirs,
            Some(Agreed {
                version: VERSION,
                caps: CAPS
            })
        );
        assert_eq!(agreed(&later, &reply), theirs);
        let sent = hello(false, CAPS);
        let newer = Reply::Hello {
            version: VERSION + 1,
            caps: 0,
        };
        assert_eq!(agreed(&sent, &newer), None);
        let (_, none) = answer(
            &Request::Hello {
                version: 0,
                caps: 0,
            },
            CAPS,
        );
        assert_eq!(none, None);
        let (_, none) = answer(
            &Request::Cursor {
                root: PathBuf::from(r"C:\"),
            },
            CAPS,
        );
        assert_eq!(none, None, "a first message that isn't a Hello");
    }

    #[test]
    fn frames_round_trip_and_refuse_huge_lengths() {
        let mut buf = Vec::new();
        write_frame(&mut buf, b"hello").unwrap();
        write_frame(&mut buf, b"").unwrap();
        let mut r = buf.as_slice();
        assert_eq!(read_frame(&mut r).unwrap(), b"hello");
        assert_eq!(read_frame(&mut r).unwrap(), b"");
        assert_eq!(
            read_frame(&mut r).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        let huge = (MAX_FRAME as u32 + 1).to_le_bytes();
        assert_eq!(
            read_frame(&mut huge.as_slice()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
