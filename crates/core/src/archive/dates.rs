// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The modification dates archives keep, given to what is extracted (#1544).
//!
//! A file gets its date while it is still open from being written (`write_new_file`), which costs
//! next to nothing. A folder's date changes with everything put into it, so folders get theirs once
//! the whole archive is out, and only those the extraction made: one that was there is the user's.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::records::{le16, le32, le64};
use crate::time::{days_from_civil, system_time_from_filetime};

/// The local wall clock (year, month, day, hour, minute, second) at a moment.
type LocalTime<'a> = &'a (dyn Fn(SystemTime) -> Option<[u16; 6]> + Sync);

/// Seconds since 1970 UTC. Zero stands for "no date": tar writers that leave dates out store it.
pub(super) fn from_unix(secs: i64, nanos: u32) -> Option<SystemTime> {
    let whole = Duration::from_secs(secs.unsigned_abs());
    let time = match secs {
        0 => return None,
        1.. => SystemTime::UNIX_EPOCH.checked_add(whole),
        _ => SystemTime::UNIX_EPOCH.checked_sub(whole),
    };
    time?.checked_add(Duration::from_nanos(u64::from(nanos)))
}

/// A FILETIME; zero stands for "no date".
pub(super) fn from_filetime(ticks: u64) -> Option<SystemTime> {
    (ticks != 0)
        .then(|| system_time_from_filetime(ticks))
        .flatten()
}

/// The moment the local clock showed `parts`: how far the clock is from UTC at about that time,
/// then at the moment this gives, which may be on the other side of a daylight saving change.
fn from_local(parts: [u16; 6], local_time: LocalTime<'_>) -> Option<SystemTime> {
    let secs = |[y, mo, d, h, mi, s]: [u16; 6]| {
        days_from_civil(y.into(), mo.into(), d.into()) * 86_400
            + i64::from(h) * 3600
            + i64::from(mi) * 60
            + i64::from(s)
    };
    let shown = secs(parts);
    let mut at = shown;
    for _ in 0..2 {
        at = shown - (secs(local_time(from_unix(at, 0)?)?) - at);
    }
    from_unix(at, 0)
}

/// The date of a zip entry: exact and in UTC where the writer stored it so, otherwise the two
/// seconds of local time every zip has.
pub(super) fn of_zip<R: Read>(
    entry: &zip::read::ZipFile<'_, R>,
    local_time: LocalTime<'_>,
) -> Option<SystemTime> {
    let exact = |field: &zip::ExtraField| match field {
        zip::ExtraField::Ntfs(times) => from_filetime(times.mtime()),
        zip::ExtraField::ExtendedTimestamp(times) => from_unix(times.mod_time()?.into(), 0),
        _ => None,
    };
    entry.extra_data_fields().find_map(exact).or_else(|| {
        let t = entry.last_modified()?;
        let [mo, d, h, mi, s] = [t.month(), t.day(), t.hour(), t.minute(), t.second()];
        let parts = [t.year(), mo.into(), d.into(), h.into(), mi.into(), s.into()];
        from_local(parts, local_time)
    })
}

/// [`of_zip`] from the entry's record in the directory alone: its extra fields as stored, and the
/// local time it has.
pub(super) fn of_record(
    extra: &[u8],
    stored: Option<zip::DateTime>,
    clock: &mut Clock<'_>,
) -> Option<SystemTime> {
    exact(extra).or_else(|| clock.moment(stored?))
}

/// The exact date in a record's extra fields, if it has one there.
fn exact(extra: &[u8]) -> Option<SystemTime> {
    const NTFS: u16 = 0x000a;
    const TIMESTAMP: u16 = 0x5455;
    let mut at = 0;
    while let Some(head) = extra.get(at..at + 4) {
        let len = usize::from(le16(head, 2));
        let data = extra.get(at + 4..at + 4 + len)?;
        let changed = match le16(head, 0) {
            // The one attribute it has: 24 bytes of times, the date of change first.
            NTFS if len == 32 && le16(data, 4) == 1 && le16(data, 6) == 24 => {
                from_filetime(le64(data, 8))
            }
            // The lowest bit says that the date of change is there.
            TIMESTAMP if len >= 5 && data[0] & 1 != 0 => from_unix(le32(data, 1).into(), 0),
            _ => None,
        };
        if changed.is_some() {
            return changed;
        }
        at += 4 + len;
    }
    None
}

/// Turns the local times of many zip entries into moments. The system is asked once for every hour
/// of the calendar that comes up, not twice for every entry.
pub(super) struct Clock<'a> {
    local_time: LocalTime<'a>,
    hours: HashMap<[u16; 4], Option<SystemTime>>,
}

impl<'a> Clock<'a> {
    pub(super) fn new(local_time: LocalTime<'a>) -> Self {
        Self {
            local_time,
            hours: HashMap::new(),
        }
    }

