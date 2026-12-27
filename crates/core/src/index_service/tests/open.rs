// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Tests of telling the searches on screen of the changes that concern them (#2343).

use super::*;
use crate::fs::WatchEvent;
use crate::index_query::{BestBy, NameMatch, Wanted};
use crate::index_service::open::{Listed, OpenSearch, OpenSearches};
use crate::search::SearchHit;

const ME: &str = r"C:\Users\me";

fn file(name: &str, size: u64) -> Entry {
    Entry::new(name, EntryKind::File, size, None, 0)
}

fn folder(name: &str, changed: u64) -> Entry {
    let at = std::time::UNIX_EPOCH + Duration::from_secs(changed);
    Entry::new(name, EntryKind::Dir, 0, Some(at), 0)
}

/// A search on screen over an index of `fs`, as the app keeps one.
struct Watching {
    fs: Arc<FakeFs>,
    svc: IndexService,
    searches: Arc<OpenSearches>,
    search: OpenSearch,
    wakes: Arc<AtomicUsize>,
    query: String,
    similar: bool,
    limit: usize,
    best: BestBy,
}

impl Watching {
    fn new(fs: &Arc<FakeFs>, query: &str, journal: Option<Arc<dyn Journal>>) -> Self {
        let searches = Arc::<OpenSearches>::default();
        let options = IndexOptions {
            journal,
            searches: Arc::clone(&searches),
            ..opts(None)
        };
        let svc = IndexService::start(Arc::clone(fs) as Arc<dyn Fs>, options, || {});
        wait("index built", || ready(&svc));
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&wakes);
        let search = searches.open(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        let this = Self {
            fs: Arc::clone(fs),
            svc,
            searches,
            search,
            wakes,
            query: query.to_owned(),
            similar: false,
            limit: 100,
            best: BestBy::Match,
        };
        this.ask();
        this
    }

    /// Asks the index and says what is listed now.
    fn ask(&self) {
        self.search.begin(&self.query, Clock::default());
        let look = |names| {
            self.svc
                .search_until(
                    &self.query,
                    Clock::default(),
                    Wanted {
                        names,
                        best: self.best,
                    },
                    self.limit,
                    false,
                    &AtomicBool::new(false),
                )
                .unwrap()
        };
        let mut found = look(NameMatch::Exact);
        let full = found.len() >= self.limit;
        if self.similar {
            found.extend(look(NameMatch::Similar));
        }
        let hits = found
            .into_iter()
            .map(|hit| {
                let name = hit.path.file_name().unwrap().to_string_lossy();
                let kind = if hit.is_dir {
                    EntryKind::Dir
                } else {
                    EntryKind::File
                };
                Arc::new(SearchHit {
                    rel: Arc::from(hit.path.to_string_lossy().as_ref()),
                    entry: Entry::new(&*name, kind, hit.size, hit.modified, hit.attributes()),
                    snippet: None,
                })
            })
            .collect();
        self.search.found(Listed {
            hits: Arc::new(hits),
            similar: self.similar,
            full: (full, false),
            best: self.best,
        });
    }

    /// Every change queued so far is recorded, and told.
    fn drained(&self) {
        wait("changes recorded", || {
            !self.svc.shared.draining.load(Ordering::Acquire)
        });
    }

