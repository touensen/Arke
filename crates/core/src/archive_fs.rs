// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What [`crate::Fs`] needs of the archive code to show archives as folders: places in archives
//! ([`ArchivePath`]) are listed and read through [`ArchiveFs`]. `RoutingFs` in arke-remote sends
//! them here, as it sends servers' to the connections.

use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::time::SystemTime;

use rust_i18n::t;

use crate::Entry;
use crate::archive::{ArchiveKind, ArchiveTree, LeftOut, NodeId, Unchangeable};
use crate::archive_path::ArchivePath;
use crate::fs::{DirIter, Listed, ReadSeek};

pub use crate::fs::Stale;

/// What an archive says of one item, beyond what its folder's listing has ([`Entry`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ItemFacts {
    /// Uncompressed size; of a folder, of everything below it.
    pub size: u64,
    /// Size in the archive, counted the same way; `None` when it isn't known for all of it.
    pub packed: Option<u64>,
    /// Files below a folder; 0 for a file.
    pub files: u64,
    /// Folders below a folder, itself not counted.
    pub dirs: u64,
    /// Taking it out, or something in it, needs the password.
    pub encrypted: bool,
    /// When it was modified.
    pub modified: Option<SystemTime>,
    /// The CRC-32 the archive states for a file.
    pub crc32: Option<u32>,
    /// The number of a zip's compression method; [`crate::archive::zip_method_name`] names it.
    pub method: Option<u16>,
}

impl ItemFacts {
    /// The part of the uncompressed size compression saves, in percent, as File Explorer's "Ratio"
    /// column has it. `None` without a packed size, and for nothing.
    pub fn saved_percent(&self) -> Option<u8> {
        let packed = self.packed.filter(|_| self.size > 0)?;
        let saved = self.size.saturating_sub(packed);
        u8::try_from(u128::from(saved) * 100 / u128::from(self.size)).ok()
    }

    /// What `tree` says of `id`. Goes through everything below a folder once.
    fn of(tree: &ArchiveTree, id: NodeId) -> Self {
        let node = tree.node(id);
        let mut facts = Self {
            packed: Some(0),
            modified: node.modified,
            crc32: node.crc32,
            method: node.method,
            ..Self::default()
        };
        let mut pending = vec![id];
        while let Some(at) = pending.pop() {
            let node = tree.node(at);
            if node.is_dir {
                facts.dirs += u64::from(at != id);
                pending.extend(tree.children(at));
                continue;
            }
            facts.files += u64::from(at != id);
            facts.size = facts.size.saturating_add(node.size);
            let sum = |(sum, packed): (u64, u64)| sum.saturating_add(packed);
            facts.packed = facts.packed.zip(node.packed).map(sum);
            facts.encrypted |= node.encrypted;
        }
        facts
    }
}

/// What an archive says of a folder in it and of the items there ([`ArchiveFs::facts`]): what its
/// columns, its totals and Properties show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderFacts {
    /// The archive's format.
    pub kind: ArchiveKind,
    /// The archive was read to its end; not yet for one that is still being read through.
    pub complete: bool,
    /// What the archive has that isn't listed, in the whole of it.
    pub left_out: LeftOut,
    /// Why the archive can't be changed; `None` when it can.
    pub fixed: Option<Unchangeable>,
    /// The folder itself.
    pub folder: ItemFacts,
    /// The items in it, by name.
    pub items: HashMap<Arc<str>, ItemFacts>,
}

impl FolderFacts {
    /// What `tree` says of the folder `id` and the items in it. Goes through everything below it:
    /// a few milliseconds for 100,000 items, so not for the UI thread.
    pub fn of(tree: &ArchiveTree, id: NodeId) -> Self {
        let items: HashMap<Arc<str>, ItemFacts> = tree
            .children(id)
            .map(|item| (Arc::from(tree.node(item).name), ItemFacts::of(tree, item)))
            .collect();
        let mut folder = ItemFacts {
            packed: Some(0),
            modified: tree.node(id).modified,
            ..ItemFacts::default()
        };
        for item in tree.children(id) {
            let node = tree.node(item);
            let Some(facts) = items.get(node.name) else {
                continue;
            };
            folder.files += facts.files + u64::from(!node.is_dir);
            folder.dirs += facts.dirs + u64::from(node.is_dir);
            folder.size = folder.size.saturating_add(facts.size);
            let sum = |(sum, packed): (u64, u64)| sum.saturating_add(packed);
            folder.packed = folder.packed.zip(facts.packed).map(sum);
            folder.encrypted |= facts.encrypted;
        }
        Self {
            kind: tree.kind(),
            complete: tree.is_complete(),
            left_out: tree.left_out(),
            fixed: tree.changeable().err(),
            folder,
            items,
        }
    }
}

