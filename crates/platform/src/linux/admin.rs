// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Continue as administrator" on Linux (#586): the helper that runs an operation as root, and
//! what Arke and it say to each other. The app starts it through `pkexec` (polkit asks for the
//! password, `crates/app/src/platform/linux/admin.rs`); it is Arke's own program started with
//! [`HELPER_ARG`], which runs nothing else as root.
//!
//! # Protocol
//!
//! One JSON object per line over the helper's stdin and stdout ([`ToHelper`], [`FromHelper`]).
//! The helper says `ready` once it runs (polkit said yes); Arke sends one `run` with the
//! operation, settled with the user before (names taken, permanent delete confirmed); the helper
//! sends `progress` while it works and `done` with how it ended, and exits. A `cancel`, or its
//! stdin closing (Arke gone), stops the operation before its next item. Paths go as the hex of
//! their bytes, so names that aren't UTF-8 arrive as they are.
//!
//! # As root, every request is hostile
//!
//! - Only the operations the app makes: copy, move, delete for good, rename, new folder or file.
//!   Never to the trash (root's trash isn't the user's), never undo, nothing else.
//! - Paths are absolute and normalized (no `.`, `..`, `//`, NUL), names valid, sizes bounded
//!   ([`MAX_REQUEST`], [`MAX_ITEMS`]); a settled copy or move only places items from its sources
//!   into its destination ([`settle`]).
//! - Every folder an item is looked up through, links resolved, may only be changed by root or
//!   the user who asked ([`place_failures`]): by its mode (a group only theirs) and its access
//!   control list. Nobody else can swap a folder on the way for a link while the operation runs,
//!   so the engine's lookups by path, after the check, go where the check went. Inside the
//!   items, the engine reads and deletes through open folders and follows no link
//!   (`file_ops.rs`).
//! - Never through `/proc`, `/sys` or `/dev`, a kernel file system, FUSE or a share
//!   ([`Trust::special`]): their magic links lead elsewhere than they look, and FUSE's or a
//!   server's answers to the check needn't be the ones the operation gets.
//! - A copy or move takes only items of root's or the requester's ([`foreign_sources`]):
//!   another user's file moved into `/etc` would stay theirs to change.
//! - Nothing comes from the environment: `pkexec` clears it, and the helper reads only
//!   `PKEXEC_UID` (who asked), refusing to run without it or as anyone but root.
//! - Items it makes belong to root. New folders and files get the usual permissions (umask
//!   022). A copy keeps its source's permissions but never write for the group or others
//!   ([`file_ops::Rules::ROOT`]), since `fchmod` ignores the umask: a world-writable file copied
//!   into `/etc` must not become a root file anyone may change. A move on one file system keeps
//!   its owner and permissions, as with `sudo mv`.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use arke_core::failure::FailReason;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::file_ops::{self, Bin, Rules, Words};
use super::mounts::{self, Mount};
use crate::error::PlatformError;
use crate::types::{
    FileOp, Holder, ItemFailure, Landing, OpOutcome, OpProgress, Placed, Seen, SettledOp,
};

/// The refusal, when `folder`'s permissions keep the user from making anything in it; `None` when
/// they don't, and when it can't be told. Writes nothing.
pub fn refuses_new(folder: &Path) -> Option<io::Error> {
    let name = std::ffi::CString::new(folder.as_os_str().as_bytes()).ok()?;
    // SAFETY: `name` is NUL-terminated and lives for the call; `access` only reads.
    if unsafe { libc::access(name.as_ptr(), libc::W_OK | libc::X_OK) } == 0 {
        return None;
    }
    Some(io::Error::last_os_error()).filter(|e| e.kind() == io::ErrorKind::PermissionDenied)
}

/// The argument that starts Arke's program as the helper (and as nothing else, under `pkexec`).
pub const HELPER_ARG: &str = "--admin-helper";
/// The polkit action the packages install for the helper ([`policy`]).
pub const ACTION_ID: &str = "io.github.koimsurai.Arke.file-operations";
/// Where the packages put the program, which the polkit action names.
pub const PACKAGED_PROGRAM: &str = "/usr/bin/arke";

/// The longest request line the helper reads: room for a copy of a large selection.
pub const MAX_REQUEST: usize = 64 * 1024 * 1024;
/// The most paths in one request.
pub const MAX_ITEMS: usize = 1_000_000;
/// The longest line after the request (`cancel`).
const MAX_COMMAND: usize = 4096;
/// The longest line Arke reads from the helper: a `done` listing many failures.
pub const MAX_REPORT: usize = 256 * 1024 * 1024;
/// The longest path the kernel takes, and the longest name.
const PATH_MAX: usize = 4096;
const NAME_MAX: usize = 255;
/// How often the helper sends progress while it works.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);
/// The helper's exit codes; never 126 or 127, which are `pkexec`'s own.
const EXIT_REFUSED: u8 = 2;
const EXIT_BROKEN: u8 = 3;

// ───────────────────────── Protocol ─────────────────────────

/// What Arke sends the helper.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToHelper {
    /// The operation to run; only the first line may be one.
    Run(Box<Request>),
    /// Stop before the next item.
    Cancel,
}

/// What the helper sends Arke.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FromHelper {
    /// It runs as root: polkit said yes.
    Ready,
    /// How far it is.
    Progress(Progress),
    /// How it ended; the helper exits after it.
    Done(Outcome),
}

/// A settled operation ([`SettledOp`]) as it goes to the helper.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    op: WireOp,
    items: Vec<WirePlaced>,
    replaced: Vec<WireSeen>,
    emptied: Vec<WirePath>,
    /// The app's words for a folder copied into itself ([`Words::into_itself`]).
    into_itself: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum WireOp {
    Copy {
        sources: Vec<WirePath>,
        dest: WirePath,
    },
    Move {
        sources: Vec<WirePath>,
        dest: WirePath,
    },
    /// For good: there is no trash for root to put the user's items in.
    Delete {
        paths: Vec<WirePath>,
    },
    Rename {
        path: WirePath,
        new_name: String,
    },
    RenameMany {
        items: Vec<(WirePath, String)>,
    },
    NewFolder {
        parent: WirePath,
        name: String,
    },
    NewFile {
        parent: WirePath,
        name: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WirePlaced {
    source: WirePath,
    folder: WirePath,
    landing: WireLanding,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireLanding {
    Free,
    Renamed(String),
    Replaces,
    Duplicate,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireSeen {
    path: WirePath,
    size: u64,
    /// Seconds and nanoseconds since 1970; `None` when unknown (then it isn't replaced).
    modified: Option<(u64, u32)>,
}

/// A path as the hex of its bytes: a Linux name need not be UTF-8.
#[derive(Clone, Debug, PartialEq, Eq)]
struct WirePath(PathBuf);

impl Serialize for WirePath {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&arke_core::format::hex(self.0.as_os_str().as_bytes()))
    }
}

impl<'de> Deserialize<'de> for WirePath {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        let bytes = arke_core::format::from_hex(&text)
            .ok_or_else(|| serde::de::Error::custom("a path that isn't hex"))?;
        Ok(Self(PathBuf::from(OsString::from_vec(bytes))))
    }
}

fn wire(path: &Path) -> WirePath {
    WirePath(path.to_path_buf())
}

fn wire_all(paths: &[PathBuf]) -> Vec<WirePath> {
    paths.iter().map(|p| wire(p)).collect()
}

/// Progress, as the helper's [`OpProgress`] has it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    done: u64,
    work_done: u64,
    work_total: u64,
    in_bytes: bool,
    bytes: u64,
    bytes_total: u64,
}

impl Progress {
    /// What `progress` says now.
    pub fn of(progress: &OpProgress) -> Self {
        let work = progress.work();
        Self {
            done: progress.done.load(Ordering::Relaxed),
            work_done: work.done,
            work_total: work.total,
            in_bytes: work.in_bytes,
            bytes: progress.bytes.load(Ordering::Relaxed),
            bytes_total: progress.bytes_total.load(Ordering::Relaxed),
        }
    }

    /// Puts it in `progress`, which Arke draws.
    pub fn store(&self, progress: &OpProgress) {
        progress.done.store(self.done, Ordering::Relaxed);
        progress.set_work(crate::types::Work {
            done: self.work_done,
            total: self.work_total,
            in_bytes: self.in_bytes,
        });
        progress.bytes.store(self.bytes, Ordering::Relaxed);
        progress
            .bytes_total
            .store(self.bytes_total, Ordering::Relaxed);
    }
}

/// How the operation ended, as the engine says it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// It ran to the end.
    Done,
    /// Cancelled before anything failed.
    Cancelled,
    /// These items failed; the rest is done.
    Items {
        /// The items, in order.
        failed: Vec<WireFailure>,
    },
    /// Cancelled after items failed, or in the middle of deleting one.
    Stopped {
        /// The item being deleted when it stopped, if part of it was already gone.
        partial: Option<String>,
        /// The items that failed before, in order.
        failed: Vec<WireFailure>,
    },
    /// The helper ran nothing: the request was not one it takes, or the engine failed in a way
    /// it doesn't report item by item. For the log.
    Refused {
        /// Why, in plain English.
        why: String,
    },
}

/// One [`ItemFailure`] on the wire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireFailure {
    path: WirePath,
    reason: String,
    detail: String,
    holders: Vec<(String, u32)>,
}

