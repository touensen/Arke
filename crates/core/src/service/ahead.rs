// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A folder listed before the pane that will show it exists ([`ListAhead`]): making a window, and
//! on a cold start the graphics device, takes longer than listing most folders.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;

use super::{DirService, IoEvent, ListOptions, Sink};
use crate::entry::hidden_rules_version;
use crate::fs::Fs;
use crate::net::NetProbe;

/// A folder being listed for a pane that isn't there yet.
///
/// It is a whole [`DirService`] at its first request, which the pane takes over
/// ([`Self::hand_over`]). When the pane then asks for this folder with the same options, it goes
/// on with this listing and the watch that came with it; when it asks for anything else, that is
/// listed as usual and this listing ends like any a pane leaves. It also ends when this is dropped
/// with no pane having taken it.
pub struct ListAhead {
    service: DirService,
    first: FirstRequest,
}

/// What a [`ListAhead`] asked for.
struct FirstRequest {
    path: PathBuf,
    opts: ListOptions,
    /// Hiding rules it is listed under ([`hidden_rules_version`]).
    rules: u32,
    relay: Arc<Relay>,
}

impl FirstRequest {
    /// Whether this listing is the one `path` with `opts` would get now.
    fn answers(&self, path: &Path, opts: &ListOptions) -> bool {
        self.path == path && self.opts == *opts && self.rules == hidden_rules_version()
    }
}

impl ListAhead {
    /// Starts listing `path`. Like [`DirService::navigate`], it returns at once and does no I/O
    /// itself.
    pub fn start(
        fs: Arc<dyn Fs>,
        probe: Option<Arc<dyn NetProbe>>,
        path: PathBuf,
        opts: ListOptions,
    ) -> Self {
        let relay = Arc::new(Relay::default());
        let found = Arc::clone(&relay);
        let mut service = DirService::new(fs, Arc::new(move |event| found.send(event)));
        if let Some(probe) = probe {
            service = service.with_probe(probe);
        }
        let first = FirstRequest {
            path: path.clone(),
            opts,
            rules: hidden_rules_version(),
            relay,
        };
        service.navigate(path, opts);
        Self { service, first }
    }

    /// Whether this lists `path`.
    pub fn is_of(&self, path: &Path) -> bool {
        self.first.path == path
    }

    /// Whether the whole folder has been read.
    pub fn is_listed(&self) -> bool {
        self.first.relay.has_listing()
    }

    /// The service for the pane, which reads `fs` and reports to `sink` from now on. What this
    /// listing finds waits until the pane has gone on with it and takes it
    /// ([`DirService::take_ahead`]).
    pub fn hand_over(self, fs: Arc<dyn Fs>, sink: Sink) -> DirService {
        let Self { mut service, first } = self;
        service.fs = fs;
        service.sink = sink;
        service.ahead = Mutex::new(Ahead {
            first: Some(first),
            claimed: None,
        });
        service
    }
}

/// A [`DirService`]'s part of it: the listing it came with, until its pane went on with that
/// ([`Self::claim`]) and took what it found.
#[derive(Default)]
pub(super) struct Ahead {
    /// Until the pane asks for its first folder.
    first: Option<FirstRequest>,
    /// The pane asked for that very listing, and has yet to take what it found.
    claimed: Option<Arc<Relay>>,
}

impl Ahead {
    /// The pane asks for `path` with `opts`: whether the listing the service came with is the
    /// answer. Any other request does away with it.
    pub(super) fn claim(&mut self, path: &Path, opts: &ListOptions) -> bool {
        self.claimed = self
            .first
            .take()
            .filter(|first| first.answers(path, opts))
            .map(|first| first.relay);
        self.claimed.is_some()
    }

    /// The listing claimed, if what it found wasn't taken yet.
    pub(super) const fn take_claimed(&mut self) -> Option<Arc<Relay>> {
        self.claimed.take()
    }

    /// Whether the listing claimed has read the whole folder, and that wasn't taken yet.
    pub(super) fn has_listing(&self) -> bool {
        self.claimed
            .as_ref()
            .is_some_and(|relay| relay.has_listing())
    }
}

