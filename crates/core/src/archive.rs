// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Archives: zip, tar and tar.gz in Rust; 7z in Rust (`sevenz`); RAR and tar.xz/.bz2/.zst through
//! Windows' own libarchive (`system`). Background threads only (heavy file I/O).
//!
//! No RAR decoder is linked: the UnRAR license isn't AGPL-compatible, and libarchive's own RAR
//! reader is only used as the copy Windows ships (archiveint.dll, or tar.exe on older systems).
//! Split sets (`x.7z.001`, `x.zip.001`, and `x.zip` with `x.z01`...) are read as one file (`split`).
//! Every format's entries go through the same `safe_relative_path` and `write_new_file` below, so
//! the rules are the same for all of them, the mark of the web included (`mark`).
//!
//! Looking through an archive like a folder (#515): [`read_tree`] lists everything in it once
//! (`contents`), [`extract_items`] and [`read_item`] take single items out (`take`), and
//! [`change_zip`] changes a zip (`edit`).
//!
//! Safety rules:
//! - Every entry path is rechecked: absolute paths, `..` and drive letters are rejected (zip slip).
//!   Characters Windows forbids become `_`; reserved names (CON, NUL...) get a `_` prefix.
//! - **Existing files are never overwritten**: name clashes are skipped and counted.
//! - Symlinks, hard links and device files are skipped.
//! - Cancellable at any time; already extracted files are kept (as in Explorer) and the caller
//!   reports them.
//!
//! File names: valid UTF-8 is used as is, otherwise the caller's legacy decoder is used (the system
//! ANSI code page on Windows), so names in old non-UTF-8 zips stay readable.

use crate::sort::NameKey;
use rust_i18n::t;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, Write};
use std::ops::ControlFlow;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[cfg(windows)]
mod bsdtar;
mod contents;
mod dates;
mod edit;
#[cfg(windows)]
mod libarchive;
mod mark;
#[cfg(windows)]
mod rar_sums;
mod records;
mod sevenz;
mod split;
mod system;
mod take;
mod zip_parallel;
mod zip_password;
mod zstd;

pub use contents::{
    ArchiveNode, ArchiveStamp, ArchiveTotals, ArchiveTree, LeftOut, NodeId, TreeOptions, read_tree,
};
pub use edit::{ChangeOptions, ChangeSummary, Clash, ZipChange, change_zip, check_replaceable};
#[cfg(all(test, windows))]
pub(crate) use mark::stream as zone_stream;
pub use mark::zone_of;
pub use take::{ItemStart, copy_item, extract_items, extract_to, read_item};

use contents::{Each, Found, FoundKind};
use mark::Mark;
use split::Source;
use take::Wanted;

/// Why an archive could not be extracted, compressed or listed.
///
/// Display is the localized, user-facing message (`archive.*` keys in `core.yml`). Cancellation is
/// not an error: it is reported through `cancelled` in the summaries.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    /// The destination archive already exists; compressing never overwrites.
    #[error("{}", t!("archive.exists", path = .path.display()))]
    Exists {
        /// The existing destination.
        path: PathBuf,
    },
    /// A folder or the archive file could not be created.
    #[error("{}", t!("archive.create_failed", path = .path.display(), error = .source))]
    Create {
        /// What was being created.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// The archive file could not be opened.
    #[error("{}", t!("archive.open_failed", error = .source))]
    Open {
        /// The archive.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// A part of a split archive (`x.7z.002`, `x.z01`...) isn't there.
    #[error("{}", t!("archive.missing_part", name = .path.display()))]
    MissingPart {
        /// The part that is missing.
        path: PathBuf,
    },
    /// An extracted file could not be written.
    #[error("{}", t!("archive.write_failed", path = .path.display(), error = .source))]
    Write {
        /// The file being written.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// An entry's data could not be read from the archive.
    #[error("{}", t!("archive.read_failed", name = .path.display(), error = .source))]
    Read {
        /// Where the entry was being extracted to.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// The file is not a valid zip.
    #[error("{}", t!("archive.not_zip", error = .source))]
    NotZip {
        /// Underlying error.
        #[source]
        source: zip::result::ZipError,
    },
    /// The file is not a valid tar.
    #[error("{}", t!("archive.not_tar", error = .source))]
    NotTar {
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// A zip entry is damaged.
    #[error("{}", t!("archive.corrupt", error = .source))]
    CorruptZip {
        /// Underlying error.
        #[source]
        source: zip::result::ZipError,
    },
    /// A tar entry is damaged.
    #[error("{}", t!("archive.corrupt", error = .source))]
    CorruptTar {
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// The zip writer failed while compressing.
    #[error("{}", t!("archive.zip_failed", error = .source))]
    Zip {
        /// Underlying error.
        #[source]
        source: zip::result::ZipError,
    },
    /// A source file could not be read while compressing.
    #[error("{}", t!("archive.zip_failed", error = .source))]
    ReadSource {
        /// The file being added.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// The zip being created could not be written.
    #[error("{}", t!("archive.zip_failed", error = .source))]
    WriteZip {
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// The file is not a valid 7z archive.
    #[error("{}", t!("archive.not_format", format = "7z", error = .source))]
    NotSevenZip {
        /// Underlying error.
        #[source]
        source: sevenz_rust2::Error,
    },
    /// A 7z entry is damaged (bad CRC, truncated stream...).
    #[error("{}", t!("archive.corrupt", error = .source))]
    CorruptSevenZip {
        /// Underlying error.
        #[source]
        source: sevenz_rust2::Error,
    },
    /// The archive (or an entry in it) is password-protected and no password was given.
    #[error("{}", t!("archive.encrypted"))]
    Encrypted,
    /// The password given doesn't open the archive (or the encrypted data is damaged: the two
    /// can't be told apart).
    #[error("{}", t!("archive.wrong_password"))]
    WrongPassword,
    /// It is password-protected, and the reader Windows has for the format can't decrypt: no
    /// password helps, so none is asked for (#2639).
    #[error("{}", t!("archive.locked", format = .format))]
    Locked {
        /// Format label (`RAR`, `tar.xz`...).
        format: &'static str,
    },
    /// Windows' reader failed on what is in the file: a checksum that doesn't match, or data it
    /// can't decode. It may get this wrong of a file that is fine, so no damage is claimed (#2347).
    #[error("{}", t!("archive.unreadable", format = .format))]
    Unreadable {
        /// Format label (`RAR`).
        format: &'static str,
        /// How the reading failed, for the log.
        #[source]
        source: Box<Self>,
    },
    /// The archive uses a compression method the reader doesn't implement.
    #[error("{}", t!("archive.unsupported_method", method = .method))]
    UnsupportedMethod {
        /// Method name as reported by the decoder.
        method: String,
    },
    /// Windows' libarchive doesn't recognize the file as the expected format.
    #[error("{}", t!("archive.not_format", format = .format, error = .source))]
    NotSystemFormat {
        /// Format label (`RAR`, `tar.xz`...).
        format: &'static str,
        /// What libarchive reported.
        #[source]
        source: SystemReaderError,
    },
    /// Windows' libarchive failed in the middle of the archive.
    #[error("{}", t!("archive.corrupt", error = .source))]
    CorruptSystem {
        /// What libarchive reported.
        #[source]
        source: SystemReaderError,
    },
    /// Neither archiveint.dll nor tar.exe is available, so this format can't be read at all.
    #[error("{}", t!("archive.system_missing", format = .format))]
    SystemReaderMissing {
        /// Format label (`RAR`, `tar.xz`...).
        format: &'static str,
    },
    /// Only the older tar.exe is available and it can't read this file: either the file is damaged
    /// or that tar.exe predates support for the format (Windows 10's has no RAR5, xz or zstd).
    #[error("{}", t!("archive.system_unsupported", format = .format, error = .source))]
    SystemUnsupported {
        /// Format label (`RAR`, `tar.xz`...).
        format: &'static str,
        /// What tar.exe reported.
        #[source]
        source: SystemReaderError,
    },
    /// tar.exe crashed. Its front end converts names to the ANSI code page and crashes on names
    /// that don't fit, so this is reported as a file name problem.
    #[error("{}", t!("archive.system_names"))]
    TarNames {
        /// Exit code and what tar.exe printed.
        #[source]
        source: SystemReaderError,
    },
    /// tar.exe failed for another reason.
    #[error("{}", t!("archive.tar_failed", error = .source))]
    TarFailed {
        /// Exit code and what tar.exe printed.
        #[source]
        source: SystemReaderError,
    },
    /// tar.exe could not be started.
    #[error("{}", t!("archive.run_failed", path = .path.display(), error = .source))]
    RunTar {
        /// tar.exe's path.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// [`list`] was given a stream for a kind that can only be read from a file
    /// ([`ArchiveKind::needs_path`]); use [`list_path`].
    #[error("{}", t!("archive.needs_file", format = .format))]
    NeedsFile {
        /// Format label.
        format: &'static str,
    },
    /// The archive isn't the one its tree was read from any more: something changed it since.
    #[error("{}", t!("archive.changed", name = .path.display()))]
    Changed {
        /// The archive.
        path: PathBuf,
    },
    /// The archive has no such item.
    #[error("{}", t!("archive.not_there", name = .name))]
    NotThere {
        /// What was asked for.
        name: String,
    },
    /// Something by that name is in the zip already.
    #[error("{}", t!("archive.exists", path = .name))]
    ItemExists {
        /// Its path in the zip.
        name: String,
    },
    /// An item of a zip can't have this name.
    #[error("{source}")]
    BadName {
        /// What is wrong with it.
        source: crate::path::NameError,
    },
    /// A folder of a zip was to be moved into itself.
    #[error("{}", t!("archive.into_itself", name = .name))]
    IntoItself {
        /// The folder's path in the zip.
        name: String,
    },
    /// The zip can't be changed. Nothing was.
    #[error("{reason}")]
    Unchangeable {
        /// Why.
        reason: Unchangeable,
    },
    /// The changed zip was written, but couldn't take the original's place (a program has that
    /// open, say). The original is as it was.
    #[error("{}", t!("archive.replace_failed", error = .source))]
    Replace {
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// The changed zip didn't read back as what it should be. The original is as it was.
    #[error("{}", t!("archive.check_failed"))]
    CheckFailed,
}

impl ArchiveError {
    /// The error with `to` in place of `from` where it names something in there: what is made in
    /// one folder on behalf of another is told of by the place the user knows.
    #[must_use]
    pub fn told_of(mut self, from: &Path, to: &Path) -> Self {
        if let Self::Exists { path }
        | Self::Create { path, .. }
        | Self::Write { path, .. }
        | Self::Read { path, .. } = &mut self
            && let Ok(rest) = path.strip_prefix(from)
        {
            *path = if rest.as_os_str().is_empty() {
                to.to_path_buf()
            } else {
                to.join(rest)
            };
        }
        self
    }

    /// The system's error under it, if it comes from one.
    #[must_use]
    pub fn system_error(&self) -> Option<&io::Error> {
        let mut at: Option<&(dyn std::error::Error + 'static)> = Some(self);
        while let Some(error) = at {
            if let Some(io) = error.downcast_ref::<io::Error>() {
                return Some(io);
            }
            at = error.source();
        }
        None
    }
}

/// Why an archive can't be changed. Display is the localized, user-facing message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unchangeable {
    /// Not a zip.
    #[error("{}", t!("archive.fixed_format"))]
    Format,
    /// A set of several files.
    #[error("{}", t!("archive.fixed_split"))]
    Split,
    /// Something comes before the zip in the file: a program that unpacks it, mostly.
    #[error("{}", t!("archive.fixed_program"))]
    Program,
    /// It is signed, and wouldn't be any more.
    #[error("{}", t!("archive.fixed_signed"))]
    Signed,
    /// It has something in it that would be lost.
    #[error("{}", t!("archive.fixed_unknown"))]
    Unknown,
    /// Its files are protected in more than one way, so there is none to add others with.
    #[error("{}", t!("archive.fixed_passwords"))]
    Passwords,
    /// It is in another archive, and what is looked into is a copy of it.
    #[error("{}", t!("archive.fixed_nested"))]
    Nested,
}

impl Unchangeable {
    /// Why an archive called `name` can't be changed, as far as its name tells. `None` for a zip,
    /// which may still have something in it that says no ([`ArchiveTree::changeable`]).
    pub fn by_name(name: &str) -> Option<Self> {
        if byte_split(name).is_some() {
            return Some(Self::Split);
        }
        (archive_kind(name) != Some(ArchiveKind::Zip)).then_some(Self::Format)
    }
}

/// An error reported by Windows' libarchive (archiveint.dll) or by tar.exe.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct SystemReaderError {
    /// libarchive's status code, or tar.exe's exit code.
    pub code: i32,
    /// The message as reported (libarchive's text is English, decoded from the ANSI code page).
    pub message: String,
}

/// Archive format, detected from the file name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveKind {
    /// `.zip` (stored or deflate).
    Zip,
    /// Uncompressed `.tar`.
    Tar,
    /// Gzip-compressed tar (`.tar.gz`, `.tgz`).
    TarGz,
    /// xz-compressed tar (`.tar.xz`, `.txz`), read by Windows' libarchive.
    TarXz,
    /// bzip2-compressed tar (`.tar.bz2`, `.tbz2`, `.tbz`), read by Windows' libarchive.
    TarBz2,
    /// Zstandard-compressed tar (`.tar.zst`, `.tzst`), read by Windows' libarchive.
    TarZst,
    /// `.7z`, decoded in-process (sevenz-rust2).
    SevenZip,
    /// `.rar` (RAR4 and RAR5, and the first volume of a `.partN.rar` set), read by Windows'
    /// libarchive.
    Rar,
}

impl ArchiveKind {
    /// Whether the archive must be read from a file on disk (Windows' libarchive opens files by
    /// path, and multi-volume sets need the sibling files), so [`list_path`] is needed instead of
    /// [`list`].
    pub const fn needs_path(self) -> bool {
        matches!(self, Self::TarXz | Self::TarBz2 | Self::TarZst | Self::Rar)
    }

    /// Short format name for messages.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::Tar => "tar",
            Self::TarGz => "tar.gz",
            Self::TarXz => "tar.xz",
            Self::TarBz2 => "tar.bz2",
            Self::TarZst => "tar.zst",
            Self::SevenZip => "7z",
            Self::Rar => "RAR",
        }
    }
}

/// Supported extensions, longest first (`.tar.gz` must match before `.tar`).
const SUFFIXES: &[(&str, ArchiveKind)] = &[
    (".tar.gz", ArchiveKind::TarGz),
    (".tar.xz", ArchiveKind::TarXz),
    (".tar.bz2", ArchiveKind::TarBz2),
    (".tar.zst", ArchiveKind::TarZst),
    (".tbz2", ArchiveKind::TarBz2),
    (".tzst", ArchiveKind::TarZst),
    (".tgz", ArchiveKind::TarGz),
    (".txz", ArchiveKind::TarXz),
    (".tbz", ArchiveKind::TarBz2),
    (".zip", ArchiveKind::Zip),
    (".tar", ArchiveKind::Tar),
    (".rar", ArchiveKind::Rar),
    (".7z", ArchiveKind::SevenZip),
];

/// Most volumes looked for in a multi-volume RAR set.
const MAX_VOLUMES: u32 = 9999;

/// Case-insensitive suffix match (`get` avoids slicing inside a multibyte char).
fn suffix_len(name: &str) -> Option<(usize, ArchiveKind)> {
    if let Some(split) = byte_split(name) {
        // The set is opened from its first volume; the others aren't offered on their own.
        return (split.number == 1).then_some((split.suffix_len, split.kind));
    }
    let (len, kind) = SUFFIXES.iter().find_map(|(suffix, kind)| {
        let start = name.len().checked_sub(suffix.len())?;
        name.get(start..)?
            .eq_ignore_ascii_case(suffix)
            .then_some((suffix.len(), *kind))
    })?;
    if kind == ArchiveKind::Rar
        && let Some(part) = rar_part(&name[..name.len() - len])
    {
        // libarchive can only read a set from its first volume, so later parts aren't offered;
        // the folder name drops ".part1" too.
        return (part.number == 1).then_some((len + part.suffix_len, kind));
    }
    Some((len, kind))
}

/// The `.001` in `name.7z.001` or `name.zip.001`: 7-Zip's "split to volumes", one archive cut
/// into pieces.
#[derive(Debug, PartialEq, Eq)]
struct ByteSplit {
    kind: ArchiveKind,
    /// Length of `.7z.001`.
    suffix_len: usize,
    /// Length of the name up to the volume number.
    prefix_len: usize,
    /// Number of digits (`001` → 3), kept when naming the next volumes.
    width: usize,
    number: u32,
}

/// A plain `x.001` isn't one: it has to say what the pieces make.
fn byte_split(name: &str) -> Option<ByteSplit> {
    let dot = name.rfind('.')?;
    let digits = &name[dot + 1..];
    if !(3..=6).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let stem = &name[..dot];
    let (inner, kind) = [(".7z", ArchiveKind::SevenZip), (".zip", ArchiveKind::Zip)]
        .into_iter()
        .find(|(inner, _)| {
            stem.len()
                .checked_sub(inner.len())
                .and_then(|start| stem.get(start..))
                .is_some_and(|tail| tail.eq_ignore_ascii_case(inner))
        })?;
    Some(ByteSplit {
        kind,
        suffix_len: inner.len() + 1 + digits.len(),
        prefix_len: dot + 1,
        width: digits.len(),
        number: digits.parse().ok()?,
    })
}

/// The `.partN` in `name.partN.rar` (the stem passed here has `.rar` removed).
#[derive(Debug, PartialEq, Eq)]
struct RarPart {
    /// Length of `.partN`.
    suffix_len: usize,
    /// Number of digits (`part01` → 2), kept when naming the next volumes.
    width: usize,
    number: u32,
}

fn rar_part(stem: &str) -> Option<RarPart> {
    let dot = stem.rfind('.')?;
    let tail = &stem[dot + 1..];
    if !tail.get(..4)?.eq_ignore_ascii_case("part") {
        return None;
    }
    let digits = tail.get(4..)?;
    if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(RarPart {
        suffix_len: stem.len() - dot,
        width: digits.len(),
        number: digits.parse().ok()?,
    })
}

/// Byte range of the last run of ASCII digits in `stem` (at most 9 digits, so it fits a `u64`).
#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "RAR sets open through libarchive, Windows only")
)]
fn last_digit_run(stem: &str) -> Option<(usize, usize)> {
    let bytes = stem.as_bytes();
    let end = bytes.iter().rposition(u8::is_ascii_digit)? + 1;
    let start = bytes[..end]
        .iter()
        .rposition(|b| !b.is_ascii_digit())
        .map_or(0, |i| i + 1);
    (end - start <= 9).then_some((start, end))
}

/// Every volume of the RAR set starting at `first` (`x.part1.rar`, `x.part2.rar`... or the older
/// `x.rar`, `x.r00`, `x.r01`...), in order and stopping at the first missing one. Just `first` for a
/// single-volume archive.
#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "RAR sets open through libarchive, Windows only")
)]
fn rar_volumes(first: &Path) -> Vec<PathBuf> {
    let mut out = vec![first.to_path_buf()];
    let Some(name) = first.file_name().and_then(|n| n.to_str()) else {
        return out;
    };
    let Some(stem) = name.len().checked_sub(4).and_then(|cut| name.get(..cut)) else {
        return out;
    };
    let ext = &name[stem.len()..];
    let next_names: Box<dyn Iterator<Item = String>> = if let Some(part) = rar_part(stem) {
        let base = &stem[..stem.len() - part.suffix_len];
        // Keep the original spelling of ".part" (5 ASCII bytes).
        let word = &stem[base.len()..base.len() + 5];
        Box::new(
            (part.number + 1..=MAX_VOLUMES)
                .map(move |n| format!("{base}{word}{n:0width$}{ext}", width = part.width)),
        )
    } else {
        let old_style = first.with_file_name(format!("{stem}.r00"));
        match last_digit_run(stem) {
            // WinRAR's "last number + 1" naming, only when the old `.r00` set isn't there.
            Some((start, end)) if !old_style.is_file() => {
                let (head, tail) = (&stem[..start], &stem[end..]);
                let width = end - start;
                let number: u64 = stem[start..end].parse().unwrap_or(0);
                Box::new(
                    (number + 1..number + u64::from(MAX_VOLUMES))
                        .map(move |n| format!("{head}{n:0width$}{tail}{ext}")),
                )
            }
            _ => Box::new((0..100).map(move |n| format!("{stem}.r{n:02}"))),
        }
    };
    for next in next_names {
        let path = first.with_file_name(next);
        if !path.is_file() {
            break;
        }
        out.push(path);
    }
    out
}

/// Whether a file can be extracted, by name.
///
/// Only the name: this is for deciding what a row in a listing is, where nothing opens the file.
/// Whatever reads the archive's contents goes by its first bytes instead ([`kind_by_head`]) and
/// takes this as the answer when they say nothing.
pub fn archive_kind(name: &str) -> Option<ArchiveKind> {
    suffix_len(name).map(|(_, kind)| kind)
}

/// How much of the start of a file [`kind_by_head`] wants: the `ustar` mark of a tar is at 257.
pub const HEAD_LEN: usize = 512;

/// The format the first bytes of a file say it is, if they say one: the magic of gzip, xz, bzip2,
/// zstd, zip, 7z and RAR, or the `ustar` mark of a tar. A tar from before that mark (or a format
/// with no magic) says nothing, and the name decides ([`archive_kind`]).
pub fn kind_by_head(head: &[u8]) -> Option<ArchiveKind> {
    let starts = |magic: &[u8]| head.starts_with(magic);
    if starts(&[0x1f, 0x8b, 0x08]) {
        Some(ArchiveKind::TarGz)
    } else if starts(&[0xfd, b'7', b'z', b'X', b'Z', 0]) {
        Some(ArchiveKind::TarXz)
    } else if starts(b"BZh")
        && head
            .get(3)
            .is_some_and(|level| (b'1'..=b'9').contains(level))
    {
        Some(ArchiveKind::TarBz2)
    } else if starts(&[0x28, 0xb5, 0x2f, 0xfd]) {
        Some(ArchiveKind::TarZst)
    } else if starts(b"PK\x03\x04") || starts(b"PK\x05\x06") || starts(b"PK\x07\x08") {
        Some(ArchiveKind::Zip)
    } else if starts(&[b'7', b'z', 0xbc, 0xaf, 0x27, 0x1c]) {
        Some(ArchiveKind::SevenZip)
    } else if starts(b"Rar!\x1a\x07") {
        Some(ArchiveKind::Rar)
    } else if head.get(257..262) == Some(b"ustar".as_slice()) {
        Some(ArchiveKind::Tar)
    } else {
        None
    }
}

/// The format of the open archive `file` (at `path`): what its first bytes say, else `by_name`.
/// This is the one place the format of a file that is read is decided. One read of up to
/// [`HEAD_LEN`] bytes of a file that is about to be read anyway; `file` is rewound to the start.
/// The volumes of a split set (`x.7z.001`) keep their name's format: the set is named for it.
fn kind_of_file(
    file: &mut File,
    path: &Path,
    by_name: ArchiveKind,
) -> Result<ArchiveKind, ArchiveError> {
    let name = path
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    if byte_split(&name).is_some() {
        return Ok(by_name);
    }
    let mut head = [0_u8; HEAD_LEN];
    let mut len = 0;
    while len < HEAD_LEN {
        match file.read(&mut head[len..]) {
            Ok(0) => break,
            Ok(read) => len += read,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            // The open that follows reports what is wrong with the file.
            Err(_) => break,
        }
    }
    file.rewind().map_err(|source| ArchiveError::Open {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(kind_by_head(&head[..len]).unwrap_or(by_name))
}

/// Folder name for "Extract to <name>\": the archive name without its extension.
pub fn folder_name_for(archive_name: &str) -> String {
    let cut = suffix_len(archive_name).map_or(0, |(len, _)| len);
    let stem = archive_name[..archive_name.len() - cut].trim_end_matches(['.', ' ']);
    if stem.is_empty() {
        t!("archive.folder_fallback").into_owned()
    } else {
        stem.to_owned()
    }
}

/// Progress report passed to [`ExtractOptions::progress`] and [`CompressOptions::progress`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtractProgress {
    /// Progress and total (uncompressed size for zip and 7z; compressed bytes read for tar and the
    /// formats read by Windows' libarchive).
    pub done: u64,
    /// Final value of `done` (same unit).
    pub total: u64,
    /// Files written so far.
    pub files: u64,
}

/// Result of [`extract`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtractSummary {
    /// Files extracted.
    pub files: u64,
    /// Folder entries created (or already present).
    pub dirs: u64,
    /// Skipped because the destination already had that name (no overwrite).
    pub skipped_existing: u64,
    /// Skipped as unsafe path or unsupported type (links etc.).
    pub skipped_unsafe: u64,
    /// Stopped by `cancel`; files extracted before that are kept.
    pub cancelled: bool,
}

impl ExtractSummary {
    /// How many entries of the archive this is about.
    const fn met(&self) -> u64 {
        self.files + self.dirs + self.skipped_existing + self.skipped_unsafe
    }
}

/// Callbacks and cancellation for [`extract`] and [`extract_items`].
pub struct ExtractOptions<'a> {
    /// Set from another thread to stop as soon as possible.
    pub cancel: &'a AtomicBool,
    /// Called periodically from the extracting thread.
    pub progress: &'a (dyn Fn(ExtractProgress) + Sync),
    /// Decoder for non-UTF-8 names.
    pub decode_legacy: &'a (dyn Fn(&[u8]) -> String + Sync),
    /// Converts to local (year, month, day, hour, minute, second), as for [`CompressOptions`]: a
    /// zip may have its dates in local time only.
    pub local_time: &'a (dyn Fn(std::time::SystemTime) -> Option<[u16; 6]> + Sync),
    /// For a password-protected zip or 7z (#346); `None` until the user gives one.
    pub password: Option<&'a str>,
    /// Most threads a zip with many files is extracted on, this one included; 1 extracts entry
    /// by entry on this thread. Other formats always use one. The caller passes more only where
    /// writing in parallel pays (solid-state drives).
    pub workers: usize,
    /// Told of each file left alone because something by its name was there already, with the
    /// path it was to have ([`ExtractSummary::skipped_existing`]), from the threads writing.
    pub taken: Option<&'a (dyn Fn(&Path) + Sync)>,
}