impl WireFailure {
    fn of(failure: &ItemFailure) -> Self {
        Self {
            path: wire(&failure.path),
            reason: reason_name(failure.reason).to_owned(),
            detail: failure.detail.clone(),
            holders: failure
                .holders
                .iter()
                .map(|h| (h.app.clone(), h.pid))
                .collect(),
        }
    }

    fn into_failure(self) -> ItemFailure {
        let mut failure = ItemFailure::new(self.path.0, reason_of(&self.reason), self.detail);
        failure.holders = self
            .holders
            .into_iter()
            .map(|(app, pid)| Holder { app, pid })
            .collect();
        failure
    }
}

impl Outcome {
    /// What the engine returned.
    pub fn of(result: &Result<OpOutcome, PlatformError>) -> Self {
        let all = |failed: &[ItemFailure]| failed.iter().map(WireFailure::of).collect();
        match result {
            Ok(OpOutcome::Done) => Self::Done,
            Ok(OpOutcome::Cancelled) => Self::Cancelled,
            Err(PlatformError::Items { failed }) => Self::Items {
                failed: all(failed),
            },
            Err(PlatformError::Stopped { partial, failed }) => Self::Stopped {
                partial: partial.clone(),
                failed: all(failed),
            },
            Err(other) => Self::Refused {
                why: other.to_string(),
            },
        }
    }

    /// As the engine's result again, for the app.
    pub fn into_result(self) -> Result<OpOutcome, PlatformError> {
        let all = |failed: Vec<WireFailure>| failed.into_iter().map(WireFailure::into_failure);
        match self {
            Self::Done => Ok(OpOutcome::Done),
            Self::Cancelled => Ok(OpOutcome::Cancelled),
            Self::Items { failed } => Err(PlatformError::Items {
                failed: all(failed).collect(),
            }),
            Self::Stopped { partial, failed } => Err(PlatformError::Stopped {
                partial,
                failed: all(failed).collect(),
            }),
            Self::Refused { why } => Err(PlatformError::Host(why)),
        }
    }
}

/// Every [`FailReason`], for [`reason_of`]; in step with [`reason_name`]'s match.
const REASONS: [FailReason; 18] = [
    FailReason::InUse,
    FailReason::AccessDenied,
    FailReason::ReadOnly,
    FailReason::PathTooLong,
    FailReason::NameTooLong,
    FailReason::NoRecycleBin,
    FailReason::TooBigForBin,
    FailReason::BadName,
    FailReason::BadNameInside,
    FailReason::DiskFull,
    FailReason::TooBigForDrive,
    FailReason::Offline,
    FailReason::Gone,
    FailReason::DriveGone,
    FailReason::NameTaken,
    FailReason::PropertiesLost,
    FailReason::StillBusy,
    FailReason::Other,
];

const fn reason_name(reason: FailReason) -> &'static str {
    match reason {
        FailReason::InUse => "in_use",
        FailReason::AccessDenied => "access_denied",
        FailReason::ReadOnly => "read_only",
        FailReason::PathTooLong => "path_too_long",
        FailReason::NameTooLong => "name_too_long",
        FailReason::NoRecycleBin => "no_recycle_bin",
        FailReason::TooBigForBin => "too_big_for_bin",
        FailReason::BadName => "bad_name",
        FailReason::BadNameInside => "bad_name_inside",
        FailReason::DiskFull => "disk_full",
        FailReason::TooBigForDrive => "too_big_for_drive",
        FailReason::Offline => "offline",
        FailReason::Gone => "gone",
        FailReason::DriveGone => "drive_gone",
        FailReason::NameTaken => "name_taken",
        FailReason::PropertiesLost => "properties_lost",
        FailReason::StillBusy => "still_busy",
        FailReason::Other => "other",
    }
}

/// The reason [`reason_name`] named; anything else is [`FailReason::Other`].
fn reason_of(name: &str) -> FailReason {
    REASONS
        .into_iter()
        .find(|r| reason_name(*r) == name)
        .unwrap_or(FailReason::Other)
}

/// The request for `op`, with the app's words for failures. `None` for what the helper doesn't
/// take: a delete to the trash (root's trash isn't the user's; the app asks about deleting for
/// good instead).
pub fn request(op: &SettledOp, into_itself: &str) -> Option<Request> {
    let wire_op = match &op.op {
        FileOp::Copy { sources, dest } => WireOp::Copy {
            sources: wire_all(sources),
            dest: wire(dest),
        },
        FileOp::Move { sources, dest } => WireOp::Move {
            sources: wire_all(sources),
            dest: wire(dest),
        },
        FileOp::Delete {
            recycle: true,
            paths: _,
        } => return None,
        FileOp::Delete {
            paths,
            recycle: false,
        } => WireOp::Delete {
            paths: wire_all(paths),
        },
        FileOp::Rename { path, new_name } => WireOp::Rename {
            path: wire(path),
            new_name: new_name.clone(),
        },
        FileOp::RenameMany { items } => WireOp::RenameMany {
            items: items.iter().map(|(p, n)| (wire(p), n.clone())).collect(),
        },
        FileOp::NewFolder { parent, name } => WireOp::NewFolder {
            parent: wire(parent),
            name: name.clone(),
        },
        FileOp::NewFile { parent, name } => WireOp::NewFile {
            parent: wire(parent),
            name: name.clone(),
        },
    };
    let since_1970 = |t: SystemTime| {
        let d = t.duration_since(SystemTime::UNIX_EPOCH).ok()?;
        Some((d.as_secs(), d.subsec_nanos()))
    };
    Some(Request {
        op: wire_op,
        items: op
            .items
            .iter()
            .map(|item| WirePlaced {
                source: wire(&item.source),
                folder: wire(&item.folder),
                landing: match &item.landing {
                    Landing::Free => WireLanding::Free,
                    Landing::Renamed(name) => WireLanding::Renamed(name.clone()),
                    Landing::Replaces => WireLanding::Replaces,
                    Landing::Duplicate => WireLanding::Duplicate,
                },
            })
            .collect(),
        replaced: op
            .replaced
            .iter()
            .map(|seen| WireSeen {
                path: wire(&seen.path),
                size: seen.size,
                modified: seen.modified.and_then(since_1970),
            })
            .collect(),
        emptied: wire_all(&op.emptied),
        into_itself: into_itself.to_owned(),
    })
}

/// `message` as one line.
pub fn encode<T: Serialize>(message: &T) -> io::Result<String> {
    serde_json::to_string(message).map_err(io::Error::other)
}

/// A line as a message; `None` when it isn't one.
pub fn decode<T: for<'de> Deserialize<'de>>(line: &str) -> Option<T> {
    serde_json::from_str(line.trim()).ok()
}

/// The next line of `input`, without its newline: `None` at the end, an error past `max` bytes or
/// for text that isn't UTF-8.
pub fn read_line(input: &mut impl BufRead, max: usize) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    let limit = u64::try_from(max).unwrap_or(u64::MAX).saturating_add(1);
    if input.by_ref().take(limit).read_until(b'\n', &mut line)? == 0 {
        return Ok(None);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    } else if line.len() > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "a line longer than allowed",
        ));
    }
    String::from_utf8(line)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn send(output: &mut impl Write, message: &FromHelper) -> io::Result<()> {
    let line = encode(message)?;
    writeln!(output, "{line}")?;
    output.flush()
}

// ───────────────────────── Checking a request ─────────────────────────

/// `path` if it is absolute and normalized: no `.` or `..`, no empty name (`//`, a trailing `/`),
/// no NUL, within the kernel's lengths. `named`: it must have a name (not `/`).
fn checked_path(path: &WirePath, named: bool) -> Result<PathBuf, String> {
    let bytes = path.0.as_os_str().as_bytes();
    let bad = |why: &str| Err(format!("{why}: {}", path.0.display()));
    if bytes.first() != Some(&b'/') {
        return bad("not absolute");
    }
    if bytes.len() > PATH_MAX || bytes.contains(&0) {
        return bad("too long, or holds a NUL");
    }
    if bytes == b"/" {
        return if named {
            bad("the root")
        } else {
            Ok(path.0.clone())
        };
    }
    for name in bytes[1..].split(|&b| b == b'/') {
        if name.is_empty() || name == b"." || name == b".." || name.len() > NAME_MAX {
            return bad("not normalized");
        }
    }
    Ok(path.0.clone())
}

/// `name` if it can name an item in a folder.
fn checked_name(name: &str) -> Result<String, String> {
    if matches!(name, "" | "." | "..") || name.contains(['/', '\0']) || name.len() > NAME_MAX {
        return Err(format!("not a name: {name:?}"));
    }
    Ok(name.to_owned())
}

fn checked_paths(paths: &[WirePath]) -> Result<Vec<PathBuf>, String> {
    if paths.is_empty() || paths.len() > MAX_ITEMS {
        return Err(format!("{} items", paths.len()));
    }
    paths.iter().map(|p| checked_path(p, true)).collect()
}

