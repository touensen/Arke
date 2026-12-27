// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! One disk's journal: the paths that changed, numbered in order, as the USN journal numbers
//! NTFS's records. Arke's [`Cursor`] is `(journal ID, number of the next change)`.
//!
//! - Kept in memory, at most [`KEEP`] changes: older ones are dropped, and an Arke further behind
//!   than that is told it lost its place (it rebuilds that disk's index).
//! - Saved on a clean stop and taken up again at the next start. A journal found at start is
//!   deleted once read, so a crash leaves none: the disk then gets a new journal ID, since
//!   whatever changed after the crash is in no journal.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};

use arke_core::journal::{Change, Cursor};

/// The most changes kept: about 30 MB of paths at worst, about a day of a busy disk.
pub(crate) const KEEP: usize = 1 << 18;
/// The start of a saved journal, with its format's version.
const MAGIC: &[u8; 8] = b"ARKEJL1\n";

#[derive(Debug)]
pub(crate) struct Changelog {
    /// This journal's ID: a new one whenever changes may have been missed.
    pub(crate) id: u64,
    /// The number of the oldest change kept.
    first: i64,
    changes: VecDeque<Change>,
}

/// What a follower at a position gets.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Since {
    /// The changes after it (at most the number asked for), and the position after them.
    Changes(Vec<Change>, Cursor),
    /// Not in this journal any more (another ID, dropped, or ahead of it): the follower lost its
    /// place.
    Lost,
}

impl Changelog {
    /// An empty journal with a new ID.
    pub(crate) fn new() -> Self {
        Self::with_id(new_id())
    }

    pub(crate) fn with_id(id: u64) -> Self {
        Self {
            id,
            first: 0,
            changes: VecDeque::new(),
        }
    }

    /// The position after the last change.
    pub(crate) fn cursor(&self) -> Cursor {
        Cursor {
            journal: self.id,
            usn: self.first + count(self.changes.len()),
        }
    }

    /// Adds changes, dropping the oldest past [`KEEP`].
    pub(crate) fn push(&mut self, changes: impl IntoIterator<Item = Change>) {
        self.changes.extend(changes);
        let over = self.changes.len().saturating_sub(KEEP);
        if over > 0 {
            self.changes.drain(..over);
            self.first += count(over);
        }
    }

    /// Starts anew under a new ID: changes were missed (the queue overflowed, the disk went
    /// away).
    pub(crate) fn reset(&mut self) {
        *self = Self::new();
    }

    /// Up to `most` changes after `from`.
    pub(crate) fn since(&self, from: Cursor, most: usize) -> Since {
        let end = self.cursor().usn;
        if from.journal != self.id || from.usn < self.first || from.usn > end {
            return Since::Lost;
        }
        let start = (from.usn - self.first) as usize;
        let taken: Vec<Change> = self.changes.range(start..).take(most).cloned().collect();
        let usn = from.usn + count(taken.len());
        Since::Changes(
            taken,
            Cursor {
                journal: self.id,
                usn,
            },
        )
    }

    /// Writes the journal to `path` (through a file beside it, renamed into place).
    pub(crate) fn save(&self, path: &Path) -> io::Result<()> {
        let mut out = Vec::with_capacity(64 + self.changes.len() * 64);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&self.id.to_le_bytes());
        out.extend_from_slice(&self.first.to_le_bytes());
        out.extend_from_slice(&(self.changes.len() as u64).to_le_bytes());
        for change in &self.changes {
            let bytes = change.path.as_os_str().as_bytes();
            out.push(u8::from(change.moved_in));
            out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(bytes);
        }
        let partial = path.with_extension("partial");
        let mut file = std::fs::File::create(&partial)?;
        file.write_all(&out)?;
        file.sync_all()?;
        std::fs::rename(&partial, path)
    }

    /// Reads the journal saved at `path` and deletes the file, so that a crash after this leaves
    /// none (see the module's notes). `None` when there's none or it can't be read.
    pub(crate) fn take(path: &Path) -> Option<Self> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .read_to_end(&mut bytes)
            .ok()?;
        if let Err(err) = std::fs::remove_file(path) {
            // Kept, it would be taken up again after a crash: better none.
            log::warn!("can't delete {}: {err}", path.display());
            return None;
        }
        Self::parse(&bytes)
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let rest = bytes.strip_prefix(MAGIC)?;
        let (id, rest) = rest.split_first_chunk::<8>()?;
        let (first, rest) = rest.split_first_chunk::<8>()?;
        let (count, mut rest) = rest.split_first_chunk::<8>()?;
        let count = usize::try_from(u64::from_le_bytes(*count)).ok()?;
        // Each change takes at least 5 bytes: check the count against the length first.
        if count > rest.len() / 5 || count > KEEP {
            return None;
        }
        let mut changes = VecDeque::with_capacity(count);
        for _ in 0..count {
            let (&moved_in, after) = rest.split_first()?;
            let (len, after) = after.split_first_chunk::<4>()?;
            let len = u32::from_le_bytes(*len) as usize;
            let path = after.get(..len)?;
            changes.push_back(Change::at(
                PathBuf::from(OsString::from_vec(path.to_vec())),
                moved_in != 0,
            ));
            rest = &after[len..];
        }
        rest.is_empty().then(|| Self {
            id: u64::from_le_bytes(*id),
            first: i64::from_le_bytes(*first),
            changes,
        })
    }
}

