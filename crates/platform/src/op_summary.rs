// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The one line a file operation leaves in `arke.log` when it ends, so "the copy got stuck" or
//! "some items failed" can be read from the log without asking.
//!
//! What it says: how many items, how many bytes, how long, which path ran it (the copy engine,
//! fast copy, fast move, fast recycle, purge), how long single files took where that is measured,
//! and what failed, grouped by error code with the names of the first few and, for a file in
//! use, the program holding it.
//!
//! Nothing here is written per file: the paths only count ([`TimeHist`] is a fixed array of
//! counters), and the line is built once, after the operation, from the failures it collected.
//! The log is capped, and a line per file would push the history before it out.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use arke_core::failure::FailReason;
use arke_core::site::Site;
use parking_lot::Mutex;

use crate::types::{Holder, ItemFailure};

/// A file that took longer than this to copy counts as slow in the summary.
pub const SLOW: Duration = Duration::from_millis(500);

/// Failures of one kind shown by name, at most.
const EXAMPLES: usize = 3;

/// Programs named for one failed item, at most.
const HOLDERS: usize = 2;

/// Buckets of [`TimeHist`]: bucket `b` holds times from `2^b` microseconds up to twice that (the
/// first also anything shorter, the last anything longer: about 8 seconds and up).
const BUCKETS: usize = 24;

/// How long single files took, in a fixed number of counters: the operation records each file
/// with a few atomic additions, and the summary reads the median and the slow tail off it.
/// Percentiles are the upper edge of the bucket they fall in (at most twice too high), capped at
/// the longest time seen.
#[derive(Default)]
pub struct TimeHist {
    buckets: [AtomicU64; BUCKETS],
    count: AtomicU64,
    slow: AtomicU64,
    longest_us: AtomicU64,
}

impl TimeHist {
    /// Notes that one file took `took`. Any thread.
    pub fn record(&self, took: Duration) {
        let us = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
        let bucket = usize::try_from((us | 1).ilog2()).map_or(BUCKETS - 1, |b| b.min(BUCKETS - 1));
        self.buckets[bucket].fetch_add(1, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
        if took > SLOW {
            self.slow.fetch_add(1, Ordering::Relaxed);
        }
        self.longest_us.fetch_max(us, Ordering::Relaxed);
    }

    /// Files recorded.
    pub fn count(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    /// Files that took longer than [`SLOW`].
    pub fn slow(&self) -> u64 {
        self.slow.load(Ordering::Relaxed)
    }

    /// The longest time recorded.
    pub fn longest(&self) -> Duration {
        Duration::from_micros(self.longest_us.load(Ordering::Relaxed))
    }

    /// The time `per_mille` thousandths of the files took at most (500: the median, 990: the
    /// slowest hundredth starts above it); `None` when nothing was recorded.
    pub fn quantile(&self, per_mille: u64) -> Option<Duration> {
        let total = self.count();
        if total == 0 {
            return None;
        }
        let rank = total
            .saturating_mul(per_mille.min(1000))
            .div_ceil(1000)
            .max(1);
        let mut seen = 0u64;
        for (bucket, n) in self.buckets.iter().enumerate() {
            seen += n.load(Ordering::Relaxed);
            if seen >= rank {
                // The last bucket has no upper edge.
                if bucket == BUCKETS - 1 {
                    break;
                }
                let edge = Duration::from_micros(1u64 << (bucket + 1));
                return Some(edge.min(self.longest()));
            }
        }
        Some(self.longest())
    }
}

/// What an operation notes while it runs, for its summary line: which path ran it, how long
/// single files took, and, once it ended, the line itself until the app takes it.
#[derive(Default)]
pub struct OpLog {
    ran: Mutex<Vec<&'static str>>,
    /// Time per file, for the paths that measure it.
    pub files: TimeHist,
    line: Mutex<Option<String>>,
}

impl OpLog {
    /// Notes that `how` ("fast copy", "copy engine"...) ran part of the operation. Once per path,
    /// not per item.
    pub fn ran(&self, how: &'static str) {
        let mut ran = self.ran.lock();
        if !ran.contains(&how) {
            ran.push(how);
        }
    }

    /// The paths that ran, in the order they started.
    pub fn paths(&self) -> Vec<&'static str> {
        self.ran.lock().clone()
    }

    /// Keeps the finished operation's summary line for the app to log with the operation's number.
    pub fn set_line(&self, line: String) {
        *self.line.lock() = Some(line);
    }

    /// The summary line, once; `None` when the operation left none (or it was taken already).
    pub fn take_line(&self) -> Option<String> {
        self.line.lock().take()
    }
}

/// What the operation did, as the summary says it.
pub struct Facts<'a> {
    /// Items the user chose.
    pub items: usize,
    /// Files and folders the operation went through (progress's `done`).
    pub entries: u64,
    /// Bytes copied across volumes; 0 when the operation moves none (deletes, renames).
    pub bytes: u64,
    /// Time from start to end.
    pub took: Duration,
    /// Paths that ran it ([`OpLog::paths`]).
    pub ran: &'a [&'static str],
    /// How long single files took.
    pub files: &'a TimeHist,
    /// What failed.
    pub failed: &'a [ItemFailure],
}

