//! The modification dates archives keep, given to what is extracted (#1544).
//!
//! A file gets its date while it is still open from being written (`write_new_file`), which costs
//! next to nothing. A folder's date changes with everything put into it, so folders get theirs once
//! the whole archive is out, and only those the extraction made: one that was there is the user's.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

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
        if let Ok(folder) = open_folder(&dest.join(rel)) {
            let _ = folder.set_modified(*time);
        }
    }
}

#[cfg(windows)]
fn open_folder(path: &Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    /// Only the dates are written.
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    /// What opening a folder takes.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

#[cfg(not(windows))]
fn open_folder(path: &Path) -> std::io::Result<File> {
    fs::OpenOptions::new().read(true).open(path)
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
    fn no_date_is_no_date() {
        assert_eq!(from_unix(0, 5), None);
        assert_eq!(from_filetime(0), None);
        assert_eq!(from_local([2024, 1, 1, 0, 0, 0], &|_| None), None);
        // Before 1970 is a date like any other.
        assert!(from_unix(-86_400, 0).unwrap() < SystemTime::UNIX_EPOCH);
    }
}
