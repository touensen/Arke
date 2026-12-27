// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! [`RoutingFs`]: the app's `Fs`. Remote URLs go to [`Remotes`], places inside archives to an
//! [`ArchiveFs`], everything on the disk to the local file system, and what only looks like one of
//! the first two nowhere. Remote folders are not watched (no change notifications over
//! SFTP/WebDAV); Arke relists them after its own changes and on F5. A folder in an archive is
//! listed again when the archive file changes.

use std::io;
use std::path::Path;
use std::sync::Arc;

use arke_core::Entry;
use arke_core::archive_fs::{ArchiveFs, FolderFacts, NoArchives};
use arke_core::archive_path::ArchivePath;
use arke_core::fs::{
    ChangeCallback, ChangeEvent, DirIter, Fs, HeldUp, Listed, SizeItem, Stale, WatchCallback,
    WatchEvent, scan_sizes_by_listing,
};
use arke_core::site::{Site, off_disk, site_of};

use crate::hub::Remotes;

/// Local, remote or in an archive, by path.
pub struct RoutingFs {
    local: Arc<dyn Fs>,
    remotes: Arc<Remotes>,
    archives: Arc<dyn ArchiveFs>,
}

impl RoutingFs {
    /// Routes remote URLs to `remotes` and paths on the disk to `local`. Archives aren't shown as
    /// folders without [`Self::with_archives`].
    pub fn new(local: Arc<dyn Fs>, remotes: Arc<Remotes>) -> Self {
        Self {
            local,
            remotes,
            archives: Arc::new(NoArchives),
        }
    }

    /// Routes places inside archives to `archives`.
    #[must_use]
    pub fn with_archives(mut self, archives: Arc<dyn ArchiveFs>) -> Self {
        self.archives = archives;
        self
    }

    /// Watches the archive file `place` is in, by the folder it lies in on the disk: `changed` is
    /// called for each change of the file itself, replaced and deleted ones included, and when
    /// changes there were lost. Other files in that folder say nothing.
    fn watch_archive(
        &self,
        place: &ArchivePath,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> io::Result<Box<dyn Send>> {
        let folder = place.file().parent().ok_or_else(nowhere)?;
        let file = arke_core::path::key(place.file());
        self.local.watch(
            folder,
            Box::new(move |event| {
                let ours = match event {
                    WatchEvent::Changed(paths) => {
                        paths.iter().any(|p| arke_core::path::key(p) == file)
                    }
                    WatchEvent::Rescan => true,
                    WatchEvent::Partial => false,
                };
                if ours {
                    changed();
                }
            }),
        )
    }
}

fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "not available on remote locations",
    )
}

/// The error for a path that is written like a URL or a place in an archive but isn't one
/// ([`Site::Unknown`]): nothing is there, and the disk isn't asked.
fn nowhere() -> io::Error {
    io::ErrorKind::NotFound.into()
}

