// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What an FTP server lists, read into [`Item`]s: MLSD's facts, and the two layouts of LIST that
//! servers use (Unix's `ls -l` and the DOS-style one). A line that makes no sense is skipped, never
//! an error: a folder with one odd line still lists.
//!
//! Names stay the bytes the server sent: which encoding they are in is for the caller to say.

use std::time::{Duration, SystemTime};

/// Longest line read as part of a listing; a longer one is skipped.
pub(super) const MAX_LINE: usize = 8 * 1024;

/// What an item is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    File,
    Dir,
    /// A symbolic link; where it leads is not in the listing.
    Link,
}

/// One item of a listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Item {
    /// As sent, in whatever encoding the server uses.
    pub(super) name: Vec<u8>,
    pub(super) kind: Kind,
    /// 0 for folders and links, and when the line gives none.
    pub(super) size: u64,
    pub(super) modified: Option<SystemTime>,
}

/// The lines of a listing: split at line ends, without them, the empty and over-long ones left out.
pub(super) fn lines(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split(|b| *b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter(|line| !line.is_empty() && line.len() <= MAX_LINE)
}

/// The item a line of LIST describes, in either layout; `now` tells which year a time without one
/// is in.
pub(super) fn parse_list(line: &[u8], now: SystemTime) -> Option<Item> {
    parse_unix(line, now).or_else(|| parse_dos(line))
}

/// Days since 1970-01-01 of a date in the Gregorian calendar; `None` for a day that doesn't exist.
fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let year_of_era = y.rem_euclid(400);
    let m = i64::from(month);
    let day_of_year = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    Some(era * 146_097 + day_of_era - 719_468)
}

/// The year `days` after 1970-01-01 falls in.
fn year_of(days: i64) -> i64 {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let year = year_of_era + era * 400;
    if shifted_month >= 10 { year + 1 } else { year }
}

const fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

const fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Seconds since 1970, also of a time before it.
fn unix_seconds(time: SystemTime) -> i64 {
    let whole = |length: Duration| i64::try_from(length.as_secs()).unwrap_or(i64::MAX);
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => whole(after),
        Err(before) => -whole(before.duration()),
    }
}

/// `time` as `MFMT` takes it, `YYYYMMDDHHMMSS` in UTC; `None` for a year that isn't four digits.
pub(super) fn fact_time(time: SystemTime) -> Option<String> {
    let seconds = unix_seconds(time);
    let (year, month, day) = arke_core::time::civil_from_days(seconds.div_euclid(86_400));
    let of_day = seconds.rem_euclid(86_400);
    (1..=9999).contains(&year).then(|| {
        format!(
            "{year:04}{month:02}{day:02}{:02}{:02}{:02}",
            of_day / 3600,
            of_day / 60 % 60,
            of_day % 60
        )
    })
}

/// Whether a listed time has hours and minutes: an old file's line gives only its day, which reads
/// as midnight.
pub(super) fn has_clock(listed: SystemTime) -> bool {
    unix_seconds(listed) % 86_400 != 0
}

/// How far east of UTC (in seconds) a clock is that shows `listed` (read as if it were UTC) at the
/// moment `utc`. Zones lie on quarters of an hour, and a listing leaves the seconds off. `None`
/// when that is no zone there is: the file changed in between, or one of the two is wrong.
pub(super) fn zone_between(listed: SystemTime, utc: SystemTime) -> Option<i64> {
    const QUARTER: i64 = 15 * 60;
    let apart = unix_seconds(listed) - unix_seconds(utc);
    let east = (apart + QUARTER / 2).div_euclid(QUARTER) * QUARTER;
    let real = (-12 * 3600..=14 * 3600).contains(&east);
    (real && (apart - east).abs() <= 60).then_some(east)
}

/// The moment a clock `east` seconds east of UTC shows `listed`.
pub(super) fn moved_west(listed: SystemTime, east: i64) -> SystemTime {
    let length = Duration::from_secs(east.unsigned_abs());
    let moved = if east < 0 {
        listed.checked_add(length)
    } else {
        listed.checked_sub(length)
    };
    moved.unwrap_or(listed)
}

