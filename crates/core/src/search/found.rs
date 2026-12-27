// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What a subfolder search keeps of the items it came across, for as long as its results are
//! shown (#1912: a search below a whole drive kept an entry, a path and a name of its own for each
//! of up to two million items, over a gigabyte).
//!
//! - An item the index holds as it is now is kept as its id there, 4 bytes, with the index kept
//!   alongside ([`crate::index::TreeItem::kept`]): what it is comes back from the index.
//! - Any other item (listed from the disk, changed since the index was built, found by a content
//!   search) is kept as a small record, its name in one text shared by all of them.
//! - Each folder's path below the root is in that text once, for all the items in it.
//!
//! The hits the list shows ([`SearchHit`]) are made from these when results are sent, at most
//! [`super::MAX_HITS`] at a time, and the ones made for the last results are reused.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::RwLock;

use super::{Footprint, SearchHit};
use crate::entry::{Entry, EntryKind};
use crate::index::{Index, TreeItem};

/// A kept item: all that the matcher holds of it besides the text it matches. The top bit says
/// which list of [`Store`] it is in, the rest where.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Kept(u32);

/// Set in a [`Kept`] that is the place of an index id ([`Store::indexed`]).
const IN_INDEX: u32 = 1 << 31;

impl Kept {
    /// Item `at` of [`Store::listed`], or of [`Store::indexed`] with `in_index`; `None` when the
    /// place doesn't fit beside the top bit (over two billion items of a kind).
    fn at(at: usize, in_index: bool) -> Option<Self> {
        let at = u32::try_from(at).ok().filter(|&at| at < IN_INDEX)?;
        Some(Self(if in_index { at | IN_INDEX } else { at }))
    }

    /// Which list and where in it.
    const fn place(self) -> (bool, usize) {
        (self.0 & IN_INDEX != 0, (self.0 & !IN_INDEX) as usize)
    }
}

/// A piece of [`Store::text`].
#[derive(Clone, Copy, Debug)]
struct Span {
    at: u32,
    len: u32,
}

/// An item kept by itself (not by its id in the index).
#[derive(Debug)]
struct Listed {
    /// The folder it is in ([`Store::folders`]).
    folder: u32,
    name: Span,
    kind: u8,
    attributes: u32,
    mode: u32,
    size: u64,
    modified: i64,
    created: i64,
}

/// What a few items have besides: a content search's matching line, the name a folder's
/// `desktop.ini` gives it.
#[derive(Debug, Default)]
struct Extra {
    snippet: Option<Arc<str>>,
    shown: Option<Arc<str>>,
}

#[derive(Debug, Default)]
struct Store {
    /// The index whose ids [`Self::indexed`] holds, kept as long as the results are.
    index: Option<Arc<Index>>,
    /// The names of the [`Self::listed`] items and the folders' paths, one after another.
    text: String,
    /// Each folder's path below the root with the separator after it (empty for the root).
    folders: Vec<Span>,
    listed: Vec<Listed>,
    /// Ids in [`Self::index`].
    indexed: Vec<u32>,
    /// Where in [`Self::indexed`] each folder's items start, with the folder: they come folder by
    /// folder, so this is far shorter than the items.
    runs: Vec<(u32, u32)>,
    extra: HashMap<Kept, Extra>,
}

impl Store {
    fn text(&self, span: Span) -> &str {
        &self.text[span.at as usize..(span.at + span.len) as usize]
    }

    /// `s` added to the text; `None` when the text can't grow past what a [`Span`] reaches.
    fn add_text(&mut self, s: &str) -> Option<Span> {
        let at = u32::try_from(self.text.len()).ok()?;
        let len = u32::try_from(s.len()).ok()?;
        at.checked_add(len)?;
        self.text.push_str(s);
        Some(Span { at, len })
    }

    /// The folder `prefix` (its path with the separator after it): the last one when it is the
    /// same, as the items of a folder come one after another.
    fn folder(&mut self, prefix: &str) -> Option<u32> {
        if let Some(&last) = self.folders.last()
            && self.text(last) == prefix
        {
            return u32::try_from(self.folders.len() - 1).ok();
        }
        let span = self.add_text(prefix)?;
        self.folders.push(span);
        u32::try_from(self.folders.len() - 1).ok()
    }

    /// The prefix of the folder of `indexed` item `at`.
    fn run_folder(&self, at: usize) -> Option<&str> {
        let run = self
            .runs
            .partition_point(|&(start, _)| start as usize <= at)
            .checked_sub(1)?;
        let folder = *self.folders.get(self.runs[run].1 as usize)?;
        Some(self.text(folder))
    }

