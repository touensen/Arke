// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use super::*;
use std::io::{Read as _, Write as _};
use std::sync::atomic::AtomicUsize;

/// A folder with archives in it, and the service that has them open.
struct World {
    dir: tempfile::TempDir,
    archives: Arc<Archives>,
}

impl World {
    fn new() -> Self {
        Self::keeping(Duration::from_secs(600))
    }

    fn keeping(keep_for: Duration) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("arke-archives-test-")
            .tempdir()
            .unwrap();
        let archives = Archives::new(ArchiveConfig {
            cache_dir: dir.path().join("cache"),
            decode_legacy: Box::new(|bytes| String::from_utf8_lossy(bytes).into_owned()),
            local_time: Box::new(|_| None),
            keep_for,
        });
        Self { dir, archives }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn zip(&self, name: &str, entries: &[(&str, &[u8])]) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, zip_bytes(entries)).unwrap();
        path
    }

    /// One of the protected archives; its password is "secret", and `a.txt` is in it.
    fn protected(&self, name: &str) -> PathBuf {
        let from = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/archive/tests/fixtures")
            .join(name);
        let path = self.path(name);
        fs::copy(from, &path).unwrap();
        path
    }

    /// Answers the questions for a password with `answers`, then with none. Returns what was
    /// asked: whether the last answer was wrong.
    fn answering(&self, answers: &[&str]) -> Arc<Mutex<Vec<bool>>> {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (seen, answers) = (Arc::clone(&asked), owned(answers));
        self.archives.set_ask(Box::new(move |question| {
            let mut seen = seen.lock();
            seen.push(question.wrong);
            answers.get(seen.len() - 1).cloned()
        }));
        asked
    }

    fn names(&self, place: &ArchivePath) -> Vec<String> {
        names(self.archives.list(place).unwrap())
    }
}

fn owned(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| (*text).to_owned()).collect()
}

fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let options = zip::write::SimpleFileOptions::default();
    let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    for (name, body) in entries {
        zip.start_file(*name, options).unwrap();
        zip.write_all(body).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn names(listed: DirIter) -> Vec<String> {
    let mut names: Vec<String> = listed
        .map(|entry| entry.unwrap().name.to_string())
        .collect();
    names.sort();
    names
}

fn place(archive: &Path, inner: &str) -> ArchivePath {
    ArchivePath::new(archive, inner).unwrap()
}

const ENTRIES: [(&str, &[u8]); 4] = [
    ("docs/a.txt", b"hello"),
    ("docs/deep/b.txt", b"deep"),
    ("c.bin", &[7; 3000]),
    ("README", b"read me"),
];

#[test]
fn an_archive_is_a_file_system() {
    let world = World::new();
    let zip = world.zip("x.zip", &ENTRIES);
    let root = place(&zip, "");
    assert_eq!(world.names(&root), ["README", "c.bin", "docs"]);
    assert_eq!(world.names(&root.join("docs")), ["a.txt", "deep"]);
    let archives = &world.archives;
    let top = archives.stat(&root).unwrap();
    assert_eq!((&*top.name, top.kind), ("x.zip", EntryKind::Dir));
    let file = archives.stat(&root.join("c.bin")).unwrap();
    assert_eq!((file.kind, file.size), (EntryKind::File, 3000));
    let a = root.join("docs/a.txt");
    assert_eq!(archives.read(&a, 5).unwrap(), b"hello");
    assert!(archives.read(&a, 4).is_err(), "bigger than asked for");
    assert_eq!(archives.read_head(&a, 2).unwrap(), b"he");
    let mut text = String::new();
    let mut opened = archives.open(&a).unwrap();
    opened.read_to_string(&mut text).unwrap();
    assert_eq!(text, "hello");

    let none = place(&world.path("none.zip"), "");
    for gone in [root.join("gone"), none] {
        let listed = archives.list(&gone).map(drop).unwrap_err();
        assert_eq!(listed.kind(), io::ErrorKind::NotFound);
        let found = archives.stat(&gone).unwrap_err();
        assert_eq!(found.kind(), io::ErrorKind::NotFound);
    }
    let listed = archives.list(&a).map(drop).unwrap_err();
    assert_eq!(listed.kind(), io::ErrorKind::NotADirectory);
}

/// What the columns and Properties show comes from the same tree as the listing.
#[test]
fn it_tells_what_the_archive_says_of_a_folder() {
    let world = World::new();
    let root = place(&world.zip("x.zip", &ENTRIES), "");
    let all = world.archives.facts(&root).unwrap();
    assert_eq!((all.kind, all.complete), (ArchiveKind::Zip, true));
    assert_eq!((all.folder.files, all.folder.dirs), (4, 2));
    let docs = world.archives.facts(&root.join("docs")).unwrap();
    assert_eq!(docs.folder, all.items["docs"]);
    assert_eq!(docs.items["a.txt"].size, 5);

    let not_there = |inner: &str| {
        let facts = world.archives.facts(&root.join(inner));
        facts.unwrap_err().kind()
    };
    assert_eq!(not_there("gone"), io::ErrorKind::NotFound);
    assert_eq!(not_there("README"), io::ErrorKind::NotADirectory);

    let locked = place(&world.protected("aes.zip"), "");
    let locked = world.archives.facts(&locked).unwrap();
    assert!(locked.items["a.txt"].encrypted && locked.folder.encrypted);
}

/// An archive is read once, and again only when its file has changed.
#[test]
fn a_tree_is_kept_until_the_file_changes() {
    let world = World::new();
    let zip = world.zip("x.zip", &ENTRIES);
    let root = place(&zip, "");
    let tree = || world.archives.source(&root, None).unwrap().tree;
    let first = tree();
    assert!(Arc::ptr_eq(&first, &tree()), "from memory");
    world.zip("x.zip", &[("new.txt", b"another archive by now")]);
    assert_eq!(world.names(&root), ["new.txt"]);
    assert!(!Arc::ptr_eq(&first, &tree()));
    assert_eq!(world.archives.kept(), 1, "the old one is gone");
}

/// A listing tells whether the file on the disk has changed since, also after somebody else has
/// listed it anew, and of an archive in another too.
#[test]
fn a_listing_knows_when_it_is_outdated() {
    let world = World::new();
    let outer = |text: &[u8]| {
        let inner = zip_bytes(&[("b.txt", text)]);
        world.zip("x.zip", &[("in.zip", &inner)])
    };
    let root = place(&outer(b"one"), "");
    let nested = root.join("in.zip").enter().unwrap();
    let listed = || {
        [&root, &nested].map(|folder| {
            let listed = world.archives.list_until(folder, Box::new(|| false));
            listed.unwrap().outdated.unwrap()
        })
    };
    let first = listed();
    assert!(first.iter().all(|outdated| !outdated()));
    outer(b"another one");
    let second = listed();
    assert!(first.iter().all(|outdated| outdated()));
    assert!(second.iter().all(|outdated| !outdated()));
}

#[test]
fn only_the_last_few_are_kept_and_not_for_ever() {
    let fill = |world: &World| {
        for n in 0..KEEP_ARCHIVES + 2 {
            let zip = world.zip(&format!("{n}.zip"), &ENTRIES);
            world.names(&place(&zip, ""));
        }
    };
    // The oldest goes just after the last one read has answered, so it may still be there for a
    // moment.
    let until = |world: &World, most: usize| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while world.archives.kept() > most {
            assert!(Instant::now() < deadline, "more than {most} are kept");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    // Kept for long: only their number lets any of them go.
    let world = World::keeping(Duration::from_secs(3600));
    fill(&world);
    until(&world, KEEP_ARCHIVES);

    let world = World::keeping(Duration::from_millis(300));
    fill(&world);
    until(&world, 0);
}

/// An archive without a list of contents: the items come while it is read, each once, and whoever
/// has enough of it isn't kept waiting.
#[test]
fn a_compressed_tar_is_listed_as_it_is_read() {
    let world = World::new();
    let path = world.path("x.tar.gz");
    let gz = flate2::write::GzEncoder::new(
        fs::File::create(&path).unwrap(),
        flate2::Compression::fast(),
    );
    let mut tar = tar::Builder::new(gz);
    for n in 0..2000 {
        let mut header = tar::Header::new_gnu();
        header.set_size(1000);
        header.set_cksum();
        let name = format!("d{}/f{n:04}", n % 2);
        tar.append_data(&mut header, name, &[1; 1000][..]).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap();
    let root = place(&path, "");
    let listed = world
        .archives
        .list_until(&root.join("d1"), Box::new(|| false))
        .unwrap();
    let names = names(listed.entries);
    assert_eq!(names.len(), 1000);
    assert_eq!((&*names[0], &*names[999]), ("f0001", "f1999"));
    assert_eq!(world.names(&root), ["d0", "d1"]);

    // Read anew, by somebody who has gone already.
    let file = fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        .unwrap();
    drop(file);
    let gone = world.archives.list_until(&root, Box::new(|| true));
    let items = gone.map_or(0, |gone| gone.entries.count());
    assert!(items <= 2, "{items}");
    assert_eq!(world.names(&root), ["d0", "d1"], "and read on for others");
}

/// The names of `aes.7z` are protected too: entering it asks, a wrong password asks again, and the
/// right one is remembered.
#[test]
fn entering_an_archive_with_hidden_names_asks_for_its_password() {
    let world = World::new();
    let root = place(&world.protected("aes.7z"), "");
    let asked = world.answering(&["wrong", "secret"]);
    let background = world.archives.list(&root).map(drop).unwrap_err();
    assert_eq!(background.kind(), io::ErrorKind::PermissionDenied);
    assert!(asked.lock().is_empty(), "only who looks at it may ask");
    assert!(world.archives.needs_password(&root.join("a.txt")));

    let listed = world.archives.list_until(&root, Box::new(|| false));
    assert_eq!(names(listed.unwrap().entries), ["a.txt"]);
    assert_eq!(*asked.lock(), [false, true]);
    assert_eq!(world.names(&root), ["a.txt"], "known now");
    assert!(!world.archives.needs_password(&root.join("a.txt")));
    let start = world.archives.read_head(&root.join("a.txt"), 4).unwrap();
    assert_eq!(start.len(), 4);
    assert_eq!(asked.lock().len(), 2);
}

#[test]
fn saying_no_to_the_question_is_no_error_to_report() {
    let world = World::new();
    let root = place(&world.protected("aes.7z"), "");
    let asked = world.answering(&[]);
    let declined = world.archives.list_until(&root, Box::new(|| false));
    let error = declined.map(drop).unwrap_err();
    assert_eq!(crate::net::describe(&error, false).1, FailKind::Declined);
    assert_eq!(*asked.lock(), [false]);
}

/// The names in a protected zip are there for all to see; its files take the password, asked for
/// once, and only by who may.
#[test]
fn taking_out_a_protected_file_asks_once() {
    for name in ["zipcrypto.zip", "aes.zip"] {
        let world = World::new();
        let root = place(&world.protected(name), "");
        let file = root.join("a.txt");
        let asked = world.answering(&["wrong", "secret"]);
        assert_eq!(world.names(&root), ["a.txt"]);
        assert!(world.archives.needs_password(&file));
        assert!(world.archives.read(&file, 1 << 20).is_err());
        let cancel = AtomicBool::new(false);
        let items = [(file.clone(), world.path("out/b.txt"))];
        let quiet = Job::quiet(&cancel);
        let refused = world.archives.take_out(&items, &|_| {}, &quiet);
        assert!(refused.unwrap_err().needs_password(), "{name}");
        assert!(asked.lock().is_empty());

        let job = Job { ask: true, ..quiet };
        let taken = world.archives.take_out(&items, &|_| {}, &job).unwrap();
        assert_eq!(taken.files, 1, "{name}");
        assert_eq!(*asked.lock(), [false, true], "{name}");
        let body = fs::read(world.path("out/b.txt")).unwrap();
        assert_eq!(world.archives.read(&file, 1 << 20).unwrap(), body);
        let mut poured = Vec::new();
        world.archives.pour(&file, &mut poured, &cancel).unwrap();
        assert_eq!(poured, body);
        world.archives.unlock(&[file], &|| false).unwrap();
        assert_eq!(asked.lock().len(), 2, "{name}");
    }
}

/// Another archive under the name of one whose password is known: that one is forgotten.
#[test]
fn a_password_that_is_no_longer_right_is_asked_for_again() {
    let world = World::new();
    let path = world.protected("aes.zip");
    let file = place(&path, "a.txt");
    let asked = world.answering(&["secret"]);
    world
        .archives
        .passwords
        .lock()
        .insert(crate::path::key(&path), Arc::from("of another one"));
    let cancel = AtomicBool::new(false);
    let job = Job {
        ask: true,
        ..Job::quiet(&cancel)
    };
    let items = [(file, world.path("b.txt"))];
    let taken = world.archives.take_out(&items, &|_| {}, &job).unwrap();
    assert_eq!(taken.files, 1);
    assert_eq!(*asked.lock(), [false]);
}

/// An archive in an archive is taken out once and read there.
#[test]
fn an_archive_in_an_archive_is_a_folder_too() {
    let world = World::new();
    let innermost = zip_bytes(&[("c.txt", b"innermost")]);
    let inner = zip_bytes(&[("b/c.zip", &innermost), ("b.txt", b"inner")]);
    let outer = world.zip("outer.zip", &[("in/inner.zip", &inner)]);
    let first = place(&outer, "in/inner.zip").enter().unwrap();
    assert_eq!(world.names(&first), ["b", "b.txt"]);
    let second = first.join("b/c.zip").enter().unwrap();
    assert_eq!(world.names(&second), ["c.txt"]);
    let text = world.archives.read(&second.join("c.txt"), 100).unwrap();
    assert_eq!(text, b"innermost");
    let top = world.archives.stat(&second).unwrap();
    assert_eq!((&*top.name, top.kind), ("c.zip", EntryKind::Dir));
    let copies = || fs::read_dir(world.path("cache")).unwrap().count();
    assert_eq!(copies(), 2);
    world.names(&second);
    assert_eq!(copies(), 2, "taken out once");
}

#[test]
fn copies_are_made_once_and_changed_ones_left_alone() {
    let world = World::new();
    let zip = world.zip("x.zip", &ENTRIES);
    let other = world.zip("y.zip", &[("c.bin", b"the other")]);
    let places = [
        place(&zip, "docs/a.txt"),
        place(&other, "c.bin"),
        place(&zip, "c.bin"),
    ];
    let cancel = AtomicBool::new(false);
    let copies = || {
        let job = Job::quiet(&cancel);
        world.archives.copies_of(&places, &job).unwrap()
    };
    let first = copies();
    let names: Vec<_> = first.iter().map(|p| p.file_name().unwrap()).collect();
    assert_eq!(names, ["a.txt", "c.bin", "c.bin"], "in the order asked for");
    assert_eq!(fs::read(&first[0]).unwrap(), b"hello");
    assert_eq!(fs::read(&first[1]).unwrap(), b"the other");
    assert_eq!(fs::read(&first[2]).unwrap().len(), 3000);
    assert_eq!(copies(), first);

    // Somebody worked on it.
    fs::write(&first[0], "my own words").unwrap();
    let again = copies();
    assert_ne!(again[0], first[0]);
    assert_eq!(again[1..], first[1..]);
    assert_eq!(fs::read(&again[0]).unwrap(), b"hello");
    assert_eq!(fs::read(&first[0]).unwrap(), b"my own words");
}

/// Several who want the same copy at a time get the same one, made once.
#[test]
fn one_copy_serves_everybody() {
    let world = World::new();
    let big = vec![b'x'; 1 << 20];
    let file = place(&world.zip("x.zip", &[("big.txt", &big)]), "big.txt");
    let paths: Vec<PathBuf> = std::thread::scope(|scope| {
        let tasks: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    let cancel = AtomicBool::new(false);
                    let job = Job::quiet(&cancel);
                    let places = std::slice::from_ref(&file);
                    world.archives.copies_of(places, &job).unwrap().remove(0)
                })
            })
            .collect();
        tasks.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(paths.iter().all(|path| *path == paths[0]), "{paths:?}");
    assert_eq!(fs::metadata(&paths[0]).unwrap().len(), big.len() as u64);
}

/// Items of several archives in one go: each to its place, and the progress is of them all.
#[test]
fn items_of_several_archives_come_out_together() {
    let world = World::new();
    let zip = world.zip("x.zip", &ENTRIES);
    let other = world.zip("y.zip", &[("c.bin", &[1; 500])]);
    let items = [
        (place(&zip, "docs"), world.path("out/papers")),
        (place(&other, "c.bin"), world.path("out/c.bin")),
    ];
    let last = Mutex::new(ExtractProgress::default());
    let progress = |now: ExtractProgress| *last.lock() = now;
    let placed = AtomicUsize::new(0);
    let count = |_: &Path| {
        placed.fetch_add(1, Ordering::Relaxed);
    };
    let cancel = AtomicBool::new(false);
    let job = Job {
        progress: &progress,
        ..Job::quiet(&cancel)
    };
    let taken = world.archives.take_out(&items, &count, &job).unwrap();
    assert_eq!(taken.files, 3);
    assert_eq!(placed.load(Ordering::Relaxed), 3);
    let last = *last.lock();
    assert_eq!((last.done, last.total), (509, 509));
    let deep = fs::read(world.path("out/papers/deep/b.txt")).unwrap();
    assert_eq!(deep, b"deep");

    cancel.store(true, Ordering::Relaxed);
    let stopped = world.archives.take_out(&items, &count, &job);
    assert!(matches!(stopped, Err(TakeError::Cancelled)));
}

/// Changes to one zip come one after the other, and each is told what the one before left there.
#[test]
fn changes_to_a_zip_wait_for_each_other() {
    let world = World::new();
    let zip = world.zip("x.zip", &ENTRIES);
    let root = place(&zip, "");
    let before = ArchiveStamp::of(&zip).unwrap();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let cancel = AtomicBool::new(false);
                let next = &mut |tree: &ArchiveTree| {
                    let path = format!("new-{}", tree.children(NodeId::ROOT).len());
                    Ok(vec![ZipChange::NewFolder { path }])
                };
                let job = Job::quiet(&cancel);
                let changed = world.archives.change(&root, next, &job).unwrap();
                assert_ne!(changed.before, changed.after);
                assert_eq!(changed.summary.dirs, 1);
            });
        }
    });
    assert_ne!(ArchiveStamp::of(&zip).unwrap(), before);
    let there = [
        "README", "c.bin", "docs", "new-3", "new-4", "new-5", "new-6",
    ];
    assert_eq!(world.names(&root), there);
}