/// Lists and reads what is inside archives. Background threads only, like [`crate::Fs`]; several
/// threads may ask at once, for the same archive too.
///
/// Errors are the file system's: `NotFound` for an archive or an item that isn't there,
/// `NotADirectory` for a listing of a file, `PermissionDenied` for an archive file that can't be
/// opened. Anything else is shown to the user as the error words it, so its text is a localized
/// one (or a [`crate::net::LocationError`]).
pub trait ArchiveFs: Send + Sync + 'static {
    /// The items in `folder`, its subfolders as folders and nothing of what is in them. Names are
    /// what [`ArchivePath::join`] takes: one name, no separator, no `..`.
    ///
    /// Asked again each time the folder is shown and each time the archive file changed, so an
    /// archive that was read already and hasn't changed since answers from memory.
    fn list(&self, folder: &ArchivePath) -> io::Result<DirIter>;

    /// [`Self::list`] for somebody who looks at the folder: an archive that takes long to read
    /// gives the items as they come, until `stale` says that they aren't wanted any more, and the
    /// user may be asked for the password its names take. [`Listed::outdated`] tells whether the
    /// archive file has changed since.
    fn list_until(&self, folder: &ArchivePath, stale: Stale) -> io::Result<Listed> {
        drop(stale);
        self.list(folder).map(Listed::from)
    }

    /// One item, as [`Self::list`] gives it. The archive itself is a folder with its name.
    fn stat(&self, item: &ArchivePath) -> io::Result<Entry>;

    /// All of a file's bytes; an error, without reading them, when there are more than `max_len`.
    fn read(&self, file: &ArchivePath, max_len: u64) -> io::Result<Vec<u8>>;

    /// Up to `len` bytes from a file's start, unpacking no more than it has to.
    fn read_head(&self, file: &ArchivePath, len: u64) -> io::Result<Vec<u8>>;

    /// A file for reading in any order.
    fn open(&self, file: &ArchivePath) -> io::Result<Box<dyn ReadSeek>>;

    /// What the archive says of `folder` and its items: [`FolderFacts::of`] the tree
    /// [`Self::list`] answers from. Asked once the folder is listed, never before.
    fn facts(&self, folder: &ArchivePath) -> io::Result<FolderFacts> {
        let _ = folder;
        Err(io::Error::new(io::ErrorKind::Unsupported, not_available()))
    }
}

/// The message for what can't be done with an item in an archive.
pub fn not_available() -> String {
    t!("io.not_in_archive").into_owned()
}

/// Stands where the archive code isn't plugged in: every place says it isn't available.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoArchives;

impl NoArchives {
    fn unsupported() -> io::Error {
        io::Error::new(io::ErrorKind::Unsupported, not_available())
    }
}

impl ArchiveFs for NoArchives {
    fn list(&self, _: &ArchivePath) -> io::Result<DirIter> {
        Err(Self::unsupported())
    }
    fn stat(&self, _: &ArchivePath) -> io::Result<Entry> {
        Err(Self::unsupported())
    }
    fn read(&self, _: &ArchivePath, _: u64) -> io::Result<Vec<u8>> {
        Err(Self::unsupported())
    }
    fn read_head(&self, _: &ArchivePath, _: u64) -> io::Result<Vec<u8>> {
        Err(Self::unsupported())
    }
    fn open(&self, _: &ArchivePath) -> io::Result<Box<dyn ReadSeek>> {
        Err(Self::unsupported())
    }
}

/// Archives in memory, for tests.
#[cfg(any(test, feature = "test-support"))]
pub mod fake {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    use parking_lot::Mutex;

    use super::{ArchiveFs, ArchivePath, DirIter, Entry, FolderFacts, ItemFacts, ReadSeek, io};
    use crate::archive::{ArchiveKind, LeftOut, Unchangeable};
    use crate::fake::FakeFs;
    use crate::fs::Fs as _;
    use crate::{EntryKind, archive_path};

    /// Places in archives kept in a [`FakeFs`] of their own, under their canonical paths: fill it,
    /// make it hang or fail through [`Self::files`].
    #[derive(Default)]
    pub struct FakeArchives {
        files: Arc<FakeFs>,
        facts: Mutex<HashMap<PathBuf, FolderFacts>>,
    }

    impl FolderFacts {
        /// Facts of a whole `kind` archive with nothing said of its items yet, for tests.
        pub fn empty(kind: ArchiveKind) -> Self {
            Self {
                kind,
                complete: true,
                left_out: LeftOut::default(),
                fixed: (kind != ArchiveKind::Zip).then_some(Unchangeable::Format),
                folder: ItemFacts::default(),
                items: HashMap::new(),
            }
        }