/// Extracts into `dest`, creating it if needed. Files get the archive's mark of the web, if it has
/// one (`mark`).
pub fn extract(
    archive: &Path,
    dest: &Path,
    kind: ArchiveKind,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    crate::fs::debug_assert_not_ui_thread("extract", archive);
    fs::create_dir_all(dest).map_err(|source| ArchiveError::Create {
        path: dest.to_path_buf(),
        source,
    })?;
    let mark = Mark::of(archive);
    let places = Places::new(Dest::Folder(dest, &mark), None);
    take_out(archive, kind, &places, opts)
}

/// One pass over an archive, in which every entry that `places` has a place for goes there. This
/// is how everything is extracted and how single items are taken out ([`extract_items`]).
fn take_out(
    archive: &Path,
    kind: ArchiveKind,
    places: &Places<'_>,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    let open_error = |source| ArchiveError::Open {
        path: archive.to_path_buf(),
        source,
    };
    let mut file = File::open(archive).map_err(open_error)?;
    let meta = file.metadata().map_err(open_error)?;
    // `kind` is the name's; the bytes decide (a compressed tar called `x.tar`).
    let kind = kind_of_file(&mut file, archive, kind)?;
    // Entries are asked for by their number, which means nothing in any other archive.
    let changed = || ArchiveError::Changed {
        path: archive.to_path_buf(),
    };
    let (stamp, total) = (ArchiveStamp::of_metadata(&meta), meta.len());
    if places.wanted.is_some_and(|wanted| !wanted.is_of(stamp)) {
        return Err(changed());
    }
    let watch = Watch {
        cancel: opts.cancel,
        tick: &|_| {},
    };
    let summary = match kind {
        ArchiveKind::Zip => {
            let source = Source::open(file, archive, kind)?;
            extract_zip(source, archive, places, opts)
        }
        ArchiveKind::Tar => {
            let counting = CountingReader::new(file, watch);
            let read = counting.read_counter();
            let read = || read.load(Ordering::Relaxed);
            // What isn't taken out is skipped over, not read.
            let mut tar = tar::Archive::new(counting);
            extract_tar(tar.entries_with_seek(), &read, total, None, places, opts)
        }
        ArchiveKind::TarGz => {
            let counting = CountingReader::new(file, watch);
            let read = counting.read_counter();
            let read = || read.load(Ordering::Relaxed);
            let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(counting));
            extract_tar(tar.entries(), &read, total, None, places, opts)
        }
        ArchiveKind::SevenZip => {
            let source = Source::open(file, archive, kind)?;
            sevenz::extract(CountingReader::new(source, watch), places, opts)
        }
        ArchiveKind::TarXz | ArchiveKind::TarBz2 | ArchiveKind::TarZst | ArchiveKind::Rar => {
            // Opened above only to report a missing or locked file the same way for every kind.
            drop(file);
            system::extract(kind, archive, places, opts)
        }
    }
    .map_err(|error| match kind {
        ArchiveKind::Rar => unreadable_rar(error),
        _ => error,
    })?;
    // Every entry asked for comes up once, or this isn't the archive they were listed from.
    let asked = places.wanted.map_or(0, Wanted::count);
    if !summary.cancelled && summary.met() < asked {
        return Err(changed());
    }
    Ok(summary)
}

/// A failure to decode a RAR as [`ArchiveError::Unreadable`]; trouble with the disk, the
/// destination or a password stays as it is.
fn unreadable_rar(error: ArchiveError) -> ArchiveError {
    let decoding = match &error {
        ArchiveError::NotSystemFormat { .. }
        | ArchiveError::CorruptSystem { .. }
        | ArchiveError::NotTar { .. }
        | ArchiveError::CorruptTar { .. }
        | ArchiveError::TarFailed { .. } => true,
        // A failure of the disk has the system's error code; the decoder's and the check's don't.
        ArchiveError::Read { source, .. } => source.raw_os_error().is_none(),
        _ => false,
    };
    if !decoding {
        return error;
    }
    log::warn!("Windows' reader couldn't read a RAR: {error}");
    ArchiveError::Unreadable {
        format: ArchiveKind::Rar.label(),
        source: Box::new(error),
    }
}

/// After extracting into a new folder: when the folder holds exactly one item and it is a folder
/// (an archive with a single top-level folder, #450), moves that folder's contents up into `dest`
/// and removes it, so the result isn't `name\name\`. Archives with several top-level items, or
/// with a single file, are left as they are. Returns whether anything moved. Only call it on a
/// folder that was empty before the extraction, so nothing the user already had is touched.
///
/// Renames only, on one volume, so it costs next to nothing. If it fails part way, everything is
/// still under `dest` (some of it one level down).
pub fn flatten_single_folder(dest: &Path) -> io::Result<bool> {
    let mut items = fs::read_dir(dest)?;
    let Some(only) = items.next().transpose()? else {
        return Ok(false);
    };
    if items.next().is_some() || !only.file_type()?.is_dir() {
        return Ok(false);
    }
    drop(items);
    let mut inner = only.path();
    let inner_name = only.file_name();
    let mut children = Vec::new();
    for child in fs::read_dir(&inner)? {
        children.push(child?.file_name());
    }
    // A child named like its folder (`a\a`) would be in the way of moving it up; the folder
    // steps aside first. Otherwise the folder itself is never renamed, which a scanner holding
    // a file inside could refuse.
    let clash = children
        .iter()
        .any(|c| c.to_string_lossy().to_lowercase() == inner_name.to_string_lossy().to_lowercase());
    if clash {
        let aside = dest.join(format!("{}.arke-flatten", inner_name.to_string_lossy()));
        fs::rename(&inner, &aside)?;
        inner = aside;
    }
    for name in &children {
        fs::rename(inner.join(name), dest.join(name))?;
    }
    fs::remove_dir(&inner)?;
    Ok(true)
}

// ───────────────────────── Compress ─────────────────────────

/// Result of compressing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompressSummary {
    /// Files added.
    pub files: u64,
    /// Folders added.
    pub dirs: u64,
    /// Skipped links and unreadable items.
    pub skipped: u64,
    /// Cancelled by the user (no partial archive is left).
    pub cancelled: bool,
}