/// The operation a request asks for, checked: only what the app makes, with absolute,
/// normalized paths and valid names; a copy or move places only items of its sources, or inside
/// them, into its destination or a folder in it. With the app's words for failures.
pub fn settle(request: Request) -> Result<(SettledOp, Words), String> {
    let Request {
        op,
        items,
        replaced,
        emptied,
        into_itself,
    } = request;
    if into_itself.len() > 1024 {
        return Err("words too long".into());
    }
    let op = match op {
        WireOp::Copy { sources, dest } => FileOp::Copy {
            sources: checked_paths(&sources)?,
            dest: checked_path(&dest, false)?,
        },
        WireOp::Move { sources, dest } => FileOp::Move {
            sources: checked_paths(&sources)?,
            dest: checked_path(&dest, false)?,
        },
        WireOp::Delete { paths } => FileOp::Delete {
            paths: checked_paths(&paths)?,
            recycle: false,
        },
        WireOp::Rename { path, new_name } => FileOp::Rename {
            path: checked_path(&path, true)?,
            new_name: checked_name(&new_name)?,
        },
        WireOp::RenameMany { items } => {
            if items.is_empty() || items.len() > MAX_ITEMS {
                return Err(format!("{} items", items.len()));
            }
            FileOp::RenameMany {
                items: items
                    .iter()
                    .map(|(path, name)| Ok((checked_path(path, true)?, checked_name(name)?)))
                    .collect::<Result<_, String>>()?,
            }
        }
        WireOp::NewFolder { parent, name } => FileOp::NewFolder {
            parent: checked_path(&parent, false)?,
            name: checked_name(&name)?,
        },
        WireOp::NewFile { parent, name } => FileOp::NewFile {
            parent: checked_path(&parent, false)?,
            name: checked_name(&name)?,
        },
    };
    let mut settled = SettledOp::plain(op);
    if matches!(settled.op, FileOp::Copy { .. } | FileOp::Move { .. }) {
        place(&mut settled, items, replaced, emptied)?;
    } else if !items.is_empty() || !replaced.is_empty() || !emptied.is_empty() {
        return Err("placements for an operation that has none".into());
    }
    Ok((settled, Words { into_itself }))
}

/// Gives the copy or move `settled` the placements of its request, checked: items only of its
/// sources, or inside them, into its destination or a folder in it; replaced files only there;
/// folders emptied only by a move, of its sources.
fn place(
    settled: &mut SettledOp,
    items: Vec<WirePlaced>,
    replaced: Vec<WireSeen>,
    emptied: Vec<WirePath>,
) -> Result<(), String> {
    let (FileOp::Copy { sources, dest } | FileOp::Move { sources, dest }) = &settled.op else {
        return Err("placements for an operation that has none".into());
    };
    let is_move = matches!(settled.op, FileOp::Move { .. });
    if items.len() > MAX_ITEMS || replaced.len() > MAX_ITEMS || emptied.len() > MAX_ITEMS {
        return Err("too many items".into());
    }
    // One look per folder above a path, not one per source: a request may hold many of each.
    let source_set: HashSet<&Path> = sources.iter().map(PathBuf::as_path).collect();
    let of_sources = |path: &Path| path.ancestors().any(|a| source_set.contains(a));
    let in_dest = |path: &Path| path.starts_with(dest);
    let mut placed = Vec::with_capacity(items.len());
    for item in items {
        let source = checked_path(&item.source, true)?;
        let folder = checked_path(&item.folder, false)?;
        if !of_sources(&source) || !in_dest(&folder) {
            return Err(format!(
                "{} into {}: not of the operation",
                source.display(),
                folder.display()
            ));
        }
        let landing = match item.landing {
            WireLanding::Free => Landing::Free,
            WireLanding::Renamed(name) => Landing::Renamed(checked_name(&name)?),
            WireLanding::Replaces => Landing::Replaces,
            WireLanding::Duplicate if !is_move => Landing::Duplicate,
            WireLanding::Duplicate => return Err("a move kept beside itself".into()),
        };
        placed.push(Placed {
            source,
            folder,
            landing,
        });
    }
    let mut seen = Vec::with_capacity(replaced.len());
    for item in replaced {
        let path = checked_path(&item.path, true)?;
        if !in_dest(&path) {
            return Err(format!("{}: not in the destination", path.display()));
        }
        let modified = item.modified.and_then(|(secs, nanos)| {
            SystemTime::UNIX_EPOCH.checked_add(Duration::new(secs, nanos.min(999_999_999)))
        });
        seen.push(Seen {
            path,
            size: item.size,
            modified,
        });
    }
    let mut folders = Vec::with_capacity(emptied.len());
    for folder in emptied {
        let folder = checked_path(&folder, true)?;
        if !is_move || !of_sources(&folder) {
            return Err(format!("{}: not a source's folder", folder.display()));
        }
        folders.push(folder);
    }
    settled.items = placed;
    settled.replaced = seen;
    settled.emptied = folders;
    Ok(())
}

/// What a lookup of `path` goes through must be safe ([`trusted_folder`]): with `whole`, `path`
/// itself (a folder written in), else the folder it is in.
fn lookups(op: &SettledOp) -> Vec<(&Path, bool)> {
    let mut paths: Vec<(&Path, bool)> = Vec::new();
    match &op.op {
        FileOp::Copy { sources, dest } | FileOp::Move { sources, dest } => {
            paths.extend(sources.iter().map(|s| (s.as_path(), false)));
            paths.push((dest, true));
        }
        FileOp::Delete { paths: items, .. } => {
            paths.extend(items.iter().map(|p| (p.as_path(), false)));
        }
        FileOp::Rename { path, .. } => paths.push((path, false)),
        FileOp::RenameMany { items } => {
            paths.extend(items.iter().map(|(p, _)| (p.as_path(), false)));
        }
        FileOp::NewFolder { parent, .. } | FileOp::NewFile { parent, .. } => {
            paths.push((parent, true));
        }
    }
    for item in &op.items {
        paths.push((&item.source, false));
        paths.push((&item.folder, true));
    }
    paths.extend(op.replaced.iter().map(|seen| (seen.path.as_path(), false)));
    paths.extend(op.emptied.iter().map(|f| (f.as_path(), false)));
    paths
}

/// The items of `op` that the helper won't touch because something on their way, a folder or a
/// link, can be changed by someone other than root and `requester` (who could swap it for a link
/// to anywhere while the operation runs), or isn't there; or, copied or moved, because they
/// belong to someone else ([`foreign_sources`]). Empty when all of them are safe.
/// `None` when `cancel` was set meanwhile (a long selection takes a while to look at).
pub fn place_failures(
    op: &SettledOp,
    requester: u32,
    cancel: &AtomicBool,
) -> Option<Vec<ItemFailure>> {
    let trust = Trust::of(requester);
    let mut failures = Failures::default();
    unsafe_lookups(op, &trust, cancel, &mut failures)?;
    for path in foreign_sources(op, &trust, cancel)? {
        failures.add(path, &io::Error::from_raw_os_error(libc::EPERM));
    }
    Some(failures.list)
}

/// The items refused so far, each once.
#[derive(Default)]
struct Failures {
    list: Vec<ItemFailure>,
    paths: HashSet<PathBuf>,
}

impl Failures {
    fn add(&mut self, path: &Path, error: &io::Error) {
        if self.paths.insert(path.to_path_buf()) {
            self.list.push(file_ops::failure(path.to_path_buf(), error));
        }
    }
}

/// The items of a copy or move that belong to someone other than root and the requester. Moved
/// as root, another user's file would land where root trusts it and stay theirs (a 0666 file of
/// bob's moved from `/tmp` into `/etc`, still bob's to change); copied, it would be read with
/// root's rights. The requester's own items go as they are: a move keeps them theirs, as
/// `sudo mv` does.
fn foreign_sources<'a>(
    op: &'a SettledOp,
    trust: &Trust,
    cancel: &AtomicBool,
) -> Option<Vec<&'a Path>> {
    let (FileOp::Copy { sources, .. } | FileOp::Move { sources, .. }) = &op.op else {
        return Some(Vec::new());
    };
    let mut seen = HashSet::new();
    let mut foreign = Vec::new();
    for path in sources
        .iter()
        .chain(op.items.iter().map(|item| &item.source))
    {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if seen.insert(path.as_path())
            && std::fs::symlink_metadata(path).is_ok_and(|meta| !trust.owns(&meta))
        {
            foreign.push(path.as_path());
        }
    }
    Some(foreign)
}