    /// The hit for `kept`.
    fn hit(&self, kept: Kept) -> Option<SearchHit> {
        let extra = self.extra.get(&kept);
        let (in_index, at) = kept.place();
        let (prefix, mut entry) = if in_index {
            let id = *self.indexed.get(at)?;
            (self.run_folder(at)?, self.index.as_ref()?.entry_of(id)?)
        } else {
            let item = self.listed.get(at)?;
            let entry = Entry::new(
                self.text(item.name),
                kind_of(item.kind),
                item.size,
                time_of(item.modified),
                item.attributes,
            )
            .with_created(time_of(item.created))
            .with_mode(item.mode);
            (self.text(*self.folders.get(item.folder as usize)?), entry)
        };
        entry.shown = extra.and_then(|e| e.shown.clone());
        let mut rel = String::with_capacity(prefix.len() + entry.name.len());
        rel.push_str(prefix);
        rel.push_str(&entry.name);
        Some(SearchHit {
            rel: Arc::from(rel),
            entry,
            snippet: extra.and_then(|e| e.snippet.clone()),
        })
    }
}

/// What a search kept: shared by its walk, which adds to it, and the coordinator, which makes the
/// hits from it. Dropped when the search walks again or ends.
#[derive(Debug)]
pub(super) struct Found {
    store: RwLock<Store>,
    /// The tab's count of what its search holds, for the problem report.
    footprint: Arc<Footprint>,
    /// What this added to it, taken back when it is dropped.
    items: AtomicU64,
    bytes: AtomicU64,
}

impl Found {
    pub(super) fn new(footprint: Arc<Footprint>) -> Self {
        Self {
            store: RwLock::new(Store::default()),
            footprint,
            items: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
        }
    }

    /// Keeps an item listed from the disk (or from the pane's listing), in the folder `prefix`
    /// (its path below the root with the separator after it; empty for the root), with a
    /// content search's matching line. `None` when nothing more can be kept.
    pub(super) fn keep_listed(
        &self,
        prefix: &str,
        entry: &Entry,
        snippet: Option<Arc<str>>,
    ) -> Option<Kept> {
        let mut store = self.store.write();
        let kept = Kept::at(store.listed.len(), false)?;
        let folder = store.folder(prefix)?;
        let name = store.add_text(&entry.name)?;
        store.listed.push(Listed {
            folder,
            name,
            kind: kind_byte(entry.kind),
            attributes: entry.attributes,
            mode: entry.mode,
            size: entry.size,
            modified: stamp(entry.modified),
            created: stamp(entry.created),
        });
        if snippet.is_some() || entry.shown.is_some() {
            store.extra.insert(
                kept,
                Extra {
                    snippet,
                    shown: entry.shown.clone(),
                },
            );
        }
        drop(store);
        self.count(size_of::<Listed>() + entry.name.len());
        Some(kept)
    }

    /// Keeps an item the index handed over: by its id when the index holds it as it is now
    /// ([`TreeItem::kept`]), otherwise as [`Self::keep_listed`] keeps one.
    pub(super) fn keep_indexed(&self, item: &TreeItem<'_>) -> Option<Kept> {
        let Some((index, id)) = item.kept else {
            return self.keep_listed(item.folder_prefix(), &item.entry(), None);
        };
        let mut store = self.store.write();
        if store.index.is_none() {
            store.index = Some(Arc::clone(index));
        }
        let same = store
            .index
            .as_ref()
            .is_some_and(|held| Arc::ptr_eq(held, index));
        if !same {
            // Another index than the one the ids are kept for (never within one pass).
            drop(store);
            return self.keep_listed(item.folder_prefix(), &item.entry(), None);
        }
        let at = store.indexed.len();
        let kept = Kept::at(at, true)?;
        let folder = store.folder(item.folder_prefix())?;
        if store.runs.last().is_none_or(|&(_, last)| last != folder) {
            store.runs.push((u32::try_from(at).ok()?, folder));
        }
        store.indexed.push(id);
        drop(store);
        self.count(size_of::<u32>());
        Some(kept)
    }

    /// The hits for `kept`, in that order: the ones in `made` (made for the last results) as they
    /// are, the others made now. `made` is left with these.
    pub(super) fn hits(
        &self,
        kept: &[Kept],
        made: &mut HashMap<Kept, Arc<SearchHit>>,
    ) -> Vec<Arc<SearchHit>> {
        let store = self.store.read();
        let mut now = HashMap::with_capacity(kept.len());
        let hits: Vec<Arc<SearchHit>> = kept
            .iter()
            .filter_map(|&k| {
                let hit = match made.remove(&k) {
                    Some(hit) => hit,
                    None => Arc::new(store.hit(k)?),
                };
                now.insert(k, Arc::clone(&hit));
                Some(hit)
            })
            .collect();
        drop(store);
        *made = now;
        hits
    }

    /// The walk is over: the lists give back the room they grew into and didn't fill.
    pub(super) fn settle(&self) {
        let mut store = self.store.write();
        store.text.shrink_to_fit();
        store.folders.shrink_to_fit();
        store.listed.shrink_to_fit();
        store.indexed.shrink_to_fit();
        store.runs.shrink_to_fit();
    }

    /// Counts an item kept and `bytes` it takes (here, or in the matcher).
    pub(super) fn count(&self, bytes: usize) {
        let bytes = bytes as u64;
        self.items.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
        self.footprint.add(1, bytes);
    }

    /// Counts `bytes` more that the matcher takes for items already counted.
    pub(super) fn count_bytes(&self, bytes: usize) {
        let bytes = bytes as u64;
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
        self.footprint.add(0, bytes);
    }
}