/// The summary line for `facts`. `lookup` names the programs holding a file for the first few
/// failures of a sharing or lock violation that don't have theirs yet (the Restart Manager on
/// Windows); it runs at most [`EXAMPLES`] times per error code, and only for those.
pub fn summary(facts: &Facts<'_>, mut lookup: impl FnMut(&Path) -> Vec<Holder>) -> String {
    use std::fmt::Write as _;
    let mut line = format!("summary: {}", plural(facts.items, "item"));
    // Writing to a String can't fail.
    if facts.entries > 0 {
        let _ = write!(line, " ({} files and folders)", facts.entries);
    }
    if facts.bytes > 0 {
        let _ = write!(line, ", {}", bytes(facts.bytes));
    }
    let _ = write!(line, " in {}", short(facts.took));
    if !facts.ran.is_empty() {
        let _ = write!(line, " via {}", facts.ran.join(" + "));
    }
    if let (Some(p50), Some(p99)) = (facts.files.quantile(500), facts.files.quantile(990)) {
        let _ = write!(
            line,
            "; per file p50 {}, p99 {}, max {}, {} over {}",
            short(p50),
            short(p99),
            short(facts.files.longest()),
            facts.files.slow(),
            short(SLOW)
        );
    }
    if !facts.failed.is_empty() {
        let groups = group(facts.failed, &mut lookup);
        let groups: Vec<String> = groups.iter().map(Group::text).collect();
        let _ = write!(
            line,
            "; {} failed: {}",
            facts.failed.len(),
            groups.join(", ")
        );
    }
    line
}

/// What failures are grouped by: the system's error code when there is one, else the reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    /// A Win32 error (also an HRESULT that wraps one).
    Win32(u32),
    /// Any other HRESULT, such as the copy engine's.
    Hresult(u32),
    /// No code was kept.
    Reason(FailReason),
}

impl Cause {
    fn of(failure: &ItemFailure) -> Self {
        Self::new(failure.code, failure.reason)
    }

    fn new(code: Option<u32>, reason: FailReason) -> Self {
        match code {
            Some(code) if code & 0xFFFF_0000 == 0x8007_0000 => Self::Win32(code & 0xFFFF),
            Some(code) if code <= 0xFFFF => Self::Win32(code),
            Some(code) => Self::Hresult(code),
            None => Self::Reason(reason),
        }
    }

    /// A sharing or lock violation: the file is open in another program.
    const fn is_lock(self) -> bool {
        matches!(self, Self::Win32(32 | 33))
    }

    /// The code and what it means, as the summary names it.
    fn name(self) -> String {
        match self {
            Self::Win32(code) => match meaning(code) {
                Some(text) => format!("{code} {text}"),
                None => format!("error {code}"),
            },
            Self::Hresult(code) => format!("{code:#010x}"),
            Self::Reason(reason) => format!("{reason:?}"),
        }
    }
}