/// Adds to `failures` the paths of `op` found through a folder that isn't safe
/// ([`trusted_folder`]), each folder looked at once. `None` when cancelled.
fn unsafe_lookups(
    op: &SettledOp,
    trust: &Trust,
    cancel: &AtomicBool,
    failures: &mut Failures,
) -> Option<()> {
    let mut known: HashMap<PathBuf, Result<(), io::Error>> = HashMap::new();
    for (path, whole) in lookups(op) {
        let folder = if whole {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        if !known.contains_key(folder) && cancel.load(Ordering::Relaxed) {
            return None;
        }
        // The item itself, where the check of its folder doesn't go.
        if trust.special(path) {
            failures.add(path, &io::Error::from_raw_os_error(libc::EPERM));
            continue;
        }
        let verdict = known
            .entry(folder.to_path_buf())
            .or_insert_with(|| trusted_folder(folder, trust));
        if let Err(error) = verdict {
            let error = error.raw_os_error().map_or_else(
                || io::Error::new(error.kind(), error.to_string()),
                io::Error::from_raw_os_error,
            );
            failures.add(path, &error);
        }
    }
    Some(())
}

/// Whether the program at `program` may be run as root for user `uid`: it is a file of root's or
/// theirs that nobody else may write to (its mode or its ACL), in folders only root or they can
/// change ([`trusted_folder`]). Otherwise whoever can change it would run as root the next time
/// the user says yes. Looks up the user database and the mounts.
pub fn trusted_program(program: &Path, uid: u32) -> bool {
    let trust = Trust::of(uid);
    let Ok(meta) = std::fs::symlink_metadata(program) else {
        return false;
    };
    let writable = meta.mode() & 0o002 != 0
        || (meta.mode() & 0o020 != 0 && !trust.trusted_group(meta.gid()))
        || trust.acl_shared(program);
    let folder_ok = program
        .parent()
        .is_some_and(|folder| trusted_folder(folder, &trust).is_ok());
    meta.is_file() && trust.owns(&meta) && !writable && folder_ok && !trust.special(program)
}

/// Where the kernel shows itself as files ([`Trust::special`]).
const KERNEL_PLACES: [&str; 3] = ["/proc", "/sys", "/dev"];
/// The kernel's own file systems, wherever they are mounted ([`Trust::special`]).
const KERNEL_FILE_SYSTEMS: [&str; 18] = [
    "proc",
    "sysfs",
    "devtmpfs",
    "devpts",
    "securityfs",
    "cgroup",
    "cgroup2",
    "pstore",
    "efivarfs",
    "bpf",
    "mqueue",
    "debugfs",
    "tracefs",
    "fusectl",
    "configfs",
    "binfmt_misc",
    "nsfs",
    "rpc_pipefs",
];

/// Who may change what the helper goes through: root, the user who asked, and the groups only
/// they are in.
struct Trust {
    /// The user who asked.
    uid: u32,
    /// Their own group, where the system gives each user one of their own that nobody else is
    /// in (folders are then often writable by the group: umask 002).
    private_gid: Option<u32>,
    /// The file systems mounted now, for [`Trust::special`].
    mounts: Vec<Mount>,
}

impl Trust {
    fn of(uid: u32) -> Self {
        Self::new(uid, private_group(uid))
    }

    fn new(uid: u32, private_gid: Option<u32>) -> Self {
        Self {
            uid,
            private_gid,
            mounts: mounts::mounts(),
        }
    }

    /// Whether `path` is somewhere the helper never goes, whoever owns it: the kernel's own
    /// places (`/proc`, `/sys`, `/dev`), whose magic links lead elsewhere than they look and
    /// whose files are no files; or a file system whose answers the check can't rely on: the
    /// kernel's ([`KERNEL_FILE_SYSTEMS`]), FUSE (a user's program says what is there, and may
    /// say otherwise the next time), or a share (the server decides who may write).
    fn special(&self, path: &Path) -> bool {
        KERNEL_PLACES.iter().any(|place| path.starts_with(place))
            || mounts::mount_of(&self.mounts, path).is_some_and(|m| {
                KERNEL_FILE_SYSTEMS.contains(&m.fs_type.as_str())
                    || m.fs_type == "fuse"
                    || m.fs_type.starts_with("fuse.")
                    || m.is_network()
            })
    }

    /// Whether `meta` belongs to root or the requester.
    fn owns(&self, meta: &std::fs::Metadata) -> bool {
        meta.uid() == 0 || meta.uid() == self.uid
    }

    /// Whether someone else may write to the folder `meta` at `path`: anyone, a group that isn't
    /// root's or the requester's own, or someone its access control list names
    /// ([`acl_lets_others_write`]).
    fn shared(&self, path: &Path, meta: &std::fs::Metadata) -> bool {
        let group_ok = self.trusted_group(meta.gid());
        meta.mode() & 0o002 != 0
            || (meta.mode() & 0o020 != 0 && !group_ok)
            || (meta.is_dir() && self.acl_shared(path))
    }

    /// Whether only root and the requester can change what is in the folder `meta` at `path`: it
    /// is theirs and nobody else may write to it, or it is sticky, so what is theirs in it stays.
    fn trusts(&self, path: &Path, meta: &std::fs::Metadata) -> bool {
        self.owns(meta) && (!self.shared(path, meta) || meta.mode() & libc::S_ISVTX != 0)
    }

    fn trusted_user(&self, uid: u32) -> bool {
        uid == 0 || uid == self.uid
    }

    fn trusted_group(&self, gid: u32) -> bool {
        gid == 0 || Some(gid) == self.private_gid
    }

    /// Whether the folder at `path` has an access control list that lets someone else write.
    /// One that can't be read is taken as letting them (a file system without them says so,
    /// and has none).
    fn acl_shared(&self, path: &Path) -> bool {
        match access_acl(path) {
            Ok(None) => false,
            Ok(Some(acl)) => acl_lets_others_write(
                &acl,
                |uid| self.trusted_user(uid),
                |gid| self.trusted_group(gid),
            ),
            Err(error) => {
                log::warn!("admin: {}'s ACL unreadable: {error}", path.display());
                true
            }
        }
    }
}

/// The POSIX access ACL of `path` (not followed), as the kernel stores it in the
/// `system.posix_acl_access` attribute; `None` when it has none, or its file system has none.
fn access_acl(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let name = c"system.posix_acl_access";
    // A header and 8 bytes an entry: room for 4096 entries, more than ext4 stores.
    let mut value = vec![0u8; 4 + 8 * 4096];
    // SAFETY: `path` and `name` are NUL-terminated, and `value` is writable for its length.
    let read = unsafe {
        libc::lgetxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    let Ok(read) = usize::try_from(read) else {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENODATA | libc::EOPNOTSUPP) => Ok(None),
            _ => Err(error),
        };
    };
    value.truncate(read);
    Ok(Some(value))
}

/// Whether the ACL `acl` (the kernel's `posix_acl_xattr` form: a version, then tag, permissions
/// and id per entry) lets a user or group other than the trusted ones write: a named user or
/// group entry with write that its mask leaves. The owner, owning group and others are the mode's
/// bits, checked on their own. One that can't be read lets them.
fn acl_lets_others_write(
    acl: &[u8],
    trusted_user: impl Fn(u32) -> bool,
    trusted_group: impl Fn(u32) -> bool,
) -> bool {
    const VERSION: u32 = 2;
    const USER: u16 = 0x02;
    const GROUP: u16 = 0x08;
    const MASK: u16 = 0x10;
    const WRITE: u16 = 0x02;
    let Some((header, body)) = acl.split_first_chunk::<4>() else {
        return true;
    };
    let (entries, rest) = body.as_chunks::<8>();
    if u32::from_le_bytes(*header) != VERSION || !rest.is_empty() {
        return true;
    }
    let entries: Vec<(u16, u16, u32)> = entries
        .iter()
        .map(|e| {
            (
                u16::from_le_bytes([e[0], e[1]]),
                u16::from_le_bytes([e[2], e[3]]),
                u32::from_le_bytes([e[4], e[5], e[6], e[7]]),
            )
        })
        .collect();
    let mask = entries
        .iter()
        .find(|(tag, ..)| *tag == MASK)
        .map_or(0o7, |(_, perm, _)| *perm);
    entries.iter().any(|&(tag, perm, id)| {
        let named = match tag {
            USER => !trusted_user(id),
            GROUP => !trusted_group(id),
            _ => false,
        };
        named && perm & mask & WRITE != 0
    })
}

/// Whether some user other than `uid` has `gid` as their primary group, in the users the
/// system can list (`/etc/passwd`, and the directories set up to list theirs). The listing is
/// one for the whole process: one at a time.
fn others_have_group(uid: u32, gid: u32) -> bool {
    static LISTING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _listing = LISTING.lock();
    let mut buffer = vec![0u8; 16 * 1024];
    let mut others = false;
    // SAFETY: `setpwent` has no preconditions; the listing is ours while `LISTING` is held.
    unsafe { libc::setpwent() };
    loop {
        // SAFETY: an all-zero `passwd` is a valid value (null pointers, zero ids) to be filled in.
        let mut user: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found = std::ptr::null_mut();
        // SAFETY: every pointer is valid for the call, and `buffer` for its whole length.
        let status = unsafe {
            libc::getpwent_r(
                &raw mut user,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &raw mut found,
            )
        };
        if status == libc::ERANGE && buffer.len() < 1024 * 1024 {
            buffer.resize(buffer.len() * 4, 0);
            continue;
        }
        if status != 0 || found.is_null() {
            // The end of the list (ENOENT), or a listing that failed: whose group it is then
            // isn't known, so it isn't the requester's alone.
            others |= status != libc::ENOENT && status != 0;
            break;
        }
        if user.pw_gid == gid && user.pw_uid != uid {
            others = true;
            break;
        }
    }
    // SAFETY: `endpwent` has no preconditions.
    unsafe { libc::endpwent() };
    others
}

