// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Fallback when archiveint.dll is missing (Windows 10, Server 2019/2022): `System32\tar.exe`.
//!
//! tar.exe is used only as a decoder: `tar.exe --format pax -cf - @-` reads the archive from stdin
//! and writes every entry back out as a pax tar on stdout, which the tar crate reads with the same
//! checks as a plain `.tar` (safe paths, no overwrite, links skipped). Letting tar.exe extract
//! itself (`-x -k`) was rejected: it can't skip links, and it reports neither skipped existing files
//! nor what it refused except as ANSI text on stderr.
//!
//! Known limits, all from tar.exe's ANSI front end or its age:
//! - stdin is the archive's own file handle: tar.exe reads command-line paths in the ANSI code
//!   page (a path outside it fails to open), and RAR needs a seekable input. pax names on stdout
//!   are UTF-8, so every name that fits the code page comes out exact.
//! - A name that doesn't fit the ANSI code page makes tar.exe crash; that is reported as
//!   [`ArchiveError::TarNames`] (files before it are kept).
//! - Windows 10's tar.exe has no RAR5, xz or zstd: [`ArchiveError::SystemUnsupported`].
//! - Only the first volume of a multi-volume RAR is read.
//! - Some RAR5 archives make tar.exe warn "Truncated write": it gives up on the entry, fills it up
//!   with zeros to its size and goes on, so the stream looks whole and the file is damaged (#1423).
//!   Every file of a RAR is therefore held against the checksum the archive states
//!   ([`rar_sums`]), and a RAR whose stream fails is extracted by tar.exe itself instead
//!   ([`extract_staged`]), under the same check.

use super::contents::{Each, Found};
use super::rar_sums::{self, Stated, Sums};
use super::system::system_dir;
use super::{
    ArchiveError, ArchiveKind, ArchiveListing, CountingReader, Dest, ExtractOptions,
    ExtractProgress, ExtractSummary, Places, SystemReaderError, Wanted, Watch,
};
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;

/// No console window flashes up for the child.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// NTSTATUS of an access violation, as an exit code.
const STATUS_ACCESS_VIOLATION: u32 = 0xC000_0005;
/// How much of tar.exe's stderr is kept for the error message.
const STDERR_LIMIT: u64 = 16 * 1024;

/// `System32\tar.exe`, if present. Never `tar` from `PATH`: Git for Windows puts GNU tar there,
/// which has no RAR support and different options.
pub(super) fn tar_exe() -> Option<PathBuf> {
    let path = system_dir()?.join("tar.exe");
    path.is_file().then_some(path)
}

/// The decoding command: `archive` on stdin, pax on stdout.
fn command(tar: &Path, archive: File) -> Command {
    let mut cmd = Command::new(tar);
    cmd.args(["--format", "pax", "-cf", "-", "@-"])
        // bsdtar applies these to every run; a user's setting must not change our stream.
        .env_remove("TAR_READER_OPTIONS")
        .env_remove("TAR_WRITER_OPTIONS")
        // The file itself, not a pipe: libarchive's RAR reader needs to seek, and from a pipe
        // tar.exe silently outputs no entries and exits 0.
        .stdin(Stdio::from(archive))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// tar.exe's stdout, noting whether the stream reached its end-of-archive block. The tar reader
/// stops at a zero block (the end tar.exe writes once every entry is out) and also, without an
/// error, at the end of the stream between two entries (tar.exe stopped early): only the first
/// means every entry came through.
struct Marked<R> {
    inner: R,
    /// How many zero bytes the stream read so far ends with (a pipe may hand a block over in
    /// pieces).
    trailing_zeros: usize,
    /// A read returned nothing: the stream ended.
    ended: bool,
}

impl<R> Marked<R> {
    const fn new(inner: R) -> Self {
        Self {
            inner,
            trailing_zeros: 0,
            ended: false,
        }
    }

    /// The reader stopped at the end-of-archive block, not at the stream's end.
    const fn whole(&self) -> bool {
        self.trailing_zeros >= 512 && !self.ended
    }
}

impl<R: Read> Read for Marked<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        let got = &buf[..n];
        if n == 0 {
            self.ended = !buf.is_empty();
        } else if got.iter().all(|b| *b == 0) {
            self.trailing_zeros += n;
        } else {
            self.trailing_zeros = got.iter().rev().take_while(|b| **b == 0).count();
        }
        Ok(n)
    }
}

/// The stream from tar.exe ended between two entries: some may be missing, whatever its exit code
/// says.
fn cut_short() -> ArchiveError {
    ArchiveError::CorruptTar {
        source: io::Error::from(io::ErrorKind::UnexpectedEof),
    }
}

/// The first lines of what tar.exe said on stderr, for a log line: it can say the same thing about
/// every entry.
fn first_lines(message: &str) -> String {
    message.lines().take(3).collect::<Vec<_>>().join(" | ")
}

/// How far tar.exe has read `file`, a duplicate of its stdin, or 0 if that can't be told. Only
/// asks: `Seek::stream_position` reads the position and then sets it to what it read, which moved
/// tar.exe back when it had read on in between, and entries were lost without an error.
fn position_of(file: &File) -> u64 {
    use std::os::windows::io::AsRawHandle;
    use windows::Wdk::Storage::FileSystem::{FilePositionInformation, NtQueryInformationFile};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::IO::IO_STATUS_BLOCK;
    let mut status = IO_STATUS_BLOCK::default();
    // FILE_POSITION_INFORMATION: one 64-bit integer.
    let mut at = 0i64;
    // SAFETY: the handle is open for the call, and both out pointers are valid for their sizes.
    let asked = unsafe {
        NtQueryInformationFile(
            HANDLE(file.as_raw_handle()),
            &raw mut status,
            (&raw mut at).cast(),
            size_of::<i64>() as u32,
            FilePositionInformation,
        )
    };
    if asked.is_ok() {
        u64::try_from(at).unwrap_or(0)
    } else {
        0
    }
}