/// Callbacks and cancellation for compressing.
pub struct CompressOptions<'a> {
    /// Set from another thread to stop; the partial archive is deleted.
    pub cancel: &'a AtomicBool,
    /// Progress in bytes compressed / total (same `ExtractProgress` type, shared by the toast).
    pub progress: &'a (dyn Fn(ExtractProgress) + Sync),
    /// Converts a modified time to local (year, month, day, hour, minute, second); zip stores local
    /// time.
    pub local_time: &'a (dyn Fn(std::time::SystemTime) -> Option<[u16; 6]> + Sync),
}

/// One item to put in the archive.
enum Entry {
    Dir {
        name: String,
        modified: Option<std::time::SystemTime>,
    },
    File {
        path: PathBuf,
        name: String,
        size: u64,
        modified: Option<std::time::SystemTime>,
    },
}

/// Compresses `sources` (files and folders in one folder) into `dest` (.zip).
///
/// - Writes to `dest.partial` and renames on success; deleted on cancel or failure, so no
///   broken archive is left behind. One already there, left by a crash, stays, and a number is
///   added to the name.
/// - Fails if `dest` exists (no overwrite); the caller picks a unique name first.
/// - Links and junctions are skipped and counted, never followed (no whole drives or cycles).
pub fn compress(
    sources: &[PathBuf],
    dest: &Path,
    opts: &CompressOptions<'_>,
) -> Result<CompressSummary, ArchiveError> {
    crate::fs::debug_assert_not_ui_thread("compress", dest);
    let mut entries = Vec::new();
    let mut skipped = Vec::new();
    for source in sources {
        let Some(name) = source.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        collect(source, &name, &mut entries, &mut skipped, opts.cancel);
    }
    if opts.cancel.load(Ordering::Relaxed) {
        return Ok(CompressSummary {
            skipped: skipped.len() as u64,
            cancelled: true,
            ..CompressSummary::default()
        });
    }
    if dest.exists() {
        return Err(ArchiveError::Exists {
            path: dest.to_path_buf(),
        });
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    let (partial, file) = edit::Temp::create(&options, |n| {
        dest.with_extension(match n {
            0 => "zip.partial".to_owned(),
            n => format!("{n}.zip.partial"),
        })
    })
    // Told by the name the user knows, not by the temporary one.
    .map_err(|(_, source)| ArchiveError::Create {
        path: dest.to_path_buf(),
        source,
    })?;
    let mut adding = Adding::new(total_size(&entries), opts);
    let result = write_zip(file, &entries, &mut adding);
    let summary = CompressSummary {
        files: adding.progress.files,
        dirs: adding.dirs,
        skipped: (skipped.len() + adding.skipped.len()) as u64,
        cancelled: matches!(result, Ok(false)),
    };
    if result? {
        // Made meanwhile, as by another job for the same name.
        if dest.exists() {
            return Err(ArchiveError::Exists {
                path: dest.to_path_buf(),
            });
        }
        fs::rename(&partial.0, dest).map_err(|source| ArchiveError::Create {
            path: dest.to_path_buf(),
            source,
        })?;
    }
    Ok(summary)
}

/// How much content there is in `entries`.
fn total_size(entries: &[Entry]) -> u64 {
    entries
        .iter()
        .map(|e| match e {
            Entry::File { size, .. } => *size,
            Entry::Dir { .. } => 0,
        })
        .sum()
}

/// Lists items under `path` to compress (names `/`-separated, relative to the source's folder).
/// `skipped`: the links and what can't be read.
fn collect(
    path: &Path,
    name: &str,
    out: &mut Vec<Entry>,
    skipped: &mut Vec<PathBuf>,
    cancel: &AtomicBool,
) {
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    // symlink_metadata: don't follow links (junctions and symlinks both count as links).
    let Ok(meta) = fs::symlink_metadata(path) else {
        skipped.push(path.to_path_buf());
        return;
    };
    if meta.file_type().is_symlink() || is_reparse_point(&meta) {
        skipped.push(path.to_path_buf());
        return;
    }
    if meta.is_dir() {
        out.push(Entry::Dir {
            name: format!("{name}/"),
            modified: meta.modified().ok(),
        });
        let Ok(read) = fs::read_dir(path) else {
            skipped.push(path.to_path_buf());
            return;
        };
        let mut children = Vec::new();
        for child in read {
            match child {
                Ok(child) => children.push(child),
                // Not all of it is known, so it isn't all there.
                Err(_) => skipped.push(path.to_path_buf()),
            }
        }
        children.sort_by_key(fs::DirEntry::file_name);
        for child in children {
            let child_name = format!("{name}/{}", child.file_name().to_string_lossy());
            collect(&child.path(), &child_name, out, skipped, cancel);
        }
    } else {
        out.push(Entry::File {
            path: path.to_path_buf(),
            name: name.to_owned(),
            size: meta.len(),
            modified: meta.modified().ok(),
        });
    }
}

#[cfg(windows)]
fn is_reparse_point(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_: &fs::Metadata) -> bool {
    false
}

/// Stores the local modified time (zip format); falls back to the default if conversion fails.
fn with_time(
    options: zip::write::SimpleFileOptions,
    modified: Option<std::time::SystemTime>,
    opts: &CompressOptions<'_>,
) -> zip::write::SimpleFileOptions {
    if let Some([y, mo, d, h, mi, se]) = modified.and_then(|m| (opts.local_time)(m))
        && let (Ok(mo), Ok(d), Ok(h), Ok(mi), Ok(se)) = (
            u8::try_from(mo),
            u8::try_from(d),
            u8::try_from(h),
            u8::try_from(mi),
            u8::try_from(se),
        )
        && let Ok(time) = zip::DateTime::from_date_and_time(y, mo, d, h, mi, se)
    {
        options.last_modified_time(time)
    } else {
        options
    }
}

/// Extensions of formats that are already compressed (images, video, audio, archives, Office and
/// similar zip containers). Deflating them costs time and saves next to nothing, so they are
/// stored. Lowercase, without the dot. PDF is left out on purpose: some are mostly text.
const PRECOMPRESSED: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "avif", "mp4", "m4v", "mkv", "mov", "avi",
    "webm", "wmv", "mp3", "aac", "m4a", "ogg", "opus", "flac", "wma", "zip", "7z", "rar", "gz",
    "tgz", "bz2", "xz", "zst", "lz4", "docx", "xlsx", "pptx", "odt", "ods", "odp", "epub", "jar",
    "apk", "msix", "whl", "nupkg",
];

/// Bytes of a file tried with deflate to see if it is worth compressing.
const SAMPLE_LEN: usize = 64 * 1024;

/// The deflated sample must be at least this much smaller (here 5%) for a file to be deflated.
const MIN_SAVING_PERCENT: usize = 5;

/// The entry's name ends in an extension of an already compressed format.
fn is_precompressed(name: &str) -> bool {
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    PRECOMPRESSED.iter().any(|e| ext.eq_ignore_ascii_case(e))
}

/// Whether deflate saves enough on `sample` (the start of a file) to be worth it.
fn compresses_well(sample: &[u8]) -> bool {
    use flate2::Compression;
    use flate2::write::DeflateEncoder;
    let mut enc = DeflateEncoder::new(Vec::with_capacity(sample.len() / 2), Compression::fast());
    if enc.write_all(sample).is_err() {
        return true;
    }
    let Ok(out) = enc.finish() else {
        return true;
    };
    out.len() * 100 <= sample.len() * (100 - MIN_SAVING_PERCENT)
}

/// Reads the first [`SAMPLE_LEN`] bytes of `src` into `buf` and judges them with
/// [`compresses_well`], then rewinds. Anything that goes wrong answers `true`, which is what
/// happened to every file before.
fn samples_well(src: &mut File, buf: &mut [u8]) -> bool {
    use std::io::{Seek, SeekFrom};
    let len = SAMPLE_LEN.min(buf.len());
    let mut got = 0;
    while got < len {
        match src.read(&mut buf[got..len]) {
            Ok(0) | Err(_) => break,
            Ok(n) => got += n,
        }
    }
    if src.seek(SeekFrom::Start(0)).is_err() {
        return true;
    }
    got == 0 || compresses_well(&buf[..got])
}

/// Writes a whole zip. `false`: cancelled before the end.
fn write_zip(to: File, entries: &[Entry], adding: &mut Adding<'_>) -> Result<bool, ArchiveError> {
    let zip_error = |source| ArchiveError::Zip { source };
    let mut zip = zip::ZipWriter::new(BufWriter::new(to));
    if !adding.add(&mut zip, entries)? {
        return Ok(false);
    }
    let mut out = zip.finish().map_err(zip_error)?;
    out.flush()
        .map_err(|source| ArchiveError::WriteZip { source })?;
    Ok(true)
}

/// How the files put into a zip are encrypted, with which password.
enum Lock {
    Aes(zip::AesMode, Vec<u8>),
    /// The old method, for zips that have it already.
    ZipCrypto(Vec<u8>),
}

/// Puts files and folders into a zip that is being written: a new one, or one that is changed
/// ([`edit`]).
struct Adding<'a> {
    opts: &'a CompressOptions<'a>,
    /// Folders are never encrypted.
    lock: Option<Lock>,
    progress: ExtractProgress,
    /// Folders added.
    dirs: u64,
    /// The files that couldn't be opened, and aren't in the zip.
    skipped: Vec<PathBuf>,
    buf: Vec<u8>,
}

impl<'a> Adding<'a> {
    /// `total`: what the progress ends at.
    fn new(total: u64, opts: &'a CompressOptions<'a>) -> Self {
        Self {
            opts,
            lock: None,
            progress: ExtractProgress {
                total,
                ..ExtractProgress::default()
            },
            dirs: 0,
            skipped: Vec::new(),
            buf: vec![0; 256 * 1024],
        }
    }

    fn cancelled(&self) -> bool {
        self.opts.cancel.load(Ordering::Relaxed)
    }