/// The group of `uid`'s own, as systems that give every user one have it: their primary group,
/// named after them, with nobody else in it (no members listed but them, and no other user's
/// primary group). Read from the system's user and group databases. A user a directory service
/// won't list (LDAP or AD without enumeration) can't be seen: if their primary group were the
/// requester's, it would still pass.
fn private_group(uid: u32) -> Option<u32> {
    let mut buffer = vec![0u8; 16 * 1024];
    // SAFETY: an all-zero `passwd` is a valid value (null pointers, zero ids) to be filled in.
    let mut user: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found = std::ptr::null_mut();
    // SAFETY: every pointer is valid for the call, and `buffer` for its whole length; the
    // strings `user` points to live in `buffer`.
    let status = unsafe {
        libc::getpwuid_r(
            uid,
            &raw mut user,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &raw mut found,
        )
    };
    if status != 0 || found.is_null() || user.pw_name.is_null() {
        return None;
    }
    // SAFETY: `pw_name` is a NUL-terminated string in `buffer`, which outlives this copy.
    let name = unsafe { std::ffi::CStr::from_ptr(user.pw_name) }.to_owned();
    let gid = user.pw_gid;
    let mut group_buffer = vec![0u8; 64 * 1024];
    // SAFETY: an all-zero `group` is a valid value (null pointers, zero id) to be filled in.
    let mut group: libc::group = unsafe { std::mem::zeroed() };
    let mut found = std::ptr::null_mut();
    // SAFETY: as for `getpwuid_r`; the group's strings live in `group_buffer`.
    let status = unsafe {
        libc::getgrgid_r(
            gid,
            &raw mut group,
            group_buffer.as_mut_ptr().cast(),
            group_buffer.len(),
            &raw mut found,
        )
    };
    if status != 0 || found.is_null() || group.gr_name.is_null() {
        return None;
    }
    // SAFETY: `gr_name` is a NUL-terminated string in `group_buffer`.
    if unsafe { std::ffi::CStr::from_ptr(group.gr_name) } != name.as_c_str() {
        return None;
    }
    // Its members, a null-terminated list: none, or only the user.
    let mut member = group.gr_mem;
    while !member.is_null() {
        // SAFETY: `member` points into the null-terminated list in `group_buffer`.
        let entry = unsafe { *member };
        if entry.is_null() {
            break;
        }
        // SAFETY: each entry is a NUL-terminated string in `group_buffer`.
        if unsafe { std::ffi::CStr::from_ptr(entry) } != name.as_c_str() {
            return None;
        }
        // SAFETY: the list goes on to its null entry, which hasn't been reached yet.
        member = unsafe { member.add(1) };
    }
    (!others_have_group(uid, gid)).then_some(gid)
}

/// Whether the folder at `path` is found through folders that only root or the requester can
/// change ([`Trust`]): each folder on the way, the links on it resolved, is theirs and no one
/// else may write to it, unless it is sticky (`/tmp`) and what the lookup takes in it is theirs.
/// `EPERM` when not, or the error that stopped the lookup.
fn trusted_folder(path: &Path, trust: &Trust) -> Result<(), io::Error> {
    let ours = |meta: &std::fs::Metadata| trust.owns(meta);
    let refused = || Err(io::Error::from_raw_os_error(libc::EPERM));
    let root = std::fs::symlink_metadata("/")?;
    if !trust.trusts(Path::new("/"), &root) {
        return refused();
    }
    // Names still to look up, last first; links put theirs in front.
    let mut pending: Vec<OsString> = path
        .components()
        .rev()
        .filter_map(|c| match c {
            Component::Normal(name) => Some(name.to_os_string()),
            _ => None,
        })
        .collect();
    let mut at = PathBuf::from("/");
    let mut at_meta = root.clone();
    let mut links = 0;
    while let Some(name) = pending.pop() {
        if name == OsStr::new("..") {
            at.pop();
            at_meta = std::fs::symlink_metadata(&at)?;
            continue;
        }
        if name.is_empty() || name == OsStr::new(".") {
            continue;
        }
        let next = at.join(&name);
        // Before it is looked at: a share that stopped answering isn't waited on.
        if trust.special(&next) {
            return refused();
        }
        let meta = std::fs::symlink_metadata(&next)?;
        // In a folder others may write to (sticky), only what belongs to root or the requester
        // stays where it is.
        if trust.shared(&at, &at_meta) && !ours(&meta) {
            return refused();
        }
        if meta.file_type().is_symlink() {
            links += 1;
            if links > 40 {
                return Err(io::Error::from_raw_os_error(libc::ELOOP));
            }
            let target = std::fs::read_link(&next)?;
            if target.is_absolute() {
                at = PathBuf::from("/");
                at_meta = root.clone();
            }
            pending.extend(target.components().rev().filter_map(|c| match c {
                Component::Normal(name) => Some(name.to_os_string()),
                Component::ParentDir => Some(OsString::from("..")),
                _ => None,
            }));
            continue;
        }
        if !meta.is_dir() {
            return Err(io::Error::from_raw_os_error(libc::ENOTDIR));
        }
        if !trust.trusts(&next, &meta) {
            return refused();
        }
        at = next;
        at_meta = meta;
    }
    Ok(())
}

// ───────────────────────── The helper ─────────────────────────

/// Who asked, from the helper's effective user and `pkexec`'s `PKEXEC_UID`: `None` unless it
/// runs as root, started by `pkexec`.
pub fn requester(euid: u32, pkexec_uid: Option<&OsStr>) -> Option<u32> {
    if euid != 0 {
        return None;
    }
    pkexec_uid?.to_str()?.parse().ok()
}

/// Whether this process runs as root (Arke started as root has nothing more to ask for).
pub fn is_root() -> bool {
    // SAFETY: `geteuid` has no preconditions and can't fail.
    unsafe { libc::geteuid() == 0 }
}

/// The user this process runs as.
pub fn current_uid() -> u32 {
    // SAFETY: `getuid` has no preconditions and can't fail.
    unsafe { libc::getuid() }
}

/// `arke --admin-helper`, run by `pkexec` as root: serves one request over stdin and stdout and
/// exits. Refuses to run unless it is root and `pkexec` started it.
pub fn run_helper() -> ExitCode {
    // SAFETY: `geteuid` has no preconditions and can't fail.
    let euid = unsafe { libc::geteuid() };
    let Some(requester) = requester(euid, std::env::var_os("PKEXEC_UID").as_deref()) else {
        let _ = io::stderr().write_all(b"arke: --admin-helper runs only as root, through pkexec\n");
        return ExitCode::from(EXIT_REFUSED);
    };
    serve_stdio(requester)
}

/// What the helper does once it knows who asked: serves one request over this process's stdin
/// and stdout ([`serve`]), making items with the usual permissions (umask 022, whatever the
/// user's) and from the root folder. Tests run it as the user running them.
pub fn serve_stdio(requester: u32) -> ExitCode {
    // SAFETY: `umask` has no preconditions and can't fail.
    unsafe { libc::umask(0o022) };
    let _ = std::env::set_current_dir("/");
    match serve(io::stdin(), io::stdout().lock(), requester) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr(), "arke: admin helper: {error}");
            ExitCode::from(EXIT_BROKEN)
        }
    }
}

/// The trash of the helper: none. A delete to the trash never reaches it ([`request`]).
struct NoTrash;