/// A running tar.exe decoding one archive. Dropping it kills the process (cancel, or enough
/// entries listed).
struct Decoder {
    child: Child,
    stdout: ChildStdout,
    /// A duplicate of tar.exe's stdin handle. Duplicates share the file position, so this tells
    /// how far tar.exe has read (progress).
    position: File,
    stderr: Option<JoinHandle<Vec<u8>>>,
    done: bool,
}

impl Decoder {
    fn spawn(tar: &Path, archive: &Path) -> Result<Self, ArchiveError> {
        Self::spawn_with(tar, archive, command)
    }

    /// [`Self::spawn`] with the command built by `build` (given tar.exe and the archive's handle).
    fn spawn_with(
        tar: &Path,
        archive: &Path,
        build: impl FnOnce(&Path, File) -> Command,
    ) -> Result<Self, ArchiveError> {
        let open_error = |source| ArchiveError::Open {
            path: archive.to_path_buf(),
            source,
        };
        let file = File::open(archive).map_err(open_error)?;
        let position = file.try_clone().map_err(open_error)?;
        let run_error = |source| ArchiveError::RunTar {
            path: tar.to_path_buf(),
            source,
        };
        let mut child = build(tar, file).spawn().map_err(run_error)?;
        let (Some(stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(run_error(io::Error::other("tar.exe pipes")));
        };
        // Drained on its own thread so a chatty tar.exe never blocks on a full stderr pipe.
        let stderr = std::thread::Builder::new()
            .name("tar-stderr".into())
            .spawn(move || {
                let mut kept = Vec::new();
                let _ = (&mut stderr).take(STDERR_LIMIT).read_to_end(&mut kept);
                let _ = io::copy(&mut stderr, &mut io::sink());
                kept
            })
            .ok();
        Ok(Self {
            child,
            stdout,
            position,
            stderr,
            done: false,
        })
    }

    /// Reads the rest of stdout, waits for tar.exe and turns a failure into an error.
    fn finish(
        mut self,
        kind: ArchiveKind,
        decode_legacy: &dyn Fn(&[u8]) -> String,
    ) -> Result<(), ArchiveError> {
        // The pax end-of-archive padding may still be in the pipe; tar.exe can't exit until
        // it's read.
        let _ = io::copy(&mut self.stdout, &mut io::sink());
        let status = self.child.wait();
        self.done = true;
        let stderr = self
            .stderr
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let code = status.ok().and_then(|s| s.code()).unwrap_or(-1);
        let message = match std::str::from_utf8(&stderr) {
            Ok(s) => s.trim().to_owned(),
            Err(_) => decode_legacy(&stderr).trim().to_owned(),
        };
        status_error(kind, code, message).map_or(Ok(()), Err)
    }

    /// [`Self::finish`] after everything asked for came through (`whole`): a failure exit that only
    /// means warnings is no failure then. Some tar.exe versions warn about every entry of some
    /// RAR5 archives ("Truncated write; file may have grown while being archived", worded
    /// differently from one version to another) and exit with an error. The entries' names and
    /// sizes are right even so; their content may not be, so an extraction has to check that.
    fn finish_whole(
        self,
        kind: ArchiveKind,
        decode_legacy: &dyn Fn(&[u8]) -> String,
        whole: bool,
    ) -> Result<(), ArchiveError> {
        match self.finish(kind, decode_legacy) {
            Err(ArchiveError::TarFailed { source }) if whole => {
                log::warn!(
                    "tar.exe exited {} after a complete stream; taken as warnings: {}",
                    source.code,
                    first_lines(&source.message)
                );
                Ok(())
            }
            other => other,
        }
    }

    /// [`Self::finish`] after our reader failed on the stream (`ours`): tar.exe's own error says
    /// more when it crashed or can't read the archive, ours when it only warned (the stream broke
    /// on our side, and a list of its warnings would hide where).
    fn finish_broken(
        self,
        kind: ArchiveKind,
        decode_legacy: &dyn Fn(&[u8]) -> String,
        ours: ArchiveError,
    ) -> ArchiveError {
        match self.finish(kind, decode_legacy) {
            Err(ArchiveError::TarFailed { source }) => {
                log::warn!(
                    "the stream from tar.exe broke ({ours}); tar.exe exited {}: {}",
                    source.code,
                    first_lines(&source.message)
                );
                ours
            }
            Err(theirs) => theirs,
            Ok(()) => ours,
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        // Ends once the process is gone (the pipe breaks).
        if let Some(stderr) = self.stderr.take() {
            let _ = stderr.join();
        }
    }
}

/// Maps tar.exe's exit code and stderr to an error; `None` on success.
fn status_error(kind: ArchiveKind, code: i32, message: String) -> Option<ArchiveError> {
    if code == 0 {
        return None;
    }
    // Exit codes are NTSTATUS values for crashes; compare the bit pattern.
    let source = SystemReaderError { code, message };
    let lower = source.message.to_ascii_lowercase();
    // Its own extraction skips a name that doesn't fit the code page, and says so.
    let name = lower.contains("unreadable filename");
    Some(if lower.contains("encrypt") {
        ArchiveError::Locked {
            format: kind.label(),
        }
    } else if code.cast_unsigned() == STATUS_ACCESS_VIOLATION || name {
        ArchiveError::TarNames { source }
    } else if lower.contains("unrecognized archive format")
        || lower.contains("not supported")
        || lower.contains("unsupported")
        || lower.contains("can't initialize filter")
    {
        ArchiveError::SystemUnsupported {
            format: kind.label(),
            source,
        }
    } else {
        ArchiveError::TarFailed { source }
    })
}

/// Lists through tar.exe, stopping (and killing it) at item `max`.
pub(super) fn list(
    tar: &Path,
    kind: ArchiveKind,
    path: &Path,
    max: usize,
    decode_legacy: &dyn Fn(&[u8]) -> String,
) -> Result<ArchiveListing, ArchiveError> {
    let mut decoder = Decoder::spawn(tar, path)?;
    let mut stdout = Marked::new(&mut decoder.stdout);
    let listed = super::list_tar(&mut stdout, max, decode_legacy);
    let whole = stdout.whole();
    match listed {
        Ok(listing) if !listing.complete => Ok(listing),
        Ok(listing) => {
            decoder.finish_whole(kind, decode_legacy, whole)?;
            if whole { Ok(listing) } else { Err(cut_short()) }
        }
        Err(e) => Err(decoder.finish_broken(kind, decode_legacy, e)),
    }
}

/// Goes through the entries as tar.exe streams them, and kills it when that is enough.
pub(super) fn scan(
    tar: &Path,
    kind: ArchiveKind,
    path: &Path,
    watch: Watch<'_>,
    decode_legacy: &dyn Fn(&[u8]) -> String,
    each: Each<'_>,
) -> Result<(), ArchiveError> {
    let mut decoder = Decoder::spawn(tar, path)?;
    let Decoder {
        stdout, position, ..
    } = &mut decoder;
    let tick = |_: u64| (watch.tick)(position_of(position));
    let mut stdout = Marked::new(stdout);
    let mut enough = false;
    let scanned = {
        let watch = Watch {
            cancel: watch.cancel,
            tick: &tick,
        };
        let mut stream = tar::Archive::new(CountingReader::new(&mut stdout, watch));
        super::scan_tar(stream.entries(), &mut |found: Found<'_>| {
            let flow = each(found);
            enough |= flow.is_break();
            flow
        })
    };
    let whole = stdout.whole();
    match scanned {
        // Dropping the decoder kills tar.exe.
        _ if enough || watch.cancel.load(Ordering::Relaxed) => Ok(()),
        Ok(()) => {
            decoder.finish_whole(kind, decode_legacy, whole)?;
            if whole { Ok(()) } else { Err(cut_short()) }
        }
        Err(e) => Err(decoder.finish_broken(kind, decode_legacy, e)),
    }
}

/// Extracts through tar.exe; progress is how far tar.exe has read the archive.
///
/// For RAR, a stream that breaks or brings a damaged file (some RAR5 archives make tar.exe warn
/// "Truncated write" and put them short into the pax stream) gets a second try through tar.exe's
/// own extraction, which does extract them: [`extract_staged`]. A RAR whose files can't be checked
/// goes that way at once.
pub(super) fn extract(
    tar: &Path,
    kind: ArchiveKind,
    archive: &Path,
    places: &Places<'_>,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    if kind != ArchiveKind::Rar {
        return extract_stream(tar, kind, archive, None, places, opts);
    }
    let sums = match rar_sums::read(&super::rar_volumes(archive)) {
        Stated::Sums(sums) => sums,
        Stated::Locked => {
            return Err(ArchiveError::Locked {
                format: kind.label(),
            });
        }
        Stated::Unsure => return extract_staged(tar, kind, archive, None, places, opts),
    };
    match extract_stream(tar, kind, archive, Some(&sums), places, opts) {
        Err(first) if broke_stream(&first) => {
            log::warn!("the stream from tar.exe failed ({first}); extracting with tar.exe itself");
            match staged_try(tar, kind, archive, Some(&sums), places, opts) {
                Ok(done) => Ok(done),
                Err(second) => {
                    // Always logged: only one of the two errors reaches the user.
                    log::warn!(
                        "tar.exe's own extraction failed too ({}); the stream's failure was: {first}",
                        second.error()
                    );
                    Err(second.shown(first))
                }
            }
        }
        other => other,
    }
}