/// The moment this PC's clock shows `listed`, with the summer time of that day.
#[cfg(windows)]
pub(super) fn by_this_pcs_clock(listed: SystemTime) -> SystemTime {
    /// 1970-01-01 as an OLE date.
    const EPOCH: f64 = 25_569.0;
    #[expect(
        clippy::cast_precision_loss,
        reason = "a listed year has four digits: far from where seconds get lost"
    )]
    let days = unix_seconds(listed) as f64 / 86_400.0;
    crate::wpd::ole_date(EPOCH + days).unwrap_or(listed)
}

/// Elsewhere the zone isn't looked up: the time is taken as UTC.
#[cfg(not(windows))]
pub(super) const fn by_this_pcs_clock(listed: SystemTime) -> SystemTime {
    listed
}

/// A moment in UTC; LIST's times are set right later, by the server's zone. `None` for one that
/// doesn't exist or is before 1970.
fn at(year: i64, month: u32, day: u32, time: (u32, u32, u32)) -> Option<SystemTime> {
    let (hour, minute, second) = time;
    if !(1970..=9999).contains(&year) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day)?;
    let secs = days * 86_400 + i64::from(hour * 3600 + minute * 60 + second);
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(secs).ok()?))
}

/// `YYYYMMDDHHMMSS`, with fractions of a second left off: MLSD's `modify` fact, and MDTM's reply.
pub(super) fn parse_fact_time(text: &str) -> Option<SystemTime> {
    let digits = text.trim().get(..14)?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let part = |range: std::ops::Range<usize>| -> Option<u32> { digits.get(range)?.parse().ok() };
    at(
        i64::from(part(0..4)?),
        part(4..6)?,
        part(6..8)?,
        (part(8..10)?, part(10..12)?, part(12..14)?),
    )
}

/// One line of MLSD (or the fact line of an MLST reply, without its leading space): facts
/// separated by `;`, one space, and then the name, which may itself start or end with spaces.
/// `None` for the folder itself and its parent (`cdir`, `pdir`), and for a line without a type.
pub(super) fn parse_mlsd(line: &[u8]) -> Option<Item> {
    let space = line.iter().position(|b| *b == b' ')?;
    let (facts, name) = (&line[..space], &line[space + 1..]);
    if name.is_empty() {
        return None;
    }
    let mut kind = None;
    let mut size = 0;
    let mut modified = None;
    for fact in facts.split(|b| *b == b';') {
        let Some(eq) = fact.iter().position(|b| *b == b'=') else {
            continue;
        };
        let key = String::from_utf8_lossy(&fact[..eq]).to_ascii_lowercase();
        let value = String::from_utf8_lossy(&fact[eq + 1..]).into_owned();
        match key.as_str() {
            "type" => {
                let value = value.to_ascii_lowercase();
                kind = match value.as_str() {
                    "cdir" | "pdir" => return None,
                    "dir" => Some(Kind::Dir),
                    v if v.starts_with("os.unix=slink") || v.starts_with("os.unix=symlink") => {
                        Some(Kind::Link)
                    }
                    _ => Some(Kind::File),
                };
            }
            "size" => size = value.trim().parse().unwrap_or(0),
            "modify" => modified = parse_fact_time(&value),
            _ => {}
        }
    }
    let kind = kind?;
    Some(Item {
        name: name.to_vec(),
        kind,
        size: if kind == Kind::File { size } else { 0 },
        modified,
    })
}

