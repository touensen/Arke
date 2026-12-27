// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Change journal (the NTFS USN journal): a more reliable change source than watching.
//!
//! `Fs::watch_tree` only works while Arke is running and overflows under load. The USN
//! journal is kept by the file system even while Arke is closed, so we store a journal
//! position ([`Cursor`]) with the index before building it, replay what changed while we
//! were closed on the next start, and then keep following.
//!
//! Reading the journal needs admin rights, so an optional background service
//! (`arke-indexd`) reads it and hands paths to Arke. Without the service, or on non-NTFS
//! volumes, we fall back to watching.

use std::io;
use std::path::{Path, PathBuf};

/// Position in the journal. `journal` changes when the journal is deleted and recreated,
/// which invalidates old positions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    /// Journal ID (UsnJournalID).
    pub journal: u64,
    /// Position of the next record (USN).
    pub usn: i64,
}

/// A path that may have changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// Absolute path of the changed item.
    pub path: PathBuf,
    /// A folder moved in (or renamed): its contents need relisting too.
    pub moved_in: bool,
    /// The folder at `path` was renamed or moved there from this path on the same volume: what
    /// the index has there moves along, without listing it again. Only from a service that pairs
    /// a rename's two records, for a client that said it takes them; `moved_in` is set too, for
    /// when the old place isn't known.
    pub renamed_from: Option<PathBuf>,
}

impl Change {
    /// A change of `path` (`moved_in`: a folder moved in, list it too).
    pub fn at(path: impl Into<PathBuf>, moved_in: bool) -> Self {
        Self {
            path: path.into(),
            moved_in,
            renamed_from: None,
        }
    }

    /// The folder at `from` renamed or moved to `to`.
    pub fn renamed(from: impl Into<PathBuf>, to: impl Into<PathBuf>) -> Self {
        Self {
            path: to.into(),
            moved_in: true,
            renamed_from: Some(from.into()),
        }
    }
}

/// Event delivered to a [`Journal::follow`] callback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalEvent {
    /// These paths may have changed; `cursor` is the position after this batch.
    Changed {
        /// Changed paths in journal order (may repeat a path).
        changes: Vec<Change>,
        /// Position to resume from once this batch is applied.
        cursor: Cursor,
    },
    /// Everything from while we were closed has been sent; live changes from here on.
    CaughtUp,
    /// Gap in the journal (cleared, wrapped): rebuild the index.
    Lost,
    /// The connection to the journal ended (the index service stopped or was updated), but the
    /// journal itself may be intact: follow it again from the last position, and rebuild only if
    /// that fails (#343).
    Disconnected,
}

/// Callback for [`Journal::follow`]; runs on a background thread.
pub type JournalCallback = Box<dyn Fn(JournalEvent) + Send + Sync>;

/// [`Listed::parent`] value for the root.
pub const LISTED_ROOT: u32 = u32::MAX;

/// One item of a whole-volume listing (the service reads the NTFS MFT).
/// Parents always come before their children, and siblings are contiguous.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    /// Index of the parent in the listing; [`LISTED_ROOT`] for the root.
    pub parent: u32,
    /// File name only (no path).
    pub name: String,
    /// File attributes (folders have `FILE_ATTRIBUTE_DIRECTORY`).
    pub attributes: u32,
    /// File size in bytes (0 for folders).
    pub size: u64,
    /// Modified time in Unix seconds, 0 if unknown.
    pub mtime: u32,
    /// Symlink, junction or mount point.
    pub link: bool,
}

impl Listed {
    /// Converts to an [`Entry`](crate::entry::Entry); `mtime` 0 becomes no modified time.
    pub fn to_entry(&self) -> crate::entry::Entry {
        use crate::entry::{Entry, EntryKind};
        let is_dir = self.attributes & 0x10 != 0;
        let kind = if self.link {
            EntryKind::Link { is_dir }
        } else if is_dir {
            EntryKind::Dir
        } else {
            EntryKind::File
        };
        let modified = (self.mtime != 0)
            .then(|| std::time::UNIX_EPOCH + std::time::Duration::from_secs(u64::from(self.mtime)));
        Entry::new(
            self.name.as_str(),
            kind,
            self.size,
            modified,
            self.attributes,
        )
    }
}

/// Receives one batch of the listing; returning false stops (cancel). While the listing is being
/// read it may be called with an empty batch now and then, only to ask whether to go on.
pub type ListSink<'a> = &'a mut dyn FnMut(Vec<Listed>) -> bool;