/// Why the second try ([`staged_try`]) failed.
enum Failure {
    /// What the check of the files it extracted found: damaged ones, or not all of them. Closer to
    /// the truth than the stream's failure, which may name a file this try got right.
    Found(ArchiveError),
    /// Anything else (tar.exe or the disk).
    Other(ArchiveError),
}

impl From<ArchiveError> for Failure {
    fn from(error: ArchiveError) -> Self {
        Self::Other(error)
    }
}

impl Failure {
    const fn error(&self) -> &ArchiveError {
        match self {
            Self::Found(error) | Self::Other(error) => error,
        }
    }

    fn into_error(self) -> ArchiveError {
        match self {
            Self::Found(error) | Self::Other(error) => error,
        }
    }

    /// The error to show, `first` being the stream's: what the check found, or the second try's own
    /// disk or write trouble; otherwise the stream's, as before.
    fn shown(self, first: ArchiveError) -> ArchiveError {
        match self {
            Self::Found(error) | Self::Other(error @ ArchiveError::Write { .. }) => error,
            Self::Other(_) => first,
        }
    }
}

/// Whether `error` is the pax stream failing (as opposed to the archive, the names or the
/// destination).
const fn broke_stream(error: &ArchiveError) -> bool {
    matches!(
        error,
        ArchiveError::TarFailed { .. }
            | ArchiveError::NotTar { .. }
            | ArchiveError::CorruptTar { .. }
            | ArchiveError::Read { .. }
    )
}