/// One that waits for its turn can be stopped, and one that was is as if it had never been.
#[test]
fn a_cancelled_change_leaves_the_zip_alone() {
    let world = World::new();
    let zip = world.zip("x.zip", &ENTRIES);
    let root = place(&zip, "");
    let bytes = fs::read(&zip).unwrap();
    let cancel = AtomicBool::new(false);
    let job = Job::quiet(&cancel);
    let delete = &mut |_: &ArchiveTree| {
        // The second, while this one has its turn.
        let stopped = AtomicBool::new(true);
        let waits = Job::quiet(&stopped);
        let second = world
            .archives
            .change(&root, &mut |_| Ok(Vec::new()), &waits);
        assert!(matches!(second, Err(TakeError::Cancelled)));
        cancel.store(true, Ordering::Relaxed);
        let path = "docs".to_owned();
        Ok(vec![ZipChange::Delete { path }])
    };
    let stopped = world.archives.change(&root, delete, &job);
    assert!(matches!(stopped, Err(TakeError::Cancelled)));
    assert_eq!(fs::read(&zip).unwrap(), bytes);

    // Its turn is over.
    cancel.store(false, Ordering::Relaxed);
    let none = &mut |_: &ArchiveTree| Ok(Vec::new());
    let changed = world.archives.change(&root, none, &job).unwrap();
    assert_eq!(changed.before, changed.after, "nothing to do");
}