    /// Whether changes at `paths`, reported in one batch, make the search due; asks again then.
    fn due_after(&self, paths: &[&str]) -> bool {
        let paths = paths.iter().map(|path| Path::new(ME).join(path)).collect();
        self.fs.emit(Path::new(r"C:\"), &WatchEvent::Changed(paths));
        self.drained();
        self.take_due()
    }

    fn take_due(&self) -> bool {
        let due = self.search.due();
        if due {
            self.ask();
        }
        due
    }
}

/// What can alter the results wakes the search, once per batch; the rest of what goes on on a
/// drive doesn't.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_search_is_told_only_of_what_it_may_list() {
    let me = Path::new(ME);
    let fs = FakeFs::new();
    fs.insert_dir(
        me,
        vec![
            file("report.txt", 1),
            file("cache.log", 1),
            folder("reports", 1_000),
            folder("work", 1_000),
        ],
    );
    fs.insert_dir(me.join("work"), vec![file("report-b.txt", 1)]);
    let w = Watching::new(&fs, "report", None);

    // Temporary files made and deleted, a log that grows.
    fs.add_file(me, "~tmp1.tmp", 1);
    assert!(!w.due_after(&["~tmp1.tmp"]), "another name");
    fs.remove(me, "~tmp1.tmp");
    fs.add_file(me, "cache.log", 2);
    assert!(!w.due_after(&["~tmp1.tmp", "cache.log"]), "still others");
    // A folder listed: its date changes with every file made in it.
    fs.remove(me, "reports");
    fs.add_entry(me, folder("reports", 2_000));
    assert!(!w.due_after(&["reports"]), "only its date");
    // Reported, but nothing changed.
    assert!(!w.due_after(&["report.txt"]), "the same as listed");
    assert_eq!(w.wakes.load(Ordering::SeqCst), 0, "never woken");

    fs.add_file(me, "my report.md", 1);
    assert!(w.due_after(&["my report.md"]), "a new match");
    fs.add_file(me, "report.txt", 5);
    assert!(w.due_after(&["report.txt"]), "a size on screen");
    // As many as before, but not the same ones.
    fs.remove(me, "my report.md");
    fs.add_file(me, "report-c.txt", 1);
    assert!(
        w.due_after(&["my report.md", "report-c.txt"]),
        "one gone, one new"
    );
    // Renamed away, and to a match.
    fs.remove(me, "report-c.txt");
    fs.add_file(me, "other.txt", 1);
    assert!(w.due_after(&["report-c.txt", "other.txt"]), "renamed away");
    fs.remove(me, "other.txt");
    fs.add_file(me, "report-d.txt", 1);
    assert!(
        w.due_after(&["other.txt", "report-d.txt"]),
        "renamed to a match"
    );
    // A folder with another name goes, with a hit below it.
    fs.remove_dir(&me.join("work"));
    assert!(w.due_after(&["work"]), "a hit went with its folder");
    assert_eq!(w.wakes.load(Ordering::SeqCst), 6, "once each");
}

/// Names that only match fuzzily count when they are listed (or looked for).
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn similar_names_count_while_they_are_listed() {
    let me = Path::new(ME);
    let fs = FakeFs::new();
    fs.insert_dir(me, vec![file("report.txt", 1)]);
    let mut w = Watching::new(&fs, "report", None);
    fs.add_file(me, "r_e_p_o_r_t.txt", 1);
    assert!(!w.due_after(&["r_e_p_o_r_t.txt"]), "closed");
    w.similar = true;
    w.ask();
    fs.remove(me, "r_e_p_o_r_t.txt");
    assert!(w.due_after(&["r_e_p_o_r_t.txt"]), "listed, and gone");
    fs.add_file(me, "r-e-p-o-r-t.txt", 1);
    assert!(w.due_after(&["r-e-p-o-r-t.txt"]), "a new one");
}

/// Filters by size and date, and a list that is full: a file there before comes in by its size or
/// date only where the query goes by them.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn sizes_and_dates_count_where_the_query_goes_by_them() {
    let me = Path::new(ME);
    let fs = FakeFs::new();
    let names = ["a.log", "ab.log", "abc.log"];
    fs.insert_dir(me, names.map(|name| file(name, 1)).to_vec());
    let mut w = Watching::new(&fs, "log size:>10", None);
    fs.add_file(me, "a.log", 5);
    assert!(!w.due_after(&["a.log"]), "too small still");
    fs.add_file(me, "a.log", 50);
    assert!(w.due_after(&["a.log"]), "large enough now");

    // Three match and one is listed: the others growing changes nothing, a new one may.
    w.query = "log".to_owned();
    w.limit = 1;
    w.ask();
    let listed = w.svc.search("'log", Clock::default(), 1, false)[0]
        .path
        .clone();
    let other = names
        .into_iter()
        .find(|name| !listed.ends_with(name))
        .unwrap();
    fs.add_file(me, other, 70);
    assert!(!w.due_after(&[other]), "matches, but isn't listed");
    fs.add_file(me, "new.log", 1);
    assert!(w.due_after(&["new.log"]), "may be among the best");

    // The largest is listed: another one growing may take its place.
    w.best = BestBy::Largest;
    w.ask();
    fs.add_file(me, "new.log", 90);
    assert!(w.due_after(&["new.log"]), "larger than the one listed");
}