/// The words of a line with where each starts and ends, as many as `max`.
fn words(line: &[u8], max: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (at, byte) in line.iter().enumerate() {
        let space = matches!(byte, b' ' | b'\t');
        match (start, space) {
            (None, false) => start = Some(at),
            (Some(from), true) => {
                out.push((from, at));
                start = None;
                if out.len() == max {
                    return out;
                }
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        out.push((from, line.len()));
    }
    out
}

fn is_number(word: &[u8]) -> bool {
    !word.is_empty() && word.iter().all(u8::is_ascii_digit)
}

fn number(word: &[u8]) -> Option<u32> {
    std::str::from_utf8(word).ok()?.parse().ok()
}

fn month_of(word: &[u8]) -> Option<u32> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let word = String::from_utf8_lossy(word).to_ascii_lowercase();
    let at = MONTHS.iter().position(|m| *m == word)?;
    u32::try_from(at + 1).ok()
}

/// `HH:MM`.
fn clock(word: &[u8]) -> Option<(u32, u32)> {
    let (hour, minute) = word.split_at(word.iter().position(|b| *b == b':')?);
    let minute = &minute[1..];
    if hour.is_empty() || hour.len() > 2 || minute.len() != 2 {
        return None;
    }
    Some((number(hour)?, number(minute)?))
}

/// What follows the date: the single space after it, and the name.
fn name_after(line: &[u8], end: usize) -> Option<&[u8]> {
    let rest = line.get(end..)?;
    let rest = rest
        .strip_prefix(b" ")
        .or_else(|| rest.strip_prefix(b"\t"))?;
    (!rest.is_empty()).then_some(rest)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The time of a Unix listing: a year alone, or a time of day, which says the last six months and
/// so is in the year it is not ahead of `now` by more than a day.
fn unix_time(month: u32, day: u32, third: &[u8], now: SystemTime) -> Option<SystemTime> {
    if third.len() == 4 && is_number(third) {
        return at(i64::from(number(third)?), month, day, (0, 0, 0));
    }
    let (hour, minute) = clock(third)?;
    let since = now.duration_since(SystemTime::UNIX_EPOCH).ok()?;
    let this_year = year_of(i64::try_from(since.as_secs() / 86_400).ok()?);
    let limit = now + Duration::from_hours(24);
    match at(this_year, month, day, (hour, minute, 0)) {
        Some(time) if time <= limit => Some(time),
        _ => at(this_year - 1, month, day, (hour, minute, 0)),
    }
}

/// `drwxr-xr-x   2 owner group     4096 Jan  1  2024 name`, also with a time in the place of the
/// year, with no group, and with an ISO date (`2024-01-01 12:30`) in place of month and day.
fn parse_unix(line: &[u8], now: SystemTime) -> Option<Item> {
    let kind = match line.first()? {
        b'd' => Kind::Dir,
        b'l' => Kind::Link,
        b'-' | b'c' | b'b' | b'p' | b's' => Kind::File,
        _ => return None,
    };
    let spans = words(line, 12);
    let piece = |ix: usize| spans.get(ix).map(|&(from, to)| &line[from..to]);
    if spans.first().is_none_or(|&(from, to)| to - from < 9) {
        return None;
    }
    // The size is the number just before the date, wherever the owner and group columns end.
    for ix in 2..spans.len().saturating_sub(1) {
        let (size, date) = (piece(ix - 1)?, piece(ix)?);
        if !is_number(size) {
            continue;
        }
        let (modified, last) = if let Some(month) = month_of(date) {
            let (Some(day), Some(third)) = (piece(ix + 1), piece(ix + 2)) else {
                continue;
            };
            if !is_number(day) || day.len() > 2 {
                continue;
            }
            let Some(time) = unix_time(month, number(day)?, third, now) else {
                continue;
            };
            (Some(time), ix + 2)
        } else if let Some(time) = iso_date(date, piece(ix + 1)) {
            (time, ix + 1)
        } else {
            continue;
        };
        let name = name_after(line, spans.get(last)?.1)?;
        let name = if kind == Kind::Link {
            find(name, b" -> ").map_or(name, |arrow| &name[..arrow])
        } else {
            name
        };
        if name.is_empty() {
            return None;
        }
        return Some(Item {
            name: name.to_vec(),
            kind,
            size: if kind == Kind::File {
                std::str::from_utf8(size)
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0)
            } else {
                0
            },
            modified,
        });
    }
    None
}

/// `2024-01-15` and `12:30` (the second word), as `Some(time)` when they are one; the time is
/// `None` inside when it can't exist.
#[expect(
    clippy::option_option,
    reason = "not a date, and a date that can't exist, are two answers"
)]
fn iso_date(date: &[u8], time: Option<&[u8]>) -> Option<Option<SystemTime>> {
    let mut parts = date.split(|b| *b == b'-');
    let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || year.len() != 4 || !is_number(year) {
        return None;
    }
    let (hour, minute) = clock(time?)?;
    Some(at(
        i64::from(number(year)?),
        number(month)?,
        number(day)?,
        (hour, minute, 0),
    ))
}