impl Drop for Found {
    fn drop(&mut self) {
        self.footprint
            .take(*self.items.get_mut(), *self.bytes.get_mut());
    }
}

/// [`EntryKind`] in a byte.
const fn kind_byte(kind: EntryKind) -> u8 {
    match kind {
        EntryKind::Dir => 0,
        EntryKind::File => 1,
        EntryKind::Link { is_dir: false } => 2,
        EntryKind::Link { is_dir: true } => 3,
    }
}

const fn kind_of(byte: u8) -> EntryKind {
    match byte {
        0 => EntryKind::Dir,
        2 => EntryKind::Link { is_dir: false },
        3 => EntryKind::Link { is_dir: true },
        _ => EntryKind::File,
    }
}

/// Nanoseconds in a tick of [`stamp`]: the 100 ns a Windows file time counts in, so a time read
/// from the disk there is kept exactly.
const TICK_NANOS: u128 = 100;
/// A [`stamp`] of no time.
const NO_TIME: i64 = i64::MIN;

/// `time` in 8 bytes (an `Option<SystemTime>` takes 12 to 16): ticks since 1970, negative
/// before; [`NO_TIME`] for none.
fn stamp(time: Option<SystemTime>) -> i64 {
    let Some(time) = time else {
        return NO_TIME;
    };
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_nanos() / TICK_NANOS).unwrap_or(i64::MAX),
        // Never NO_TIME: a negative i64 has a positive counterpart.
        Err(before) => {
            i64::try_from(before.duration().as_nanos() / TICK_NANOS).map_or(NO_TIME + 1, |t| -t)
        }
    }
}

/// The time a [`stamp`] keeps.
fn time_of(stamp: i64) -> Option<SystemTime> {
    if stamp == NO_TIME {
        return None;
    }
    let ticks = u128::from(stamp.unsigned_abs());
    let nanos = ticks * TICK_NANOS;
    let span = Duration::new(
        u64::try_from(nanos / 1_000_000_000).ok()?,
        u32::try_from(nanos % 1_000_000_000).ok()?,
    );
    if stamp >= 0 {
        UNIX_EPOCH.checked_add(span)
    } else {
        UNIX_EPOCH.checked_sub(span)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A time is kept to the 100 ns, before 1970 too; no time stays none.
    #[test]
    fn times_are_kept_in_eight_bytes() {
        let later = UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_700);
        let earlier = UNIX_EPOCH - Duration::new(11_644_473_600, 0);
        for time in [Some(later), Some(earlier), Some(UNIX_EPOCH), None] {
            assert_eq!(time_of(stamp(time)), time);
        }
    }

    /// Items are kept by their id in the index, or by themselves with their names in one text,
    /// and come back as the hits they were: path below the root, entry, line.
    #[test]
    fn kept_items_come_back_as_hits() {
        let found = Found::new(Arc::default());
        let mut entry = Entry::new(
            "Plan.TXT",
            EntryKind::File,
            42,
            Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            0x21,
        );
        entry.shown = Some(Arc::from("Shown"));
        let a = found.keep_listed("", &entry, None).unwrap();
        let b = found
            .keep_listed(r"docs\deep\", &entry, Some(Arc::from("line")))
            .unwrap();
        let c = found
            .keep_listed(
                r"docs\deep\",
                &Entry::new("x", EntryKind::Dir, 0, None, 0),
                None,
            )
            .unwrap();
        let mut made = HashMap::new();
        let hits = found.hits(&[c, b, a], &mut made);
        let shown: Vec<(&str, &str, u64, Option<&str>)> = hits
            .iter()
            .map(|h| (&*h.rel, &*h.entry.name, h.entry.size, h.snippet.as_deref()))
            .collect();
        assert_eq!(
            shown,
            [
                (r"docs\deep\x", "x", 0, None),
                (r"docs\deep\Plan.TXT", "Plan.TXT", 42, Some("line")),
                ("Plan.TXT", "Plan.TXT", 42, None),
            ]
        );
        assert_eq!(hits[2].entry.modified, entry.modified);
        assert_eq!(hits[2].entry.attributes, 0x21);
        assert_eq!(hits[2].entry.shown.as_deref(), Some("Shown"));
        assert_eq!(hits[0].entry.kind, EntryKind::Dir);
        // The folder's path is in the text once.
        assert_eq!(found.store.read().folders.len(), 2);
        // The hits made last time are reused.
        let again = found.hits(&[a], &mut made);
        assert!(Arc::ptr_eq(&again[0], &hits[2]));
        assert_eq!(made.len(), 1);
    }

    /// What a search keeps is counted for the problem report, and taken back when it ends.
    #[test]
    fn what_is_kept_is_counted_until_dropped() {
        let footprint = Arc::new(Footprint::default());
        let found = Found::new(Arc::clone(&footprint));
        found.keep_listed("", &Entry::new("a", EntryKind::File, 1, None, 0), None);
        found.count_bytes(10);
        assert_eq!(footprint.items(), 1);
        assert!(footprint.bytes() > 10);
        drop(found);
        assert_eq!((footprint.items(), footprint.bytes()), (0, 0));
    }
}