/// What another program does to the file meanwhile is looked at again, once.
#[test]
fn a_zip_changed_meanwhile_is_read_again() {
    let world = World::new();
    let zip = world.zip("x.zip", &ENTRIES);
    let root = place(&zip, "");
    let cancel = AtomicBool::new(false);
    let mut rounds = 0;
    let plan = &mut |tree: &ArchiveTree| {
        rounds += 1;
        if rounds == 1 {
            world.zip("x.zip", &[("other.txt", b"by another program")]);
        }
        assert_eq!(tree.find("other.txt").is_some(), rounds == 2);
        let path = "mine".to_owned();
        Ok(vec![ZipChange::NewFolder { path }])
    };
    let job = Job::quiet(&cancel);
    world.archives.change(&root, plan, &job).unwrap();
    assert_eq!(world.names(&root), ["mine", "other.txt"]);
}

/// What can't be changed is told by its name, before anything is read or worked out.
#[test]
fn only_a_zip_on_the_disk_is_changed() {
    let world = World::new();
    let inner = zip_bytes(&ENTRIES);
    let outer = world.zip("outer.zip", &[("in/inner.zip", &inner)]);
    let nested = place(&place(&outer, "in/inner.zip").to_path(), "");
    let cancel = AtomicBool::new(false);
    for (place, why) in [
        (nested.clone(), Unchangeable::Nested),
        (place(&world.path("x.7z"), "docs"), Unchangeable::Format),
        (place(&world.path("x.zip.001"), ""), Unchangeable::Split),
    ] {
        assert_eq!(fixed_by_name(&place), Some(why));
        let refused = world.archives.change(
            &place,
            &mut |_| panic!("not asked what to do"),
            &Job::quiet(&cancel),
        );
        let Err(TakeError::Failed(error)) = refused else {
            panic!("{refused:?}");
        };
        let told = matches!(*error, ArchiveError::Unchangeable { reason } if reason == why);
        assert!(told, "{error}");
    }
    assert_eq!(fixed_by_name(&place(&outer, "in")), None);
    let facts = world.archives.facts(&nested).unwrap();
    assert_eq!(facts.fixed, Some(Unchangeable::Nested));
}

