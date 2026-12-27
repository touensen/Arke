// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Lists folders as Arke does, by handle (`by_handle.rs`), and with `FindFirstFileExW` as std asks
//! it, and compares what they say: `arke --check-listing`. For trying the first on drives and
//! file systems nobody at hand has.
//!
//! It only reads folders. No file is opened, links and junctions are not followed, and an
//! online-only folder is not entered, since listing one makes the sync client fetch it.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering as Memory};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use super::{FIND_PATTERN_MAX, by_handle, find_dir, volume_of};
use crate::entry::{Entry, EntryKind};
use crate::wide;

/// Differences kept in full; the rest are counted.
pub const SHOWN: usize = 50;
/// Folders compared at once, at most.
const WALKERS: usize = 4;
/// How often the caller hears how far it is.
const PROGRESS: Duration = Duration::from_secs(5);

/// What a comparison found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Folders listed both ways.
    pub folders: u64,
    /// Items in them.
    pub items: u64,
    /// How many of them couldn't be read by handle, so `FindFirstFileExW` was asked instead, as
    /// Arke does. That listing is compared all the same.
    pub fell_back: u64,
    /// Folders not compared, by why.
    pub skipped: BTreeMap<String, u64>,
    /// Folders whose items changed each time they were read, so nothing can be said of those.
    pub changing: u64,
    /// Differences that stayed when the folder was read again.
    pub different: u64,
    /// The first [`SHOWN`] of them: which item, and what each way says of it.
    pub shown: Vec<String>,
}

impl Report {
    fn add(&mut self, dir: &Path, checked: &Checked) {
        match &checked.outcome {
            Outcome::Compared { items, fell_back } => {
                self.folders += 1;
                self.items += items;
                self.fell_back += u64::from(*fell_back);
            }
            Outcome::Skipped(why) => *self.skipped.entry(why.clone()).or_default() += 1,
        }
        if checked.online_only > 0 {
            *self.skipped.entry("online-only".to_owned()).or_default() += checked.online_only;
        }
        self.changing += u64::from(checked.changing);
        self.different += checked.differences.len() as u64;
        let room = SHOWN.saturating_sub(self.shown.len());
        let shown = checked.differences.iter().take(room);
        self.shown
            .extend(shown.map(|d| format!("{}: {}", dir.join(&d.name).display(), d.what)));
    }
}

/// Compares `root` and every folder below it. `progress` is called now and then, from any of the
/// threads, with what was found so far.
pub fn check(root: &Path, progress: &(dyn Fn(&Report) + Sync)) -> Report {
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    let found = Mutex::new((Report::default(), Instant::now()));
    // Level by level: what is below the folders of one level is the next.
    let mut level = vec![root.to_path_buf()];
    while !level.is_empty() {
        let next = AtomicUsize::new(0);
        let below = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..cores.min(WALKERS).min(level.len()) {
                scope.spawn(|| {
                    while let Some(dir) = level.get(next.fetch_add(1, Memory::Relaxed)) {
                        let mut checked = check_folder(dir);
                        below.lock().append(&mut checked.below);
                        let mut found = found.lock();
                        found.0.add(dir, &checked);
                        if found.1.elapsed() >= PROGRESS {
                            found.1 = Instant::now();
                            progress(&found.0);
                        }
                    }
                });
            }
        });
        level = below.into_inner();
    }
    found.into_inner().0
}

/// What one folder came to.
enum Outcome {
    Compared { items: u64, fell_back: bool },
    Skipped(String),
}

struct Checked {
    outcome: Outcome,
    differences: Vec<Difference>,
    changing: bool,
    /// Folders in it that are not here yet, left out of `below`.
    online_only: u64,
    /// The folders in it, to compare next.
    below: Vec<PathBuf>,
}

impl Checked {
    const fn new(outcome: Outcome) -> Self {
        Self {
            outcome,
            differences: Vec::new(),
            changing: false,
            online_only: 0,
            below: Vec::new(),
        }
    }