/// What a Win32 error means, for the ones that turn up in file operations.
const fn meaning(code: u32) -> Option<&'static str> {
    Some(match code {
        2 | 3 => "not found",
        5 => "access denied",
        19 => "write protected",
        32 => "sharing violation",
        33 => "lock violation",
        53 | 64 | 67 => "network path lost",
        80 | 183 => "name taken",
        111 | 206 => "path too long",
        112 => "disk full",
        225 | 226 => "blocked by antivirus",
        1224 => "file mapped by a program",
        1920 => "can't access file",
        6009 => "read-only",
        _ => return None,
    })
}

/// Failures of one cause.
struct Group {
    cause: Cause,
    count: usize,
    examples: Vec<Example>,
}

/// One failed item named in the summary.
struct Example {
    name: String,
    holders: Vec<Holder>,
}

impl Group {
    fn text(&self) -> String {
        let named: Vec<String> = self
            .examples
            .iter()
            .map(|example| {
                let holders: Vec<String> = example
                    .holders
                    .iter()
                    .take(HOLDERS)
                    .map(|h| format!("{} (PID {})", h.app, h.pid))
                    .collect();
                if holders.is_empty() {
                    example.name.clone()
                } else {
                    format!("{} held by {}", example.name, holders.join(" and "))
                }
            })
            .collect();
        let more = self.count.saturating_sub(self.examples.len());
        let more = if more > 0 {
            format!(", +{more} more")
        } else {
            String::new()
        };
        format!(
            "{}x {} ({}{more})",
            self.count,
            self.cause.name(),
            named.join(", ")
        )
    }
}

/// `failed` by cause, in the order each first turns up, with the first few of each named.
fn group(failed: &[ItemFailure], lookup: &mut impl FnMut(&Path) -> Vec<Holder>) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for failure in failed {
        let cause = Cause::of(failure);
        let at = groups
            .iter()
            .position(|g| g.cause == cause)
            .unwrap_or_else(|| {
                groups.push(Group {
                    cause,
                    count: 0,
                    examples: Vec::new(),
                });
                groups.len() - 1
            });
        let group = &mut groups[at];
        group.count += 1;
        if group.examples.len() < EXAMPLES {
            let holders = if !failure.holders.is_empty() || !cause.is_lock() {
                failure.holders.clone()
            } else {
                lookup(&failure.path)
            };
            group.examples.push(Example {
                name: failure.name(),
                holders,
            });
        }
    }
    groups
}

/// What kind of place a path is in. The log says this and never the path's names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathKind {
    /// A drive inside the PC.
    Local,
    /// A removable drive (a USB stick, a card).
    Removable,
    /// A network share mapped to a drive letter.
    Mapped,
    /// A `\\server\share` path.
    Unc,
    /// A server reached by Arke itself (SFTP, WebDAV).
    Remote,
    /// A phone or other portable device.
    Phone,
    /// A disc drive.
    Disc,
    /// Inside an archive file.
    Archive,
    /// Anything else, or not told.
    Unknown,
}

impl PathKind {
    /// How the log words it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Local => "local drive",
            Self::Removable => "removable drive",
            Self::Mapped => "mapped drive",
            Self::Unc => "UNC path",
            Self::Remote => "remote server",
            Self::Phone => "phone",
            Self::Disc => "disc drive",
            Self::Archive => "archive",
            Self::Unknown => "unknown place",
        }
    }
}

/// `GetDriveTypeW`'s numbers for a drive letter: the ones [`path_kind`] tells apart.
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;