    fn moment(&mut self, t: zip::DateTime) -> Option<SystemTime> {
        let local_time = self.local_time;
        let hour = [t.year(), t.month().into(), t.day().into(), t.hour().into()];
        let start = *self.hours.entry(hour).or_insert_with(|| {
            let [y, mo, d, h] = hour;
            from_local([y, mo, d, h, 0, 0], local_time)
        });
        let past = u64::from(t.minute()) * 60 + u64::from(t.second());
        start?.checked_add(Duration::from_secs(past))
    }
}

/// Dates a file just written, which is still open. Ignored when the drive doesn't take it (FAT
/// begins in 1980): the file itself is whole.
pub(super) fn set_file(file: &File, modified: Option<SystemTime>) {
    if let Some(time) = modified {
        let _ = file.set_modified(time);
    }
}

/// Dates `folders` (their paths under `dest`), once nothing more is put into them. Ignored like a
/// file's.
pub(super) fn set_folders(dest: &Path, folders: &[(PathBuf, SystemTime)]) {
    for (rel, time) in folders {
        let _ = crate::fs::set_modified(&dest.join(rel), *time);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clock eight hours ahead of UTC, and one more from 1 May 2024, 00:00 UTC, on.
    #[expect(clippy::unnecessary_wraps, reason = "the callback's type")]
    fn clock(at: SystemTime) -> Option<[u16; 6]> {
        let secs = i64::try_from(at.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs());
        let secs = secs.unwrap();
        let summer = secs >= days_from_civil(2024, 5, 1) * 86_400;
        let local = secs + if summer { 9 } else { 8 } * 3600;
        let (y, m, d) = crate::time::civil_from_days(local.div_euclid(86_400));
        let of_day = local.rem_euclid(86_400);
        Some([y, m, d, of_day / 3600, of_day / 60 % 60, of_day % 60].map(|n| n as u16))
    }

    #[test]
    fn a_local_time_is_the_moment_the_clock_showed_it() {
        // The seconds around the change included, but for the hour the clock skips.
        for at in [
            "2024-01-15T03:04:06",
            "2024-04-30T23:59:58",
            "2024-05-01T00:00:00",
            "2024-05-01T05:30:00",
            "2024-12-31T20:00:00",
        ] {
            let civil: jiff::civil::DateTime = at.parse().unwrap();
            let utc: SystemTime = civil
                .to_zoned(jiff::tz::TimeZone::UTC)
                .unwrap()
                .timestamp()
                .into();
            let shown = clock(utc).unwrap();
            assert_eq!(from_local(shown, &clock), Some(utc), "{at}");
        }
    }

    #[test]
    fn the_exact_date_is_found_among_the_extra_fields() {
        let field = |id: u16, data: &[u8]| {
            let mut out = id.to_le_bytes().to_vec();
            out.extend_from_slice(&u16::try_from(data.len()).unwrap().to_le_bytes());
            out.extend_from_slice(data);
            out
        };
        let time = SystemTime::UNIX_EPOCH + Duration::from_hours(473_352);
        let ticks = crate::time::filetime_from_system_time(time).unwrap();
        let mut times = vec![0, 0, 0, 0, 1, 0, 24, 0];
        times.extend_from_slice(&ticks.to_le_bytes());
        times.extend_from_slice(&[0; 16]);
        let mut stamp = vec![1];
        stamp.extend_from_slice(&1_704_067_200u32.to_le_bytes());
        let other = field(0x7875, &[1, 2, 3]);
        for fields in [
            [other.clone(), field(0x000a, &times)],
            [other.clone(), field(0x5455, &stamp)],
        ] {
            assert_eq!(exact(&fields.concat()), Some(time));
        }
        // None there, one cut short, and padding.
        assert_eq!(exact(&other), None);
        assert_eq!(exact(&field(0x5455, &stamp)[..7]), None);
        assert_eq!(exact(&[0, 0]), None);
    }

    /// The same as one by one, asked for far fewer times.
    #[test]
    fn many_local_times_ask_once_an_hour() {
        let asked = std::sync::atomic::AtomicU32::new(0);
        let counting = |at: SystemTime| {
            asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            clock(at)
        };
        let mut hours = Clock::new(&counting);
        for (minute, second) in [(0u8, 0u8), (4, 6), (59, 58)] {
            let stored = zip::DateTime::from_date_and_time(2024, 6, 2, 9, minute, second).unwrap();
            let parts = [2024, 6, 2, 9, minute.into(), second.into()];
            assert_eq!(
                of_record(&[], Some(stored), &mut hours),
                from_local(parts, &clock)
            );
        }
        assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert_eq!(of_record(&[], None, &mut hours), None);
    }

    #[test]
    fn no_date_is_no_date() {
        assert_eq!(from_unix(0, 5), None);
        assert_eq!(from_filetime(0), None);
        assert_eq!(from_local([2024, 1, 1, 0, 0, 0], &|_| None), None);
        // Before 1970 is a date like any other.
        assert!(from_unix(-86_400, 0).unwrap() < SystemTime::UNIX_EPOCH);
    }
}