    /// Takes the folders among `entries`, the items of `dir`, to go on with. Links are no folders.
    fn go_into(mut self, dir: &Path, entries: &[Entry]) -> Self {
        for entry in entries.iter().filter(|e| e.kind == EntryKind::Dir) {
            if entry.is_cloud_placeholder() {
                self.online_only += 1;
            } else {
                self.below.push(dir.join(&*entry.name));
            }
        }
        self
    }
}

fn check_folder(dir: &Path) -> Checked {
    let pattern = wide(dir.join("*"));
    if pattern.len() > FIND_PATTERN_MAX + 1 {
        let why = "path too long for both ways, with what is below it";
        return Checked::new(Outcome::Skipped(why.to_owned()));
    }
    let (new, fell_back) = new_way(dir, &pattern);
    let old = old_way(dir);
    let listed = match (&new, &old) {
        (Ok(listed), _) | (Err(_), Ok(listed)) => listed,
        (Err(why), Err(_)) => return Checked::new(Outcome::Skipped(why.clone())),
    };
    let items = listed.entries.len() as u64;
    let outcome = Outcome::Compared { items, fell_back };
    let mut checked = Checked::new(outcome).go_into(dir, &listed.entries);
    if !compare(&new, &old).is_empty() {
        // Files come, go and grow while this runs: read once more, between two reads the old way.
        let before = old_way(dir);
        let (new, _) = new_way(dir, &pattern);
        checked.differences = lasting(&before, &new, &old_way(dir));
        checked.changing = checked.differences.is_empty();
    }
    checked
}

/// A listing, or why there is none.
type Way = Result<Listing, String>;

/// Lists `dir` as Arke does ([`super::read_dir`]), whatever `ARKE_OLD_LISTING` says, and whether
/// it fell back from reading by handle.
fn new_way(dir: &Path, pattern: &[u16]) -> (Way, bool) {
    if let Some(listed) = by_handle::open(dir, pattern) {
        return (way(listed), false);
    }
    let listed = find_dir(pattern, volume_of(dir)).map_or_else(|| old_way(dir), way);
    (listed, true)
}

/// Lists `dir` with std: `FindFirstFileExW` too, and none of Arke's own code for it, so it also
/// tells on what both of Arke's ways would get wrong alike.
fn old_way(dir: &Path) -> Way {
    way(std::fs::read_dir(dir).map(|items| {
        items.filter_map(|item| match item {
            Ok(item) => Entry::from_dir_entry(&item).map(Ok),
            Err(err) => Some(Err(err)),
        })
    }))
}

fn way(listed: io::Result<impl Iterator<Item = io::Result<Entry>>>) -> Way {
    listed.map(Listing::of).map_err(|err| reason(&err))
}

/// The differences `new` has to both of the listings made around it.
fn lasting(before: &Way, new: &Way, after: &Way) -> Vec<Difference> {
    let later = compare(new, after);
    let mut lasting = compare(new, before);
    lasting.retain(|difference| later.contains(difference));
    lasting
}

/// What the two ways don't say alike. Two that both can't list the folder agree.
fn compare(new: &Way, old: &Way) -> Vec<Difference> {
    let what = match (new, old) {
        (Ok(new), Ok(old)) => return differences(new, old),
        (Err(_), Err(_)) => return Vec::new(),
        (Ok(_), Err(why)) => format!("new: listed; old: {why}"),
        (Err(why), Ok(_)) => format!("new: {why}; old: listed"),
    };
    vec![Difference {
        name: String::new(),
        what,
    }]
}

fn reason(err: &io::Error) -> String {
    match err.raw_os_error().map(crate::net::win32_code) {
        Some(2 | 3) => "not found".to_owned(),
        Some(5) => "access denied".to_owned(),
        Some(code) => format!("error {code}"),
        None => err.to_string(),
    }
}

/// What a listing brought, in its order.
struct Listing {
    entries: Vec<Entry>,
    /// Why it ended early.
    broken: Option<String>,
}

impl Listing {
    fn of(listed: impl Iterator<Item = io::Result<Entry>>) -> Self {
        let mut entries = Vec::new();
        for item in listed {
            match item {
                Ok(entry) => entries.push(entry),
                Err(err) => {
                    let broken = Some(reason(&err));
                    return Self { entries, broken };
                }
            }
        }
        Self {
            entries,
            broken: None,
        }
    }
}