    /// `false`: cancelled before the end.
    fn add<W: Write + Seek>(
        &mut self,
        zip: &mut zip::ZipWriter<W>,
        entries: &[Entry],
    ) -> Result<bool, ArchiveError> {
        for entry in entries {
            if self.cancelled() {
                return Ok(false);
            }
            match entry {
                Entry::Dir { name, modified } => {
                    let options = with_time(Self::options(), *modified, self.opts);
                    zip.add_directory(name.as_str(), options)
                        .map_err(|source| ArchiveError::Zip { source })?;
                    self.dirs += 1;
                }
                Entry::File {
                    path,
                    name,
                    size,
                    modified,
                } => {
                    let Ok(file) = File::open(path) else {
                        self.skipped.push(path.clone());
                        continue;
                    };
                    let options = Self::options().large_file(*size >= u64::from(u32::MAX));
                    let options = with_time(options, *modified, self.opts);
                    if !self.add_file(zip, (path.as_path(), file), (name, *size), options)? {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }

    fn options() -> zip::write::SimpleFileOptions {
        zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
    }

    /// Adds one file (its path, for messages, and the file itself) under a name; its size is what
    /// it was when it was listed. `false`: cancelled before the end.
    fn add_file<W: Write + Seek>(
        &mut self,
        zip: &mut zip::ZipWriter<W>,
        (path, mut file): (&Path, File),
        (name, size): (&str, u64),
        options: zip::write::SimpleFileOptions,
    ) -> Result<bool, ArchiveError> {
        use zip::unstable::write::FileOptionsExt;
        let stored = is_precompressed(name)
            || (size >= SAMPLE_LEN as u64 && !samples_well(&mut file, &mut self.buf));
        let options = if stored {
            options.compression_method(zip::CompressionMethod::Stored)
        } else {
            options
        };
        let started = match &self.lock {
            None => zip.start_file(name, options),
            Some(Lock::Aes(mode, password)) => {
                zip.start_file(name, options.with_aes_encryption_bytes(*mode, password))
            }
            Some(Lock::ZipCrypto(password)) => {
                FileOptionsExt::with_deprecated_encryption(options, password)
                    .and_then(|options| zip.start_file(name, options))
            }
        };
        started.map_err(|source| ArchiveError::Zip { source })?;
        loop {
            if self.cancelled() {
                return Ok(false);
            }
            let n = file
                .read(&mut self.buf)
                .map_err(|source| ArchiveError::ReadSource {
                    path: path.to_path_buf(),
                    source,
                })?;
            if n == 0 {
                break;
            }
            zip.write_all(&self.buf[..n])
                .map_err(|source| ArchiveError::WriteZip { source })?;
            self.progress.done += n as u64;
            (self.opts.progress)(self.progress);
        }
        self.progress.files += 1;
        Ok(true)
    }
}

/// One item in an archive (for previews).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveItem {
    /// Path in the archive (`/`-separated, no trailing `/` for folders).
    pub path: String,
    /// Uncompressed size in bytes (0 for folders).
    pub size: u64,
    /// Folder entry.
    pub is_dir: bool,
}

/// Archive contents listing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchiveListing {
    /// First `max` items in archive order ([`Self::into_tree_order`] sorts them for display).
    pub items: Vec<ArchiveItem>,
    /// Files counted (all of them only if `complete`).
    pub files: usize,
    /// Folders counted (all of them only if `complete`).
    pub dirs: usize,
    /// Total uncompressed size.
    pub size: u64,
    /// Whether the whole archive was read (tar needs a full read for totals; we stop when there are
    /// too many).
    pub complete: bool,
}

impl ArchiveListing {
    /// Counts `item` and keeps it if fewer than `max` are kept.
    fn push(&mut self, item: ArchiveItem, max: usize) {
        if item.is_dir {
            self.dirs += 1;
        } else {
            self.files += 1;
            self.size = self.size.saturating_add(item.size);
        }
        if self.items.len() < max {
            self.items.push(item);
        }
    }

    /// Whether streaming listers should stop (the totals are then incomplete).
    const fn is_full(&self, max: usize) -> bool {
        self.files + self.dirs >= max
    }

    /// Puts the kept items in tree order, like File Explorer's folder tree: each folder right
    /// before its contents, folders before files at every level, names in natural order. Archives
    /// store entries in whatever order they were added (often a folder's files before the folder
    /// itself, or no folder records at all), so folders that only appear in paths are added too.
    #[must_use]
    pub fn into_tree_order(mut self) -> Self {
        let mut known: std::collections::HashSet<String> = self
            .items
            .iter()
            .filter(|i| i.is_dir)
            .map(|i| i.path.clone())
            .collect();
        let mut implied = Vec::new();
        for item in &self.items {
            let mut end = 0;
            while let Some(slash) = item.path[end..].find('/') {
                end += slash;
                let parent = &item.path[..end];
                if !parent.is_empty() && known.insert(parent.to_owned()) {
                    implied.push(ArchiveItem {
                        path: parent.to_owned(),
                        size: 0,
                        is_dir: true,
                    });
                }
                end += 1;
            }
        }
        self.dirs += implied.len();
        self.items.extend(implied);
        // Each name's key is made once, however many paths it is in.
        let mut made = std::collections::HashMap::<String, NameKey>::new();
        let mut keyed: Vec<(Vec<NameKey>, ArchiveItem)> = self
            .items
            .into_iter()
            .map(|item| {
                let parts = item
                    .path
                    .split('/')
                    .map(|part| {
                        made.entry(part.to_owned())
                            .or_insert_with(|| NameKey::new(part))
                            .clone()
                    })
                    .collect();
                (parts, item)
            })
            .collect();
        keyed.sort_by(|(a, x), (b, y)| tree_cmp(a, x, b, y));
        self.items = keyed.into_iter().map(|(_, item)| item).collect();
        self
    }
}

/// Tree order of two archive items, given the keys of their path components: folders first at
/// each level, then by name as the file list has them.
fn tree_cmp(a: &[NameKey], x: &ArchiveItem, b: &[NameKey], y: &ArchiveItem) -> std::cmp::Ordering {
    let x_raw: Vec<&str> = x.path.split('/').collect();
    let y_raw: Vec<&str> = y.path.split('/').collect();
    for (k, (pa, pb)) in a.iter().zip(b).enumerate() {
        // A component is a folder when more follow it, or when it ends a folder's own path.
        let a_dir = k + 1 < a.len() || x.is_dir;
        let b_dir = k + 1 < b.len() || y.is_dir;
        let order = b_dir
            .cmp(&a_dir)
            .then_with(|| pa.cmp(pb))
            .then_with(|| x_raw[k].cmp(y_raw[k]));
        if order.is_ne() {
            return order;
        }
    }
    // One path contains the other: the folder comes before what's in it.
    a.len().cmp(&b.len())
}

/// A raw entry name for display: UTF-8 or the legacy code page, `/`-separated, no trailing `/`.
fn display_name(raw: &[u8], decode_legacy: &dyn Fn(&[u8]) -> String) -> String {
    let name = match std::str::from_utf8(raw) {
        Ok(s) => s.to_owned(),
        Err(_) => decode_legacy(raw),
    };
    name.replace('\\', "/").trim_end_matches('/').to_owned()
}

/// An entry name as one line of text: each control character (a line feed, a tab...) shows as a
/// space (#1955). Only for drawing; the entry's own name and path keep the characters.
pub fn one_line(name: &str) -> std::borrow::Cow<'_, str> {
    if name.chars().any(char::is_control) {
        name.chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
            .into()
    } else {
        name.into()
    }
}

/// Lists an archive file of any kind without extracting it; see [`list`].
pub fn list_path(
    kind: ArchiveKind,
    path: &Path,
    max: usize,
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> Result<ArchiveListing, ArchiveError> {
    crate::fs::debug_assert_not_ui_thread("list_path", path);
    let mut file = File::open(path).map_err(|source| ArchiveError::Open {
        path: path.to_path_buf(),
        source,
    })?;
    // `kind` is the name's; the bytes decide (a compressed tar called `x.tar`).
    let kind = kind_of_file(&mut file, path, kind)?;
    if kind.needs_path() {
        // Windows' libarchive opens the file itself (and its other volumes).
        drop(file);
        return system::list(kind, path, max, decode_legacy);
    }
    // Split sets are read as one file. The other kinds go through `Source` too, so the zip and 7z
    // readers aren't compiled a second time for a plain file.
    let source = if matches!(kind, ArchiveKind::Zip | ArchiveKind::SevenZip) {
        Source::open(file, path, kind)?
    } else {
        Source::Plain(file)
    };
    list(kind, BufReader::new(source), max, decode_legacy)
}

/// Lists archive contents without extracting. zip and 7z read only their directory; tar
/// stops at item `max`. Kinds that [need a path](ArchiveKind::needs_path) fail with
/// [`ArchiveError::NeedsFile`]; use [`list_path`] for those.
pub fn list(
    kind: ArchiveKind,
    reader: impl Read + io::Seek + 'static,
    max: usize,
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> Result<ArchiveListing, ArchiveError> {
    let name = |raw: &[u8]| display_name(raw, decode_legacy);
    let mut listing = ArchiveListing::default();
    let push = |listing: &mut ArchiveListing, item: ArchiveItem| listing.push(item, max);
    match kind {
        ArchiveKind::Zip => {
            let mut zip =
                zip::ZipArchive::new(reader).map_err(|source| ArchiveError::NotZip { source })?;
            for i in 0..zip.len() {
                let entry = zip
                    .by_index_raw(i)
                    .map_err(|source| ArchiveError::CorruptZip { source })?;
                let item = ArchiveItem {
                    path: name(entry.name_raw()),
                    size: entry.size(),
                    is_dir: entry.is_dir(),
                };
                push(&mut listing, item);
            }
            listing.complete = true;
        }
        ArchiveKind::Tar => return list_tar(reader, max, decode_legacy),
        ArchiveKind::TarGz => {
            return list_tar(flate2::read::GzDecoder::new(reader), max, decode_legacy);
        }
        ArchiveKind::SevenZip => return sevenz::list(reader, max, decode_legacy),
        ArchiveKind::TarXz | ArchiveKind::TarBz2 | ArchiveKind::TarZst | ArchiveKind::Rar => {
            return Err(ArchiveError::NeedsFile {
                format: kind.label(),
            });
        }
    }
    Ok(listing)
}

/// The [`ArchiveListing`] of what `scan` goes through: its first `max` items. `count_all`: the rest
/// is still counted, which costs nothing in a format with a directory.
fn shortlist(
    max: usize,
    count_all: bool,
    decode_legacy: &dyn Fn(&[u8]) -> String,
    scan: impl FnOnce(Each<'_>) -> Result<(), ArchiveError>,
) -> Result<ArchiveListing, ArchiveError> {
    let mut listing = ArchiveListing {
        complete: true,
        ..ArchiveListing::default()
    };
    scan(&mut |found: Found<'_>| {
        if !count_all && listing.is_full(max) {
            listing.complete = false;
            return ControlFlow::Break(());
        }
        let item = ArchiveItem {
            path: display_name(found.name, decode_legacy),
            size: found.size,
            is_dir: found.kind == FoundKind::Folder,
        };
        listing.push(item, max);
        ControlFlow::Continue(())
    })?;
    Ok(listing)
}

/// Lists a tar stream, stopping at item `max`.
fn list_tar(
    reader: impl Read,
    max: usize,
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> Result<ArchiveListing, ArchiveError> {
    let mut archive = tar::Archive::new(reader);
    shortlist(max, false, decode_legacy, |each| {
        scan_tar(archive.entries(), each)
    })
}

/// Goes through the entries of a tar.
fn scan_tar<R: Read>(
    entries: io::Result<tar::Entries<'_, R>>,
    each: Each<'_>,
) -> Result<(), ArchiveError> {
    let entries = entries.map_err(|source| ArchiveError::NotTar { source })?;
    for (index, entry) in entries.enumerate() {
        let entry = entry.map_err(|source| ArchiveError::CorruptTar { source })?;
        let kind = match entry.header().entry_type() {
            tar::EntryType::Directory => FoundKind::Folder,
            tar::EntryType::Regular | tar::EntryType::Continuous => FoundKind::File,
            tar::EntryType::XGlobalHeader | tar::EntryType::XHeader => FoundKind::Other,
            _ => FoundKind::Link,
        };
        let name = entry.path_bytes();
        let found = Found {
            index,
            name: &name,
            kind,
            size: entry.size(),
            packed: None,
            modified: tar_date(entry.header()),
            encrypted: false,
            crc32: None,
            method: None,
        };
        if each(found).is_break() {
            break;
        }
    }
    Ok(())
}

/// The date of a tar's entry.
fn tar_date(header: &tar::Header) -> Option<std::time::SystemTime> {
    let secs = i64::try_from(header.mtime().ok()?).ok()?;
    dates::from_unix(secs, 0)
}

/// Turns a name inside an archive into a safe relative path; `None` if unsafe.
pub fn safe_relative_path(raw: &[u8], decode_legacy: &dyn Fn(&[u8]) -> String) -> Option<PathBuf> {
    let name = match std::str::from_utf8(raw) {
        Ok(s) => s.to_owned(),
        Err(_) => decode_legacy(raw),
    };
    if name.contains('\0') {
        return None;
    }
    let unified = name.replace('\\', "/");
    if unified.starts_with('/') {
        return None;
    }
    let mut out = PathBuf::new();
    for part in unified.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            // A drive letter or alternate data stream (`C:`, `a:stream`) would escape the
            // destination on Windows.
            p if p.len() >= 2 && p.as_bytes()[1] == b':' && out.as_os_str().is_empty() => {
                return None;
            }
            p => out.push(sanitize_component(p)),
        }
    }
    if out.as_os_str().is_empty() {
        return None;
    }
    // Final check: plain relative components only.
    out.components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then_some(out)
}

fn sanitize_component(part: &str) -> String {
    let mut s: String = part
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    while s.ends_with(['.', ' ']) {
        s.pop();
    }
    if s.is_empty() {
        s.push('_');
    }
    if crate::path::validate_file_name(&s).is_err() {
        // Only reserved names (CON, NUL, COM1...) are left.
        s.insert(0, '_');
    }
    s
}

fn cancelled(opts: &ExtractOptions<'_>) -> bool {
    opts.cancel.load(Ordering::Relaxed)
}

/// What became of one file of an archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Written {
    Done,
    /// Something by that name was there already; it is left alone.
    Exists,
    /// The job was cancelled partway; the part written is gone again.
    Cancelled,
}

impl Written {
    /// Counts it in `summary` (a cancelled file counts as neither).
    pub(super) const fn count(self, summary: &mut ExtractSummary) {
        match self {
            Self::Done => summary.files += 1,
            Self::Exists => summary.skipped_existing += 1,
            Self::Cancelled => {}
        }
    }
}

/// Where what is taken out of an archive goes.
#[derive(Clone, Copy)]
enum Dest<'a> {
    /// Into this folder, the files with this mark.
    Folder(&'a Path, &'a Mark),
    /// Each item to a path of its own: what goes to `rel` goes exactly there.
    Placed(take::Placing<'a>),
    /// The start of one file, kept in memory.
    Memory(&'a take::Head),
    /// One file, handed on piece by piece.
    Stream(&'a (dyn Fn(&[u8]) -> io::Result<()> + Sync)),
}

impl<'a> Dest<'a> {
    /// The folder the paths of the items start from; `None` when nothing goes to the disk.
    fn folder(self) -> Option<&'a Path> {
        match self {
            Self::Folder(dest, _) => Some(dest),
            Self::Placed(_) => Some(Path::new("")),
            Self::Memory(_) | Self::Stream(_) => None,
        }
    }

    /// What the files written there get.
    fn mark(self) -> &'a Mark {
        match self {
            Self::Folder(_, mark) => mark,
            Self::Placed(placing) => placing.mark,
            Self::Memory(_) | Self::Stream(_) => &mark::NO_MARK,
        }
    }

    /// Call once a file is at `path`, complete.
    fn placed(self, path: &Path) {
        if let Self::Placed(placing) = self {
            (placing.placed)(path);
        }
    }

    /// What messages call the item that goes to `rel`.
    fn path(self, rel: &Path) -> PathBuf {
        self.folder()
            .map_or_else(|| rel.to_path_buf(), |dest| dest.join(rel))
    }

    fn make_folder(self, rel: &Path) -> Result<(), ArchiveError> {
        let Some(dest) = self.folder() else {
            return Ok(());
        };
        let path = dest.join(rel);
        fs::create_dir_all(&path).map_err(|source| ArchiveError::Create { path, source })
    }

    /// Puts a file there; see [`write_new_file`].
    fn write(
        self,
        rel: &Path,
        reader: impl Read,
        expected: Option<u64>,
        modified: Option<std::time::SystemTime>,
        on_bytes: &mut dyn FnMut(u64),
        opts: &ExtractOptions<'_>,
    ) -> Result<Written, ArchiveError> {
        let new = (expected, modified, self.mark());
        match self {
            Self::Folder(dest, _) => write_new_file(&dest.join(rel), reader, new, on_bytes, opts),
            Self::Placed(_) => {
                let written = write_new_file(rel, reader, new, on_bytes, opts)?;
                if written == Written::Done {
                    self.placed(rel);
                }
                Ok(written)
            }
            Self::Memory(head) => head.fill(rel, reader, expected, on_bytes, opts),
            Self::Stream(pour) => take::pour_all(rel, reader, expected, pour, on_bytes, opts),
        }
    }

    /// Call once everything is taken out.
    fn set_folder_dates(self, folders: &[(PathBuf, std::time::SystemTime)]) {
        if let Some(dest) = self.folder() {
            dates::set_folders(dest, folders);
        }
    }
}

/// What a pass over an archive does with one of its entries.
enum Place {
    /// It goes here, below the destination.
    At(PathBuf),
    /// It wasn't asked for.
    Skip,
    /// It has no safe name, or a link is in the way.
    Unsafe,
}

/// Where entries go in a destination that may hold things already: never into or over a link that
/// is there. The destination itself may be one.
struct Places<'a> {
    dest: Dest<'a>,
    /// The entries to take out, and where to; every one, by its own name, when `None`.
    wanted: Option<&'a Wanted<'a>>,
    /// What the destination held at the start, ASCII lowercase: an entry under any other name
    /// needs no look at the disk.
    there: std::collections::HashSet<String>,
    /// The last folder found to be no link, so its other entries only look at themselves.
    plain: std::cell::RefCell<Option<PathBuf>>,
    /// The folders made, with the dates they are to get.
    folders: std::cell::RefCell<Vec<(PathBuf, std::time::SystemTime)>>,
}

impl<'a> Places<'a> {
    fn new(dest: Dest<'a>, wanted: Option<&'a Wanted<'a>>) -> Self {
        let there = match dest {
            Dest::Folder(dest, _) => fs::read_dir(dest).map_or_default(|items| {
                items
                    .flatten()
                    .map(|item| item.file_name().to_string_lossy().to_ascii_lowercase())
                    .collect()
            }),
            Dest::Placed(_) | Dest::Memory(_) | Dest::Stream(_) => std::collections::HashSet::new(),
        };
        Self {
            dest,
            wanted,
            there,
            plain: std::cell::RefCell::default(),
            folders: std::cell::RefCell::default(),
        }
    }

    /// Everything goes into the folder `dest`, without a mark.
    #[cfg(all(test, windows))]
    fn everything(dest: &'a Path) -> Self {
        Self::new(Dest::Folder(dest, &mark::NO_MARK), None)
    }

    /// Where entry `index` goes, whose name is `raw`: where it was asked to, or to its
    /// [`safe_relative_path`].
    fn place(&self, index: usize, raw: &[u8], decode_legacy: &dyn Fn(&[u8]) -> String) -> Place {
        let rel = match self.wanted {
            None => safe_relative_path(raw, decode_legacy),
            Some(wanted) => match wanted.place(index) {
                Some(rel) => Some(rel.to_path_buf()),
                None => return Place::Skip,
            },
        };
        rel.filter(|rel| self.clear(rel))
            .map_or(Place::Unsafe, Place::At)
    }

    /// One past the last entry that is asked for: an archive read from front to back isn't read
    /// any further.
    fn end(&self) -> usize {
        self.wanted.map_or(usize::MAX, Wanted::end)
    }

    /// Whether nothing on the way to `rel` is a link.
    fn clear(&self, rel: &Path) -> bool {
        let Dest::Folder(dest, _) = self.dest else {
            return true;
        };
        let Some(first) = rel.iter().next().map(|n| n.to_string_lossy()) else {
            return true;
        };
        // Windows finds an item by its short name (`LONGNA~1`) too, and has case rules of its own
        // for other letters: those are looked up.
        let listed = first.is_ascii() && !first.contains('~');
        if listed && !self.there.contains(&first.to_ascii_lowercase()) {
            return true;
        }
        let link = |path: &Path| fs::symlink_metadata(path).map(|m| m.is_symlink());
        let parent = rel.parent().unwrap_or(rel);
        if self.plain.borrow().as_deref() != Some(parent) {
            let mut at = dest.to_path_buf();
            for name in parent {
                at.push(name);
                match link(&at) {
                    Ok(true) => return false,
                    Ok(false) => {}
                    // Not there yet, so nothing below it is either.
                    Err(_) => return true,
                }
            }
            *self.plain.borrow_mut() = Some(parent.to_path_buf());
        }
        !link(&dest.join(rel)).unwrap_or(false)
    }

    /// Whether the folder `rel` is one the extraction makes: nothing was there by the name of the
    /// topmost folder it is in (or it is itself).
    fn makes(&self, rel: &Path) -> bool {
        rel.iter().next().is_some_and(|first| {
            let first = first.to_string_lossy().to_ascii_lowercase();
            !self.there.contains(&first)
        })
    }

    /// The folder `rel` gets this date at the end ([`Self::set_folder_dates`]), unless it was
    /// there before.
    fn date_folder(&self, rel: PathBuf, modified: Option<std::time::SystemTime>) {
        if let Some(time) = modified.filter(|_| self.makes(&rel)) {
            self.folders.borrow_mut().push((rel, time));
        }
    }

    /// Call once everything is extracted.
    fn set_folder_dates(&self) {
        self.dest.set_folder_dates(&self.folders.borrow());
    }
}

/// How much room is left for the user on the drive holding an existing folder. Core can't ask the
/// system, so the app says how ([`set_free_space`]); not knowing never stops an extraction.
static FREE_SPACE: std::sync::OnceLock<fn(&Path) -> Option<u64>> = std::sync::OnceLock::new();

/// Tells extraction how to learn the room left on a drive (the app, once at startup).
pub fn set_free_space(free_space: fn(&Path) -> Option<u64>) {
    let _ = FREE_SPACE.set(free_space);
}

/// Room an extraction leaves on its drive: it stops rather than fill the drive, which would leave
/// Windows and every other program without room.
const SPACE_RESERVE: u64 = 256 * 1024 * 1024;
/// How often the room left is asked about while writing: each thread after this many bytes,
/// whichever entries they went to. Asking for every one of many small files would slow them down.
const SPACE_CHECK_EVERY: u64 = 64 * 1024 * 1024;