/// Source of change-journal positions, change streams and MFT listings for a volume root.
pub trait Journal: Send + Sync + 'static {
    /// Current journal position for this root; `None` if unsupported (no service, not NTFS).
    /// Connects to the service, so call it on a background thread.
    fn cursor(&self, root: &Path) -> Option<Cursor>;
    /// Sends changes from `from` on, then keeps sending new ones. Stops when the return value is
    /// dropped.
    fn follow(
        &self,
        root: &Path,
        from: Cursor,
        on_event: JournalCallback,
    ) -> io::Result<Box<dyn Send>>;
    /// Lists the whole root at once from the NTFS MFT (much faster than walking folders),
    /// in batches to `sink`. Errors if unsupported (no service, not NTFS, old service) and the
    /// caller walks folders instead. Connects to the service; call on a background thread.
    fn list(&self, root: &Path, sink: ListSink) -> io::Result<()> {
        let _ = (root, sink);
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(any(test, feature = "test-support"))]
pub use fake::FakeJournal;

#[cfg(any(test, feature = "test-support"))]
mod fake {
    use super::{Change, Cursor, Journal, JournalCallback, JournalEvent, ListSink, Listed};
    use parking_lot::Mutex;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    /// Fake journal for tests: push changes by hand; `follow` replays everything after `from`,
    /// then forwards new ones live.
    #[derive(Default)]
    pub struct FakeJournal {
        state: Mutex<State>,
        /// Wakes [`Journal::cursor`] calls held by [`FakeJournal::hold_cursor`].
        released: parking_lot::Condvar,
    }

    #[derive(Default)]
    struct State {
        journal: u64,
        /// (position, change)
        log: Vec<(i64, Change)>,
        next: i64,
        /// Oldest position still kept (earlier ones were overwritten).
        lowest: i64,
        followers: Vec<(PathBuf, Arc<JournalCallback>)>,
        follow_calls: usize,
        /// Listings returned by [`Journal::list`] (none means unsupported).
        listings: Vec<(PathBuf, Vec<Listed>)>,
        list_calls: usize,
        /// [`Journal::cursor`] waits until this is unset (a service slow to answer).
        cursor_held: bool,
        /// [`Journal::cursor`] calls so far, held ones included.
        cursor_calls: usize,
    }

    impl FakeJournal {
        /// Creates an empty journal with ID `journal`; the first record gets USN 1.
        pub fn new(journal: u64) -> Arc<Self> {
            let this = Self::default();
            {
                let mut s = this.state.lock();
                s.journal = journal;
                s.next = 1;
                s.lowest = 1;
            }
            Arc::new(this)
        }

        /// Makes [`Journal::cursor`] wait until [`Self::release_cursor`], as a service that takes
        /// its time to answer (one asked again in an older version).
        pub fn hold_cursor(&self) {
            self.state.lock().cursor_held = true;
        }

        /// Lets the calls held by [`Self::hold_cursor`] answer.
        pub fn release_cursor(&self) {
            self.state.lock().cursor_held = false;
            self.released.notify_all();
        }

        /// Number of [`Journal::cursor`] calls so far, held ones included.
        pub fn cursor_calls(&self) -> usize {
            self.state.lock().cursor_calls
        }

        /// Records a change (current followers get it immediately).
        pub fn push(&self, path: impl Into<PathBuf>, moved_in: bool) {
            self.push_change(Change::at(path, moved_in));
        }

        /// Records a folder renamed or moved from `from` to `to`, as a service that pairs a
        /// rename's records sends it.
        pub fn push_rename(&self, from: impl Into<PathBuf>, to: impl Into<PathBuf>) {
            self.push_change(Change::renamed(from, to));
        }

        /// Records `change` (current followers get it immediately).
        pub fn push_change(&self, change: Change) {
            self.push_batch(vec![change]);
        }

        /// Records `changes` in order, which current followers get at once as one batch, as the
        /// service sends what one read of the journal gave.
        pub fn push_batch(&self, changes: Vec<Change>) {
            let (followers, cursor) = {
                let mut s = self.state.lock();
                for change in &changes {
                    let usn = s.next;
                    s.next += 1;
                    s.log.push((usn, change.clone()));
                }
                let cursor = Cursor {
                    journal: s.journal,
                    usn: s.next,
                };
                (s.followers.clone(), cursor)
            };
            for (root, cb) in followers {
                let mine: Vec<Change> = changes
                    .iter()
                    .filter(|change| change.path.starts_with(&root))
                    .cloned()
                    .collect();
                if !mine.is_empty() {
                    cb(JournalEvent::Changed {
                        changes: mine,
                        cursor,
                    });
                }
            }
        }

        /// All old records overwritten (journal wrapped): following can only start from now.
        pub fn forget_all(&self) {
            let mut s = self.state.lock();
            s.log.clear();
            s.lowest = s.next;
        }