impl Bin for NoTrash {
    fn put(&self, _path: &Path) -> io::Result<PathBuf> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn take_back(&self, _in_trash: &Path) -> io::Result<PathBuf> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// Runs the checked operation with Linux's own engine, by root's rules ([`Rules::ROOT`]).
fn perform(op: &SettledOp, progress: &Arc<OpProgress>, words: &Words) -> Outcome {
    let (result, _undo) = match op.op {
        FileOp::Copy { .. } | FileOp::Move { .. } => {
            file_ops::run_settled_with(op, progress, words, Rules::ROOT)
        }
        _ => file_ops::run_with(&op.op, progress, &NoTrash, words, Rules::ROOT),
    };
    Outcome::of(&result)
}

/// Serves one request from `input` to `output` as user `requester` asked it: says it is ready,
/// reads the request, checks it, runs it while sending progress, and says how it ended. A
/// `cancel` or the end of `input` stops the operation before its next item. Errors only when
/// `output` can't be written (Arke is gone).
pub fn serve(
    input: impl Read + Send + 'static,
    mut output: impl Write,
    requester: u32,
) -> io::Result<()> {
    send(&mut output, &FromHelper::Ready)?;
    let mut input = BufReader::new(input);
    let line = match read_line(&mut input, MAX_REQUEST) {
        Ok(Some(line)) => line,
        // Arke went away without asking anything.
        Ok(None) => return Ok(()),
        Err(error) => {
            let why = format!("unreadable request: {error}");
            return send(&mut output, &FromHelper::Done(Outcome::Refused { why }));
        }
    };
    let progress = Arc::new(OpProgress::default());
    {
        // From here a cancel counts, while the request is looked at too.
        let progress = Arc::clone(&progress);
        crate::spawn_thread("admin-input", move || {
            // Anything but a cancel is ignored; the end of the input (Arke gone) cancels too.
            while let Ok(Some(line)) = read_line(&mut input, MAX_COMMAND) {
                if decode::<ToHelper>(&line) == Some(ToHelper::Cancel) {
                    break;
                }
            }
            progress.cancel.store(true, Ordering::Relaxed);
        });
    }
    let checked = match decode::<ToHelper>(&line) {
        Some(ToHelper::Run(request)) => settle(*request),
        _ => Err("not a request".to_owned()),
    };
    let (op, words) = match checked {
        Ok(checked) => checked,
        Err(why) => return send(&mut output, &FromHelper::Done(Outcome::Refused { why })),
    };
    let Some(unsafe_places) = place_failures(&op, requester, &progress.cancel) else {
        return send(&mut output, &FromHelper::Done(Outcome::Cancelled));
    };
    if !unsafe_places.is_empty() {
        let failed = unsafe_places.iter().map(WireFailure::of).collect();
        return send(&mut output, &FromHelper::Done(Outcome::Items { failed }));
    }
    let (tx, rx) = flume::bounded(1);
    {
        let progress = Arc::clone(&progress);
        crate::spawn_thread("admin-op", move || {
            let outcome = perform(&op, &progress, &words);
            let _ = tx.send(outcome);
        });
    }
    let mut last = None;
    let mut writing = true;
    loop {
        match rx.recv_timeout(PROGRESS_EVERY) {
            Ok(outcome) => {
                send(&mut output, &FromHelper::Progress(Progress::of(&progress)))?;
                return send(&mut output, &FromHelper::Done(outcome));
            }
            Err(flume::RecvTimeoutError::Timeout) => {
                let now = Progress::of(&progress);
                if writing && last != Some(now) {
                    last = Some(now);
                    if send(&mut output, &FromHelper::Progress(now)).is_err() {
                        // Arke is gone: stop, and let the operation finish its item cleanly.
                        progress.cancel.store(true, Ordering::Relaxed);
                        writing = false;
                    }
                }
            }
            Err(flume::RecvTimeoutError::Disconnected) => {
                let why = "the operation stopped unexpectedly".to_owned();
                return send(&mut output, &FromHelper::Done(Outcome::Refused { why }));
            }
        }
    }
}

// ───────────────────────── polkit ─────────────────────────

/// The words of the polkit action in one language.
pub struct PolicyWords {
    /// The language as polkit names it (`de`, `zh_TW`); empty for the default.
    pub locale: String,
    /// What the action is, for the tools that list actions.
    pub description: String,
    /// What the password prompt says.
    pub message: String,
}

/// `text` for XML.
fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The polkit action file the packages install
/// (`/usr/share/polkit-1/actions/io.github.koimsurai.Arke.policy`): running the helper of
/// [`PACKAGED_PROGRAM`] needs an administrator's password, which the session keeps for a few
/// minutes (`auth_admin_keep`), and the prompt says why in the user's language. Without it (a
/// copy installed in the home folder), `pkexec` asks with its own words, every time.
pub fn policy(words: &[PolicyWords]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE policyconfig PUBLIC \"-//freedesktop//DTD PolicyKit Policy Configuration 1.0//EN\"\n \
         \"http://www.freedesktop.org/standards/PolicyKit/1/policyconfig.dtd\">\n\
         <policyconfig>\n  <vendor>Arke</vendor>\n  \
         <vendor_url>https://github.com/Koimsurai/Arke</vendor_url>\n",
    );
    let _ = writeln!(out, "  <icon_name>{}</icon_name>", super::APP_ID);
    let _ = writeln!(out, "  <action id=\"{ACTION_ID}\">");
    let lang = |locale: &str| {
        if locale.is_empty() {
            String::new()
        } else {
            format!(" xml:lang=\"{}\"", xml(locale))
        }
    };
    for w in words {
        let _ = writeln!(
            out,
            "    <description{}>{}</description>",
            lang(&w.locale),
            xml(&w.description)
        );
    }
    for w in words {
        let _ = writeln!(
            out,
            "    <message{}>{}</message>",
            lang(&w.locale),
            xml(&w.message)
        );
    }
    let _ = write!(
        out,
        "    <defaults>\n      <allow_any>auth_admin</allow_any>\n      \
         <allow_inactive>auth_admin</allow_inactive>\n      \
         <allow_active>auth_admin_keep</allow_active>\n    </defaults>\n    \
         <annotate key=\"org.freedesktop.policykit.exec.path\">{PACKAGED_PROGRAM}</annotate>\n    \
         <annotate key=\"org.freedesktop.policykit.exec.argv1\">{HELPER_ARG}</annotate>\n  \
         </action>\n</policyconfig>\n"
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn settled(op: FileOp) -> SettledOp {
        SettledOp::unchecked(op)
    }

    /// `request` as it reaches the helper: encoded, decoded and checked.
    fn through(request: Request) -> Result<SettledOp, String> {
        let line = encode(&ToHelper::Run(Box::new(request))).map_err(|e| e.to_string())?;
        let Some(ToHelper::Run(request)) = decode(&line) else {
            return Err("didn't decode".into());
        };
        settle(*request).map(|(op, _)| op)
    }

    /// Every operation the app makes goes to the helper and comes out the same, names that
    /// aren't UTF-8 included; a delete to the trash doesn't go.
    #[test]
    fn requests_round_trip() {
        let odd = PathBuf::from(OsString::from_vec(b"/tmp/caf\xe9 \"x\"\n".to_vec()));
        let then = SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 123);
        let mut copy = settled(FileOp::Copy {
            sources: vec![odd.clone(), PathBuf::from("/srv/a")],
            dest: PathBuf::from("/opt/x"),
        });
        copy.items[1].landing = Landing::Renamed("a (2)".into());
        copy.items.push(Placed {
            source: PathBuf::from("/srv/a/inner"),
            folder: PathBuf::from("/opt/x/a"),
            landing: Landing::Replaces,
        });
        copy.replaced.push(Seen {
            path: PathBuf::from("/opt/x/a/inner"),
            size: 3,
            modified: Some(then),
        });
        let mut moved = settled(FileOp::Move {
            sources: vec![PathBuf::from("/srv/a")],
            dest: PathBuf::from("/"),
        });
        moved.emptied.push(PathBuf::from("/srv/a"));
        let ops = [
            copy,
            moved,
            SettledOp::plain(FileOp::Delete {
                paths: vec![odd.clone()],
                recycle: false,
            }),
            SettledOp::plain(FileOp::Rename {
                path: PathBuf::from("/opt/a"),
                new_name: "b é".into(),
            }),
            SettledOp::plain(FileOp::RenameMany {
                items: vec![(PathBuf::from("/opt/a"), "c".into())],
            }),
            SettledOp::plain(FileOp::NewFolder {
                parent: PathBuf::from("/"),
                name: "New folder".into(),
            }),
            SettledOp::plain(FileOp::NewFile {
                parent: PathBuf::from("/opt"),
                name: "a.txt".into(),
            }),
        ];
        for op in ops {
            let request = request(&op, "into itself").unwrap();
            assert_eq!(through(request), Ok(op));
        }
        let recycle = SettledOp::plain(FileOp::Delete {
            paths: vec![odd],
            recycle: true,
        });
        assert_eq!(request(&recycle, ""), None, "no trash for root");
    }

    fn request_for(op: FileOp) -> Request {
        request(&SettledOp::unchecked(op), "").unwrap()
    }