/// `01-15-24  03:45PM       <DIR>          name` and `01-15-2024  03:45PM        1234 name`.
fn parse_dos(line: &[u8]) -> Option<Item> {
    let spans = words(line, 3);
    let [date, time, size] =
        [spans.first()?, spans.get(1)?, spans.get(2)?].map(|&(from, to)| &line[from..to]);
    let mut parts = date.split(|b| *b == b'-');
    let (month, day, year) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || !is_number(month) || !is_number(day) || !is_number(year) {
        return None;
    }
    let year = match (year.len(), i64::from(number(year)?)) {
        (4, year) => year,
        (2, year) if year < 70 => 2000 + year,
        (2, year) => 1900 + year,
        _ => return None,
    };
    let has_suffix = time.len() > 2 && time[time.len() - 2..].iter().all(u8::is_ascii_alphabetic);
    let (clock_part, suffix) = if has_suffix {
        time.split_at(time.len() - 2)
    } else {
        (time, &b""[..])
    };
    let (mut hour, minute) = clock(clock_part)?;
    if !suffix.is_empty() {
        if !(1..=12).contains(&hour) {
            return None;
        }
        let pm = suffix.eq_ignore_ascii_case(b"PM");
        if !pm && !suffix.eq_ignore_ascii_case(b"AM") {
            return None;
        }
        hour = hour % 12 + if pm { 12 } else { 0 };
    }
    let modified = at(year, number(month)?, number(day)?, (hour, minute, 0));
    let (kind, size) = if size.eq_ignore_ascii_case(b"<DIR>") {
        (Kind::Dir, 0)
    } else {
        let digits: Vec<u8> = size.iter().copied().filter(|b| *b != b',').collect();
        if !is_number(&digits) {
            return None;
        }
        let size = std::str::from_utf8(&digits).ok()?.parse().unwrap_or(0);
        (Kind::File, size)
    };
    // The name follows the size after the padding: a name that starts with spaces loses them.
    let rest = &line[spans.get(2)?.1..];
    let name = &rest[rest
        .iter()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count()..];
    if name.is_empty() {
        return None;
    }
    Some(Item {
        name: name.to_vec(),
        kind,
        size,
        modified,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-16 12:00 UTC.
    fn now() -> SystemTime {
        at(2026, 12, 16, (12, 0, 0)).unwrap()
    }

    fn secs(time: Option<SystemTime>) -> u64 {
        time.unwrap()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    #[test]
    fn dates_are_counted_from_1970() {
        assert_eq!(secs(at(1970, 1, 1, (0, 0, 0))), 0);
        assert_eq!(secs(at(1994, 11, 6, (8, 49, 37))), 784_111_777);
        assert_eq!(secs(at(2024, 2, 29, (0, 0, 0))), 1_709_164_800);
        assert_eq!(at(2025, 2, 29, (0, 0, 0)), None, "no such day");
        assert_eq!(
            at(1969, 12, 31, (23, 59, 59)),
            None,
            "before the epoch is unknown"
        );
        assert_eq!(at(2024, 13, 1, (0, 0, 0)), None);
        assert_eq!(year_of(0), 1970);
        assert_eq!(year_of(19_722), 2023, "2023-12-31");
        assert_eq!(year_of(19_723), 2024, "2024-01-01");
        assert_eq!(year_of(19_787), 2024, "2024-03-05");
    }

    #[test]
    fn mlsd_facts_name_and_time() {
        let file = parse_mlsd(b"type=file;size=1234;modify=20240115154530.123;perm=r; my file.txt")
            .unwrap();
        assert_eq!(file.name, b"my file.txt");
        assert_eq!((file.kind, file.size), (Kind::File, 1234));
        assert_eq!(secs(file.modified), secs(at(2024, 1, 15, (15, 45, 30))));
        let dir = parse_mlsd(b"Type=DIR;Modify=20240115154530; sub").unwrap();
        assert_eq!((dir.kind, dir.size), (Kind::Dir, 0));
        let link = parse_mlsd(b"type=OS.unix=slink:/srv/x;size=3; shortcut").unwrap();
        assert_eq!(link.kind, Kind::Link);
        // Spaces at either end of a name are part of it.
        assert_eq!(
            parse_mlsd(b"type=file;  padded ").unwrap().name,
            b" padded "
        );
        assert_eq!(parse_mlsd(b"type=cdir; .").map(|i| i.name), None);
        assert_eq!(parse_mlsd(b"type=pdir; ..").map(|i| i.name), None);
        assert_eq!(parse_mlsd(b"size=5; no type"), None);
        assert_eq!(parse_mlsd(b"type=file;"), None, "no name");
        assert_eq!(parse_mlsd(b"nonsense"), None);
    }

    #[test]
    fn unix_lines_with_years_times_links_and_odd_names() {
        let list = |line: &str| parse_list(line.as_bytes(), now());
        let dir = list("drwxr-xr-x   2 ftp  ftp      4096 Jan 15  2024 Photos 2024").unwrap();
        assert_eq!(
            (dir.name.as_slice(), dir.kind, dir.size),
            (&b"Photos 2024"[..], Kind::Dir, 0)
        );
        assert_eq!(secs(dir.modified), secs(at(2024, 1, 15, (0, 0, 0))));
        let file = list("-rw-r--r--   1 ftp  ftp   1048576 Nov 10 08:30 report final.pdf").unwrap();
        assert_eq!(
            (file.name.as_slice(), file.size),
            (&b"report final.pdf"[..], 1_048_576)
        );
        assert_eq!(
            secs(file.modified),
            secs(at(2026, 11, 10, (8, 30, 0))),
            "this year"
        );
        // A time in the future of the year is last year's.
        let old = list("-rw-r--r--   1 ftp  ftp         5 Dec 20 08:30 old.txt").unwrap();
        assert_eq!(secs(old.modified), secs(at(2025, 12, 20, (8, 30, 0))));
        // A day ahead is still this year (clock differences).
        let tomorrow = list("-rw-r--r--   1 ftp  ftp         5 Dec 17 08:30 now.txt").unwrap();
        assert_eq!(secs(tomorrow.modified), secs(at(2026, 12, 17, (8, 30, 0))));
        let link =
            list("lrwxrwxrwx   1 ftp  ftp         4 Jan  1  2024 latest -> releases/2024").unwrap();
        assert_eq!(
            (link.name.as_slice(), link.kind, link.size),
            (&b"latest"[..], Kind::Link, 0)
        );
        // No group column; spaces at either end of the name; tabs.
        let no_group = list("-rw-r--r--   1 ftp 77 Jan  1  2024  lead and trail  ").unwrap();
        assert_eq!(no_group.name, b" lead and trail  ");
        assert_eq!(no_group.size, 77);
        let tabbed = list("-rw-r--r--\t1\tftp\tftp\t9\tJan\t1\t2024\ttab.txt").unwrap();
        assert_eq!(tabbed.name, b"tab.txt");
        // ISO dates.
        let iso = list("-rw-r--r-- 1 ftp ftp 12 2024-01-15 10:30 iso name").unwrap();
        assert_eq!(iso.name, b"iso name");
        assert_eq!(secs(iso.modified), secs(at(2024, 1, 15, (10, 30, 0))));
        // A name that looks like a date does not confuse it.
        let tricky =
            list("-rw-r--r--   1 ftp  ftp         5 Jan  1  2024 Feb 3 2020 12:00 x").unwrap();
        assert_eq!(tricky.name, b"Feb 3 2020 12:00 x");
        assert_eq!(tricky.size, 5);
        // Feb 29 on a leap year's time of day, read in a year that has none.
        let leap = parse_list(
            b"-rw-r--r--   1 ftp  ftp         5 Feb 29 08:30 leap.txt",
            at(2025, 3, 1, (0, 0, 0)).unwrap(),
        )
        .unwrap();
        assert_eq!(secs(leap.modified), secs(at(2024, 2, 29, (8, 30, 0))));
    }

    #[test]
    fn the_zone_is_what_two_clocks_differ_by() {
        let utc = at(2026, 12, 16, (8, 5, 42)).unwrap();
        let zone = |time| zone_between(at(2026, 12, 16, time).unwrap(), utc);
        // The listing leaves the seconds off, and rounds down or up.
        assert_eq!(zone((16, 5, 0)), Some(8 * 3600));
        assert_eq!(zone((16, 6, 0)), Some(8 * 3600));
        assert_eq!(zone((8, 5, 0)), Some(0));
        assert_eq!(zone((13, 35, 0)), Some(5 * 3600 + 1800), "India");
        assert_eq!(zone((3, 5, 0)), Some(-5 * 3600));
        assert_eq!(zone((16, 12, 0)), None, "changed in between");
        let far = at(2026, 12, 18, (8, 5, 0)).unwrap();
        assert_eq!(zone_between(far, utc), None);
        let listed = at(2026, 12, 16, (16, 5, 0)).unwrap();
        assert_eq!(
            moved_west(listed, 8 * 3600),
            at(2026, 12, 16, (8, 5, 0)).unwrap()
        );
        assert!(has_clock(listed));
        assert!(!has_clock(at(2024, 1, 15, (0, 0, 0)).unwrap()));
    }

    #[test]
    fn dos_lines() {
        let list = |line: &str| parse_list(line.as_bytes(), now());
        let dir = list("01-15-24  03:45PM       <DIR>          My Folder").unwrap();
        assert_eq!(
            (dir.name.as_slice(), dir.kind),
            (&b"My Folder"[..], Kind::Dir)
        );
        assert_eq!(secs(dir.modified), secs(at(2024, 1, 15, (15, 45, 0))));
        let file = list("01-15-2024  12:05AM              1,234 notes  v2.txt ").unwrap();
        assert_eq!(
            (file.name.as_slice(), file.size),
            (&b"notes  v2.txt "[..], 1234)
        );
        assert_eq!(
            secs(file.modified),
            secs(at(2024, 1, 15, (0, 5, 0))),
            "12 AM is midnight"
        );
        let noon = list("12-31-99  12:00PM  5 y2k.txt").unwrap();
        assert_eq!(secs(noon.modified), secs(at(1999, 12, 31, (12, 0, 0))));
        let h24 = list("03-04-25  17:20  5 plain.txt").unwrap();
        assert_eq!(secs(h24.modified), secs(at(2025, 3, 4, (17, 20, 0))));
    }

    #[test]
    fn lines_that_make_no_sense_are_skipped() {
        for line in [
            "total 12",
            "",
            "drwxr-xr-x",
            "-rw-r--r-- 1 a b notanumber Jan 1 2024 x",
            "-rw-r--r-- 1 a b 5 Foo 1 2024 x",
            "-rw-r--r-- 1 a b 5 Jan 99 2024 x",
            "-rw-r--r-- 1 a b 5 Jan 1 2024",
            "01-15-24  13:45PM  5 x",
            "01-15-24  03:45PM  abc x",
            "226 Transfer complete",
            "garbage with no structure at all",
        ] {
            assert_eq!(parse_list(line.as_bytes(), now()), None, "{line:?}");
        }
    }

    #[test]
    fn names_stay_bytes() {
        // 报告 in GBK.
        let name = [0xb1, 0xa8, 0xb8, 0xe6];
        let line = [&b"-rw-r--r-- 1 a b 1 Jan 1 2024 "[..], &name[..]].concat();
        assert_eq!(parse_list(&line, now()).unwrap().name, name);
    }

    #[test]
    fn splits_lines_and_drops_over_long_ones() {
        let mut data = b"a\r\nb\n\r\n".to_vec();
        data.extend(std::iter::repeat_n(b'x', MAX_LINE + 1));
        data.extend_from_slice(b"\r\nc");
        let all: Vec<&[u8]> = lines(&data).collect();
        assert_eq!(all, [&b"a"[..], &b"b"[..], &b"c"[..]]);
    }

    /// How long the lines of a folder of 20,000 files take to read. Run in release.
    #[test]
    #[ignore = "benchmark; run manually"]
    #[expect(clippy::print_stdout, reason = "the result")]
    fn list_speed() {
        for (what, line) in [
            (
                "unix",
                "-rw-r--r--   1 user group   12345 Dec 10 12:00 some file name.txt\r\n",
            ),
            (
                "mlsd",
                "type=file;size=12345;modify=20261210120000;UNIX.mode=0644; some file name.txt\r\n",
            ),
        ] {
            let data = line.repeat(20_000);
            let mut took: Vec<_> = (0..101)
                .map(|_| {
                    let started = std::time::Instant::now();
                    let read = lines(data.as_bytes())
                        .filter_map(|l| match what {
                            "unix" => parse_list(l, now()),
                            _ => parse_mlsd(l),
                        })
                        .count();
                    assert_eq!(read, 20_000);
                    started.elapsed()
                })
                .collect();
            took.sort();
            println!("{what}: median {:?}, best {:?}", took[50], took[0]);
        }
    }
}