        /// Journal deleted and recreated (new ID).
        pub fn recreate(&self, journal: u64) {
            let followers = {
                let mut s = self.state.lock();
                s.journal = journal;
                s.log.clear();
                s.lowest = s.next;
                std::mem::take(&mut s.followers)
            };
            for (_, cb) in followers {
                cb(JournalEvent::Lost);
            }
        }

        /// The service went away (stopped, updated): followers are told and dropped; the journal
        /// keeps recording, so following again from the last position gets what came meanwhile.
        pub fn disconnect(&self) {
            let followers = std::mem::take(&mut self.state.lock().followers);
            for (_, cb) in followers {
                cb(JournalEvent::Disconnected);
            }
        }

        /// Number of [`Journal::follow`] calls so far.
        pub fn follow_calls(&self) -> usize {
            self.state.lock().follow_calls
        }
    }

    impl FakeJournal {
        /// Makes [`Journal::list`] return this listing.
        pub fn set_listing(&self, root: impl Into<PathBuf>, listing: Vec<Listed>) {
            let root = root.into();
            let mut s = self.state.lock();
            s.listings.retain(|(r, _)| *r != root);
            s.listings.push((root, listing));
        }

        /// Number of [`Journal::list`] calls so far.
        pub fn list_calls(&self) -> usize {
            self.state.lock().list_calls
        }

        /// Makes [`Journal::list`] return for `root` what the index service lists of what `fs`
        /// holds there: breadth first, each folder's items together, nothing from inside the
        /// folders it doesn't go into ([`crate::index::lists_into`]).
        pub fn set_listing_from(&self, fs: &dyn crate::fs::Fs, root: impl Into<PathBuf>) {
            let root = root.into();
            let mut listing: Vec<Listed> = Vec::new();
            let mut queue = std::collections::VecDeque::from([(root.clone(), super::LISTED_ROOT)]);
            while let Some((dir, at)) = queue.pop_front() {
                let Ok(items) = fs.read_dir(&dir) else {
                    continue;
                };
                for entry in items.flatten() {
                    let ix = u32::try_from(listing.len()).unwrap_or(super::LISTED_ROOT);
                    let folder = if entry.is_dir_like() { 0x10 } else { 0 };
                    listing.push(Listed {
                        parent: at,
                        name: entry.name.to_string(),
                        attributes: entry.attributes | folder,
                        size: entry.size,
                        mtime: 0,
                        link: matches!(entry.kind, crate::entry::EntryKind::Link { .. }),
                    });
                    if crate::index::lists_into(&entry) {
                        queue.push_back((dir.join(&*entry.name), ix));
                    }
                }
            }
            self.set_listing(root, listing);
        }
    }

    impl Journal for FakeJournal {
        fn list(&self, root: &Path, sink: ListSink) -> io::Result<()> {
            let listing = {
                let mut s = self.state.lock();
                s.list_calls += 1;
                s.listings
                    .iter()
                    .find(|(r, _)| r == root)
                    .map(|(_, l)| l.clone())
            };
            let listing = listing.ok_or(io::ErrorKind::Unsupported)?;
            // Batches of 3 to exercise the cross-batch case.
            for batch in listing.chunks(3) {
                if !sink(batch.to_vec()) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
            }
            Ok(())
        }

        fn cursor(&self, _root: &Path) -> Option<Cursor> {
            let mut s = self.state.lock();
            s.cursor_calls += 1;
            while s.cursor_held {
                self.released.wait(&mut s);
            }
            Some(Cursor {
                journal: s.journal,
                usn: s.next,
            })
        }

        fn follow(
            &self,
            root: &Path,
            from: Cursor,
            on_event: JournalCallback,
        ) -> io::Result<Box<dyn Send>> {
            let cb = Arc::new(on_event);
            let (backlog, cursor) = {
                let mut s = self.state.lock();
                s.follow_calls += 1;
                if from.journal != s.journal || from.usn < s.lowest {
                    drop(s);
                    cb(JournalEvent::Lost);
                    return Ok(Box::new(()));
                }
                let backlog: Vec<Change> = s
                    .log
                    .iter()
                    .filter(|(usn, c)| *usn >= from.usn && c.path.starts_with(root))
                    .map(|(_, c)| c.clone())
                    .collect();
                s.followers.push((root.to_path_buf(), Arc::clone(&cb)));
                let cursor = Cursor {
                    journal: s.journal,
                    usn: s.next,
                };
                drop(s);
                (backlog, cursor)
            };
            if !backlog.is_empty() {
                cb(JournalEvent::Changed {
                    changes: backlog,
                    cursor,
                });
            }
            cb(JournalEvent::CaughtUp);
            Ok(Box::new(()))
        }
    }
}