/// The kind of place `path` is in. `drive_type` says what a drive letter is (`GetDriveTypeW`'s
/// number for it; it is asked once, for a path with a drive letter). Text only otherwise: no
/// network, no disc is touched.
pub fn path_kind(path: &Path, drive_type: impl FnOnce(char) -> u32) -> PathKind {
    match arke_core::site::site_of(path) {
        Site::Server(url) if url.scheme.is_mtp() => return PathKind::Phone,
        Site::Server(_) => return PathKind::Remote,
        Site::Archive(_) => return PathKind::Archive,
        Site::Unknown => return PathKind::Unknown,
        Site::Disk => {}
    }
    let text = path.to_string_lossy().replace('/', "\\");
    if text.starts_with(r"\\?\UNC\") {
        return PathKind::Unc;
    }
    let local = text.strip_prefix(r"\\?\").unwrap_or(&text);
    if local.starts_with(r"\\") {
        // `\\.\` and `\\?\` are device names, not servers.
        return if local.starts_with(r"\\.\") || local.starts_with(r"\\?\") {
            PathKind::Unknown
        } else {
            PathKind::Unc
        };
    }
    let mut chars = local.chars();
    match (chars.next(), chars.next()) {
        (Some(letter), Some(':')) if letter.is_ascii_alphabetic() => {
            match drive_type(letter.to_ascii_uppercase()) {
                DRIVE_FIXED | DRIVE_RAMDISK => PathKind::Local,
                DRIVE_REMOVABLE => PathKind::Removable,
                DRIVE_REMOTE => PathKind::Mapped,
                DRIVE_CDROM => PathKind::Disc,
                _ => PathKind::Unknown,
            }
        }
        _ => PathKind::Unknown,
    }
}

/// The one line a failed operation leaves in the log (at WARN): the operation (`verb`), each
/// cause with how many items it failed, the error code and what it means where there is one, and
/// the kind of place; then which paths ran it (`ran`, [`OpLog::paths`]). No name of anything on
/// the user's disks. `causes` has one entry per item: the system's code (or none), the reason
/// and the kind of place of the item.
pub fn failure_line(
    verb: &str,
    causes: &[(Option<u32>, FailReason, PathKind)],
    ran: &[&str],
) -> String {
    let mut groups: Vec<(Cause, PathKind, usize)> = Vec::new();
    for &(code, reason, kind) in causes {
        let cause = Cause::new(code, reason);
        match groups
            .iter_mut()
            .find(|(c, k, _)| *c == cause && *k == kind)
        {
            Some(group) => group.2 += 1,
            None => groups.push((cause, kind, 1)),
        }
    }
    let groups: Vec<String> = groups
        .iter()
        .map(|(cause, kind, count)| format!("{count}x {} on {}", cause.name(), kind.name()))
        .collect();
    let mut line = format!("{verb} failed: {}", groups.join(", "));
    if !ran.is_empty() {
        // Writing to a String can't fail.
        let _ = std::fmt::Write::write_fmt(&mut line, format_args!("; via {}", ran.join(" + ")));
    }
    line
}

/// `n` of `what`, as "1 item" or "3 items".
fn plural(n: usize, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

/// A size with one decimal: "512 B", "3.2 GB".
fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut unit = 0;
    let mut scale = 1u128;
    while unit + 1 < UNITS.len() && u128::from(n) >= scale * 1024 {
        scale *= 1024;
        unit += 1;
    }
    if unit == 0 {
        return format!("{n} B");
    }
    let tenths = u128::from(n) * 10 / scale;
    format!("{}.{} {}", tenths / 10, tenths % 10, UNITS[unit])
}

/// A time as "850us", "12ms", "4.2s" or "3m05s".
fn short(d: Duration) -> String {
    if d < Duration::from_millis(1) {
        format!("{}us", d.as_micros())
    } else if d < Duration::from_secs(1) {
        format!("{}ms", d.as_millis())
    } else if d < Duration::from_secs(60) {
        let tenths = d.as_millis() / 100;
        format!("{}.{}s", tenths / 10, tenths % 10)
    } else {
        let secs = d.as_secs();
        format!("{}m{:02}s", secs / 60, secs % 60)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn failure(path: &str, code: Option<u32>, reason: FailReason) -> ItemFailure {
        let failure = ItemFailure::new(PathBuf::from(path), reason, String::new());
        match code {
            Some(code) => failure.with_code(code),
            None => failure,
        }
    }

    fn facts<'a>(
        files: &'a TimeHist,
        failed: &'a [ItemFailure],
        ran: &'a [&'static str],
    ) -> Facts<'a> {
        Facts {
            items: 2,
            entries: 12,
            bytes: 3 * 1024 * 1024 * 1024 + 300 * 1024 * 1024,
            took: Duration::from_millis(41_300),
            ran,
            files,
            failed,
        }
    }

    #[test]
    fn times_are_counted_in_a_fixed_histogram() {
        let hist = TimeHist::default();
        assert_eq!(hist.quantile(500), None);
        for _ in 0..98 {
            hist.record(Duration::from_millis(10));
        }
        hist.record(Duration::from_millis(600));
        hist.record(Duration::from_secs(3));
        assert_eq!(hist.count(), 100);
        assert_eq!(hist.slow(), 2);
        assert_eq!(hist.longest(), Duration::from_secs(3));
        // 10 ms falls in the bucket [8.2 ms, 16.4 ms): its upper edge.
        assert_eq!(hist.quantile(500), Some(Duration::from_micros(16_384)));
        // The 99th file of 100 is the 600 ms one: [524 ms, 1.05 s).
        assert_eq!(hist.quantile(990), Some(Duration::from_micros(1_048_576)));
        // Never more than what was seen.
        assert_eq!(hist.quantile(1000), Some(Duration::from_secs(3)));
    }

    #[test]
    fn an_extreme_time_lands_in_the_last_bucket() {
        let hist = TimeHist::default();
        hist.record(Duration::ZERO);
        hist.record(Duration::from_hours(24));
        assert_eq!(hist.count(), 2);
        assert_eq!(hist.slow(), 1);
        assert_eq!(hist.quantile(1000), Some(Duration::from_hours(24)));
    }

    #[test]
    fn sizes_and_times_read_short() {
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(1536), "1.5 KB");
        assert_eq!(bytes(3 * 1024 * 1024 * 1024 + 300 * 1024 * 1024), "3.2 GB");
        assert_eq!(bytes(5 * 1024 * 1024 * 1024 * 1024), "5.0 TB");
        assert!(bytes(u64::MAX).ends_with(" TB"));
        assert_eq!(short(Duration::from_micros(850)), "850us");
        assert_eq!(short(Duration::from_millis(12)), "12ms");
        assert_eq!(short(Duration::from_millis(4_250)), "4.2s");
        assert_eq!(short(Duration::from_secs(185)), "3m05s");
    }

    #[test]
    fn a_clean_operation_is_a_short_line() {
        let hist = TimeHist::default();
        let line = summary(&facts(&hist, &[], &[]), |_| unreachable!());
        assert_eq!(
            line,
            "summary: 2 items (12 files and folders), 3.2 GB in 41.3s"
        );
    }

    #[test]
    fn the_line_names_the_path_and_the_time_per_file() {
        let hist = TimeHist::default();
        hist.record(Duration::from_millis(10));
        hist.record(Duration::from_millis(900));
        let line = summary(
            &facts(&hist, &[], &["fast copy", "copy engine"]),
            |_| unreachable!(),
        );
        assert_eq!(
            line,
            "summary: 2 items (12 files and folders), 3.2 GB in 41.3s via fast copy + copy engine; \
             per file p50 16ms, p99 900ms, max 900ms, 1 over 500ms"
        );
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn failures_are_grouped_by_code_with_the_first_three_named() {
        let hist = TimeHist::default();
        let failed = vec![
            failure("C:\\t\\a.docx", Some(32), FailReason::InUse),
            // The engine's HRESULT of the same error joins the same group.
            failure("C:\\t\\b.docx", Some(0x8007_0020), FailReason::InUse),
            failure("C:\\t\\bad.exe", Some(225), FailReason::Other),
            failure("C:\\t\\c.docx", Some(32), FailReason::InUse),
            failure("C:\\t\\d.docx", Some(32), FailReason::InUse),
            failure("C:\\t\\e.docx", Some(32), FailReason::InUse),
            failure("C:\\t\\f", Some(0x8027_0027), FailReason::InUse),
            failure("C:\\t\\g", None, FailReason::TooBigForBin),
        ];
        let mut asked = Vec::new();
        let line = summary(&facts(&hist, &failed, &[]), |path| {
            asked.push(path.to_path_buf());
            vec![Holder {
                app: "Word".into(),
                pid: 77,
            }]
        });
        assert_eq!(
            line,
            "summary: 2 items (12 files and folders), 3.2 GB in 41.3s; 8 failed: \
             5x 32 sharing violation (a.docx held by Word (PID 77), b.docx held by Word (PID 77), \
             c.docx held by Word (PID 77), +2 more), 1x 225 blocked by antivirus (bad.exe), \
             1x 0x80270027 (f), 1x TooBigForBin (g)"
        );
        // Only the three named were looked up, and only they.
        assert_eq!(asked.len(), 3);
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn holders_found_already_are_not_looked_up_again() {
        let hist = TimeHist::default();
        let mut held = failure("C:\\t\\a.docx", Some(33), FailReason::InUse);
        held.holders = vec![
            Holder {
                app: "Excel".into(),
                pid: 5,
            },
            Holder {
                app: "Word".into(),
                pid: 6,
            },
            Holder {
                app: "Third".into(),
                pid: 7,
            },
        ];
        let line = summary(&facts(&hist, &[held], &[]), |_| unreachable!());
        assert!(
            line.ends_with("1x 33 lock violation (a.docx held by Excel (PID 5) and Word (PID 6))"),
            "{line}"
        );
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn other_causes_are_never_looked_up() {
        let hist = TimeHist::default();
        let failed = vec![
            failure("C:\\t\\a", Some(5), FailReason::AccessDenied),
            failure("C:\\t\\b", Some(87), FailReason::Other),
        ];
        let line = summary(&facts(&hist, &failed, &[]), |_| unreachable!());
        assert!(
            line.ends_with("2 failed: 1x 5 access denied (a), 1x error 87 (b)"),
            "{line}"
        );
    }

    #[test]
    fn a_place_is_told_by_its_kind_not_its_names() {
        let drive = |letter: char| match letter {
            'C' => DRIVE_FIXED,
            'E' => DRIVE_REMOVABLE,
            'Z' => DRIVE_REMOTE,
            'G' => DRIVE_CDROM,
            _ => 0,
        };
        let kind = |path: &str| path_kind(Path::new(path), drive);
        assert_eq!(kind(r"C:\a\b"), PathKind::Local);
        assert_eq!(kind(r"c:/a/b"), PathKind::Local);
        assert_eq!(kind(r"\\?\E:\a"), PathKind::Removable);
        assert_eq!(kind(r"Z:\"), PathKind::Mapped);
        assert_eq!(kind(r"G:\x.iso"), PathKind::Disc);
        assert_eq!(kind(r"Q:\x"), PathKind::Unknown);
        assert_eq!(kind(r"\\nas\share\a"), PathKind::Unc);
        assert_eq!(kind(r"\\?\UNC\nas\share"), PathKind::Unc);
        assert_eq!(kind(r"\\.\PhysicalDrive0"), PathKind::Unknown);
        assert_eq!(kind("sftp://me@host/home"), PathKind::Remote);
        assert_eq!(kind("mtp://pixel-7/Internal/DCIM"), PathKind::Phone);
        assert_eq!(kind("relative"), PathKind::Unknown);
        let in_archive = if cfg!(windows) {
            "archive://C:/docs/pack.zip!/a"
        } else {
            "archive:///docs/pack.zip!/a"
        };
        assert_eq!(kind(in_archive), PathKind::Archive);
    }

    #[test]
    fn a_failed_operation_is_one_line_of_causes_and_paths() {
        use FailReason::{AccessDenied, InUse};
        let causes = [
            (Some(5), AccessDenied, PathKind::Local),
            (Some(0x8007_0005), AccessDenied, PathKind::Local),
            (Some(53), InUse, PathKind::Unc),
            (None, AccessDenied, PathKind::Phone),
        ];
        assert_eq!(
            failure_line("op.copy", &causes, &["fast copy", "copy engine"]),
            "op.copy failed: 2x 5 access denied on local drive, 1x 53 network path lost on UNC \
             path, 1x AccessDenied on phone; via fast copy + copy engine"
        );
        assert_eq!(
            failure_line("op.rename", &causes[..1], &[]),
            "op.rename failed: 1x 5 access denied on local drive"
        );
    }

    #[test]
    fn the_log_keeps_each_path_once_and_gives_the_line_once() {
        let log = OpLog::default();
        log.ran("fast copy");
        log.ran("copy engine");
        log.ran("fast copy");
        assert_eq!(log.paths(), ["fast copy", "copy engine"]);
        assert_eq!(log.take_line(), None);
        log.set_line("summary: x".into());
        assert_eq!(log.take_line().as_deref(), Some("summary: x"));
        assert_eq!(log.take_line(), None);
    }
}