/// The command extracting `archive` (stdin) into `dir`, tar.exe's own way. `dir` is the working
/// directory, not `-C`: tar.exe reads command-line paths in the ANSI code page.
fn extract_command(tar: &Path, archive: File, dir: &Path) -> Command {
    let mut cmd = Command::new(tar);
    cmd.args(["-xf", "-"])
        .current_dir(dir)
        .env_remove("TAR_READER_OPTIONS")
        .env_remove("TAR_WRITER_OPTIONS")
        .stdin(Stdio::from(archive))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// A folder where tar.exe extracts; deleted when dropped.
struct Staging(PathBuf);

impl Staging {
    /// Inside the destination, so that the result only has to be moved. A file that is only read
    /// into memory has none, and goes through the system's folder for temporary files.
    fn for_dest(dest: Dest<'_>) -> Self {
        // Several may be taken out at a time, each through a place of its own.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = format!(".arke-tar-{}-{n}", std::process::id());
        Self(match dest {
            Dest::Folder(dest, _) => dest.join(name),
            Dest::Placed(placing) => placing.beside.join(name),
            Dest::Memory(_) | Dest::Stream(_) => std::env::temp_dir().join(name),
        })
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// One file or folder tar.exe wrote into the staging folder.
struct Staged {
    /// Path below the staging folder.
    rel: PathBuf,
    size: u64,
    is_dir: bool,
    /// A folder's date, which tar.exe gave it; a file takes its own along.
    modified: Option<std::time::SystemTime>,
}

/// What is in the staging folder, and how many links were left out (never followed or moved).
fn staged_items(root: &Path) -> io::Result<(Vec<Staged>, u64)> {
    let mut found = Vec::new();
    let mut skipped = 0;
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for item in fs::read_dir(&dir)? {
            let item = item?;
            let kind = item.file_type()?;
            let path = item.path();
            let rel = path
                .strip_prefix(root)
                .map_or_else(|_| path.clone(), Path::to_path_buf);
            if kind.is_symlink() {
                skipped += 1;
            } else if kind.is_dir() {
                found.push(Staged {
                    rel,
                    size: 0,
                    is_dir: true,
                    modified: item.metadata().and_then(|m| m.modified()).ok(),
                });
                pending.push(path);
            } else if kind.is_file() {
                found.push(Staged {
                    rel,
                    size: item.metadata()?.len(),
                    is_dir: false,
                    modified: None,
                });
            } else {
                skipped += 1;
            }
        }
    }
    Ok((found, skipped))
}

/// The CRC-32 of a file's content; `None`: cancelled.
fn crc_of(path: &Path, opts: &ExtractOptions<'_>) -> io::Result<Option<u32>> {
    let mut file = File::open(path)?;
    let mut crc = crc32fast::Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        if super::cancelled(opts) {
            return Ok(None);
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            return Ok(Some(crc.finalize()));
        }
        crc.update(&buf[..n]);
    }
}

/// How a file that is none of the archive's differs from them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Mismatch {
    /// The archive has no file of this size: cut short or grown.
    Size,
    /// The archive has files of this size, none with this CRC-32.
    Content,
}

/// A file below the staging folder that is none of the archive's.
#[derive(Debug, PartialEq, Eq)]
struct Damaged {
    rel: PathBuf,
    size: u64,
    mismatch: Mismatch,
}

/// What [`check`] found: whether the files below the staging folder are the archive's.
#[derive(Debug, Default, PartialEq, Eq)]
struct Check {
    /// Files on the disk.
    files: usize,
    /// Files the archive states.
    expected: usize,
    /// The files that are none of the archive's.
    damaged: Vec<Damaged>,
    /// Files not read, as one was damaged already: they may be damaged too, which only their
    /// content tells.
    unread: usize,
}

impl Check {
    /// Every file there, and each as its checksum says.
    fn is_whole(&self) -> bool {
        self.damaged.is_empty() && self.files == self.expected
    }

    /// The error to show: the first damaged file, or else that some are missing.
    fn error(&self) -> ArchiveError {
        match self.damaged.first() {
            Some(file) => ArchiveError::Read {
                path: file.rel.clone(),
                source: super::damaged(),
            },
            None => cut_short(),
        }
    }