impl Fs for RoutingFs {
    fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
        match site_of(path) {
            Site::Disk => self.local.read_dir(path),
            Site::Server(url) => {
                let entries = self.remotes.list(&url)?;
                Ok(Box::new(entries.into_iter().map(Ok)))
            }
            Site::Archive(place) => self.archives.list(&place),
            Site::Unknown => Err(nowhere()),
        }
    }

    fn read_dir_until(&self, path: &Path, stale: Stale) -> io::Result<Listed> {
        match site_of(path) {
            Site::Disk => self.local.read_dir_until(path, stale),
            Site::Archive(place) => self.archives.list_until(&place, stale),
            Site::Server(_) | Site::Unknown => self.read_dir(path).map(Listed::from),
        }
    }

    fn stat(&self, path: &Path) -> io::Result<Entry> {
        match site_of(path) {
            Site::Disk => self.local.stat(path),
            Site::Server(url) => Ok(self.remotes.stat(&url)?),
            Site::Archive(place) => self.archives.stat(&place),
            Site::Unknown => Err(nowhere()),
        }
    }

    /// Remote listings and archives carry the names as they are; only local items can be found
    /// under another spelling (#310).
    fn listed_name(&self, path: &Path) -> Option<String> {
        if off_disk(path) {
            return None;
        }
        self.local.listed_name(path)
    }

    /// A server may tell `Docs` from `docs`, so names there match as written. An archive can hold
    /// both, but on Windows nothing is put into one beside an item it couldn't be taken out with
    /// ([`arke_core::archive::change_zip`]).
    fn folds_case(&self, folder: &Path) -> bool {
        match site_of(folder) {
            Site::Disk => self.local.folds_case(folder),
            Site::Archive(_) => cfg!(windows),
            Site::Server(_) | Site::Unknown => false,
        }
    }

    /// A server and an archive only have their listing; a local folder is walked by the local file
    /// system's own (much cheaper) walk, as it was before the router.
    fn scan_sizes(&self, dir: &Path, each: &mut dyn FnMut(SizeItem)) -> io::Result<()> {
        if off_disk(dir) {
            return scan_sizes_by_listing(self, dir, each);
        }
        self.local.scan_sizes(dir, each)
    }

    fn archive_facts(&self, folder: &Path) -> io::Result<FolderFacts> {
        match site_of(folder) {
            Site::Archive(place) => self.archives.facts(&place),
            Site::Disk => self.local.archive_facts(folder),
            Site::Server(_) | Site::Unknown => Err(unsupported()),
        }
    }

    fn watch(&self, path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
        match site_of(path) {
            Site::Disk => self.local.watch(path, on_event),
            Site::Archive(place) => {
                self.watch_archive(&place, move || on_event(WatchEvent::Rescan))
            }
            Site::Server(_) | Site::Unknown => Err(unsupported()),
        }
    }

    fn watch_tree(&self, path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
        if off_disk(path) {
            return Err(unsupported());
        }
        self.local.watch_tree(path, on_event)
    }

    fn watch_changes(&self, path: &Path, on_change: ChangeCallback) -> io::Result<Box<dyn Send>> {
        match site_of(path) {
            Site::Disk => self.local.watch_changes(path, on_change),
            Site::Archive(place) => {
                self.watch_archive(&place, move || on_change(ChangeEvent::Rescan))
            }
            Site::Server(_) | Site::Unknown => Err(unsupported()),
        }
    }

    fn read(&self, path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
        match site_of(path) {
            Site::Disk => self.local.read(path, max_len),
            Site::Server(url) => Ok(self.remotes.read(&url, max_len)?),
            Site::Archive(place) => self.archives.read(&place, max_len),
            Site::Unknown => Err(nowhere()),
        }
    }

    fn read_head(&self, path: &Path, len: u64) -> io::Result<Vec<u8>> {
        match site_of(path) {
            Site::Disk => self.local.read_head(path, len),
            Site::Server(url) => Ok(self.remotes.read_head(&url, len)?),
            Site::Archive(place) => self.archives.read_head(&place, len),
            Site::Unknown => Err(nowhere()),
        }
    }

    fn read_link(&self, path: &Path) -> io::Result<std::path::PathBuf> {
        if off_disk(path) {
            return Err(unsupported());
        }
        self.local.read_link(path)
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn arke_core::fs::ReadSeek>> {
        match site_of(path) {
            Site::Disk => self.local.open(path),
            Site::Server(url) => {
                let local = self.remotes.fetch(&url, crate::hub::PREVIEW_MAX)?;
                Ok(Box::new(io::BufReader::new(std::fs::File::open(local)?)))
            }
            Site::Archive(place) => self.archives.open(&place),
            Site::Unknown => Err(nowhere()),
        }
    }

    fn open_sequential(&self, path: &Path) -> io::Result<Box<dyn arke_core::fs::ReadSeek>> {
        if off_disk(path) {
            return self.open(path);
        }
        self.local.open_sequential(path)
    }

    /// A phone whose driver is reading it all again; servers and archives say nothing.
    fn held_up(&self, path: &Path) -> Option<HeldUp> {
        match site_of(path) {
            Site::Disk => self.local.held_up(path),
            Site::Server(url) => self
                .remotes
                .phone_stalled(&url)
                .then_some(HeldUp::DeviceRereading),
            Site::Archive(_) | Site::Unknown => None,
        }
    }

    fn give_up(&self, path: &Path) {
        match site_of(path) {
            Site::Disk => self.local.give_up(path),
            Site::Server(url) => self.remotes.give_up_on_phone(&url),
            Site::Archive(_) | Site::Unknown => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::EntryKind;
    use arke_core::fake::FakeFs;

    /// A transport that is never used: these tests touch no network.
    struct NoHttp;

    impl crate::dav::Transport for NoHttp {
        fn send(
            &self,
            _: crate::dav::Request<'_>,
            _: &mut dyn std::io::Write,
            _: crate::dav::Progress<'_>,
        ) -> crate::RemoteResult<u16> {
            Err(crate::RemoteError::Server("no http".into()))
        }
    }

    fn routing(local: Arc<dyn Fs>) -> RoutingFs {
        let remotes = Remotes::new(crate::RemotesConfig {
            known_hosts: None,
            cache_dir: std::env::temp_dir().join(format!("arke-routing-{}", std::process::id())),
            secrets: Arc::new(crate::creds::NoSecrets),
            transport: Arc::new(NoHttp),
            portable: Arc::new(crate::mtp::NoDevices),
        });
        RoutingFs::new(local, remotes)
    }

    /// A local file system with a size walk of its own: it lists nothing through `read_dir`, so
    /// only its own `scan_sizes` can say there is a file.
    struct OwnWalk;

    impl Fs for OwnWalk {
        fn read_dir(&self, _: &Path) -> io::Result<DirIter> {
            Ok(Box::new(std::iter::empty()))
        }
        fn stat(&self, path: &Path) -> io::Result<Entry> {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                path.display().to_string(),
            ))
        }
        fn watch(&self, _: &Path, _: WatchCallback) -> io::Result<Box<dyn Send>> {
            Err(unsupported())
        }
        fn read(&self, _: &Path, _: u64) -> io::Result<Vec<u8>> {
            Err(unsupported())
        }
        fn read_head(&self, _: &Path, _: u64) -> io::Result<Vec<u8>> {
            Err(unsupported())
        }
        fn scan_sizes(
            &self,
            _: &Path,
            each: &mut dyn FnMut(arke_core::fs::SizeItem),
        ) -> io::Result<()> {
            each(arke_core::fs::SizeItem::File(7));
            Ok(())
        }
    }

    /// A folder on the disk, and the archive `pack.zip` in it as a folder.
    const ARCHIVE: (&str, &str) = if cfg!(windows) {
        (r"C:\docs", "archive://C:/docs/pack.zip!")
    } else {
        ("/docs", "archive:///docs/pack.zip!")
    };

    fn names(listed: io::Result<DirIter>) -> Vec<String> {
        listed
            .unwrap()
            .map(|entry| entry.unwrap().name.to_string())
            .collect()
    }

    fn file(name: &str) -> Entry {
        Entry::new(name, EntryKind::File, 1, None, 0)
    }

    /// Places in archives are read by the archive code, whatever the disk has under such a path,
    /// and one that can't be read is nowhere: the disk isn't asked for either.
    #[test]
    fn places_in_archives_never_reach_the_disk() {
        let (_, root) = ARCHIVE;
        let disk = FakeFs::new();
        for decoy in [root, "archive://docs", "sftp://"] {
            disk.insert_dir(decoy, vec![file("decoy.txt")]);
            disk.set_content(Path::new(decoy).join("decoy.txt"), b"decoy".to_vec());
        }
        let archives = arke_core::archive_fs::fake::FakeArchives::new();
        archives.insert(&format!("{root}/photos"), vec![file("a.txt")]);
        let item = Path::new(root).join("photos").join("a.txt");
        archives.files().set_content(&item, b"hello".to_vec());
        let fs = routing(disk).with_archives(archives);

        assert_eq!(names(fs.read_dir(Path::new(root))), ["photos"]);
        let found = fs.stat(Path::new(root)).unwrap();
        assert_eq!(
            (&*found.name, found.is_dir_like()),
            ("pack.zip", true),
            "the archive is a folder with its name"
        );
        assert_eq!(&*fs.stat(&item).unwrap().name, "a.txt");
        assert_eq!(fs.read(&item, 10).unwrap(), b"hello");
        assert_eq!(fs.read_head(&item, 2).unwrap(), b"he");
        for mut opened in [fs.open(&item), fs.open_sequential(&item)].map(Result::unwrap) {
            let mut text = String::new();
            io::Read::read_to_string(&mut opened, &mut text).unwrap();
            assert_eq!(text, "hello");
        }
        assert_eq!(fs.folds_case(Path::new(root)), cfg!(windows));
        assert_eq!(fs.listed_name(&item), None);
        assert!(fs.read_link(&item).is_err());
        assert!(fs.watch_tree(Path::new(root), Box::new(|_| {})).is_err());
        let mut sizes = Vec::new();
        fs.scan_sizes(&Path::new(root).join("photos"), &mut |item| {
            sizes.push(format!("{item:?}"));
        })
        .unwrap();
        assert_eq!(sizes, ["File(1)"]);

        for nowhere in ["archive://docs", "sftp://"] {
            let path = Path::new(nowhere);
            let decoy = path.join("decoy.txt");
            assert!(fs.read_dir(path).is_err(), "{nowhere}");
            assert!(fs.stat(&decoy).is_err(), "{nowhere}");
            assert!(fs.read(&decoy, 10).is_err(), "{nowhere}");
            assert!(fs.read_head(&decoy, 10).is_err(), "{nowhere}");
            assert!(fs.open(&decoy).is_err(), "{nowhere}");
            assert!(fs.watch(path, Box::new(|_| {})).is_err(), "{nowhere}");
        }
    }

    /// Until the archive code is plugged in, a place in an archive says it isn't available.
    #[test]
    fn without_the_archive_code_archives_say_so() {
        let (_, root) = ARCHIVE;
        let fs = routing(FakeFs::new());
        let error = fs.read_dir(Path::new(root)).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert_eq!(error.to_string(), arke_core::archive_fs::not_available());
    }

    /// A folder in an archive is listed again when the archive file changes on the disk, and only
    /// then.
    #[test]
    fn a_change_of_the_archive_file_lists_the_folder_again() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (folder, root) = ARCHIVE;
        let folder = Path::new(folder);
        let disk = FakeFs::new();
        disk.insert_dir(folder, vec![file("pack.zip"), file("other.txt")]);
        let fs = routing(Arc::clone(&disk) as Arc<dyn Fs>);
        let rescans = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&rescans);
        let guard = fs
            .watch_changes(
                &Path::new(root).join("photos"),
                Box::new(move |event| {
                    assert!(matches!(event, ChangeEvent::Rescan), "{event:?}");
                    seen.fetch_add(1, Ordering::Relaxed);
                }),
            )
            .unwrap();
        let count = || rescans.load(Ordering::Relaxed);
        disk.emit_changed(folder, &["other.txt", "pack.zip.tmp"]);
        assert_eq!(count(), 0, "another file changed");
        disk.emit_changed(folder, &["other.txt", "pack.zip"]);
        assert_eq!(count(), 1);
        disk.emit(folder, &WatchEvent::Rescan);
        assert_eq!(count(), 2, "changes were lost");
        drop(guard);
        assert_eq!(disk.watcher_count(folder), 0);
    }

    /// The folder size walk of a local folder is the local file system's own, not the trait's
    /// default that builds an `Entry` for every file.
    #[test]
    fn size_walks_of_local_folders_use_the_local_walk() {
        let fs = routing(Arc::new(OwnWalk));
        let mut seen = Vec::new();
        fs.scan_sizes(Path::new(r"C:\w"), &mut |item| {
            seen.push(format!("{item:?}"));
        })
        .unwrap();
        assert_eq!(seen, ["File(7)"]);
    }

    /// The name a local item is listed under reaches the folder watch through the router, so a
    /// change named in another spelling (a case-only rename, a short 8.3 name) leaves one item.
    #[test]
    fn listed_names_of_local_items_pass_through() {
        let local = FakeFs::new();
        let dir = Path::new(r"C:\w");
        local.insert_dir(
            dir,
            vec![Entry::new("Report.txt", EntryKind::File, 1, None, 0)],
        );
        let fs = routing(local);
        assert_eq!(
            fs.listed_name(&dir.join("report.txt")).as_deref(),
            Some("Report.txt")
        );
        assert_eq!(fs.listed_name(&dir.join("Report.txt")), None);
        assert_eq!(
            fs.listed_name(Path::new("http://u@10.0.0.5/files/a.txt")),
            None
        );
    }
}