        /// These facts with `facts` of the item `name`.
        #[must_use]
        pub fn with(mut self, name: &str, facts: ItemFacts) -> Self {
            self.items.insert(Arc::from(name), facts);
            self
        }
    }

    impl FakeArchives {
        /// No archives.
        pub fn new() -> Arc<Self> {
            Arc::default()
        }

        /// The file system the places are in.
        pub fn files(&self) -> &FakeFs {
            &self.files
        }

        /// Adds `entries` to the folder `place` (a canonical path) and makes the folders above
        /// it. Panics when `place` isn't in an archive.
        pub fn insert(&self, place: &str, entries: Vec<Entry>) {
            let path = std::path::Path::new(place);
            assert!(archive_path::in_archive(path), "{place} is in no archive");
            self.files.insert_dir(path, entries);
        }

        /// What [`ArchiveFs::facts`] answers for the folder `place`; `NotFound` without.
        pub fn set_facts(&self, place: &str, facts: FolderFacts) {
            self.facts.lock().insert(PathBuf::from(place), facts);
        }
    }

    impl ArchiveFs for FakeArchives {
        fn list(&self, folder: &ArchivePath) -> io::Result<DirIter> {
            self.files.read_dir(&folder.to_path())
        }
        fn stat(&self, item: &ArchivePath) -> io::Result<Entry> {
            if item.is_root() {
                drop(self.files.read_dir(&item.to_path())?);
                return Ok(Entry::new(item.name(), EntryKind::Dir, 0, None, 0));
            }
            self.files.stat(&item.to_path())
        }
        fn read(&self, file: &ArchivePath, max_len: u64) -> io::Result<Vec<u8>> {
            self.files.read(&file.to_path(), max_len)
        }
        fn read_head(&self, file: &ArchivePath, len: u64) -> io::Result<Vec<u8>> {
            self.files.read_head(&file.to_path(), len)
        }
        fn open(&self, file: &ArchivePath) -> io::Result<Box<dyn ReadSeek>> {
            self.files.open(&file.to_path())
        }
        fn facts(&self, folder: &ArchivePath) -> io::Result<FolderFacts> {
            let facts = self.facts.lock().get(&folder.to_path()).cloned();
            facts.ok_or_else(|| io::ErrorKind::NotFound.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use super::*;
    use crate::archive::{TreeOptions, read_tree};

    #[test]
    fn the_ratio_is_what_compressing_saves() {
        let facts = |size, packed| ItemFacts {
            size,
            packed,
            ..ItemFacts::default()
        };
        assert_eq!(facts(200, Some(50)).saved_percent(), Some(75));
        assert_eq!(facts(200, Some(200)).saved_percent(), Some(0));
        // Stored with a header of its own it can be bigger than it was.
        assert_eq!(facts(10, Some(22)).saved_percent(), Some(0));
        assert_eq!(facts(0, Some(0)).saved_percent(), None);
        assert_eq!(facts(200, None).saved_percent(), None);
        assert_eq!(facts(u64::MAX, Some(0)).saved_percent(), Some(100));
    }

    /// A folder's size and counts are those of everything below it, and the archive's those of
    /// all of it.
    #[test]
    fn a_folder_has_the_size_of_what_is_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, len) in [("photos/x.txt", 30), ("photos/deep/y.txt", 12), ("z", 5)] {
            zip.start_file(name, stored).unwrap();
            zip.write_all(&vec![b'a'; len]).unwrap();
        }
        zip.finish().unwrap();
        let opts = TreeOptions {
            cancel: &AtomicBool::new(false),
            progress: &|_| {},
            partial: &|_| {},
            partial_every: Duration::from_secs(60),
            decode_legacy: &|bytes| String::from_utf8_lossy(bytes).into_owned(),
            local_time: &|_| None,
            password: None,
        };
        let tree = read_tree(&path, ArchiveKind::Zip, &opts).unwrap();
        let facts = FolderFacts::of(&tree, NodeId::ROOT);
        assert!(facts.complete && facts.fixed.is_none());
        let photos = facts.items["photos"];
        assert_eq!((photos.files, photos.dirs, photos.size), (2, 1, 42));
        assert_eq!(photos.packed, Some(42));
        let z = facts.items["z"];
        assert_eq!((z.files, z.size, z.method), (0, 5, Some(0)));
        let all = facts.folder;
        assert_eq!((all.files, all.dirs, all.size), (3, 2, 47));
        assert_eq!(all.packed, Some(47));
        assert!(!all.encrypted);
    }
}