    /// For the log: the counts and the first few files that are damaged.
    fn describe(&self) -> String {
        // Enough to tell what happened; an archive of many files has no use for more lines.
        const NAMED: usize = 5;
        let missing = self.expected.saturating_sub(self.files);
        let extra = self.files.saturating_sub(self.expected);
        let named = self
            .damaged
            .iter()
            .take(NAMED)
            .map(|file| {
                let how = match file.mismatch {
                    Mismatch::Size => "size not in the archive",
                    Mismatch::Content => "only the CRC-32 differs",
                };
                format!("{} ({} bytes, {how})", file.rel.display(), file.size)
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{} files on the disk, the archive states {} ({missing} missing, {extra} extra); \
             {} damaged (not counting {} not read): {named}",
            self.files,
            self.expected,
            self.damaged.len(),
            self.unread
        )
    }
}

/// Holds the files below `root` against the archive's `sums`. This, not tar.exe's exit code, tells a
/// run that only warned from one that left files out or damaged. A file whose size no file of the
/// archive has is damaged without being read; the first file of a known size that is none of the
/// archive's ends the reading, and the files after it are only counted (a failing extraction is
/// not made to read every file once more). A whole extraction reads each file once, as before.
/// `None`: cancelled.
fn check(
    root: &Path,
    staged: &[Staged],
    sums: &Sums,
    opts: &ExtractOptions<'_>,
) -> io::Result<Option<Check>> {
    let mut found = Check {
        expected: sums.files,
        ..Check::default()
    };
    for item in staged.iter().filter(|s| !s.is_dir) {
        found.files += 1;
        let mismatch = if !sums.has_size(item.size) {
            Mismatch::Size
        } else if found.damaged.is_empty() {
            let Some(crc) = crc_of(&root.join(&item.rel), opts)? else {
                return Ok(None);
            };
            if sums.has(item.size, crc) {
                continue;
            }
            Mismatch::Content
        } else {
            found.unread += 1;
            continue;
        };
        found.damaged.push(Damaged {
            rel: item.rel.clone(),
            size: item.size,
            mismatch,
        });
    }
    Ok(Some(found))
}

/// What tar.exe said when it ended, for a log line.
fn said(outcome: &Result<(), ArchiveError>) -> String {
    match outcome {
        Ok(()) => "exit 0".to_owned(),
        Err(ArchiveError::TarFailed { source }) => {
            format!("exit {}: {}", source.code, first_lines(&source.message))
        }
        Err(other) => other.to_string(),
    }
}

/// Moves a staged file to its place, on the same drive.
fn move_into_place(from: &Path, to: &Path) -> Result<(), ArchiveError> {
    fs::rename(from, to)
        .or_else(|_| fs::copy(from, to).map(drop))
        .map_err(|source| ArchiveError::Write {
            path: to.to_path_buf(),
            source,
        })
}

/// Extracts with `tar.exe -x` into a folder inside `dest`, then moves the result into place. For
/// archives whose pax stream tar.exe breaks (see [`extract`]). The archive's checksums decide, not
/// tar.exe's exit code: unless every file is there and whole ([`all_whole`]) nothing is moved and
/// an error is returned. Without checksums tar.exe has to have had nothing to say. tar.exe's own
/// extraction keeps its defaults (no absolute or `..` paths, no links through links), links are
/// left behind, and names go through the same checks as the stream's. tar.exe extracts everything,
/// also when only some of it was asked for: it can't be told names outside the ANSI code page.
///
/// Files already in `dest` stay: one of the archive's own, by its checksum, counts as extracted
/// (the stream pass before this one wrote it), any other as skipped. The room left on the drive is watched
/// while tar.exe writes, as it is for every other extraction.
pub(super) fn extract_staged(
    tar: &Path,
    kind: ArchiveKind,
    archive: &Path,
    sums: Option<&Sums>,
    places: &Places<'_>,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    staged_try(tar, kind, archive, sums, places, opts).map_err(Failure::into_error)
}

/// [`extract_staged`], saying whether a failure is what the check of the files found.
fn staged_try(
    tar: &Path,
    kind: ArchiveKind,
    archive: &Path,
    sums: Option<&Sums>,
    places: &Places<'_>,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, Failure> {
    /// How long between looks at the process, and how many of those between looks at the room.
    const TICK: std::time::Duration = std::time::Duration::from_millis(100);
    const ROOM_EVERY: u32 = 5;

    let total = fs::metadata(archive).map_or(0, |m| m.len());
    let staging = Staging::for_dest(places.dest);
    fs::create_dir_all(&staging.0).map_err(|source| ArchiveError::Create {
        path: staging.0.clone(),
        source,
    })?;
    let mut decoder = Decoder::spawn_with(tar, archive, |tar, file| {
        extract_command(tar, file, &staging.0)
    })?;
    let mut progress = ExtractProgress {
        total,
        ..ExtractProgress::default()
    };
    let mut since_room = 0;
    // Dropping the decoder kills tar.exe on every way out of this loop but the end.
    while matches!(decoder.child.try_wait(), Ok(None)) {
        if super::cancelled(opts) {
            return Ok(ExtractSummary {
                cancelled: true,
                ..ExtractSummary::default()
            });
        }
        since_room += 1;
        if since_room >= ROOM_EVERY {
            since_room = 0;
            if !super::has_room(&staging.0, 0) {
                return Err(Failure::Other(ArchiveError::Write {
                    path: staging.0.clone(),
                    source: super::disk_full(),
                }));
            }
        }
        progress.done = position_of(&decoder.position);
        (opts.progress)(progress);
        std::thread::sleep(TICK);
    }
    let outcome = decoder.finish(kind, opts.decode_legacy);
    let read_error = |source| ArchiveError::Read {
        path: staging.0.clone(),
        source,
    };
    let (staged, links) = staged_items(&staging.0).map_err(read_error)?;
    match sums {
        None => outcome?,
        Some(sums) => match check(&staging.0, &staged, sums, opts).map_err(read_error)? {
            Some(found) if found.is_whole() => {
                if let Err(error) = outcome {
                    log::warn!(
                        "tar.exe exited with an error ({error}) but every file is whole; taken as warnings"
                    );
                }
            }
            Some(found) => {
                log::warn!(
                    "the files tar.exe extracted are not the archive's: {}; tar.exe: {}",
                    found.describe(),
                    said(&outcome)
                );
                // What tar.exe says about names or support tells why files are missing; otherwise
                // the check is what is known.
                return Err(Failure::Found(match outcome {
                    Err(
                        why @ (ArchiveError::Locked { .. }
                        | ArchiveError::TarNames { .. }
                        | ArchiveError::SystemUnsupported { .. }),
                    ) => why,
                    _ => found.error(),
                }));
            }
            None => {
                return Ok(ExtractSummary {
                    cancelled: true,
                    ..ExtractSummary::default()
                });
            }
        },
    }
    let mut summary = place_staged(&staging.0, &staged, sums, places, progress, opts)?;
    if places.wanted.is_none() {
        summary.skipped_unsafe += links;
    }
    Ok(summary)
}

/// Moves what tar.exe left in `staging` to its place.
fn place_staged(
    staging: &Path,
    staged: &[Staged],
    sums: Option<&Sums>,
    places: &Places<'_>,
    mut progress: ExtractProgress,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    // Files on the disk have no numbers any more, only their paths.
    let wanted = places.wanted.map(Wanted::by_path);
    let mut summary = ExtractSummary::default();
    for item in staged {
        if super::cancelled(opts) {
            summary.cancelled = true;
            break;
        }
        let name = item.rel.to_string_lossy();
        let mut rel = super::safe_relative_path(name.as_bytes(), opts.decode_legacy);
        if let Some(wanted) = &wanted {
            let Some(to) = rel.and_then(|rel| wanted.get(&rel).copied()) else {
                continue;
            };
            rel = Some(to.to_path_buf());
        }
        let Some(rel) = rel.filter(|rel| places.clear(rel)) else {
            summary.skipped_unsafe += 1;
            continue;
        };
        if item.is_dir {
            places.dest.make_folder(&rel)?;
            places.date_folder(rel, item.modified);
            summary.dirs += 1;
            continue;
        }
        let from = staging.join(&item.rel);
        let into = places.dest;
        let Some(dest) = into.folder() else {
            let file = File::open(&from).map_err(|source| ArchiveError::Read {
                path: rel.clone(),
                source,
            })?;
            let read = into.write(&rel, file, Some(item.size), None, &mut |_| {}, opts)?;
            read.count(&mut summary);
            continue;
        };
        let target = dest.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|source| ArchiveError::Create {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        // The stream pass before this one wrote it, unless it is something of the user's.
        let written = |there: &fs::Metadata| {
            there.is_file()
                && there.len() == item.size
                && sums.is_some_and(|sums| {
                    matches!(crc_of(&target, opts), Ok(Some(crc)) if sums.has(item.size, crc))
                })
        };
        match fs::symlink_metadata(&target) {
            Ok(there) if written(&there) => summary.files += 1,
            Ok(_) => {
                summary.skipped_existing += 1;
                if let Some(taken) = opts.taken {
                    taken(&target);
                }
            }
            Err(_) => {
                // Before it moves, so it is never in the destination without its mark.
                into.mark().put_keeping_date(&from);
                move_into_place(&from, &target)?;
                into.placed(&target);
                summary.files += 1;
            }
        }
        progress.files = summary.files;
        (opts.progress)(progress);
    }
    places.set_folder_dates();
    progress.done = progress.total;
    (opts.progress)(progress);
    Ok(summary)
}

/// Whether the stream brought everything the archive has: `sums` vouches for the files that came,
/// this for none being left out.
fn all_came(summary: &ExtractSummary, sums: &Sums) -> bool {
    let came = summary.files + summary.skipped_existing + summary.skipped_unsafe;
    came >= (sums.files + sums.links) as u64
}

/// The stream path: tar.exe writes a pax stream, which is read and written out entry by entry,
/// each file checked against `sums`. Without them any warning of tar.exe's is a failure, unless all
/// that was asked for came before.
fn extract_stream(
    tar: &Path,
    kind: ArchiveKind,
    archive: &Path,
    sums: Option<&Sums>,
    places: &Places<'_>,
    opts: &ExtractOptions<'_>,
) -> Result<ExtractSummary, ArchiveError> {
    let total = fs::metadata(archive).map_or(0, |m| m.len());
    let mut decoder = Decoder::spawn(tar, archive)?;
    let Decoder {
        stdout, position, ..
    } = &mut decoder;
    let read = || position_of(position);
    let mut stdout = Marked::new(stdout);
    let known = sums.map(|sums| |size, crc| sums.has(size, crc));
    let known = known.as_ref().map(|known| known as super::KnownFile<'_>);
    let extracted = {
        let watch = Watch {
            cancel: opts.cancel,
            tick: &|_| {},
        };
        let mut stream = tar::Archive::new(CountingReader::new(&mut stdout, watch));
        super::extract_tar(stream.entries(), &read, total, known, places, opts)
    };
    let to_the_end = stdout.whole();
    let whole = to_the_end && places.wanted.is_none();
    let asked = places.wanted.map(Wanted::count);
    match extracted {
        // Dropping the decoder kills tar.exe.
        Ok(summary) if summary.cancelled => Ok(summary),
        Ok(summary) if asked.is_some_and(|asked| summary.met() >= asked) => Ok(summary),
        Ok(summary) => {
            let whole = whole && sums.is_some_and(|sums| all_came(&summary, sums));
            decoder.finish_whole(kind, opts.decode_legacy, whole)?;
            if !to_the_end || (sums.is_some() && !whole) {
                return Err(cut_short());
            }
            Ok(summary)
        }
        Err(
            e @ (ArchiveError::NotTar { .. }
            | ArchiveError::CorruptTar { .. }
            | ArchiveError::Read { .. }),
        ) => Err(decoder.finish_broken(kind, opts.decode_legacy, e)),
        // Our side failed (e.g. the destination is full): stop tar.exe instead of draining it.
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_through_system_tar_with_stdin_and_no_window() {
        let tar = PathBuf::from(r"C:\Windows\System32\tar.exe");
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input");
        fs::write(&input, b"").unwrap();
        let cmd = command(&tar, File::open(&input).unwrap());
        assert_eq!(cmd.get_program(), tar.as_os_str());
        let args: Vec<_> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        // `@-`: the archive comes from stdin, never as an ANSI command-line path; no `-P`.
        assert_eq!(args, ["--format", "pax", "-cf", "-", "@-"]);
        let removed: Vec<_> = cmd
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        assert!(removed.contains(&"TAR_READER_OPTIONS".to_owned()));
        drop(cmd);
        if let Some(found) = tar_exe() {
            let found = found.to_string_lossy().to_ascii_lowercase();
            assert!(found.ends_with(r"\system32\tar.exe"), "{found}");
        }
    }

    /// A stream read up to its end-of-archive block is whole; one that ends between two entries
    /// (tar.exe stopped early) isn't, even if the reader saw no error. The end block may come in
    /// pieces, as from a pipe.
    #[test]
    fn a_stream_is_whole_only_up_to_its_end_block() {
        /// Hands the stream over 100 bytes at a time.
        struct Pieces<'a>(&'a [u8]);
        impl Read for Pieces<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = buf.len().min(self.0.len()).min(100);
                buf[..n].copy_from_slice(&self.0[..n]);
                self.0 = &self.0[n..];
                Ok(n)
            }
        }
        let mut built = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(3);
        header.set_cksum();
        built
            .append_data(&mut header, "a.txt", &b"abc"[..])
            .unwrap();
        let complete = built.into_inner().unwrap();
        let cut = complete[..1024].to_vec();
        let names = |stream: &mut Marked<Pieces<'_>>| {
            tar::Archive::new(stream)
                .entries()
                .unwrap()
                .map(|e| e.unwrap().path().unwrap().display().to_string())
                .collect::<Vec<_>>()
        };
        let mut whole = Marked::new(Pieces(&complete));
        assert_eq!(names(&mut whole), ["a.txt"]);
        assert!(whole.whole());
        let mut early = Marked::new(Pieces(&cut));
        assert_eq!(names(&mut early), ["a.txt"], "no error either");
        assert!(!early.whole());
    }