/// A number of changes as a journal position's difference (they're never near `i64::MAX`).
fn count(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// A random journal ID (never 0, which no journal has).
pub(crate) fn new_id() -> u64 {
    let mut bytes = [0u8; 8];
    // SAFETY: fills the 8 bytes of a buffer that lives across the call.
    let got = unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), bytes.len(), 0) };
    let id = if got == 8 {
        u64::from_ne_bytes(bytes)
    } else {
        // No random numbers (can't happen after boot): the time is unique enough.
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |t| t.as_nanos() as u64)
    };
    id.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str) -> Change {
        Change::at(path, path.ends_with('/'))
    }

    #[test]
    fn a_follower_gets_what_came_after_its_position() {
        let mut log = Changelog::with_id(7);
        let start = log.cursor();
        assert_eq!(start, Cursor { journal: 7, usn: 0 });
        log.push([change("/a"), change("/b"), change("/c/")]);
        let Since::Changes(got, at) = log.since(start, 2) else {
            panic!("lost");
        };
        assert_eq!(got, vec![change("/a"), change("/b")]);
        assert_eq!(at.usn, 2);
        let Since::Changes(got, at) = log.since(at, 10) else {
            panic!("lost");
        };
        assert_eq!(got, vec![change("/c/")]);
        assert_eq!(at, log.cursor());
        assert_eq!(log.since(at, 10), Since::Changes(vec![], at));
    }

    #[test]
    fn another_journal_or_a_dropped_position_is_lost() {
        let mut log = Changelog::with_id(7);
        let start = log.cursor();
        log.push((0..KEEP + 5).map(|i| change(&format!("/{i}"))));
        assert_eq!(log.since(start, 1), Since::Lost, "dropped");
        assert_eq!(
            log.since(
                Cursor {
                    journal: 8,
                    usn: 10
                },
                1
            ),
            Since::Lost,
            "another journal"
        );
        let ahead = Cursor {
            journal: 7,
            usn: log.cursor().usn + 1,
        };
        assert_eq!(log.since(ahead, 1), Since::Lost);
        let Since::Changes(got, _) = log.since(Cursor { journal: 7, usn: 5 }, 1) else {
            panic!("the oldest kept is still there");
        };
        assert_eq!(got, vec![change("/5")]);
        log.reset();
        assert_ne!(log.id, 7);
        assert_eq!(log.cursor().usn, 0);
    }

    #[test]
    fn a_saved_journal_is_taken_up_once() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("j");
        let mut log = Changelog::with_id(42);
        log.push([change("/home/me/報告.txt"), change("/srv/new/")]);
        log.push([Change::at(
            PathBuf::from(OsString::from_vec(b"/x/\xFF".to_vec())),
            false,
        )]);
        log.save(&file).unwrap();
        let back = Changelog::take(&file).unwrap();
        assert_eq!(back.cursor(), log.cursor());
        assert_eq!(back.changes, log.changes);
        assert!(!file.exists(), "a crash from here on gets a new journal");
        assert!(Changelog::take(&file).is_none());
    }

    #[test]
    fn a_damaged_journal_is_not_taken_up() {
        let mut log = Changelog::with_id(42);
        log.push([change("/a"), change("/b")]);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("j");
        log.save(&file).unwrap();
        let bytes = std::fs::read(&file).unwrap();
        assert!(Changelog::parse(&bytes[..bytes.len() - 1]).is_none());
        let mut longer = bytes;
        longer.push(0);
        assert!(Changelog::parse(&longer).is_none());
        assert!(Changelog::parse(b"ARKEJL0\n").is_none());
    }

    #[test]
    fn ids_differ() {
        assert_ne!(new_id(), new_id());
    }
}