thread_local! {
    /// Bytes this thread wrote since it last asked about the room left.
    static SINCE_SPACE_CHECK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Whether the drive holding `dir` has room for `more` bytes and [`SPACE_RESERVE`] besides;
/// `true` when that isn't known.
fn has_room(dir: &Path, more: u64) -> bool {
    FREE_SPACE
        .get()
        .and_then(|free_space| free_space(dir))
        .is_none_or(|free| free >= more.saturating_add(SPACE_RESERVE))
}

/// Call before writing `n` bytes more to the drive holding `dir`: fails once they would leave it
/// without room. Asks only now and then ([`SPACE_CHECK_EVERY`]).
fn room_for(dir: &Path, n: u64) -> io::Result<()> {
    let since = SINCE_SPACE_CHECK.get() + n;
    if since < SPACE_CHECK_EVERY {
        SINCE_SPACE_CHECK.set(since);
        return Ok(());
    }
    SINCE_SPACE_CHECK.set(0);
    if has_room(dir, 0) {
        Ok(())
    } else {
        Err(disk_full())
    }
}

/// The system's "disk full" error, in the system's words.
fn disk_full() -> io::Error {
    /// `ERROR_DISK_FULL` on Windows, `ENOSPC` elsewhere.
    const DISK_FULL: i32 = if cfg!(windows) { 112 } else { 28 };
    io::Error::from_raw_os_error(DISK_FULL)
}

/// Writes a file, skipping it if the destination exists. `expected`: the entry's size, when the
/// archive states it reliably; fewer bytes means it broke off, more that it isn't what it says.
/// Stops when the drive would be left without room ([`has_room`]). `modified`: the entry's date.
/// `mark`: the mark of the web it gets once it is complete, before its date is set; one that is
/// cancelled or fails has none, and goes.
fn write_new_file(
    path: &Path,
    mut reader: impl Read,
    (expected, modified, mark): (Option<u64>, Option<std::time::SystemTime>, &Mark),
    on_bytes: &mut dyn FnMut(u64),
    opts: &ExtractOptions<'_>,
) -> Result<Written, ArchiveError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| ArchiveError::Create {
            path: parent.to_path_buf(),
            source,
        })?;
        // A big entry is asked about before it starts; smaller ones as they are written.
        if expected.is_some_and(|size| size >= SPACE_CHECK_EVERY)
            && !has_room(parent, expected.unwrap_or(0))
        {
            return Err(ArchiveError::Write {
                path: path.to_path_buf(),
                source: disk_full(),
            });
        }
    }
    // create_new: atomic create-if-absent, never overwrites the user's file.
    let file = match File::options().write(true).create_new(true).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if let Some(taken) = opts.taken {
                taken(path);
            }
            return Ok(Written::Exists);
        }
        Err(source) => {
            return Err(ArchiveError::Write {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let copied = copy_entry(&file, path, &mut reader, expected, on_bytes, opts);
    if matches!(copied, Ok(true)) {
        // Writing the mark changes the date, which is set after it.
        mark.put(path);
        dates::set_file(&file, modified);
    }
    drop(file);
    match copied {
        Ok(true) => Ok(Written::Done),
        // Cancelled partway, or the archive broke off (an old tar.exe stops at a RAR entry it
        // can't decode): the half-written file would look like the real one, so it goes (#229).
        // `create_new` above made it, so it was never the user's.
        Ok(false) => {
            let _ = fs::remove_file(path);
            Ok(Written::Cancelled)
        }
        Err(e) => {
            let _ = fs::remove_file(path);
            Err(e)
        }
    }
}

/// Copies one entry into the new `file`. `Ok(false)`: cancelled before the end.
fn copy_entry(
    file: &File,
    path: &Path,
    reader: &mut impl Read,
    expected: Option<u64>,
    on_bytes: &mut dyn FnMut(u64),
    opts: &ExtractOptions<'_>,
) -> Result<bool, ArchiveError> {
    let mut out = BufWriter::new(file);
    let mut buf = vec![0u8; 256 * 1024];
    let mut written = 0u64;
    let dir = path.parent().unwrap_or(path);
    loop {
        if cancelled(opts) {
            return Ok(false);
        }
        let n = match reader.read(&mut buf) {
            Ok(n) => n,
            // The reader may have noticed first.
            Err(_) if cancelled(opts) => return Ok(false),
            Err(source) => {
                return Err(ArchiveError::Read {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        if n == 0 {
            break;
        }
        if expected.is_some_and(|size| written + n as u64 > size) {
            return Err(ArchiveError::Read {
                path: path.to_path_buf(),
                source: io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the item is bigger than the archive says",
                ),
            });
        }
        room_for(dir, n as u64)
            .and_then(|()| out.write_all(&buf[..n]))
            .map_err(|source| ArchiveError::Write {
                path: path.to_path_buf(),
                source,
            })?;
        written += n as u64;
        on_bytes(n as u64);
    }
    // A tar stream that ends early just reads as the end of the entry.
    if expected.is_some_and(|size| written < size) {
        return Err(ArchiveError::Read {
            path: path.to_path_buf(),
            source: io::ErrorKind::UnexpectedEof.into(),
        });
    }
    out.flush().map_err(|source| ArchiveError::Write {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(true)
}

/// What the first pass learns about a zip entry, from the central directory alone.
#[derive(Default)]
struct ZipEntryInfo {
    /// Its number in the zip.
    index: usize,
    /// Needs the password (folders never do).
    encrypted: bool,
    /// The password, once it is known to open it.
    password: Option<Arc<[u8]>>,
    /// Its compression method's id, to name one Arke can't read.
    method: u16,
    /// Where it goes under the destination; `None` for a name that isn't safe.
    rel: Option<PathBuf>,
    /// A folder entry.
    dir: bool,
    /// ... of a folder that isn't there before the extraction ([`Places::makes`]).
    makes: bool,
}

/// What became of one zip entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ZipOutcome {
    /// Unsafe name or a link: skipped.
    Unsafe,
    /// A folder, made (or already there), and the date it is to get.
    Dir(Option<std::time::SystemTime>),
    File(Written),
}

impl ZipOutcome {
    const fn count(self, summary: &mut ExtractSummary) {
        match self {
            Self::Unsafe => summary.skipped_unsafe += 1,
            Self::Dir(_) => summary.dirs += 1,
            Self::File(written) => written.count(summary),
        }
    }

    /// The folder of entry `info` and the date it is to get, for [`dates::set_folders`].
    fn folder_date(self, info: &ZipEntryInfo) -> Option<(PathBuf, std::time::SystemTime)> {
        match self {
            Self::Dir(Some(time)) => Some((info.rel.clone()?, time)),
            _ => None,
        }
    }
}

fn extract_zip(
    source: Source,
    archive: &Path,
    places: &Places<'_>,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    let reopen = source.reopen_handle(archive);
    let mut zip = zip::ZipArchive::new(BufReader::new(source))
        .map_err(|source| ArchiveError::NotZip { source })?;
    let mut progress = ExtractProgress::default();
    let info = |index: usize| {
        let Ok(entry) = zip.by_index_data(index) else {
            return ZipEntryInfo {
                index,
                ..ZipEntryInfo::default()
            };
        };
        progress.total = progress.total.saturating_add(entry.size());
        let rel = match places.place(index, entry.name_raw(), opts.decode_legacy) {
            Place::At(rel) => Some(rel),
            Place::Skip | Place::Unsafe => None,
        };
        ZipEntryInfo {
            index,
            encrypted: entry.encrypted() && !entry.is_dir(),
            password: None,
            method: zip_method(&entry),
            dir: entry.is_dir(),
            makes: entry.is_dir() && rel.as_ref().is_some_and(|rel| places.makes(rel)),
            rel,
        }
    };
    // Any entry can be gone to at once, so the ones not asked for aren't even looked at.
    let mut entries: Vec<ZipEntryInfo> = match places.wanted {
        None => (0..zip.len()).map(info).collect(),
        Some(wanted) => wanted.entries().map(info).collect(),
    };
    // A password-protected entry: ask for the password instead of calling the archive damaged
    // (#282), and check it against every such entry (each has its own check value, read without
    // decoding anything) before anything is written, so a mixed archive isn't left half extracted.
    let locked: Vec<(usize, u16)> = entries
        .iter()
        .filter(|e| e.encrypted)
        .map(|e| (e.index, e.method))
        .collect();
    if !locked.is_empty() {
        let password = opts.password.ok_or(ArchiveError::Encrypted)?;
        let password: Arc<[u8]> = zip_password::find(&mut zip, &locked, password)?.into();
        for entry in entries.iter_mut().filter(|e| e.encrypted) {
            entry.password = Some(Arc::clone(&password));
        }
    }
    (opts.progress)(progress);
    let dest = places.dest;
    let workers = zip_parallel::workers(&entries, opts.workers);
    if workers > 1 {
        return zip_parallel::extract(zip, &reopen, &entries, dest, opts, progress, workers);
    }
    let mut summary = ExtractSummary::default();
    let mut folders = Vec::new();
    for info in &entries {
        if cancelled(opts) {
            summary.cancelled = true;
            return Ok(summary);
        }
        let mut on_bytes = |n: u64| {
            progress.done = progress.done.saturating_add(n);
            (opts.progress)(progress);
        };
        let outcome = extract_zip_entry(&mut zip, info, dest, opts, &mut on_bytes)?;
        outcome.count(&mut summary);
        folders.extend(outcome.folder_date(info));
        progress.files = summary.files;
    }
    dest.set_folder_dates(&folders);
    summary.cancelled = cancelled(opts);
    Ok(summary)
}

/// Extracts the entry of `zip` described by `info` under `dest`. The same for one thread and for
/// several (`zip_parallel`).
fn extract_zip_entry<R: Read + io::Seek>(
    zip: &mut zip::ZipArchive<R>,
    info: &ZipEntryInfo,
    dest: Dest<'_>,
    opts: &ExtractOptions<'_>,
    on_bytes: &mut dyn FnMut(u64),
) -> Result<ZipOutcome, ArchiveError> {
    let (i, encrypted) = (info.index, info.encrypted);
    // zstd is decoded here, from the raw bytes (`zstd.rs`); encrypted, it is left to the
    // zip crate, which says it can't.
    let zstd = info.method == zstd::ZIP_ZSTD && !encrypted;
    let entry = match &info.password {
        Some(password) => zip.by_index_decrypt(i, password),
        None if zstd => zip.by_index_raw(i),
        None => zip.by_index(i),
    };
    let mut entry = entry.map_err(|source| zip_error(source, encrypted, info.method))?;
    let Some(rel) = &info.rel else {
        return Ok(ZipOutcome::Unsafe);
    };
    if entry.is_symlink() {
        return Ok(ZipOutcome::Unsafe);
    }
    let modified = dates::of_zip(&entry, opts.local_time);
    if entry.is_dir() {
        dest.make_folder(rel)?;
        return Ok(ZipOutcome::Dir(modified.filter(|_| info.makes)));
    }
    let size = Some(entry.size());
    let written = if zstd {
        let (packed, crc) = (entry.compressed_size(), entry.crc32());
        match zstd::ZstdEntry::new(&mut entry, packed, crc) {
            Ok(mut file) => dest.write(rel, &mut file, size, modified, on_bytes, opts),
            Err(source) => Err(ArchiveError::Read {
                path: dest.path(rel),
                source,
            }),
        }
    } else {
        dest.write(rel, &mut entry, size, modified, on_bytes, opts)
    };
    // ZipCrypto's check value is one byte: one wrong password in 256 passes it and decodes
    // to garbage, which fails here (bad data or CRC).
    let written = match written {
        // The zip crate says it can't decode a method only once it is read.
        Err(ArchiveError::Read { source, .. }) if source.kind() == io::ErrorKind::Unsupported => {
            Err(ArchiveError::UnsupportedMethod {
                method: zip_method_name(info.method),
            })
        }
        Err(ArchiveError::Read { .. }) if encrypted => Err(ArchiveError::WrongPassword),
        written => written,
    };
    Ok(ZipOutcome::File(written?))
}

/// Maps a zip error for an entry (`encrypted`: a password was needed for it; `method`: its
/// compression method's id).
fn zip_error(source: zip::result::ZipError, encrypted: bool, method: u16) -> ArchiveError {
    use zip::result::ZipError;
    match source {
        ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED) => ArchiveError::Encrypted,
        ZipError::InvalidPassword => ArchiveError::WrongPassword,
        // A method Arke doesn't decode (old PKZIP ones, JPEG, WavPack...): said so by name, not
        // called damage, so the app can offer another program (#341).
        ZipError::UnsupportedArchive(_) => ArchiveError::UnsupportedMethod {
            method: zip_method_name(method),
        },
        // Garbage from a wrong password (see above) can also fail as the stream starts.
        ZipError::Io(_) if encrypted => ArchiveError::WrongPassword,
        source => ArchiveError::CorruptZip { source },
    }
}

/// The number of the method a zip entry is compressed with; under AES encryption the one inside.
#[expect(
    deprecated,
    reason = "the number names the methods the crate has no constant for"
)]
fn zip_method(entry: &zip::read::ZipFileEntry<'_>) -> u16 {
    entry.compression().to_u16()
}

/// A zip compression method's name (APPNOTE 4.4.5), or its number.
pub fn zip_method_name(id: u16) -> String {
    match id {
        0 => "Store".into(),
        1 => "Shrink".into(),
        2..=5 => "Reduce".into(),
        6 => "Implode".into(),
        8 => "Deflate".into(),
        9 => "Deflate64".into(),
        10 => "PKWARE DCL Implode".into(),
        12 => "BZip2".into(),
        14 => "LZMA".into(),
        18 => "IBM TERSE".into(),
        19 => "IBM LZ77".into(),
        93 => "zstd".into(),
        95 => "XZ".into(),
        96 => "JPEG".into(),
        97 => "WavPack".into(),
        98 => "PPMd".into(),
        id => format!("#{id}"),
    }
}

/// Says whether a file of this size and CRC-32 is one the archive has.
type KnownFile<'a> = &'a dyn Fn(u64, u32) -> bool;

/// Reads an entry through, and fails at its end if what came isn't a file the archive has. The
/// writer then takes the file away again, as for any other entry that can't be read.
struct Verified<'a, R> {
    inner: R,
    size: u64,
    crc: crc32fast::Hasher,
    known: KnownFile<'a>,
}

impl<'a, R> Verified<'a, R> {
    fn new(inner: R, known: KnownFile<'a>) -> Self {
        Self {
            inner,
            size: 0,
            crc: crc32fast::Hasher::new(),
            known,
        }
    }
}

impl<R: Read> Read for Verified<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.size += n as u64;
        self.crc.update(&buf[..n]);
        if n == 0 && !buf.is_empty() && !(self.known)(self.size, self.crc.clone().finalize()) {
            return Err(damaged());
        }
        Ok(n)
    }
}

/// A file came out of an archive other than the archive says it is.
fn damaged() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "it doesn't match the archive's checksum",
    )
}

fn extract_tar<R: Read>(
    entries: io::Result<tar::Entries<'_, R>>,
    // Compressed position so far, the progress unit for tar streams.
    read: &dyn Fn() -> u64,
    total: u64,
    // Every file is held against this, where the archive behind the stream states its sums.
    known: Option<KnownFile<'_>>,
    places: &Places<'_>,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    let mut summary = ExtractSummary::default();
    let mut progress = ExtractProgress {
        total,
        ..ExtractProgress::default()
    };
    (opts.progress)(progress);
    let entries = entries.map_err(|source| ArchiveError::NotTar { source })?;
    for (index, entry) in entries.enumerate().take(places.end()) {
        if cancelled(opts) {
            summary.cancelled = true;
            return Ok(summary);
        }
        let mut entry = entry.map_err(|source| ArchiveError::CorruptTar { source })?;
        let rel = match places.place(index, &entry.path_bytes(), opts.decode_legacy) {
            Place::At(rel) => rel,
            Place::Skip => continue,
            Place::Unsafe => {
                summary.skipped_unsafe += 1;
                continue;
            }
        };
        let modified = tar_date(entry.header());
        match entry.header().entry_type() {
            tar::EntryType::Directory => {
                places.dest.make_folder(&rel)?;
                places.date_folder(rel, modified);
                summary.dirs += 1;
            }
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                let mut on_bytes = |_: u64| {
                    progress.done = read();
                    (opts.progress)(progress);
                };
                let (size, dest) = (Some(entry.size()), places.dest);
                match known {
                    Some(known) => {
                        let entry = Verified::new(&mut entry, known);
                        dest.write(&rel, entry, size, modified, &mut on_bytes, opts)
                    }
                    None => dest.write(&rel, &mut entry, size, modified, &mut on_bytes, opts),
                }?
                .count(&mut summary);
                progress.files = summary.files;
            }
            // pax / GNU long names are handled by the tar crate; links and device files are
            // skipped.
            tar::EntryType::XGlobalHeader | tar::EntryType::XHeader => {}
            _ => summary.skipped_unsafe += 1,
        }
    }
    places.set_folder_dates();
    summary.cancelled = cancelled(opts);
    if places.wanted.is_some() && !summary.cancelled {
        // Nothing after the last one asked for was read.
        progress.done = total;
        (opts.progress)(progress);
    }
    Ok(summary)
}