    /// What the app never sends is refused before anything runs: relative or unnormalized
    /// paths, NUL, names with a folder in them, the root as an item, items placed from outside
    /// the sources or outside the destination, a replaced file elsewhere, too many items, and
    /// lines that aren't a request.
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one hostile request after another, read as a list"
    )]
    fn hostile_requests_are_refused() {
        let path = |p: &[u8]| PathBuf::from(OsString::from_vec(p.to_vec()));
        let delete = |p: PathBuf| {
            request_for(FileOp::Delete {
                paths: vec![p],
                recycle: false,
            })
        };
        for bad in [
            &b"etc/passwd"[..],
            b"/etc/../etc/passwd",
            b"/etc/./passwd",
            b"/etc//passwd",
            b"/etc/passwd/",
            b"/etc/pass\0wd",
            b"/",
            b"",
        ] {
            assert!(through(delete(path(bad))).is_err(), "{bad:?}");
        }
        let long = format!("/{}", "a".repeat(256));
        assert!(
            through(delete(PathBuf::from(long))).is_err(),
            "a name too long"
        );
        for name in ["", ".", "..", "a/b", "a\0b"] {
            let rename = request_for(FileOp::Rename {
                path: PathBuf::from("/opt/a"),
                new_name: name.into(),
            });
            assert!(through(rename).is_err(), "{name:?}");
        }
        let empty = request_for(FileOp::Delete {
            paths: Vec::new(),
            recycle: false,
        });
        assert!(through(empty).is_err(), "nothing to do");

        let copy = FileOp::Copy {
            sources: vec![PathBuf::from("/srv/a")],
            dest: PathBuf::from("/opt/x"),
        };
        let mut stray = SettledOp::unchecked(copy.clone());
        stray.items[0].source = PathBuf::from("/etc/shadow");
        assert!(
            through(request(&stray, "").unwrap()).is_err(),
            "not a source"
        );
        let mut astray = SettledOp::unchecked(copy.clone());
        astray.items[0].folder = PathBuf::from("/etc");
        assert!(
            through(request(&astray, "").unwrap()).is_err(),
            "not the destination"
        );
        let mut sideways = SettledOp::unchecked(copy.clone());
        sideways.items[0].folder = PathBuf::from("/opt/xy");
        assert!(
            through(request(&sideways, "").unwrap()).is_err(),
            "a sibling"
        );
        let mut renamed = SettledOp::unchecked(copy.clone());
        renamed.items[0].landing = Landing::Renamed("../../etc".into());
        assert!(
            through(request(&renamed, "").unwrap()).is_err(),
            "a path as a name"
        );
        let mut replaced = SettledOp::unchecked(copy.clone());
        replaced.replaced.push(Seen {
            path: PathBuf::from("/etc/passwd"),
            size: 0,
            modified: None,
        });
        assert!(
            through(request(&replaced, "").unwrap()).is_err(),
            "replaces elsewhere"
        );
        let mut emptied = SettledOp::unchecked(copy);
        emptied.emptied.push(PathBuf::from("/srv/a"));
        assert!(
            through(request(&emptied, "").unwrap()).is_err(),
            "a copy empties nothing"
        );
        let mut plain = SettledOp::plain(FileOp::NewFolder {
            parent: PathBuf::from("/opt"),
            name: "x".into(),
        });
        plain.emptied.push(PathBuf::from("/opt/y"));
        assert!(
            through(request(&plain, "").unwrap()).is_err(),
            "placements on a new folder"
        );
        let many = request_for(FileOp::Delete {
            paths: vec![PathBuf::from("/tmp/x"); MAX_ITEMS + 1],
            recycle: false,
        });
        assert!(through(many).is_err(), "too many");

        for line in [
            "",
            "cancel",
            "\"cancel\"",
            "{\"run\":{\"op\":{\"delete\":{\"paths\":[\"2f\"]},\"recycle\":true}}}",
            "{\"run\":{\"op\":{\"chmod\":{\"path\":\"2f\"}}}}",
            "{\"run\":{\"op\":{\"delete\":{\"paths\":[\"/etc\"]}},\"items\":[],\"replaced\":[],\"emptied\":[],\"into_itself\":\"\"}}",
            // The root itself.
            "{\"run\":{\"op\":{\"delete\":{\"paths\":[\"2f\"]}},\"items\":[],\"replaced\":[],\"emptied\":[],\"into_itself\":\"\"}}",
            // A field the app never sends.
            "{\"run\":{\"op\":{\"delete\":{\"paths\":[\"2f6574632f78\"],\"recycle\":true}},\"items\":[],\"replaced\":[],\"emptied\":[],\"into_itself\":\"\"}}",
        ] {
            let request = match decode::<ToHelper>(line) {
                Some(ToHelper::Run(request)) => settle(*request).map(drop),
                _ => Err(String::new()),
            };
            assert!(request.is_err(), "{line}");
        }
    }

    /// Lines past their limit are refused, not read whole.
    #[test]
    fn lines_are_bounded() {
        let mut input = io::Cursor::new(b"0123456789\nabc".to_vec());
        assert!(read_line(&mut input, 5).is_err());
        let mut input = io::Cursor::new(b"01234\nabc".to_vec());
        assert_eq!(read_line(&mut input, 5).unwrap().as_deref(), Some("01234"));
        assert_eq!(read_line(&mut input, 5).unwrap().as_deref(), Some("abc"));
        assert_eq!(read_line(&mut input, 5).unwrap(), None);
    }

    /// The helper runs only as root, started by `pkexec`, for the user `pkexec` names.
    #[test]
    fn only_root_through_pkexec() {
        assert_eq!(requester(0, Some(OsStr::new("1000"))), Some(1000));
        assert_eq!(requester(1000, Some(OsStr::new("1000"))), None, "not root");
        assert_eq!(requester(0, None), None, "not through pkexec");
        assert_eq!(requester(0, Some(OsStr::new("x"))), None);
        assert_eq!(requester(0, Some(OsStr::new(""))), None);
    }

    /// Outcomes come back as the engine said them; every reason keeps its name.
    #[test]
    fn outcomes_round_trip() {
        let mut failure = ItemFailure::new(
            PathBuf::from(OsString::from_vec(b"/opt/\xff".to_vec())),
            FailReason::InUse,
            "Text file busy".into(),
        );
        failure.holders.push(Holder {
            app: "vim".into(),
            pid: 42,
        });
        for result in [
            Ok(OpOutcome::Done),
            Ok(OpOutcome::Cancelled),
            Err(PlatformError::Items {
                failed: vec![failure.clone()],
            }),
            Err(PlatformError::Stopped {
                partial: Some("big".into()),
                failed: vec![failure],
            }),
        ] {
            let line = encode(&FromHelper::Done(Outcome::of(&result))).unwrap();
            let Some(FromHelper::Done(outcome)) = decode(&line) else {
                panic!("{line}");
            };
            assert_eq!(
                format!("{:?}", outcome.into_result()),
                format!("{result:?}")
            );
        }
        for reason in REASONS {
            assert_eq!(reason_of(reason_name(reason)), reason);
        }
        assert_eq!(reason_of("made up"), FailReason::Other);
        let refused = Outcome::of(&Err(PlatformError::Unsupported)).into_result();
        assert!(matches!(refused, Err(PlatformError::Host(_))));
    }

    /// Folders on the way that someone else could change are refused; the requester's own and
    /// root's are fine, through links too, and a sticky folder only for what is theirs.
    #[test]
    fn places_others_can_change_are_refused() {
        use std::os::unix::fs::PermissionsExt;
        let me = current_uid();
        let trust = Trust::of(me);
        let tmp = tempfile::tempdir().unwrap();
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let mine = tmp.path().join("mine");
        fs::create_dir(&mine).unwrap();
        fs::set_permissions(&mine, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(mine.join("a"), b"a").unwrap();
        assert!(trusted_folder(&mine, &trust).is_ok());
        std::os::unix::fs::symlink(&mine, tmp.path().join("link")).unwrap();
        assert!(trusted_folder(&tmp.path().join("link"), &trust).is_ok());
        let someone = Trust::new(me + 1, None);
        assert!(
            trusted_folder(&mine, &someone).is_err(),
            "someone else's folder"
        );

        // Writable by the group: fine for the user's own group only.
        fs::set_permissions(&mine, fs::Permissions::from_mode(0o775)).unwrap();
        let gid = fs::metadata(&mine).unwrap().gid();
        // The user's own group, where the system gives them one, is the one their files get.
        if let Some(private) = trust.private_gid {
            assert_eq!(private, gid);
        }
        let own_group = Trust::new(me, Some(gid));
        assert!(trusted_folder(&mine, &own_group).is_ok());
        let shared_group = Trust::new(me, None);
        assert!(trusted_folder(&mine, &shared_group).is_err() || gid == 0);
        fs::set_permissions(&mine, fs::Permissions::from_mode(0o755)).unwrap();

        let open = tmp.path().join("open");
        fs::create_dir(&open).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
        fs::create_dir(open.join("in")).unwrap();
        assert!(
            trusted_folder(&open.join("in"), &trust).is_err(),
            "anyone may write there"
        );
        let delete = SettledOp::plain(FileOp::Delete {
            paths: vec![open.join("in").join("x"), mine.join("a")],
            recycle: false,
        });
        let failures = place_failures(&delete, me, &AtomicBool::new(false)).unwrap();
        assert!(
            place_failures(&delete, me, &AtomicBool::new(true)).is_none(),
            "cancelled"
        );
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].path, open.join("in").join("x"));
        assert_eq!(failures[0].reason, FailReason::AccessDenied);
        fs::set_permissions(&open, fs::Permissions::from_mode(0o1777)).unwrap();
        fs::set_permissions(open.join("in"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            trusted_folder(&open.join("in"), &trust).is_ok(),
            "sticky, and mine"
        );
        assert!(trusted_folder(&tmp.path().join("missing"), &trust).is_err());
    }

    /// An ACL entry that lets another user or group write makes a folder shared, whatever its
    /// mode says, unless its mask takes the write away; so does an ACL that can't be read.
    #[test]
    fn acls_that_let_others_write_are_seen() {
        use std::os::unix::fs::PermissionsExt;
        let acl = |entries: &[(u16, u16, u32)]| {
            let mut bytes = 2u32.to_le_bytes().to_vec();
            for (tag, perm, id) in entries {
                bytes.extend(tag.to_le_bytes());
                bytes.extend(perm.to_le_bytes());
                bytes.extend(id.to_le_bytes());
            }
            bytes
        };
        let (user_obj, user, group_obj, group, mask, other) = (1, 2, 4, 8, 0x10, 0x20);
        let me = |uid: u32| uid == 0 || uid == 1000;
        let mine = |gid: u32| gid == 0 || gid == 1000;
        let with = |named: (u16, u16, u32), mask_perm: u16| {
            acl(&[
                (user_obj, 7, u32::MAX),
                named,
                (group_obj, 5, u32::MAX),
                (mask, mask_perm, u32::MAX),
                (other, 5, u32::MAX),
            ])
        };
        assert!(acl_lets_others_write(&with((user, 7, 1234), 7), me, mine));
        assert!(acl_lets_others_write(&with((group, 2, 1234), 7), me, mine));
        assert!(
            !acl_lets_others_write(&with((user, 7, 1234), 5), me, mine),
            "masked"
        );
        assert!(
            !acl_lets_others_write(&with((user, 5, 1234), 7), me, mine),
            "read only"
        );
        assert!(
            !acl_lets_others_write(&with((user, 7, 1000), 7), me, mine),
            "the requester"
        );
        assert!(
            !acl_lets_others_write(&with((group, 7, 0), 7), me, mine),
            "root's group"
        );
        assert!(
            acl_lets_others_write(b"\x02\0\0\0\x01", me, mine),
            "unreadable"
        );
        assert!(
            acl_lets_others_write(b"\x01\0\0\0", me, mine),
            "another version"
        );

        // A real folder, where the file system has ACLs and `setfacl` is there.
        let tmp = tempfile::tempdir().unwrap();
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let dir = tmp.path().join("dir");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let trust = Trust::new(current_uid(), None);
        assert!(trusted_folder(&dir, &trust).is_ok());
        let set = std::process::Command::new("setfacl")
            .args(["-m", "u:65534:rwx"])
            .arg(&dir)
            .status();
        if set.is_ok_and(|s| s.success()) {
            let refused = trusted_folder(&dir, &trust).unwrap_err();
            assert_eq!(
                refused.raw_os_error(),
                Some(libc::EPERM),
                "bob may rename in it"
            );
        }
    }

    /// The kernel's places, and file systems whose answers can't be relied on (FUSE, shares),
    /// are refused wherever they are on the way, through links too: `/proc/self/root` looks
    /// like a folder of root's and leads to `/`.
    #[test]
    fn kernel_fuse_and_network_places_are_refused() {
        use std::os::unix::fs::PermissionsExt;
        let me = current_uid();
        let trust = Trust::new(me, None);
        let denied = |r: Result<(), io::Error>| r.unwrap_err().raw_os_error() == Some(libc::EPERM);
        assert!(denied(trusted_folder(
            Path::new("/proc/self/root/etc"),
            &trust
        )));
        assert!(denied(trusted_folder(Path::new("/sys/kernel"), &trust)));
        assert!(denied(trusted_folder(Path::new("/dev/shm"), &trust)));

        let tmp = tempfile::tempdir().unwrap();
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let to_root = tmp.path().join("to_root");
        std::os::unix::fs::symlink("/proc/self/root", &to_root).unwrap();
        assert!(
            denied(trusted_folder(&to_root.join("etc"), &trust)),
            "a link in"
        );

        for path in ["/proc", "/sys/power/state", "/dev/sda"] {
            let delete = SettledOp::plain(FileOp::Delete {
                paths: vec![PathBuf::from(path)],
                recycle: false,
            });
            let failures = place_failures(&delete, me, &AtomicBool::new(false)).unwrap();
            assert_eq!(failures.len(), 1, "{path}");
            assert_eq!(failures[0].reason, FailReason::AccessDenied);
        }

        let mount = |point: &Path, fs_type: &str| Mount {
            point: point.to_path_buf(),
            fs_type: fs_type.into(),
            source: String::new(),
            options: Vec::new(),
        };
        let fuse = tmp.path().join("fuse");
        let share = tmp.path().join("share");
        let disk = tmp.path().join("disk");
        for dir in [&fuse, &share, &disk] {
            fs::create_dir(dir).unwrap();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
            fs::create_dir(dir.join("in")).unwrap();
            fs::set_permissions(dir.join("in"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut with_mounts = Trust::new(me, None);
        with_mounts.mounts.extend([
            mount(&fuse, "fuse.sshfs"),
            mount(&share, "nfs4"),
            mount(&disk, "fuseblk"),
        ]);
        assert!(denied(trusted_folder(&fuse.join("in"), &with_mounts)));
        assert!(denied(trusted_folder(&share.join("in"), &with_mounts)));
        assert!(
            trusted_folder(&disk.join("in"), &with_mounts).is_ok(),
            "ntfs-3g"
        );
        assert!(with_mounts.special(&fuse), "the mount itself, as an item");
    }

    /// The program `pkexec` runs as root is one only root or the user can change: its folders
    /// and the file itself.
    #[test]
    fn only_a_program_nobody_else_can_change_is_run_as_root() {
        use std::os::unix::fs::PermissionsExt;
        let me = current_uid();
        let tmp = tempfile::tempdir().unwrap();
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let program = tmp.path().join("arke");
        fs::write(&program, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(trusted_program(&program, me));
        assert!(!trusted_program(&program, me + 1), "someone else's");
        assert!(!trusted_program(&tmp.path().join("missing"), me));
        assert!(!trusted_program(tmp.path(), me), "not a file");

        fs::set_permissions(&program, fs::Permissions::from_mode(0o757)).unwrap();
        assert!(!trusted_program(&program, me), "anyone may write to it");
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();

        let open = tmp.path().join("open");
        fs::create_dir(&open).unwrap();
        let inside = open.join("arke");
        fs::copy(&program, &inside).unwrap();
        fs::set_permissions(&inside, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(
            !trusted_program(&inside, me),
            "in a folder anyone may write to"
        );

        let set = std::process::Command::new("setfacl")
            .args(["-m", "u:65534:rw"])
            .arg(&program)
            .status();
        if set.is_ok_and(|s| s.success()) {
            assert!(
                !trusted_program(&program, me),
                "an ACL lets bob write to it"
            );
        }
    }

    /// A copy or move of an item someone else owns is refused; the requester's own and root's
    /// go. (Tests can't make another user's file, so the requester is someone else here.)
    #[test]
    fn items_of_other_users_are_not_copied_or_moved() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("bobs.txt");
        fs::write(&file, b"x").unwrap();
        let me = current_uid();
        let mine = Trust::new(me, None);
        let someone = Trust::new(me + 1, None);
        for op in [
            FileOp::Copy {
                sources: vec![file.clone()],
                dest: PathBuf::from("/etc"),
            },
            FileOp::Move {
                sources: vec![file.clone()],
                dest: PathBuf::from("/etc"),
            },
        ] {
            let op = settled(op);
            let go = AtomicBool::new(false);
            assert_eq!(foreign_sources(&op, &mine, &go), Some(vec![]));
            assert_eq!(
                foreign_sources(&op, &someone, &go),
                Some(vec![file.as_path()])
            );
            assert_eq!(foreign_sources(&op, &someone, &AtomicBool::new(true)), None);
        }
        let go = AtomicBool::new(false);
        let delete = settled(FileOp::Delete {
            paths: vec![file],
            recycle: false,
        });
        assert_eq!(
            foreign_sources(&delete, &someone, &go),
            Some(vec![]),
            "only copies and moves"
        );
        let roots = settled(FileOp::Copy {
            sources: vec![PathBuf::from("/etc/hostname")],
            dest: PathBuf::from("/tmp"),
        });
        if fs::symlink_metadata("/etc/hostname").is_ok_and(|m| m.uid() == 0) {
            assert_eq!(
                foreign_sources(&roots, &someone, &go),
                Some(vec![]),
                "root's"
            );
        }
    }

    /// A large request is checked in time proportional to its size: as root, before anything
    /// runs, many sources and many items must not multiply.
    #[test]
    fn large_requests_are_checked_quickly() {
        let n = 100_000;
        let sources: Vec<PathBuf> = (0..n)
            .map(|i| PathBuf::from(format!("/home/me/src/{i}")))
            .collect();
        let op = SettledOp::unchecked(FileOp::Copy {
            sources,
            dest: PathBuf::from("/opt/dest"),
        });
        let started = std::time::Instant::now();
        let settled = through(request(&op, "").unwrap()).unwrap();
        assert_eq!(settled.items.len(), n);
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{:?}",
            started.elapsed()
        );
        let mut failures = Failures::default();
        for _ in 0..3 {
            for item in &settled.items {
                failures.add(&item.source, &io::Error::from_raw_os_error(libc::EPERM));
            }
        }
        assert_eq!(failures.list.len(), n, "each once");
    }

    /// The requester's own group is only theirs when no other user has it as their primary
    /// group: root's is root's, never anyone else's.
    #[test]
    fn a_group_another_user_has_is_not_private() {
        assert!(others_have_group(u32::MAX - 1, 0));
        let me = current_uid();
        if let Some(gid) = Trust::of(me).private_gid {
            assert!(!others_have_group(me, gid));
        }
    }

    /// The policy names the helper and keeps the password a few minutes; its words are escaped.
    #[test]
    fn policy_names_the_helper() {
        let text = policy(&[
            PolicyWords {
                locale: String::new(),
                description: "Change files".into(),
                message: "Arke needs <permission> & more".into(),
            },
            PolicyWords {
                locale: "zh_TW".into(),
                description: "變更檔案".into(),
                message: "需要權限".into(),
            },
        ]);
        assert!(text.contains("<allow_active>auth_admin_keep</allow_active>"));
        assert!(text.contains(">/usr/bin/arke</annotate>"));
        assert!(text.contains(">--admin-helper</annotate>"));
        assert!(text.contains("<message>Arke needs &lt;permission&gt; &amp; more</message>"));
        assert!(text.contains("<description xml:lang=\"zh_TW\">"));
    }

    /// The helper itself, as the user running the tests: says it is ready, runs a request on
    /// temporary folders, sends how it ended, and stops when cancelled or when its input ends.
    #[test]
    fn the_helper_serves_one_request() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // Only the user may change it, whatever their umask.
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(root.join("dest")).unwrap();
        fs::set_permissions(root.join("dest"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(root.join("a.txt"), b"a").unwrap();
        let op = SettledOp::unchecked(FileOp::Copy {
            sources: vec![root.join("a.txt")],
            dest: root.join("dest"),
        });
        let line = encode(&ToHelper::Run(Box::new(request(&op, "").unwrap()))).unwrap();
        // Arke's end stays open while the helper works: its end of input would cancel.
        let (input, mut arke) = io::pipe().unwrap();
        writeln!(arke, "{line}").unwrap();
        let mut output = Vec::new();
        serve(input, &mut output, current_uid()).unwrap();
        drop(arke);
        let reports: Vec<FromHelper> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|l| decode(l).unwrap())
            .collect();
        assert_eq!(reports.first(), Some(&FromHelper::Ready));
        assert_eq!(reports.last(), Some(&FromHelper::Done(Outcome::Done)));
        assert_eq!(fs::read(root.join("dest").join("a.txt")).unwrap(), b"a");

        // Nothing asked: nothing done.
        let mut output = Vec::new();
        serve(io::Cursor::new(Vec::new()), &mut output, current_uid()).unwrap();
        assert_eq!(String::from_utf8(output).unwrap().lines().count(), 1);

        // Not a request.
        let mut output = Vec::new();
        serve(
            io::Cursor::new(b"{\"x\":1}\n".to_vec()),
            &mut output,
            current_uid(),
        )
        .unwrap();
        let last = String::from_utf8(output)
            .unwrap()
            .lines()
            .last()
            .map(str::to_owned);
        assert!(matches!(
            last.as_deref().and_then(decode::<FromHelper>),
            Some(FromHelper::Done(Outcome::Refused { .. }))
        ));
    }
}