/// Something the two ways don't say alike.
#[derive(Debug, PartialEq, Eq)]
struct Difference {
    /// The item; empty for the folder itself.
    name: String,
    what: String,
}

fn same(a: &Entry, b: &Entry) -> bool {
    a.name == b.name
        && a.kind == b.kind
        && a.size == b.size
        && a.modified == b.modified
        && a.created == b.created
        && a.attributes == b.attributes
}

fn describe(entry: Option<&Entry>) -> String {
    let Some(e) = entry else {
        return "not there".to_owned();
    };
    let ticks = |time: Option<std::time::SystemTime>| {
        time.and_then(crate::time::filetime_from_system_time)
            .map_or_else(|| "none".to_owned(), |ticks| ticks.to_string())
    };
    format!(
        "{:?}, {} bytes, modified {}, created {}, attributes 0x{:X}",
        e.kind,
        e.size,
        ticks(e.modified),
        ticks(e.created),
        e.attributes
    )
}

/// What `new` and `old` don't say alike, item by item; that the order differs only when nothing
/// else does.
fn differences(new: &Listing, old: &Listing) -> Vec<Difference> {
    let mut found = Vec::new();
    if new.broken != old.broken {
        let new = new.broken.as_deref().unwrap_or("complete");
        let old = old.broken.as_deref().unwrap_or("complete");
        found.push(Difference {
            name: String::new(),
            what: format!("new: {new}; old: {old}"),
        });
    }
    let pairs = || new.entries.iter().zip(&old.entries);
    if new.entries.len() == old.entries.len() && pairs().all(|(a, b)| same(a, b)) {
        return found;
    }
    // By name; items of one name (two that aren't Unicode can read the same) stay in their order.
    let by_name = |listing: &Listing| {
        let mut entries = listing.entries.clone();
        entries.sort_by_cached_key(|e| Arc::clone(&e.name));
        entries
    };
    let (new_items, old_items) = (by_name(new), by_name(old));
    let mut news = new_items.iter().peekable();
    let mut olds = old_items.iter().peekable();
    loop {
        let order = match (news.peek(), olds.peek()) {
            (None, None) => break,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(a), Some(b)) => a.name.cmp(&b.name),
        };
        let a = if order.is_le() { news.next() } else { None };
        let b = if order.is_ge() { olds.next() } else { None };
        if let (Some(a), Some(b)) = (a, b)
            && same(a, b)
        {
            continue;
        }
        found.push(Difference {
            name: a.or(b).map_or_default(|e| e.name.to_string()),
            what: format!("new: {}; old: {}", describe(a), describe(b)),
        });
    }
    if found.is_empty()
        && let Some((a, b)) = pairs().find(|(a, b)| !same(a, b))
    {
        found.push(Difference {
            name: String::new(),
            what: format!("another order: {} where the old has {}", a.name, b.name),
        });
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, size: u64) -> Entry {
        Entry::new(name, EntryKind::File, size, None, 0x20)
    }

    fn listing(entries: Vec<Entry>) -> Listing {
        Listing {
            entries,
            broken: None,
        }
    }

    /// A folder tree is walked whole and both ways agree on it. A junction back to its root is
    /// compared as an item and not followed.
    #[test]
    fn a_tree_is_compared_whole_without_following_links() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let root = tmp_dir.path().join("tree");
        std::fs::create_dir_all(root.join("a").join("b")).unwrap();
        std::fs::create_dir(root.join("empty")).unwrap();
        std::fs::write(root.join("one.txt"), b"1").unwrap();
        std::fs::write(root.join("a").join("報告.txt"), b"22").unwrap();
        let linked = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(root.join("a").join("loop"))
            .arg(&root)
            .output()
            .unwrap()
            .status
            .success();
        assert!(linked, "failed to create junction");

        let report = check(&root, &|_| {});
        let _ = std::fs::remove_dir(root.join("a").join("loop"));
        // tree, a, b, empty; and a, empty, one.txt, b, 報告.txt, loop.
        let expected = Report {
            folders: 4,
            items: 6,
            ..Report::default()
        };
        assert_eq!(report, expected);

        let missing = check(&root.join("missing"), &|_| {});
        assert_eq!(missing.skipped.get("not found"), Some(&1));
        assert_eq!(missing.folders, 0);
    }

    /// Every field counts, and so does an item only one way has, the order, and a listing that
    /// breaks off.
    #[test]
    fn differences_are_told_item_by_item() {
        let old = || listing(vec![file("a", 1), file("b", 2), file("c", 3)]);
        assert!(differences(&old(), &old()).is_empty());

        let names = |new: Listing| -> Vec<String> {
            differences(&new, &old())
                .into_iter()
                .map(|d| d.name)
                .collect()
        };
        let with_b = |b: Entry| listing(vec![file("a", 1), b, file("c", 3)]);
        assert_eq!(names(with_b(file("b", 9))), ["b"]);
        let time = Some(std::time::SystemTime::UNIX_EPOCH);
        assert_eq!(names(with_b(file("b", 2).with_created(time))), ["b"]);
        let dated = Entry::new("b", EntryKind::File, 2, time, 0x20);
        assert_eq!(names(with_b(dated)), ["b"]);
        let hidden = Entry::new("b", EntryKind::File, 2, None, 0x22);
        assert_eq!(names(with_b(hidden)), ["b"]);
        let link = Entry::new("b", EntryKind::Link { is_dir: true }, 2, None, 0x20);
        assert_eq!(names(with_b(link)), ["b"]);

        assert_eq!(names(listing(vec![file("a", 1), file("c", 3)])), ["b"]);
        let more = vec![file("a", 1), file("b", 2), file("bb", 2), file("c", 3)];
        assert_eq!(names(listing(more)), ["bb"]);
        let turned = listing(vec![file("b", 2), file("a", 1), file("c", 3)]);
        let order = differences(&turned, &old());
        assert_eq!(order.len(), 1);
        assert!(order[0].what.starts_with("another order"), "{order:?}");
        let broken = Listing {
            broken: Some("error 64".to_owned()),
            ..old()
        };
        assert_eq!(names(broken), [""]);
    }

    /// What changes between the two reads the old way is no difference; what both of them say
    /// and the new way doesn't is.
    #[test]
    fn only_differences_that_last_count() {
        let before = Ok(listing(vec![file("log", 1), file("wrong", 5)]));
        let new = Ok(listing(vec![file("log", 2), file("wrong", 6)]));
        let after = Ok(listing(vec![file("log", 3), file("wrong", 5)]));
        let found = lasting(&before, &new, &after);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].name, "wrong");

        // A folder only one way can list; one that is gone by then, or that neither can.
        let denied = || Err("access denied".to_owned());
        assert_eq!(lasting(&denied(), &new, &denied()).len(), 1);
        assert_eq!(lasting(&before, &denied(), &after).len(), 1);
        assert!(lasting(&before, &new, &denied()).is_empty());
        assert!(lasting(&denied(), &denied(), &denied()).is_empty());
    }

    /// The first differences are kept in full and the rest counted; skipped folders are counted
    /// by why.
    #[test]
    fn a_report_shows_the_first_differences_and_counts_the_rest() {
        let mut report = Report::default();
        let mut checked = Checked::new(Outcome::Compared {
            items: 7,
            fell_back: true,
        });
        checked.online_only = 2;
        for i in 0..SHOWN + 10 {
            checked.differences.push(Difference {
                name: format!("f{i}"),
                what: "new: x; old: y".to_owned(),
            });
        }
        report.add(Path::new(r"C:\docs"), &checked);
        report.add(
            Path::new(r"C:\x"),
            &Checked::new(Outcome::Skipped("access denied".to_owned())),
        );
        assert_eq!(report.different, SHOWN as u64 + 10);
        assert_eq!(report.shown.len(), SHOWN);
        assert_eq!(report.shown[0], r"C:\docs\f0: new: x; old: y");
        assert_eq!(report.skipped.get("access denied"), Some(&1));
        assert_eq!(report.skipped.get("online-only"), Some(&2));
        assert_eq!((report.folders, report.items, report.fell_back), (1, 7, 1));
    }
}