/// How a reader is followed and stopped from inside its reads: what passes over a big entry
/// doesn't come back to ask in between.
#[derive(Clone, Copy)]
struct Watch<'a> {
    /// Set: every read fails from now on.
    cancel: &'a AtomicBool,
    /// Told after each read how far the archive was read.
    tick: &'a dyn Fn(u64),
}

/// Counts bytes read (tar.gz uses the compressed read position as overall progress), where it
/// seeks the position.
struct CountingReader<'a, R> {
    inner: R,
    read: Arc<AtomicU64>,
    watch: Watch<'a>,
}

impl<'a, R> CountingReader<'a, R> {
    fn new(inner: R, watch: Watch<'a>) -> Self {
        Self {
            inner,
            read: Arc::default(),
            watch,
        }
    }

    fn read_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.read)
    }
}

impl<R: Read> Read for CountingReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.watch.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("cancelled"));
        }
        let n = self.inner.read(buf)?;
        let before = self.read.fetch_add(n as u64, Ordering::Relaxed);
        (self.watch.tick)(before + n as u64);
        Ok(n)
    }
}

impl<R: Seek> Seek for CountingReader<'_, R> {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        let at = self.inner.seek(to)?;
        self.read.store(at, Ordering::Relaxed);
        Ok(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use zip::write::SimpleFileOptions;

    mod dates;
    mod edit;
    mod flatten;
    mod formats;
    #[cfg(windows)]
    mod motw;
    mod one_line;
    mod parallel;
    mod sniff;
    mod split_sets;
    mod take;
    mod tree;

    /// Tests run only in their own folder under %TEMP%, deleted afterwards (also when a test
    /// panics). The second field is what deletes it.
    struct Sandbox(
        PathBuf,
        #[expect(dead_code, reason = "held for its Drop, which deletes the folder")]
        tempfile::TempDir,
    );

    impl Sandbox {
        fn new(tag: &str) -> Self {
            let guard = tempfile::Builder::new()
                .prefix(&format!("arke-archive-test-{tag}-"))
                .tempdir()
                .unwrap();
            Self(guard.path().to_path_buf(), guard)
        }
    }

    /// Fake "Big5" for tests: maps 0xA4 0xA4 to a single CJK char.
    fn fake_big5(bytes: &[u8]) -> String {
        if bytes == [0xA4, 0xA4, b'.', b't', b'x', b't'] {
            "中.txt".into()
        } else {
            String::from_utf8_lossy(bytes).into_owned()
        }
    }

    fn opts<'a>(
        cancel: &'a AtomicBool,
        progress: &'a (dyn Fn(ExtractProgress) + Sync),
    ) -> ExtractOptions<'a> {
        ExtractOptions {
            cancel,
            progress,
            decode_legacy: &fake_big5,
            local_time: &dates::east_of_utc,
            password: None,
            // Big enough zips take the parallel path (`zip_parallel`).
            workers: 4,
            taken: None,
        }
    }

    fn write_zip(path: &Path, entries: &[(&[u8], &[u8])]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, body) in entries {
            if name.ends_with(b"/") {
                zip.add_directory(String::from_utf8_lossy(name), SimpleFileOptions::default())
                    .unwrap();
            } else {
                // Raw bytes as the name (an old zip without the UTF-8 flag).
                zip.start_file_from_path(unsafe_name(name), SimpleFileOptions::default())
                    .unwrap();
                zip.write_all(body).unwrap();
            }
        }
        zip.finish().unwrap();
    }

    fn unsafe_name(name: &[u8]) -> PathBuf {
        // The zip writer only takes strings; the non-UTF-8 case is tested separately in
        // safe_relative_path.
        PathBuf::from(String::from_utf8_lossy(name).into_owned())
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "matches the zip writer's time callback"
    )]
    fn fixed_local_time(_: std::time::SystemTime) -> Option<[u16; 6]> {
        Some([2026, 11, 10, 9, 30, 0])
    }

    #[test]
    fn compresses_folders_and_round_trips() {
        let sb = Sandbox::new("zip-make");
        let src = sb.0.join("project");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::create_dir_all(src.join("empty")).unwrap();
        fs::write(src.join("a.txt"), "aaa").unwrap();
        // Non-ASCII name: must survive the round trip (zip UTF-8 name flag).
        fs::write(src.join("sub").join("中文.md"), "# Title").unwrap();
        fs::write(sb.0.join("x.txt"), "xxx").unwrap();
        let dest = sb.0.join("project.zip");
        let cancel = AtomicBool::new(false);
        let progress = |_: ExtractProgress| {};
        let opts = CompressOptions {
            cancel: &cancel,
            progress: &progress,
            local_time: &fixed_local_time,
        };
        let summary = compress(&[src.clone(), sb.0.join("x.txt")], &dest, &opts).unwrap();
        assert_eq!(
            (summary.files, summary.dirs, summary.cancelled),
            (3, 3, false)
        );
        assert!(!sb.0.join("project.zip.partial").exists());
        // No overwrite.
        assert!(matches!(
            compress(&[sb.0.join("x.txt")], &dest, &opts),
            Err(ArchiveError::Exists { path }) if path == dest
        ));

        let mut names: Vec<String> = zip::ZipArchive::new(File::open(&dest).unwrap())
            .unwrap()
            .file_names()
            .map(|n| n.unwrap().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "project/",
                "project/a.txt",
                "project/empty/",
                "project/sub/",
                "project/sub/中文.md",
                "x.txt"
            ]
        );
        let out = sb.0.join("out");
        let noop = |_: ExtractProgress| {};
        extract(&dest, &out, ArchiveKind::Zip, &self::opts(&cancel, &noop)).unwrap();
        assert_eq!(
            fs::read_to_string(out.join("project").join("sub").join("中文.md")).unwrap(),
            "# Title"
        );
        assert!(out.join("project").join("empty").is_dir());

        // Cancel: leaves no files.
        cancel.store(true, Ordering::Relaxed);
        let dest2 = sb.0.join("cancelled.zip");
        let summary = compress(&[src], &dest2, &opts).unwrap();
        assert!(summary.cancelled);
        assert!(!dest2.exists() && !sb.0.join("cancelled.zip.partial").exists());
    }

    /// What a crash left of an earlier try isn't in the way, and isn't deleted: nothing tells
    /// that it is Arke's.
    #[test]
    fn a_partial_zip_left_behind_doesnt_stop_the_next() {
        let sb = Sandbox::new("zip-left");
        let source = sb.0.join("x.txt");
        fs::write(&source, "xxx").unwrap();
        let left = sb.0.join("x.zip.partial");
        fs::write(&left, "half").unwrap();
        let cancel = AtomicBool::new(false);
        let opts = CompressOptions {
            cancel: &cancel,
            progress: &|_| {},
            local_time: &fixed_local_time,
        };
        let dest = sb.0.join("x.zip");
        assert_eq!(compress(&[source], &dest, &opts).unwrap().files, 1);
        assert!(dest.exists());
        assert_eq!(fs::read_to_string(&left).unwrap(), "half");
        assert_eq!(fs::read_dir(&sb.0).unwrap().count(), 3, "no other is left");
    }

    /// A zip that another job made under the same name while this one was written isn't replaced.
    #[test]
    fn a_zip_made_meanwhile_is_not_replaced() {
        let sb = Sandbox::new("zip-meanwhile");
        let source = sb.0.join("x.txt");
        fs::write(&source, "xxx").unwrap();
        let dest = sb.0.join("x.zip");
        let cancel = AtomicBool::new(false);
        let opts = CompressOptions {
            cancel: &cancel,
            progress: &|_| {},
            local_time: &|_| {
                fs::write(&dest, "another").unwrap();
                None
            },
        };
        assert!(matches!(
            compress(&[source], &dest, &opts),
            Err(ArchiveError::Exists { path }) if path == dest
        ));
        assert_eq!(fs::read_to_string(&dest).unwrap(), "another");
        assert_eq!(fs::read_dir(&sb.0).unwrap().count(), 2, "no other is left");
    }

    fn tree_paths(items: &[(&str, bool)]) -> Vec<String> {
        let listing = ArchiveListing {
            items: items
                .iter()
                .map(|&(path, is_dir)| ArchiveItem {
                    path: path.into(),
                    size: u64::from(!is_dir),
                    is_dir,
                })
                .collect(),
            dirs: items.iter().filter(|i| i.1).count(),
            files: items.iter().filter(|i| !i.1).count(),
            ..ArchiveListing::default()
        };
        let ordered = listing.into_tree_order();
        assert_eq!(ordered.dirs + ordered.files, ordered.items.len());
        ordered
            .items
            .into_iter()
            .map(|i| {
                if i.is_dir {
                    format!("{}/", i.path)
                } else {
                    i.path
                }
            })
            .collect()
    }

    #[test]
    fn archive_items_are_listed_in_tree_order() {
        // Archive order: contents before their folders, and '-' (0x2D) sorting before '/'.
        let ordered = tree_paths(&[
            ("a/c/d.txt", false),
            ("a-b.txt", false),
            ("a/b.txt", false),
            ("a/c", true),
            ("a", true),
            ("Z.txt", false),
            ("file10.txt", false),
            ("file2.txt", false),
        ]);
        assert_eq!(
            ordered,
            [
                "a/",
                "a/c/",
                "a/c/d.txt",
                "a/b.txt",
                "a-b.txt",
                "file2.txt",
                "file10.txt",
                "Z.txt",
            ]
        );
    }

    /// Names in any script come in the file list's order, not by their code points.
    #[test]
    fn archive_names_are_in_the_file_list_s_order() {
        let mut names = ["张.txt", "阿.txt", "李.txt", "a-c.txt", "ab.txt", "Å.txt"];
        let ordered = tree_paths(&names.map(|name| (name, false)));
        names.sort_by(|a, b| crate::sort::text_cmp(a, b));
        assert_eq!(ordered, names);
    }

    #[test]
    fn folders_only_named_in_paths_are_listed() {
        // No folder records at all, as zips made by some tools are.
        let ordered = tree_paths(&[
            ("a/c/d.txt", false),
            ("a-b.txt", false),
            ("a/b.txt", false),
            ("b/x.txt", false),
        ]);
        assert_eq!(
            ordered,
            [
                "a/",
                "a/c/",
                "a/c/d.txt",
                "a/b.txt",
                "b/",
                "b/x.txt",
                "a-b.txt"
            ]
        );
    }

    #[test]
    fn lists_zip_without_extracting() {
        let sb = Sandbox::new("zip-list");
        let zip = sb.0.join("a.zip");
        write_zip(
            &zip,
            &[
                (b"dir/", b""),
                (b"dir/report.txt", b"hello"),
                (b"b.bin", b"xy"),
            ],
        );
        let listing = list(ArchiveKind::Zip, File::open(&zip).unwrap(), 2, &fake_big5).unwrap();
        assert!(listing.complete);
        assert_eq!((listing.files, listing.dirs, listing.size), (2, 1, 7));
        assert_eq!(
            listing.items,
            [
                ArchiveItem {
                    path: "dir".into(),
                    size: 0,
                    is_dir: true
                },
                ArchiveItem {
                    path: "dir/report.txt".into(),
                    size: 5,
                    is_dir: false
                },
            ]
        );
        assert!(!sb.0.join("dir").exists(), "listing extracts nothing");
    }

    #[test]
    fn extracts_zip_with_nested_dirs_and_chinese_names() {
        // CJK names are the point here: they must extract to the same Unicode paths.
        let sb = Sandbox::new("zip");
        let zip_path = sb.0.join("專案.zip");
        let big = vec![7u8; 300_000];
        write_zip(
            &zip_path,
            &[
                ("資料夾/".as_bytes(), b""),
                ("資料夾/報告.txt".as_bytes(), b"hello"),
                (b"a/b/c.bin", &big),
            ],
        );
        let dest = sb.0.join(folder_name_for("專案.zip"));
        let cancel = AtomicBool::new(false);
        let seen = Mutex::new(Vec::new());
        let progress = |p: ExtractProgress| seen.lock().push(p);
        let summary = extract(
            &zip_path,
            &dest,
            ArchiveKind::Zip,
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert_eq!(summary.files, 2);
        assert!(!summary.cancelled);
        assert_eq!(
            fs::read_to_string(dest.join("資料夾/報告.txt")).unwrap(),
            "hello"
        );
        assert_eq!(fs::metadata(dest.join("a/b/c.bin")).unwrap().len(), 300_000);
        let last = *seen.lock().last().unwrap();
        assert_eq!(last.done, last.total);
        assert_eq!(last.total, 300_005);
    }

    #[test]
    fn never_overwrites_and_rejects_path_traversal() {
        let sb = Sandbox::new("safe");
        let zip_path = sb.0.join("evil.zip");
        // ZipWriter refuses `..`, so test the path check directly and "no overwrite" separately.
        write_zip(
            &zip_path,
            &[(b"keep.txt", b"from zip"), (b"new.txt", b"new")],
        );
        let dest = sb.0.join("dest");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("keep.txt"), "user data").unwrap();
        let cancel = AtomicBool::new(false);
        let progress = |_: ExtractProgress| {};
        let summary = extract(
            &zip_path,
            &dest,
            ArchiveKind::Zip,
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert_eq!(summary.skipped_existing, 1);
        assert_eq!(summary.files, 1);
        assert_eq!(
            fs::read_to_string(dest.join("keep.txt")).unwrap(),
            "user data"
        );

        let none = |_: &[u8]| String::new();
        for bad in [
            &b"../evil.txt"[..],
            b"a/../../evil.txt",
            b"/etc/passwd",
            b"\\windows\\system32\\x.dll",
            b"C:/Windows/x.dll",
            b"C:x.dll",
            b"a\0b",
            b"",
            b"./",
        ] {
            assert_eq!(
                safe_relative_path(bad, &none),
                None,
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
        assert_eq!(
            safe_relative_path(b"a\\b/./c.txt", &none),
            Some(PathBuf::from("a").join("b").join("c.txt"))
        );
        assert_eq!(
            safe_relative_path(b"dir/CON.txt", &none),
            Some(PathBuf::from("dir").join("_CON.txt"))
        );
        assert_eq!(
            safe_relative_path(b"what?.txt", &none),
            Some(PathBuf::from("what_.txt"))
        );
        // Non-UTF-8 legacy names go through the decoder.
        assert_eq!(
            safe_relative_path(&[0xA4, 0xA4, b'.', b't', b'x', b't'], &fake_big5),
            Some(PathBuf::from("中.txt"))
        );
    }

    #[test]
    fn extracts_tar_gz_and_can_cancel() {
        let sb = Sandbox::new("tgz");
        let tgz = sb.0.join("backup.tar.gz");
        {
            let gz = flate2::write::GzEncoder::new(
                File::create(&tgz).unwrap(),
                flate2::Compression::fast(),
            );
            let mut builder = tar::Builder::new(gz);
            for i in 0..20 {
                let body = vec![b'x'; 10_000];
                let mut header = tar::Header::new_gnu();
                header.set_size(body.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder
                    .append_data(&mut header, format!("docs/file_{i}.txt"), &body[..])
                    .unwrap();
            }
            builder.into_inner().unwrap().finish().unwrap();
        }
        assert_eq!(archive_kind("backup.TAR.GZ"), Some(ArchiveKind::TarGz));
        assert_eq!(folder_name_for("backup.tar.gz"), "backup");
        // Preview: only the first few items; tar is not read further.
        let listing = list(ArchiveKind::TarGz, File::open(&tgz).unwrap(), 5, &fake_big5).unwrap();
        assert_eq!(listing.items.len(), 5);
        assert!(!listing.complete);
        assert_eq!(listing.items[0].path, "docs/file_0.txt");
        assert_eq!(listing.items[0].size, 10_000);

        let cancel = AtomicBool::new(false);
        let progress = |_: ExtractProgress| {};
        let dest = sb.0.join("all");
        let summary = extract(&tgz, &dest, ArchiveKind::TarGz, &opts(&cancel, &progress)).unwrap();
        assert_eq!(summary.files, 20);
        assert!(dest.join("docs").join("file_7.txt").exists());

        // Cancel at the third file.
        let cancel = AtomicBool::new(false);
        let progress = |p: ExtractProgress| {
            if p.files >= 3 {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let dest = sb.0.join("partial");
        let summary = extract(&tgz, &dest, ArchiveKind::TarGz, &opts(&cancel, &progress)).unwrap();
        assert!(summary.cancelled);
        assert!(summary.files < 20, "{summary:?}");
    }

    /// An archive that breaks off inside a file (an old tar.exe stops at a RAR entry it can't
    /// decode) is an error, and the half-written file is not left behind looking like the real
    /// one; the files before it stay (#229).
    #[test]
    fn a_file_cut_off_is_not_left_half_written() {
        let sb = Sandbox::new("cut");
        let tar_path = sb.0.join("cut.tar");
        {
            let mut builder = tar::Builder::new(File::create(&tar_path).unwrap());
            for (name, len) in [("whole.docx", 5_000usize), ("cut.docx", 200_000)] {
                let body = vec![b'w'; len];
                let mut header = tar::Header::new_gnu();
                header.set_size(len as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, name, &body[..]).unwrap();
            }
            builder.finish().unwrap();
        }
        // Keep the first entry and part of the second.
        let bytes = fs::read(&tar_path).unwrap();
        fs::write(&tar_path, &bytes[..512 + 5_120 + 512 + 60_000]).unwrap();

        let cancel = AtomicBool::new(false);
        let progress = |_: ExtractProgress| {};
        let dest = sb.0.join("out");
        let result = extract(
            &tar_path,
            &dest,
            ArchiveKind::Tar,
            &opts(&cancel, &progress),
        );
        assert!(result.is_err(), "{result:?}");
        assert_eq!(fs::read(dest.join("whole.docx")).unwrap().len(), 5_000);
        assert!(!dest.join("cut.docx").exists(), "no half-written file");
    }

    /// Cancelling inside a big file removes that file instead of keeping part of it.
    #[test]
    fn cancelling_inside_a_file_removes_it() {
        let sb = Sandbox::new("cancel-mid");
        let tar_path = sb.0.join("big.tar");
        {
            let mut builder = tar::Builder::new(File::create(&tar_path).unwrap());
            let body = vec![b'b'; 4 * 1024 * 1024];
            let mut header = tar::Header::new_gnu();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, "big.bin", &body[..])
                .unwrap();
            builder.finish().unwrap();
        }
        let cancel = AtomicBool::new(false);
        let progress = |p: ExtractProgress| {
            if p.done > 0 {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let dest = sb.0.join("out");
        let summary = extract(
            &tar_path,
            &dest,
            ArchiveKind::Tar,
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert!(summary.cancelled);
        assert_eq!(summary.files, 0);
        assert_eq!(summary.skipped_existing, 0, "not counted as already there");
        assert!(!dest.join("big.bin").exists());
    }

    #[test]
    fn garbage_is_a_clear_error() {
        let sb = Sandbox::new("bad");
        let path = sb.0.join("bad.zip");
        fs::write(&path, b"definitely not a zip").unwrap();
        let cancel = AtomicBool::new(false);
        let progress = |_: ExtractProgress| {};
        let err = extract(
            &path,
            &sb.0.join("out"),
            ArchiveKind::Zip,
            &opts(&cancel, &progress),
        )
        .unwrap_err();
        assert!(matches!(err, ArchiveError::NotZip { .. }), "{err:?}");
        assert!(err.to_string().contains("zip"), "{err}");
    }

    // ───────────────────────── 7z, RAR and compressed tars ─────────────────────────

    /// Names outside every ANSI code page (Korean, Simplified Chinese, emoji next to Traditional
    /// Chinese): they must come out exact, which tar.exe can't do.
    const CJK_DIR: &str = "資料夾";
    const CJK_FILE: &str = "資料夾/報告.txt";
    const WIDE_FILE: &str = "한국어_简体_😀.txt";

    #[test]
    fn detects_new_formats_and_rar_volumes() {
        for (name, kind) in [
            ("a.7z", ArchiveKind::SevenZip),
            ("A.RAR", ArchiveKind::Rar),
            ("a.tar.xz", ArchiveKind::TarXz),
            ("a.TXZ", ArchiveKind::TarXz),
            ("a.tar.bz2", ArchiveKind::TarBz2),
            ("a.tbz", ArchiveKind::TarBz2),
            ("a.tar.zst", ArchiveKind::TarZst),
            ("a.tzst", ArchiveKind::TarZst),
            ("movie.part1.rar", ArchiveKind::Rar),
            ("movie.PART001.rar", ArchiveKind::Rar),
            ("a.party.rar", ArchiveKind::Rar),
        ] {
            assert_eq!(archive_kind(name), Some(kind), "{name}");
        }
        // Later volumes can't be opened on their own.
        assert_eq!(archive_kind("movie.part2.rar"), None);
        assert_eq!(archive_kind("movie.part02.RAR"), None);
        assert_eq!(folder_name_for("movie.part01.rar"), "movie");
        assert_eq!(folder_name_for("a.party.rar"), "a.party");
        assert_eq!(folder_name_for("資料.7z"), "資料");
        assert_eq!(folder_name_for("x.tar.zst"), "x");
        assert!(ArchiveKind::Rar.needs_path() && ArchiveKind::TarXz.needs_path());
        assert!(!ArchiveKind::SevenZip.needs_path() && !ArchiveKind::TarGz.needs_path());
        assert!(matches!(
            list(ArchiveKind::Rar, io::Cursor::new(Vec::new()), 1, &fake_big5),
            Err(ArchiveError::NeedsFile { format: "RAR" })
        ));

        let sb = Sandbox::new("volumes");
        for name in [
            "set.part01.rar",
            "set.part02.rar",
            "set.part03.rar",
            "set.part05.rar",
        ] {
            fs::write(sb.0.join(name), b"").unwrap();
        }
        assert_eq!(
            rar_volumes(&sb.0.join("set.part01.rar")),
            ["set.part01.rar", "set.part02.rar", "set.part03.rar"].map(|n| sb.0.join(n))
        );
        for name in ["old.rar", "old.r00", "old.r01"] {
            fs::write(sb.0.join(name), b"").unwrap();
        }
        assert_eq!(
            rar_volumes(&sb.0.join("old.rar")),
            ["old.rar", "old.r00", "old.r01"].map(|n| sb.0.join(n))
        );
        assert_eq!(
            rar_volumes(&sb.0.join("single.rar")),
            [sb.0.join("single.rar")]
        );
    }

    #[test]
    fn rar_volumes_follow_winrars_last_number_rule() {
        let sb = Sandbox::new("rar-last-number");
        for name in [
            "迅雷Thunder 25.1.60.1785.1.rar",
            "迅雷Thunder 25.1.60.1785.2.rar",
            "pad.01.rar",
            "pad.02.rar",
            "pad.03.rar",
            "report2024.rar",
            "wrap.9.rar",
            "wrap.10.rar",
        ] {
            fs::write(sb.0.join(name), b"").unwrap();
        }
        assert_eq!(
            rar_volumes(&sb.0.join("迅雷Thunder 25.1.60.1785.1.rar")),
            [
                "迅雷Thunder 25.1.60.1785.1.rar",
                "迅雷Thunder 25.1.60.1785.2.rar"
            ]
            .map(|n| sb.0.join(n))
        );
        // Zero padding is kept.
        assert_eq!(
            rar_volumes(&sb.0.join("pad.01.rar")),
            ["pad.01.rar", "pad.02.rar", "pad.03.rar"].map(|n| sb.0.join(n))
        );
        // The number grows past its width.
        assert_eq!(
            rar_volumes(&sb.0.join("wrap.9.rar")),
            ["wrap.9.rar", "wrap.10.rar"].map(|n| sb.0.join(n))
        );
        // No next file: a lone "report2024.rar" is a single archive.
        assert_eq!(
            rar_volumes(&sb.0.join("report2024.rar")),
            [sb.0.join("report2024.rar")]
        );
        // Names without digits or with a huge digit run stay single.
        assert_eq!(archive_kind("report2024.rar"), Some(ArchiveKind::Rar));
        assert_eq!(last_digit_run("a.12.b"), Some((2, 4)));
        assert_eq!(last_digit_run("abc"), None);
        assert_eq!(last_digit_run("1234567890"), None);
    }

    /// Writes a 7z: `solid` entries go into one solid block, after the separate ones.
    fn write_7z(path: &Path, separate: Vec<(sevenz_rust2::ArchiveEntry, Vec<u8>)>, solid: usize) {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter, SourceReader};
        let mut writer = ArchiveWriter::create(path).unwrap();
        for (entry, body) in separate {
            writer.push_archive_entry(entry, Some(&body[..])).unwrap();
        }
        if solid > 0 {
            let bodies: Vec<Vec<u8>> = (0..solid)
                .map(|i| vec![b'a' + (i % 26) as u8; 10_000])
                .collect();
            let entries = (0..solid)
                .map(|i| ArchiveEntry::new_file(&format!("solid/檔案_{i}.txt")))
                .collect();
            let readers = bodies.iter().map(|b| SourceReader::new(&b[..])).collect();
            writer.push_archive_entries(entries, readers).unwrap();
        }
        writer.finish().unwrap();
    }

    fn sample_7z(path: &Path) {
        use sevenz_rust2::ArchiveEntry;
        let mut link = ArchiveEntry::new_file("link");
        link.has_windows_attributes = true;
        link.windows_attributes = 0x400;
        write_7z(
            path,
            vec![
                (ArchiveEntry::new_directory(CJK_DIR), Vec::new()),
                (ArchiveEntry::new_file(CJK_FILE), b"hello".to_vec()),
                (ArchiveEntry::new_file(WIDE_FILE), b"wide".to_vec()),
                (ArchiveEntry::new_file("../evil.txt"), b"evil".to_vec()),
                (link, b"C:\\Windows".to_vec()),
            ],
            4,
        );
    }

    #[test]
    fn lists_and_extracts_7z_with_cjk_names() {
        let sb = Sandbox::new("7z");
        let path = sb.0.join("專案.7z");
        sample_7z(&path);

        let listing = list_path(ArchiveKind::SevenZip, &path, 100, &fake_big5).unwrap();
        assert!(listing.complete);
        assert_eq!((listing.files, listing.dirs), (8, 1));
        let names: Vec<&str> = listing.items.iter().map(|i| i.path.as_str()).collect();
        assert!(
            names.contains(&CJK_FILE) && names.contains(&WIDE_FILE),
            "{names:?}"
        );
        assert!(names.contains(&"solid/檔案_3.txt"), "{names:?}");
        let short = list(
            ArchiveKind::SevenZip,
            File::open(&path).unwrap(),
            2,
            &fake_big5,
        )
        .unwrap();
        assert_eq!((short.items.len(), short.files + short.dirs), (2, 9));

        let dest = sb.0.join(folder_name_for("專案.7z"));
        let cancel = AtomicBool::new(false);
        let seen = Mutex::new(Vec::new());
        let progress = |p: ExtractProgress| seen.lock().push(p);
        let summary = extract(
            &path,
            &dest,
            ArchiveKind::SevenZip,
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert_eq!(
            (summary.files, summary.dirs, summary.skipped_unsafe),
            (6, 1, 2),
            "{summary:?}"
        );
        assert_eq!(fs::read_to_string(dest.join(CJK_FILE)).unwrap(), "hello");
        assert_eq!(fs::read_to_string(dest.join(WIDE_FILE)).unwrap(), "wide");
        assert_eq!(
            fs::read(dest.join("solid").join("檔案_2.txt")).unwrap(),
            vec![b'c'; 10_000]
        );
        assert!(!dest.join("link").exists() && !sb.0.join("evil.txt").exists());
        let last = *seen.lock().last().unwrap();
        assert_eq!((last.done, last.total), (40_023, 40_023));

        // Again into the same folder: nothing is overwritten, even inside the solid block.
        fs::write(dest.join("solid").join("檔案_1.txt"), "user data").unwrap();
        let summary = extract(
            &path,
            &dest,
            ArchiveKind::SevenZip,
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert_eq!((summary.files, summary.skipped_existing), (0, 6));
        assert_eq!(
            fs::read_to_string(dest.join("solid").join("檔案_1.txt")).unwrap(),
            "user data"
        );
    }

    #[test]
    fn cancels_7z_and_reports_garbage() {
        let sb = Sandbox::new("7z-cancel");
        let path = sb.0.join("many.7z");
        write_7z(&path, Vec::new(), 20);
        let cancel = AtomicBool::new(false);
        let progress = |p: ExtractProgress| {
            if p.files >= 3 {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let summary = extract(
            &path,
            &sb.0.join("out"),
            ArchiveKind::SevenZip,
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert!(summary.cancelled);
        assert!(summary.files >= 3 && summary.files < 20, "{summary:?}");

        let bad = sb.0.join("bad.7z");
        fs::write(&bad, b"not a 7z at all").unwrap();
        let err = list_path(ArchiveKind::SevenZip, &bad, 10, &fake_big5).unwrap_err();
        assert!(matches!(err, ArchiveError::NotSevenZip { .. }), "{err:?}");
        assert!(err.to_string().contains("7z"), "{err}");
    }

    /// A password-protected zip says so (as a 7z does), not that the archive is damaged (#282).
    #[test]
    fn a_zip_with_a_password_says_so() {
        let sb = Sandbox::new("zip-password");
        let path = sb.0.join("secret.zip");
        write_zip(&path, &[(b"a.txt", b"hello")]);
        // Set "encrypted" (general purpose flag bit 0) in the local and central headers, as an
        // encrypting zip tool does.
        let mut bytes = fs::read(&path).unwrap();
        for (signature, flags_at) in [(0x0403_4b50_u32, 6), (0x0201_4b50, 8)] {
            let at = bytes
                .windows(4)
                .position(|w| w == signature.to_le_bytes())
                .unwrap();
            bytes[at + flags_at] |= 1;
        }
        fs::write(&path, bytes).unwrap();
        let cancel = AtomicBool::new(false);
        let err = extract(
            &path,
            &sb.0.join("out"),
            ArchiveKind::Zip,
            &opts(&cancel, &|_| {}),
        )
        .unwrap_err();
        assert!(matches!(err, ArchiveError::Encrypted), "{err:?}");
    }

    /// Only the second entry is password-protected: it fails before the first is written.
    #[test]
    fn a_zip_with_one_encrypted_entry_extracts_nothing() {
        let sb = Sandbox::new("zip-mixed-password");
        let path = sb.0.join("mixed.zip");
        write_zip(&path, &[(b"a.txt", b"hello"), (b"b.txt", b"secret")]);
        // Set the "encrypted" flag on the second entry's local and central headers only.
        let mut bytes = fs::read(&path).unwrap();
        for (signature, flags_at) in [(0x0403_4b50_u32, 6), (0x0201_4b50, 8)] {
            let sig = signature.to_le_bytes();
            let second = bytes
                .windows(4)
                .enumerate()
                .filter(|(_, w)| *w == sig)
                .nth(1)
                .unwrap()
                .0;
            bytes[second + flags_at] |= 1;
        }
        fs::write(&path, bytes).unwrap();
        let out = sb.0.join("out");
        let cancel = AtomicBool::new(false);
        let err = extract(&path, &out, ArchiveKind::Zip, &opts(&cancel, &|_| {})).unwrap_err();
        assert!(matches!(err, ArchiveError::Encrypted), "{err:?}");
        assert!(!out.join("a.txt").exists(), "nothing was written");
    }

    /// `System32\tar.exe`, or `None` (the test is then skipped).
    #[cfg(windows)]
    fn system_tar() -> Option<PathBuf> {
        bsdtar::tar_exe()
    }

    #[cfg(windows)]
    fn run_tar(args: &[&std::ffi::OsStr]) -> bool {
        system_tar().is_some_and(|tar| {
            std::process::Command::new(tar)
                .args(args)
                .output()
                .is_ok_and(|o| o.status.success())
        })
    }

    #[cfg(windows)]
    #[test]
    fn reads_7z_made_by_windows_tar() {
        // libarchive's 7z writer (LZMA by default) and our reader must agree. ASCII names only:
        // tar.exe reads names from disk in the ANSI code page, which varies between machines.
        let sb = Sandbox::new("7z-bsdtar");
        let src = sb.0.join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("sub").join("a.txt"), "from bsdtar").unwrap();
        let path = sb.0.join("made.7z");
        let made = run_tar(&[
            "--format".as_ref(),
            "7zip".as_ref(),
            "-cf".as_ref(),
            path.as_os_str(),
            "-C".as_ref(),
            src.as_os_str(),
            "sub".as_ref(),
        ]);
        if !made {
            return; // No tar.exe, or one without a 7z writer (Windows 10).
        }
        let cancel = AtomicBool::new(false);
        let progress = |_: ExtractProgress| {};
        let dest = sb.0.join("out");
        let summary = extract(
            &path,
            &dest,
            ArchiveKind::SevenZip,
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert_eq!(summary.files, 1);
        assert_eq!(
            fs::read_to_string(dest.join("sub").join("a.txt")).unwrap(),
            "from bsdtar"
        );
    }

    /// One pax record (`LEN key=value\n`, where LEN counts the whole record).
    #[cfg(windows)]
    fn pax_record(key: &str, value: &str) -> Vec<u8> {
        let body = format!(" {key}={value}\n");
        let mut len = body.len() + 1;
        loop {
            let record = format!("{len}{body}");
            if record.len() == len {
                return record.into_bytes();
            }
            len = record.len();
        }
    }

    #[cfg(windows)]
    enum Item<'a> {
        Dir(&'a str),
        File(&'a str, &'a [u8]),
        Symlink(&'a str, &'a str),
    }

    /// A pax tar whose names are UTF-8 pax records (what tar.exe and libarchive read as Unicode).
    #[cfg(windows)]
    fn write_pax_tar(path: &Path, items: &[Item<'_>]) {
        let mut builder = tar::Builder::new(File::create(path).unwrap());
        for item in items {
            let (name, kind, body): (&str, tar::EntryType, &[u8]) = match item {
                Item::Dir(name) => (name, tar::EntryType::Directory, b""),
                Item::File(name, body) => (name, tar::EntryType::Regular, body),
                Item::Symlink(name, _) => (name, tar::EntryType::Symlink, b""),
            };
            let mut records = pax_record("path", name);
            if let Item::Symlink(_, target) = item {
                records.extend(pax_record("linkpath", target));
            }
            let mut pax = tar::Header::new_ustar();
            pax.set_entry_type(tar::EntryType::XHeader);
            pax.set_path("PaxHeader").unwrap();
            pax.set_size(records.len() as u64);
            pax.set_mode(0o644);
            pax.set_cksum();
            builder.append(&pax, &records[..]).unwrap();
            let mut header = tar::Header::new_ustar();
            header.set_entry_type(kind);
            // Placeholder; the pax path above is what readers use.
            header.set_path("placeholder").unwrap();
            header.set_size(body.len() as u64);
            header.set_mode(if kind == tar::EntryType::Directory {
                0o755
            } else {
                0o644
            });
            header.set_cksum();
            builder.append(&header, body).unwrap();
        }
        builder.into_inner().unwrap().flush().unwrap();
    }

    #[cfg(windows)]
    fn sample_pax_tar(path: &Path, extra_files: usize) {
        let bodies: Vec<(String, Vec<u8>)> = (0..extra_files)
            .map(|i| (format!("bulk/file_{i}.txt"), vec![b'x'; 10_000]))
            .collect();
        let mut items = vec![
            Item::Dir(CJK_DIR),
            Item::File(CJK_FILE, b"hello"),
            Item::File(WIDE_FILE, b"wide"),
            Item::File("../evil.txt", b"evil"),
            Item::Symlink("link", "C:/Windows"),
        ];
        items.extend(bodies.iter().map(|(n, b)| Item::File(n, b)));
        write_pax_tar(path, &items);
    }

    #[cfg(windows)]
    #[test]
    fn system_libarchive_keeps_unicode_names() {
        let Some(api) = libarchive::api() else {
            return; // Before Windows 11 23H2: no archiveint.dll.
        };
        let sb = Sandbox::new("libarchive");
        // Uncompressed on purpose: libarchive always accepts no compression, so the name handling
        // of the DLL is tested without needing an xz writer here (real xz is tested below).
        let path = sb.0.join("名前.tar.xz");
        sample_pax_tar(&path, 3);
        // Straight to the system reader: `list_path` reads the bytes and would take it as a tar.
        let listing = system::list(ArchiveKind::TarXz, &path, 100, &fake_big5).unwrap();
        let names: Vec<&str> = listing.items.iter().map(|i| i.path.as_str()).collect();
        assert_eq!(
            names,
            [
                CJK_DIR,
                CJK_FILE,
                WIDE_FILE,
                "../evil.txt",
                "bulk/file_0.txt",
                "bulk/file_1.txt",
                "bulk/file_2.txt"
            ]
        );
        assert!(listing.complete);

        let dest = sb.0.join("out");
        let cancel = AtomicBool::new(false);
        let seen = Mutex::new(Vec::new());
        let progress = |p: ExtractProgress| seen.lock().push(p);
        let summary = libarchive::extract(
            api,
            ArchiveKind::TarXz,
            &path,
            &Places::everything(&dest),
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert_eq!(
            (summary.files, summary.dirs, summary.skipped_unsafe),
            (5, 1, 2),
            "{summary:?}"
        );
        assert_eq!(fs::read_to_string(dest.join(CJK_FILE)).unwrap(), "hello");
        assert_eq!(fs::read_to_string(dest.join(WIDE_FILE)).unwrap(), "wide");
        assert!(!dest.join("link").exists() && !sb.0.join("evil.txt").exists());
        let last = *seen.lock().last().unwrap();
        assert_eq!(last.done, last.total);

        fs::write(dest.join(WIDE_FILE), "user data").unwrap();
        let summary = extract(&path, &dest, ArchiveKind::TarXz, &opts(&cancel, &progress)).unwrap();
        assert_eq!((summary.files, summary.skipped_existing), (0, 5));
        assert_eq!(
            fs::read_to_string(dest.join(WIDE_FILE)).unwrap(),
            "user data"
        );

        // Cancel partway.
        let many = sb.0.join("many.tar.xz");
        sample_pax_tar(&many, 20);
        let cancel = AtomicBool::new(false);
        let progress = |p: ExtractProgress| {
            if p.files >= 3 {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let summary = extract(
            &many,
            &sb.0.join("partial"),
            ArchiveKind::TarXz,
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert!(summary.cancelled && summary.files < 22, "{summary:?}");

        // Not a RAR: a clear error naming the format.
        let bad = sb.0.join("bad.rar");
        fs::write(&bad, b"Rar! but not really").unwrap();
        let err = list_path(ArchiveKind::Rar, &bad, 10, &fake_big5).unwrap_err();
        assert!(
            matches!(err, ArchiveError::NotSystemFormat { format: "RAR", .. }),
            "{err:?}"
        );
        assert!(err.to_string().contains("RAR"), "{err}");
    }

    /// #2889: a process started while something is taken out must not keep the archive in use.
    #[cfg(windows)]
    #[test]
    fn a_process_started_meanwhile_does_not_keep_the_archive_open() {
        use std::os::windows::fs::OpenOptionsExt;
        let Some(api) = libarchive::api() else {
            return;
        };
        let sb = Sandbox::new("libarchive-inherit");
        let path = sb.0.join("films.tar.xz");
        sample_pax_tar(&path, 3);
        let started = Mutex::new(None);
        let progress = |p: ExtractProgress| {
            if p.files > 0 {
                started.lock().get_or_insert_with(|| {
                    std::process::Command::new("ping")
                        .args(["-n", "30", "127.0.0.1"])
                        .stdout(std::process::Stdio::null())
                        .spawn()
                        .unwrap()
                });
            }
        };
        let cancel = AtomicBool::new(false);
        libarchive::extract(
            api,
            ArchiveKind::TarXz,
            &path,
            &Places::everything(&sb.0.join("out")),
            &opts(&cancel, &progress),
        )
        .unwrap();
        let alone = fs::File::options().read(true).share_mode(0).open(&path);
        let mut child = started.into_inner().expect("started while it was read");
        child.kill().unwrap();
        child.wait().unwrap();
        alone.expect("nobody has it open any more");
    }

    #[cfg(windows)]
    #[test]
    fn system_libarchive_reads_real_xz() {
        let Some(api) = libarchive::api() else {
            return;
        };
        let sb = Sandbox::new("libarchive-xz");
        let src = sb.0.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("a.txt"), "xz data").unwrap();
        let path = sb.0.join("real.tar.xz");
        if !run_tar(&[
            "-cJf".as_ref(),
            path.as_os_str(),
            "-C".as_ref(),
            src.as_os_str(),
            "a.txt".as_ref(),
        ]) {
            return;
        }
        let listing = list_path(ArchiveKind::TarXz, &path, 10, &fake_big5).unwrap();
        assert_eq!(listing.items[0].path, "a.txt");
        let cancel = AtomicBool::new(false);
        let progress = |_: ExtractProgress| {};
        let dest = sb.0.join("out");
        libarchive::extract(
            api,
            ArchiveKind::TarXz,
            &path,
            &Places::everything(&dest),
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "xz data");
    }

    #[cfg(windows)]
    #[test]
    fn tar_exe_fallback_extracts_safely() {
        let Some(tar) = system_tar() else {
            return;
        };
        let sb = Sandbox::new("bsdtar");
        // ASCII names here: tar.exe goes through the ANSI code page (see below for the rest).
        let path = sb.0.join("名前.tar.xz");
        write_pax_tar(
            &path,
            &[
                Item::Dir("dir"),
                Item::File("dir/a.txt", b"hello"),
                Item::File("../evil.txt", b"evil"),
                Item::Symlink("link", "C:/Windows"),
                Item::File("keep.txt", b"from archive"),
            ],
        );
        let listing = bsdtar::list(&tar, ArchiveKind::TarXz, &path, 100, &fake_big5).unwrap();
        let names: Vec<&str> = listing.items.iter().map(|i| i.path.as_str()).collect();
        assert_eq!(
            names,
            ["dir", "dir/a.txt", "../evil.txt", "link", "keep.txt"]
        );

        let dest = sb.0.join("out");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("keep.txt"), "user data").unwrap();
        let cancel = AtomicBool::new(false);
        let seen = Mutex::new(Vec::new());
        let progress = |p: ExtractProgress| seen.lock().push(p);
        let summary = bsdtar::extract(
            &tar,
            ArchiveKind::TarXz,
            &path,
            &Places::everything(&dest),
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert_eq!(
            (
                summary.files,
                summary.skipped_existing,
                summary.skipped_unsafe
            ),
            (1, 1, 2),
            "{summary:?}"
        );
        assert_eq!(
            fs::read_to_string(dest.join("dir").join("a.txt")).unwrap(),
            "hello"
        );
        assert_eq!(
            fs::read_to_string(dest.join("keep.txt")).unwrap(),
            "user data"
        );
        assert!(!dest.join("link").exists() && !sb.0.join("evil.txt").exists());
        let last = *seen.lock().last().unwrap();
        assert!(last.total > 0 && last.done <= last.total, "{last:?}");

        // A name no ANSI code page has: tar.exe crashes (reported as a name problem), unless the
        // system code page is UTF-8, in which case the name comes out exact.
        let wide = sb.0.join("wide.tar");
        write_pax_tar(&wide, &[Item::File(WIDE_FILE, b"wide")]);
        let dest = sb.0.join("wide-out");
        match bsdtar::extract(
            &tar,
            ArchiveKind::Rar,
            &wide,
            &Places::everything(&dest),
            &opts(&cancel, &progress),
        ) {
            Ok(summary) => {
                assert_eq!(summary.files, 1);
                assert_eq!(fs::read_to_string(dest.join(WIDE_FILE)).unwrap(), "wide");
            }
            Err(e) => assert!(matches!(e, ArchiveError::TarNames { .. }), "{e:?}"),
        }

        // Cancel partway: tar.exe is killed and the call returns.
        let many = sb.0.join("many.tar");
        sample_pax_tar_ascii(&many, 30);
        let cancel = AtomicBool::new(false);
        let progress = |p: ExtractProgress| {
            if p.files >= 3 {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let summary = bsdtar::extract(
            &tar,
            ArchiveKind::TarXz,
            &many,
            &Places::everything(&sb.0.join("partial")),
            &opts(&cancel, &progress),
        )
        .unwrap();
        assert!(summary.cancelled && summary.files < 30, "{summary:?}");

        // Garbage: tar.exe's complaint becomes a localized "can't read" error.
        let bad = sb.0.join("bad.rar");
        fs::write(&bad, b"not a rar").unwrap();
        let err = bsdtar::list(&tar, ArchiveKind::Rar, &bad, 10, &fake_big5).unwrap_err();
        assert!(
            matches!(err, ArchiveError::SystemUnsupported { format: "RAR", .. }),
            "{err:?}"
        );
    }

    /// The second try for a RAR whose pax stream breaks: tar.exe extracts itself into a folder
    /// inside the destination, the result is moved into place, files already there stay and the
    /// folder is gone again.
    #[cfg(windows)]
    #[test]
    fn tar_exe_own_extraction_fills_in_what_the_stream_left() {
        let Some(tar) = system_tar() else {
            return;
        };
        let sb = Sandbox::new("bsdtar-staged");
        let path = sb.0.join("in.tar");
        write_pax_tar(
            &path,
            &[
                Item::Dir("dir"),
                Item::File("dir/a.txt", b"hello"),
                Item::File("b.txt", b"from archive"),
                Item::File("c.txt", b"third"),
            ],
        );
        let dest = sb.0.join("out");
        fs::create_dir_all(dest.join("dir")).unwrap();
        // The user's own files, one of them as big as the archive's.
        fs::write(dest.join("dir").join("a.txt"), "mine!").unwrap();
        fs::write(dest.join("b.txt"), "user data").unwrap();
        let cancel = AtomicBool::new(false);
        let summary = bsdtar::extract_staged(
            &tar,
            ArchiveKind::Rar,
            &path,
            None,
            &Places::everything(&dest),
            &opts(&cancel, &|_| {}),
        )
        .unwrap();
        assert_eq!(
            (summary.files, summary.skipped_existing),
            (1, 2),
            "{summary:?}"
        );
        assert_eq!(fs::read_to_string(dest.join("b.txt")).unwrap(), "user data");
        assert_eq!(fs::read_to_string(dest.join("c.txt")).unwrap(), "third");
        let left: Vec<_> = fs::read_dir(&dest)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(left.iter().all(|n| !n.starts_with(".arke-tar")), "{left:?}");
    }

    #[cfg(windows)]
    fn sample_pax_tar_ascii(path: &Path, files: usize) {
        let bodies: Vec<(String, Vec<u8>)> = (0..files)
            .map(|i| (format!("bulk/file_{i}.txt"), vec![b'x'; 10_000]))
            .collect();
        let items: Vec<Item<'_>> = bodies.iter().map(|(n, b)| Item::File(n, b)).collect();
        write_pax_tar(path, &items);
    }

    #[test]
    fn precompressed_extensions_are_stored() {
        assert!(is_precompressed("photos/IMG_1.JPG"));
        assert!(is_precompressed("a.b.mp4"));
        assert!(is_precompressed("report.docx"));
        assert!(!is_precompressed("notes.txt"));
        assert!(!is_precompressed("doc.pdf"));
        assert!(!is_precompressed("jpg"));
    }

    #[test]
    fn sample_decides_between_stored_and_deflate() {
        // A xorshift stream does not compress; repeated text does.
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        let noise: Vec<u8> = (0..SAMPLE_LEN)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x.to_le_bytes()[0]
            })
            .collect();
        assert!(!compresses_well(&noise));
        let text = "the quick brown fox jumps over the lazy dog
"
        .repeat(2000);
        assert!(compresses_well(&text.as_bytes()[..SAMPLE_LEN]));
    }
}