/// A file goes into a protected zip with the zip's password or not at all; taking something away
/// needs none.
#[test]
fn a_protected_zip_takes_nothing_without_its_password() {
    let world = World::new();
    let zip = world.protected("aes.zip");
    let root = place(&zip, "");
    let bytes = fs::read(&zip).unwrap();
    let from = world.path("new.txt");
    fs::write(&from, "new").unwrap();
    let add = &mut |_: &ArchiveTree| {
        Ok(vec![ZipChange::Add {
            from: from.clone(),
            to: "new.txt".to_owned(),
            clash: crate::archive::Clash::Fail,
        }])
    };
    let cancel = AtomicBool::new(false);
    let quiet = world.archives.change(&root, add, &Job::quiet(&cancel));
    assert!(quiet.is_err_and(|error| error.needs_password()));

    let asked = world.answering(&["wrong"]);
    let asking = Job {
        ask: true,
        ..Job::quiet(&cancel)
    };
    let refused = world.archives.change(&root, add, &asking);
    assert!(matches!(refused, Err(TakeError::Cancelled)));
    assert_eq!(*asked.lock(), [false, true]);
    assert_eq!(fs::read(&zip).unwrap(), bytes);

    let delete = &mut |_: &ArchiveTree| {
        let path = "a.txt".to_owned();
        Ok(vec![ZipChange::Delete { path }])
    };
    world.archives.change(&root, delete, &asking).unwrap();
    assert!(world.names(&root).is_empty());
    assert_eq!(asked.lock().len(), 2, "nothing more was asked");
}