/// A folder moved is one record, however much it holds: it counts when a hit is below it, or when
/// the query looks at folders.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_folder_renamed_takes_the_hits_below_it_along() {
    let me = Path::new(ME);
    let fs = FakeFs::new();
    fs.insert_dir(me, vec![folder("work", 1_000), folder("music", 1_000)]);
    fs.insert_dir(me.join("work").join("deep"), vec![file("plan.txt", 1)]);
    fs.insert_dir(me.join("music"), vec![file("song.mp3", 1)]);
    let journal = FakeJournal::new(5);
    let mut w = Watching::new(&fs, "plan", Some(Arc::clone(&journal) as Arc<dyn Journal>));
    wait("following", || w.svc.status().live);
    w.ask();
    let rename = |from: &str, to: &str| {
        fs.rename_dir(&me.join(from), &me.join(to));
        journal.push_rename(me.join(from), me.join(to));
    };

    rename("music", "songs");
    w.drained();
    assert!(!w.take_due(), "nothing listed there");
    rename("work", "job");
    w.drained();
    assert!(w.take_due());
    assert_eq!(found(&w.svc, "plan"), [r"C:\Users\me\job\deep\plan.txt"]);

    // Finds the song by its folder's name, once that is it.
    w.query = r"tunes\song".to_owned();
    w.ask();
    rename("songs", "tunes");
    w.drained();
    assert!(w.take_due(), "the query looks at folders");
}

/// While a query runs nobody knows what it lists: a change its names could match makes it due,
/// others don't. The next query begun has it, whatever it looks for.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn a_change_during_a_query_is_not_missed() {
    let me = Path::new(ME);
    let fs = FakeFs::new();
    fs.insert_dir(me, vec![file("report.txt", 1)]);
    let w = Watching::new(&fs, "report", None);
    let emit = |name: &str| {
        fs.emit(Path::new(r"C:\"), &WatchEvent::Changed(vec![me.join(name)]));
        w.drained();
    };

    w.search.begin("report", Clock::default());
    fs.add_file(me, "~tmp1.tmp", 1);
    emit("~tmp1.tmp");
    fs.remove(me, "~tmp1.tmp");
    emit("~tmp1.tmp");
    assert!(!w.search.due());
    fs.remove(me, "report.txt");
    emit("report.txt");
    assert!(w.search.due(), "it may have listed that one");

    w.search.begin("other", Clock::default());
    assert!(!w.search.due(), "another query");
    fs.add_file(me, "report-b.txt", 1);
    emit("report-b.txt");
    assert!(!w.search.due());
}

/// Two indexes tell the same searches; a search closed is told nothing more.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn every_index_tells_and_a_closed_search_is_forgotten() {
    let fs = FakeFs::new();
    fs.insert_dir(ME, vec![file("report.txt", 1)]);
    let w = Watching::new(&fs, "plan", None);
    let nas = share_fs();
    let share = IndexService::start(
        Arc::clone(&nas) as Arc<dyn Fs>,
        IndexOptions {
            searches: Arc::clone(&w.searches),
            ..share_opts(None)
        },
        || {},
    );
    wait("share indexed", || ready(&share));
    assert!(w.take_due(), "another index to look in");

    let docs = Path::new(r"\\nas\s\docs");
    nas.add_file(docs, "plan-b.txt", 1);
    nas.emit(
        Path::new(r"\\nas\s"),
        &WatchEvent::Changed(vec![docs.join("plan-b.txt")]),
    );
    wait("told by the share's index", || w.search.due());

    assert!(w.searches.any());
    let Watching {
        searches, search, ..
    } = w;
    drop(search);
    assert!(!searches.any());
}

/// An item the app deleted is left out of the results by itself; one made there again is said to
/// be back.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn an_item_left_out_comes_back_when_it_is_made_again() {
    let me = Path::new(ME);
    let fs = FakeFs::new();
    fs.insert_dir(me, vec![file("report.txt", 1)]);
    let w = Watching::new(&fs, "report", None);
    fs.remove(me, "report.txt");
    w.search.leave_out(&[me.join("report.txt")]);
    assert!(w.due_after(&["report.txt"]), "it was listed");

    fs.add_file(me, "report.txt", 1);
    fs.emit(
        Path::new(r"C:\"),
        &WatchEvent::Changed(vec![me.join("report.txt")]),
    );
    w.drained();
    assert!(w.search.due());
    let back = w.search.begin("report", Clock::default());
    assert_eq!(back, [crate::path::key(&me.join("report.txt"))]);
    assert!(
        w.search.begin("report", Clock::default()).is_empty(),
        "said once"
    );
}