    fn opts(cancel: &std::sync::atomic::AtomicBool) -> ExtractOptions<'_> {
        ExtractOptions {
            cancel,
            progress: &|_| {},
            decode_legacy: &|b| String::from_utf8_lossy(b).into_owned(),
            local_time: &|_| None,
            password: None,
            workers: 1,
            taken: None,
        }
    }

    /// A RAR of two programs, and a stand-in for the tar.exe of some Windows 10s (a batch file):
    /// asked for a stream it passes on `stream` and, like the real one, only warns; asked to
    /// extract it leaves `extracted`.
    struct OldTar {
        dir: tempfile::TempDir,
        archive: PathBuf,
        tar: PathBuf,
    }

    const FIRST: &[u8] = b"MZ the first program";
    const SECOND: &[u8] = b"MZ the second program";
    /// [`SECOND`] as "Truncated write" leaves it: its size is right, its end is zeros.
    const CUT: &[u8] = b"MZ the sec\0\0\0\0\0\0\0\0\0\0\0";

    impl OldTar {
        fn new(stream: &[(&str, &[u8])], extracted: &[(&str, &[u8])]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let archive = dir.path().join("driver.rar");
            let file =
                |name, data: &[u8]| rar_sums::build::file(name, data, Some(crc32fast::hash(data)));
            fs::write(
                &archive,
                rar_sums::build::archive(false, &[file("a.exe", FIRST), file("b.exe", SECOND)]),
            )
            .unwrap();
            let mut pax = tar::Builder::new(Vec::new());
            for (name, data) in stream {
                let mut header = tar::Header::new_ustar();
                header.set_size(data.len() as u64);
                header.set_cksum();
                pax.append_data(&mut header, name, *data).unwrap();
            }
            fs::write(dir.path().join("stream.tar"), pax.into_inner().unwrap()).unwrap();
            let from = dir.path().join("extracted");
            fs::create_dir(&from).unwrap();
            for (name, data) in extracted {
                fs::write(from.join(name), data).unwrap();
            }
            let tar = dir.path().join("tar.cmd");
            fs::write(
                &tar,
                "@echo off\r\n\
                 echo tar: b.exe: Truncated write; file may have grown while being archived. 1>&2\r\n\
                 if \"%~1\"==\"--format\" (type \"%~dp0stream.tar\") else copy /y \"%~dp0extracted\\*\" . >nul\r\n\
                 exit /b 1\r\n",
            )
            .unwrap();
            Self { dir, archive, tar }
        }

        /// Extracts; also what is in the destination then.
        fn extract(&self) -> (Result<ExtractSummary, ArchiveError>, Vec<Left>) {
            let dest = self.dir.path().join("out");
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let result = extract(
                &self.tar,
                ArchiveKind::Rar,
                &self.archive,
                &Places::everything(&dest),
                &opts(&cancel),
            );
            let mut left: Vec<_> = fs::read_dir(&dest)
                .unwrap()
                .map(|item| {
                    let item = item.unwrap();
                    (
                        item.file_name().to_string_lossy().into_owned(),
                        fs::read(item.path()).unwrap(),
                    )
                })
                .collect();
            left.sort();
            (result, left)
        }
    }

    /// A file in the destination: its name and content.
    type Left = (String, Vec<u8>);

    fn whole() -> Vec<Left> {
        vec![
            ("a.exe".to_owned(), FIRST.to_vec()),
            ("b.exe".to_owned(), SECOND.to_vec()),
        ]
    }

    /// #1423: a stream that is complete but for a file filled up with zeros used to pass, and the
    /// program extracted didn't start. Now tar.exe extracts it itself.
    #[test]
    fn a_file_cut_short_in_the_stream_is_extracted_anew() {
        let (result, left) = OldTar::new(
            &[("a.exe", FIRST), ("b.exe", CUT)],
            &[("a.exe", FIRST), ("b.exe", SECOND)],
        )
        .extract();
        assert_eq!(result.unwrap().files, 2);
        assert_eq!(left, whole());
    }

    /// When tar.exe's own extraction damages the file too, that is an error and the file is not
    /// left behind.
    #[test]
    fn a_damaged_file_is_never_left_behind() {
        let damaged: [(&str, &[u8]); 2] = [("a.exe", FIRST), ("b.exe", CUT)];
        let (result, left) = OldTar::new(&damaged, &damaged).extract();
        assert!(
            matches!(&result, Err(ArchiveError::Read { path, .. }) if path.ends_with("b.exe")),
            "{result:?}"
        );
        assert_eq!(left, whole()[..1]);
    }

    /// [`FIRST`] with its last byte changed: the size is right, the content isn't.
    const BENT: &[u8] = b"MZ the first prograX";

    /// What [`check`] finds in a folder holding `files`, against the archive of [`OldTar`].
    fn checked(files: &[(&str, &[u8])]) -> Check {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("x.rar");
        let file =
            |name, data: &[u8]| rar_sums::build::file(name, data, Some(crc32fast::hash(data)));
        fs::write(
            &archive,
            rar_sums::build::archive(false, &[file("a.exe", FIRST), file("b.exe", SECOND)]),
        )
        .unwrap();
        let sums = rar_sums::read(&[&archive]).sums().unwrap();
        let root = dir.path().join("staged");
        fs::create_dir(&root).unwrap();
        for (name, data) in files {
            fs::write(root.join(name), data).unwrap();
        }
        let (staged, _) = staged_items(&root).unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        check(&root, &staged, &sums, &opts(&cancel))
            .unwrap()
            .unwrap()
    }

    fn damaged_names(found: &Check) -> Vec<(String, Mismatch)> {
        let mut names: Vec<_> = found
            .damaged
            .iter()
            .map(|d| (d.rel.display().to_string(), d.mismatch))
            .collect();
        names.sort();
        names
    }

    /// The check says which files are damaged and how, and how the number of files compares with
    /// the archive's.
    #[test]
    fn the_check_tells_damaged_missing_and_extra_files() {
        let found = checked(&[("a.exe", FIRST), ("b.exe", SECOND)]);
        assert!(found.is_whole(), "{found:?}");

        // Same size, other content; and a size no file of the archive has.
        let found = checked(&[("a.exe", BENT), ("b.exe", &b"short"[..])]);
        assert!(!found.is_whole());
        assert_eq!(
            damaged_names(&found),
            [
                ("a.exe".to_owned(), Mismatch::Content),
                ("b.exe".to_owned(), Mismatch::Size)
            ]
        );
        assert_eq!((found.files, found.expected, found.unread), (2, 2, 0));
        let said = found.describe();
        assert!(
            said.contains("a.exe (20 bytes, only the CRC-32 differs)"),
            "{said}"
        );
        assert!(
            said.contains("b.exe (5 bytes, size not in the archive)"),
            "{said}"
        );
        assert!(said.contains("0 missing, 0 extra"), "{said}");

        // Only the first file of a known size that is wrong is read; the next one is counted.
        let found = checked(&[("a.exe", BENT), ("b.exe", CUT)]);
        assert_eq!((found.damaged.len(), found.unread), (1, 1));

        let found = checked(&[("a.exe", FIRST)]);
        assert!(!found.is_whole());
        assert!(found.damaged.is_empty());
        assert!(found.describe().contains("1 missing, 0 extra"));
        assert!(matches!(found.error(), ArchiveError::CorruptTar { .. }));

        let found = checked(&[("a.exe", FIRST), ("b.exe", SECOND), ("c.exe", FIRST)]);
        assert!(!found.is_whole());
        assert!(found.describe().contains("0 missing, 1 extra"));
    }

    /// A damaged file is the error shown, by its own name.
    #[test]
    fn the_check_names_the_damaged_file() {
        let found = checked(&[("a.exe", FIRST), ("b.exe", CUT)]);
        assert!(
            matches!(found.error(), ArchiveError::Read { path, .. } if path.ends_with("b.exe"))
        );
    }

    /// The stream blames `a.exe`; tar.exe's own extraction got that one right and has `b.exe`
    /// damaged. The user is told about `b.exe`.
    #[test]
    fn the_error_shown_is_what_the_second_try_found() {
        let (result, _) = OldTar::new(
            &[("a.exe", BENT), ("b.exe", SECOND)],
            &[("a.exe", FIRST), ("b.exe", CUT)],
        )
        .extract();
        assert!(
            matches!(&result, Err(ArchiveError::Read { path, .. }) if path.ends_with("b.exe")),
            "{result:?}"
        );
    }

    /// The stream blames `a.exe`, which the second try got right; what it lacks is `b.exe`. The
    /// error must not name `a.exe`.
    #[test]
    fn a_file_the_second_try_got_right_is_not_blamed() {
        let (result, _) =
            OldTar::new(&[("a.exe", BENT), ("b.exe", SECOND)], &[("a.exe", FIRST)]).extract();
        assert!(
            matches!(&result, Err(ArchiveError::CorruptTar { .. })),
            "{result:?}"
        );
    }

    /// Warnings alone are no failure, as long as every file is whole; a file left out is one.
    #[test]
    fn warnings_pass_only_with_every_file_whole() {
        let good: [(&str, &[u8]); 2] = [("a.exe", FIRST), ("b.exe", SECOND)];
        let (result, left) = OldTar::new(&good, &[]).extract();
        assert_eq!(result.unwrap().files, 2);
        assert_eq!(left, whole());
        let (result, left) = OldTar::new(&good[..1], &good[..1]).extract();
        assert!(result.is_err(), "{result:?}");
        assert_eq!(left, whole()[..1]);
        let (result, left) = OldTar::new(&good[..1], &good).extract();
        assert_eq!(result.unwrap().files, 2, "the second try has it");
        assert_eq!(left, whole());
    }

    /// Through the tar.exe and the archiveint.dll of this Windows: the DLL doesn't mind a wrong
    /// checksum, Arke does.
    #[test]
    fn this_windows_refuses_a_damaged_rar() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("x.rar");
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let opts = opts(&cancel);
        for (n, crc) in [crc32fast::hash(FIRST), 7].into_iter().enumerate() {
            let file = rar_sums::build::file("a.exe", FIRST, Some(crc));
            fs::write(&archive, rar_sums::build::archive(false, &[file])).unwrap();
            let by_tar = tar_exe()
                .map(|tar| (tar, dir.path().join(format!("tar{n}"))))
                .map(|(tar, to)| {
                    let places = Places::everything(&to);
                    let done = extract(&tar, ArchiveKind::Rar, &archive, &places, &opts);
                    drop(places);
                    (done, to)
                });
            let by_dll = super::super::libarchive::api()
                .map(|api| (api, dir.path().join(format!("dll{n}"))))
                .map(|(api, to)| {
                    let done = super::super::libarchive::extract(
                        api,
                        ArchiveKind::Rar,
                        &archive,
                        &Places::everything(&to),
                        &opts,
                    );
                    (done, to)
                });
            for (result, to) in by_tar.into_iter().chain(by_dll) {
                let out = fs::read(to.join("a.exe")).ok();
                if n == 0 {
                    assert!(result.is_ok(), "{result:?}");
                    assert_eq!(out.as_deref(), Some(FIRST));
                } else {
                    assert!(result.is_err(), "{result:?}");
                    assert_eq!(out, None, "{}", to.display());
                }
            }
        }
    }

    /// Only a broken pax stream is retried with tar.exe's own extraction, not a refusal or a
    /// problem on the destination's side.
    #[test]
    fn only_a_broken_stream_is_retried() {
        let broken = || io::Error::from(io::ErrorKind::UnexpectedEof);
        assert!(broke_stream(&ArchiveError::Read {
            path: PathBuf::from("a"),
            source: broken(),
        }));
        assert!(broke_stream(&ArchiveError::CorruptTar { source: broken() }));
        assert!(!broke_stream(&ArchiveError::Encrypted));
        assert!(!broke_stream(&ArchiveError::Write {
            path: PathBuf::from("a"),
            source: broken(),
        }));
    }

    #[test]
    fn maps_tar_exe_failures() {
        let kind = ArchiveKind::Rar;
        assert!(status_error(kind, 0, String::new()).is_none());
        assert!(matches!(
            status_error(kind, STATUS_ACCESS_VIOLATION.cast_signed(), String::new()),
            Some(ArchiveError::TarNames { .. })
        ));
        assert!(matches!(
            status_error(kind, 1, "tar.exe: Unrecognized archive format".into()),
            Some(ArchiveError::SystemUnsupported { format: "RAR", .. })
        ));
        assert!(matches!(
            status_error(kind, 1, "tar.exe: Encrypted file is unsupported".into()),
            Some(ArchiveError::Locked { format: "RAR" })
        ));
        let other = status_error(kind, 2, "tar.exe: Truncated input file".into());
        assert!(
            matches!(&other, Some(ArchiveError::TarFailed { source }) if source.code == 2),
            "{other:?}"
        );
    }
}