/// What comes out of an archive from the internet is from the internet too.
#[cfg(windows)]
#[test]
fn the_mark_of_the_web_goes_along() {
    let world = World::new();
    let path = world.path("x.tar");
    let mut tar = tar::Builder::new(fs::File::create(&path).unwrap());
    let mut header = tar::Header::new_gnu();
    header.set_size(2);
    header.set_mtime(1_700_000_000);
    header.set_cksum();
    tar.append_data(&mut header, "a.txt", &b"hi"[..]).unwrap();
    drop(tar.into_inner().unwrap());
    let mark = b"[ZoneTransfer]\r\nZoneId=3\r\n";
    let cancel = AtomicBool::new(false);
    let take = |to: &str| {
        let items = [(place(&path, "a.txt"), world.path(to))];
        let job = Job::quiet(&cancel);
        world.archives.take_out(&items, &|_| {}, &job).unwrap();
        let to = world.path(to);
        let modified = fs::metadata(&to).unwrap().modified().unwrap();
        let date = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        assert_eq!(modified, date, "its date stays");
        fs::read(archive::zone_stream(&to)).ok()
    };
    assert_eq!(take("plain"), None);
    fs::write(archive::zone_stream(&path), mark).unwrap();
    // As File Explorer marks them: the zone, and the archive they came from.
    let given = format!(
        "[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl={}\r\n",
        path.display()
    );
    assert_eq!(take("marked"), Some(given.into_bytes()));
}