/// Keeps what the listing finds until there is a pane to tell, then passes it on.
#[derive(Default)]
pub(super) struct Relay(Mutex<Found>);

#[derive(Default)]
struct Found {
    kept: Vec<IoEvent>,
    sink: Option<Sink>,
}

impl Relay {
    fn send(&self, event: IoEvent) {
        let mut found = self.0.lock();
        let Some(sink) = found.sink.clone() else {
            found.kept.push(event);
            return;
        };
        drop(found);
        sink(event);
    }

    /// Whether the full listing is among what is kept.
    fn has_listing(&self) -> bool {
        self.0
            .lock()
            .kept
            .iter()
            .any(|event| matches!(event, IoEvent::Listing { complete: true, .. }))
    }

    /// What was found so far; everything from now on goes to `sink`.
    pub(super) fn pass_on(&self, sink: Sink) -> Vec<IoEvent> {
        let mut found = self.0.lock();
        found.sink = Some(sink);
        std::mem::take(&mut found.kept)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeFs;
    use crate::sort::{SortColumn, SortSpec};
    use std::time::{Duration, Instant};

    const DIR: &str = "/ahead";

    fn opts() -> ListOptions {
        ListOptions {
            sort: SortSpec::default(),
            show_hidden: true,
            watch: true,
            follow_shortcut: true,
        }
    }

    fn folder(count: usize) -> Arc<FakeFs> {
        let fs = FakeFs::new();
        fs.insert_many(DIR, count);
        fs
    }

    fn start(fs: &Arc<FakeFs>) -> ListAhead {
        let fs = Arc::clone(fs) as Arc<dyn Fs>;
        ListAhead::start(fs, None, PathBuf::from(DIR), opts())
    }

    type Events = Arc<Mutex<Vec<IoEvent>>>;

    /// The service as a pane takes it over, and what its sink gets.
    fn taken_over(ahead: ListAhead, fs: &Arc<FakeFs>) -> (DirService, Events) {
        let events: Events = Arc::default();
        let sink = Arc::clone(&events);
        let fs = Arc::clone(fs) as Arc<dyn Fs>;
        let service = ahead.hand_over(fs, Arc::new(move |event| sink.lock().push(event)));
        (service, events)
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for: {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn kept(ahead: &ListAhead) -> usize {
        ahead.first.relay.0.lock().kept.len()
    }

    /// The full listing among `events`: its generation and how many entries it has.
    fn full(events: &[IoEvent]) -> Option<(u64, usize)> {
        events.iter().find_map(|event| match event {
            IoEvent::Listing {
                generation,
                entries,
                complete: true,
                ..
            } => Some((*generation, entries.len())),
            _ => None,
        })
    }

    /// The pane asks for the folder that was listed meanwhile: it gets that listing, as the
    /// answer to its own request, and the folder is enumerated once.
    #[test]
    fn the_pane_goes_on_with_the_listing() {
        let fs = folder(3);
        let ahead = start(&fs);
        until("the listing", || kept(&ahead) == 1);
        let (service, events) = taken_over(ahead, &fs);
        let generation = service.navigate(PathBuf::from(DIR), opts());
        assert_eq!(generation, service.current_gen());
        assert_eq!(full(&service.take_ahead()), Some((generation, 3)));
        assert!(events.lock().is_empty(), "nothing comes twice");
        assert_eq!(fs.listings_of(Path::new(DIR)), 1);
        // Its next folder is listed as ever, the same one included.
        let again = service.navigate(PathBuf::from(DIR), opts());
        until("the folder listed again", || {
            full(&events.lock()) == Some((again, 3))
        });
        assert!(service.take_ahead().is_empty());
        assert_eq!(fs.listings_of(Path::new(DIR)), 2);
    }

    /// The pane comes while the folder is still being read: the same listing goes on and its
    /// result goes to the pane's sink.
    #[test]
    fn a_listing_under_way_goes_on() {
        let fs = folder(3);
        fs.hang(DIR);
        let ahead = start(&fs);
        until("the read", || fs.listings_of(Path::new(DIR)) == 1);
        let (service, events) = taken_over(ahead, &fs);
        let generation = service.navigate(PathBuf::from(DIR), opts());
        assert!(service.take_ahead().is_empty(), "nothing found yet");
        fs.release(Path::new(DIR));
        until("the listing", || {
            full(&events.lock()) == Some((generation, 3))
        });
        assert_eq!(fs.listings_of(Path::new(DIR)), 1);
    }

    /// A file made after the folder was read and before the pane was there comes to the pane as a
    /// change, after the listing it changes; one made later comes through the sink.
    #[test]
    fn changes_before_the_pane_is_there_are_not_missed() {
        fn added(event: &IoEvent, name: &str) -> bool {
            let IoEvent::Delta { delta, .. } = event else {
                return false;
            };
            delta.upserts.iter().any(|e| *e.name == *name)
        }
        let fs = folder(1);
        let dir = Path::new(DIR);
        let ahead = start(&fs);
        until("the listing", || kept(&ahead) == 1);
        until("the watch", || fs.watcher_count(dir) == 1);
        fs.add_file(dir, "early.txt", 1);
        fs.emit_changed(dir, &["early.txt"]);
        until("the change", || kept(&ahead) == 2);
        let (service, events) = taken_over(ahead, &fs);
        service.navigate(PathBuf::from(DIR), opts());
        let found = service.take_ahead();
        assert!(matches!(found[0], IoEvent::Listing { .. }), "{found:?}");
        assert!(added(&found[1], "early.txt"), "{found:?}");
        fs.add_file(dir, "later.txt", 1);
        fs.emit_changed(dir, &["later.txt"]);
        until("the later change", || {
            events.lock().iter().any(|event| added(event, "later.txt"))
        });
        assert_eq!(fs.watcher_count(dir), 1, "one watch all along");
    }

    /// The pane wants another order, or another folder: that is listed, and nothing of the
    /// listing made ahead shows up or stays behind.
    #[test]
    fn anything_else_is_listed_anew() {
        let other = PathBuf::from("/other");
        let by_size = ListOptions {
            sort: SortSpec::by(SortColumn::Size, false, false),
            ..opts()
        };
        for (path, opts, count) in [(PathBuf::from(DIR), by_size, 3), (other.clone(), opts(), 5)] {
            let fs = folder(3);
            fs.insert_many(&other, 5);
            let ahead = start(&fs);
            until("the listing", || kept(&ahead) == 1);
            until("the watch", || fs.watcher_count(Path::new(DIR)) == 1);
            let (service, events) = taken_over(ahead, &fs);
            let generation = service.navigate(path.clone(), opts);
            assert!(service.take_ahead().is_empty(), "not what was asked for");
            until("the listing asked for", || {
                full(&events.lock()) == Some((generation, count))
            });
            let answered = events.lock().len();
            assert_eq!(answered, 1, "nothing of the other one");
            until("only its own watch left", || {
                fs.watcher_count(Path::new(DIR)) + fs.watcher_count(&other) == 1
                    && fs.watcher_count(&path) == 1
            });
        }
    }

    /// No pane takes it (the window couldn't be opened): the listing and its watch end.
    #[test]
    fn dropped_it_ends() {
        let fs = folder(3);
        let ahead = start(&fs);
        until("the watch", || fs.watcher_count(Path::new(DIR)) == 1);
        drop(ahead);
        until("the watch to end", || fs.watcher_count(Path::new(DIR)) == 0);

        // Still reading the folder: what comes of it goes nowhere.
        let fs = folder(3);
        fs.hang(DIR);
        let ahead = start(&fs);
        until("the read", || fs.listings_of(Path::new(DIR)) == 1);
        let relay = Arc::clone(&ahead.first.relay);
        drop(ahead);
        fs.release(Path::new(DIR));
        // The listing's thread was the last to hold the relay besides this test.
        until("the read to end", || Arc::strong_count(&relay) == 1);
        assert!(relay.0.lock().kept.is_empty());
        assert_eq!(fs.watcher_count(Path::new(DIR)), 0);
    }
}
