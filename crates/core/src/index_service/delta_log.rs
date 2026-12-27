// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! `index.delta`: what changed since the saved index was built, kept as a log that only grows
//! between merges. Each save appends what changed since the one before (the records of the
//! changes put into the delta and taken out of it, by id, the journal positions, the rules when
//! they moved) instead of writing everything again, and once the file is more than twice what it
//! holds it is written anew with only that: the delta's items as they are and the main items
//! removed. Each record carries a CRC: one cut short by a power loss, or damaged, ends the log
//! there, and what came before it still counts.
//!
//! Layout: magic, the saved index's build time (the log belongs to that index only: its ids are
//! that index's) and its root count, then records: length (`u32`, of kind and payload), kind
//! (`u8`), payload, CRC-32 of kind and payload. Records are applied in order, as the changes
//! were. A log of the first format (paths instead of ids, written by earlier 0.14.1 builds) is
//! still read, by path, and written anew in this one.

use std::path::PathBuf;

use super::Followed;
use super::checkpoint::{put_rules, put_str, take_rules, take_str, take_u8, take_u32, take_u64};
use crate::index::{Delta, LateRules, Look, Recorded, Seen};
use crate::journal::Cursor;

/// File magic; a format change gets a new one (a log that can't be read only costs a replay of
/// the journal from the saved index's position). 3: folders moved by id ([`MOVE`]), which a
/// build that reads only 2 would pass over.
pub(super) const MAGIC: &[u8; 8] = b"ARKEDLT3";
/// The format before moves: read as it is, then written anew in this one.
const MAGIC_NO_MOVES: &[u8; 8] = b"ARKEDLT2";
/// The first format's magic: changes by path. Read once, then written anew.
const MAGIC_PATHS: &[u8; 8] = b"ARKEDLT1";

const RULES: u8 = 1;
const CURSORS: u8 = 2;
/// First format only: a path there, with what was seen.
const ADDED: u8 = 3;
/// First format only: a path gone.
const REMOVED: u8 = 4;
const SKIPPED: u8 = 5;
/// An item of the delta as it is (a log written anew).
const ITEM: u8 = 6;
/// A main item removed since the build with what was below it (a log written anew).
const TAKEN: u8 = 7;
/// A change put into the delta ([`Delta::put`]), in place of a main item when it names one.
const PUT: u8 = 8;
/// An item taken out with what is below it ([`Delta::remove`]).
const REMOVE: u8 = 9;
/// A folder renamed or moved with what is below it ([`Delta::rename`]): one record, whatever
/// it holds.
const MOVE: u8 = 10;

/// No id (no main item replaced, not a copy).
const NONE: u32 = u32::MAX;

/// Bytes a record adds besides its payload: length, kind, CRC.
const FRAME: usize = 4 + 1 + 4;

/// What the service knows of the log on disk, to append to it.
#[derive(Debug, Default)]
pub(super) struct DeltaFile {
    /// The index it belongs to (build time); `None` before one was read or written.
    pub built_at: Option<u64>,
    /// Its length in bytes.
    pub len: u64,
    /// The changes ([`Unsaved::seq`]) and the skipped folders' sequence number it has every
    /// change up to.
    pub seq: u64,
    pub skipped_seq: u64,
    /// Its end is damaged, or a write failed: written anew next time.
    pub stale: bool,
}

/// What changed in the delta since its log was last written to, as the log's records; kept
/// with the delta's lock held, so the records are in the order the changes were made.
#[derive(Debug, Default)]
pub(super) struct Unsaved {
    /// Records of the changes, in order.
    pub records: Vec<u8>,
    /// Changes recorded in this run (never goes back): what checkpoints count.
    pub seq: u64,
    /// The log must be written anew: the delta changed in a way records can't say (made again
    /// for another index, compacted, items taken out for the rules).
    pub anew: bool,
}

impl Unsaved {
    /// Notes what [`Delta::record`] did with `seen`.
    pub(super) fn note(&mut self, recorded: &Recorded, seen: Option<&Seen>) {
        match (recorded, seen) {
            (
                Recorded::Put {
                    parent,
                    name,
                    replaces,
                },
                Some(seen),
            ) => {
                put(&mut self.records, *parent, *replaces, name, seen);
                self.seq += 1;
            }
            (Recorded::Removed(id), _) => self.removed(*id),
            (Recorded::Moved { id, parent, name }, Some(seen)) => {
                moved(&mut self.records, *id, *parent, name, seen);
                self.seq += 1;
            }
            _ => {}
        }
    }

    /// Notes [`Delta::remove`] of `id`.
    pub(super) fn removed(&mut self, id: u32) {
        remove(&mut self.records, id);
        self.seq += 1;
    }

    /// The delta was made again or changed beyond what records say: the log is written anew,
    /// soon (it counts as a change).
    pub(super) fn start_over(&mut self) {
        self.records = Vec::new();
        self.anew = true;
        self.seq += 1;
    }
}

/// The log beside the saved index (`index.bin` -> `index.delta`). Shared by both saved files;
/// it says which index it belongs to.
pub(super) fn delta_path(cache: &std::path::Path) -> PathBuf {
    cache.with_extension("delta")
}

/// What a log holds besides the changes once read: the state it was saved in.
#[derive(Debug, Default)]
pub(super) struct Saved {
    /// The rules the index follows by now and what changed in it for them; `None` if none
    /// were saved.
    pub rules: Option<(Followed, LateRules)>,
    /// The last journal positions saved, one per root.
    pub cursors: Option<Vec<Option<Cursor>>>,
    /// The skipped folders that changed since the index counted them (path keys).
    pub skipped: Vec<String>,
    /// A log of the first format: its changes by path, in order (`None`: gone), to record by
    /// path; it is written anew in this one.
    pub paths: Option<Vec<(PathBuf, Option<Seen>)>>,
    /// Written in an earlier format: it is written anew in this one before anything is
    /// appended, so a build that reads only that format never meets a record it passes over.
    pub older: bool,
    /// Changes read.
    pub changes: usize,
}

/// The header of a log for the index built at `built_at` with `roots` roots.
pub(super) fn header(built_at: u64, roots: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(20);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&built_at.to_le_bytes());
    out.extend_from_slice(&(roots as u32).to_le_bytes());
    out
}

/// Appends one record of `kind` with `payload` to `out`.
fn frame(out: &mut Vec<u8>, kind: u8, payload: &[u8]) {
    out.extend_from_slice(&((payload.len() + 1) as u32).to_le_bytes());
    out.push(kind);
    out.extend_from_slice(payload);
    let mut crc = crc32fast::Hasher::new();
    crc.update(&[kind]);
    crc.update(payload);
    out.extend_from_slice(&crc.finalize().to_le_bytes());
}

/// The rules record.
pub(super) fn rules(out: &mut Vec<u8>, followed: &Followed, late: &LateRules) {
    let mut payload = Vec::new();
    put_rules(&mut payload, followed, late);
    frame(out, RULES, &payload);
}

/// The journal positions record, one per root (`None`: not followed).
pub(super) fn cursors(out: &mut Vec<u8>, cursors: &[Option<Cursor>]) {
    let mut payload = Vec::with_capacity(4 + 17 * cursors.len());
    payload.extend_from_slice(&(cursors.len() as u32).to_le_bytes());
    for cursor in cursors {
        match cursor {
            Some(c) => {
                payload.push(1);
                payload.extend_from_slice(&c.journal.to_le_bytes());
                payload.extend_from_slice(&c.usn.to_le_bytes());
            }
            None => payload.extend_from_slice(&[0; 17]),
        }
    }
    frame(out, CURSORS, &payload);
}

/// What a stat saw, as records keep it: folder, then hidden in the low bit, cloud placeholder
/// in the next and the attribute byte above, size, time.
fn put_seen(payload: &mut Vec<u8>, seen: &Seen) {
    let attrs = u8::from(seen.hidden) | (u8::from(seen.cloud) << 1) | (seen.attrs << 2);
    payload.extend_from_slice(&[u8::from(seen.is_dir), attrs]);
    payload.extend_from_slice(&seen.size.to_le_bytes());
    payload.extend_from_slice(&seen.modified.to_le_bytes());
}

fn take_seen(r: &mut &[u8]) -> Option<Seen> {
    let is_dir = take_u8(r)? != 0;
    let attrs = take_u8(r)?;
    Some(Seen {
        is_dir,
        hidden: attrs & 1 != 0,
        cloud: attrs & 2 != 0,
        attrs: attrs >> 2,
        size: take_u64(r)?,
        modified: take_u64(r)?,
    })
}

fn take_id(r: &mut &[u8]) -> Option<u32> {
    let (head, rest) = r.split_at_checked(4)?;
    *r = rest;
    Some(u32::from_le_bytes(head.try_into().ok()?))
}

/// A change put into the delta: `name` in folder `parent` (a global id) as `seen`, in place of
/// main item `replaces`.
pub(super) fn put(out: &mut Vec<u8>, parent: u32, replaces: Option<u32>, name: &str, seen: &Seen) {
    let mut payload = Vec::with_capacity(8 + 18 + 4 + name.len());
    payload.extend_from_slice(&parent.to_le_bytes());
    payload.extend_from_slice(&replaces.unwrap_or(NONE).to_le_bytes());
    put_seen(&mut payload, seen);
    put_str(&mut payload, name);
    frame(out, PUT, &payload);
}

/// Item `id` (a global id) taken out with what is below it.
pub(super) fn remove(out: &mut Vec<u8>, id: u32) {
    frame(out, REMOVE, &id.to_le_bytes());
}

/// Folder `id` (as [`Delta::find`] gives it) renamed or moved to `name` in folder `parent` (a
/// global id), as `seen`.
pub(super) fn moved(out: &mut Vec<u8>, id: u32, parent: u32, name: &str, seen: &Seen) {
    let mut payload = Vec::with_capacity(8 + 18 + 4 + name.len());
    payload.extend_from_slice(&id.to_le_bytes());
    payload.extend_from_slice(&parent.to_le_bytes());
    put_seen(&mut payload, seen);
    put_str(&mut payload, name);
    frame(out, MOVE, &payload);
}

/// The whole delta as it is, for a log written anew: each item (taken out again ones too, so
/// the ids stay as they are), then the main items removed since the build.
pub(super) fn dump(out: &mut Vec<u8>, delta: &Delta) {
    let mut payload = Vec::new();
    delta.each_item(|parent, look, copy_of, gone| {
        payload.clear();
        payload.extend_from_slice(&parent.to_le_bytes());
        payload.extend_from_slice(&copy_of.unwrap_or(NONE).to_le_bytes());
        payload.extend_from_slice(&[look.flags, u8::from(gone), look.attrs]);
        payload.extend_from_slice(&look.size.to_le_bytes());
        payload.extend_from_slice(&look.mtime.to_le_bytes());
        put_str(&mut payload, look.name);
        frame(out, ITEM, &payload);
    });
    for id in delta.removed_main() {
        frame(out, TAKEN, &id.to_le_bytes());
    }
}

/// A skipped folder that changed since the index counted it, by its path key.
pub(super) fn skipped(out: &mut Vec<u8>, key: &str) {
    let mut payload = Vec::with_capacity(key.len() + 4);
    put_str(&mut payload, key);
    frame(out, SKIPPED, &payload);
}

/// Reads a log written for the index built at `built_at` with `roots` roots, putting its
/// changes into `delta` (made for that index, empty) as they come, or passing them over
/// without one: what it holds up to its first record that is cut short or damaged, and how many
/// bytes that is (appending goes on from there). `None` if it is another index's, or no log.
pub(super) fn read(
    bytes: &[u8],
    built_at: u64,
    roots: usize,
    mut delta: Option<&mut Delta>,
) -> Option<(Saved, usize)> {
    let mut r = bytes;
    let (magic, rest) = r.split_at_checked(8)?;
    r = rest;
    let (by_path, older) = match magic {
        m if m == MAGIC => (false, false),
        m if m == MAGIC_NO_MOVES => (false, true),
        m if m == MAGIC_PATHS => (true, true),
        _ => return None,
    };
    if take_u64(&mut r)? != built_at || take_u32(&mut r)? != roots {
        return None;
    }
    let mut saved = Saved {
        paths: by_path.then(Vec::new),
        older,
        ..Saved::default()
    };
    let mut good = bytes.len() - r.len();
    let mut skipped: Vec<String> = Vec::new();
    while let Some((kind, payload, rest)) = next_record(r) {
        if apply(
            &mut saved,
            &mut skipped,
            delta.as_deref_mut(),
            kind,
            payload,
        )
        .is_none()
        {
            break;
        }
        r = rest;
        good = bytes.len() - r.len();
    }
    skipped.sort();
    skipped.dedup();
    saved.skipped = skipped;
    Some((saved, good))
}

/// The record at the front of `r` (kind, payload) and what follows it, if it is whole and its
/// CRC matches.
fn next_record(r: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let mut rest = r;
    let len = take_u32(&mut rest)?;
    let (body, rest) = rest.split_at_checked(len)?;
    let (crc, rest) = rest.split_at_checked(4)?;
    let (&kind, payload) = body.split_first()?;
    (crc32fast::hash(body) == u32::from_le_bytes(crc.try_into().ok()?))
        .then_some((kind, payload, rest))
}

/// Applies one record to what was read so far; `None` if it can't be made sense of.
fn apply(
    saved: &mut Saved,
    skipped: &mut Vec<String>,
    delta: Option<&mut Delta>,
    kind: u8,
    payload: &[u8],
) -> Option<()> {
    let mut r = payload;
    match kind {
        RULES => saved.rules = Some(take_rules(&mut r)?),
        CURSORS => {
            let count = take_u32(&mut r)?;
            let mut cursors = Vec::with_capacity(count.min(64));
            for _ in 0..count {
                let (c, rest) = r.split_at_checked(17)?;
                r = rest;
                cursors.push((c[0] == 1).then(|| Cursor {
                    journal: u64::from_le_bytes(c[1..9].try_into().unwrap_or_default()),
                    usn: i64::from_le_bytes(c[9..17].try_into().unwrap_or_default()),
                }));
            }
            saved.cursors = Some(cursors);
        }
        SKIPPED => skipped.push(take_str(&mut r)?),
        ADDED | REMOVED => {
            let paths = saved.paths.as_mut()?;
            let path = PathBuf::from(take_str(&mut r)?);
            let seen = if kind == ADDED {
                Some(take_seen(&mut r)?)
            } else {
                None
            };
            paths.push((path, seen));
            saved.changes += 1;
        }
        ITEM | TAKEN | PUT | REMOVE | MOVE => {
            // Without a delta they are passed over: only what else the log says is wanted.
            if let Some(delta) = delta {
                apply_change(delta, kind, r)?;
            }
            saved.changes += 1;
        }
        // A kind from a later version: passed over.
        _ => {}
    }
    Some(())
}

/// Puts one change record into `delta`; `None` if it can't be made sense of.
fn apply_change(delta: &mut Delta, kind: u8, payload: &[u8]) -> Option<()> {
    let mut r = payload;
    match kind {
        ITEM => {
            let parent = take_id(&mut r)?;
            let copy_of = take_id(&mut r)?;
            let flags = take_u8(&mut r)?;
            let gone = take_u8(&mut r)? != 0;
            let attrs = take_u8(&mut r)?;
            let size = take_u64(&mut r)?;
            let mtime = take_id(&mut r)?;
            let name = take_str(&mut r)?;
            let look = Look {
                name: &name,
                flags,
                size,
                mtime,
                attrs,
            };
            let id = delta.push_raw(parent, &look, (copy_of != NONE).then_some(copy_of))?;
            if gone {
                delta.take_out_as_saved(id);
            }
        }
        TAKEN => delta.removed_as_saved(take_id(&mut r)?),
        PUT => {
            let parent = take_id(&mut r)?;
            let replaces = take_id(&mut r)?;
            let seen = take_seen(&mut r)?;
            let name = take_str(&mut r)?;
            delta.put(parent, &name, &seen, (replaces != NONE).then_some(replaces))?;
        }
        REMOVE => {
            delta.remove(take_id(&mut r)?);
        }
        MOVE => {
            let id = take_id(&mut r)?;
            let parent = take_id(&mut r)?;
            let seen = take_seen(&mut r)?;
            let name = take_str(&mut r)?;
            delta.rename(id, parent, &name, &seen)?;
        }
        _ => {}
    }
    Some(())
}

/// Bytes the log of `delta` takes when written anew: what it is compared with to tell when the
/// log has grown to twice that.
pub(super) fn full_size(delta: &Delta, skipped: usize, roots: usize) -> usize {
    const ROUGH_RULES: usize = 256;
    // Parent, copy, flags, gone, attributes, size, time, the name's length (its bytes: about
    // what the name pool takes).
    const ITEM_BYTES: usize = FRAME + 4 + 4 + 3 + 8 + 4 + 4;
    20 + ROUGH_RULES
        + FRAME
        + 4
        + 17 * roots
        + delta.len() * ITEM_BYTES
        + delta.name_bytes()
        + delta.removed_len() * (FRAME + 4)
        + skipped * (FRAME + 4 + 64)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::entry::{Entry, EntryKind};
    use crate::fake::FakeFs;
    use crate::index::{BuildProgress, Index};

    fn seen(size: u64) -> Seen {
        Seen {
            is_dir: false,
            hidden: true,
            cloud: false,
            attrs: 3,
            size,
            modified: 1_700_000_000,
        }
    }

    /// `C:\a` with `one.txt` and `old.txt`, installed.
    fn main() -> Arc<Index> {
        let fs = FakeFs::new();
        fs.insert_dir(r"C:\", vec![Entry::new("a", EntryKind::Dir, 0, None, 0)]);
        fs.insert_dir(
            r"C:\a",
            vec![
                Entry::new("one.txt", EntryKind::File, 1, None, 0),
                Entry::new("old.txt", EntryKind::File, 1, None, 0),
            ],
        );
        let mut index = Index::build(
            fs.as_ref(),
            &[PathBuf::from(r"C:\")],
            1,
            &AtomicBool::new(false),
            &BuildProgress::default(),
            &|| {},
            false,
        );
        index.index_children();
        Arc::new(index)
    }

    /// What `delta` holds, by path: each item there, with its size.
    fn held(delta: &Delta) -> Vec<(String, u64)> {
        let mut out = Vec::new();
        for local in 0..u32::try_from(delta.len()).unwrap() {
            let id = delta.global(local);
            if delta.is_there(id)
                && let Some(look) = delta.look(id)
            {
                out.push((delta.path_of(id).display().to_string(), look.size));
            }
        }
        out.sort();
        out
    }

    /// A log of changes written as they come, and one written anew, read back into a delta
    /// of the same index: the same delta.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_log_reads_back_as_the_changes_went() {
        let index = main();
        let mut delta = Delta::new(Arc::clone(&index));
        let mut unsaved = Unsaved::default();
        // The index each log belongs to, as its header says.
        let built = 42;
        let mut out = header(built, 2);
        cursors(
            &mut out,
            &[
                Some(Cursor {
                    journal: 7,
                    usn: 100,
                }),
                None,
            ],
        );
        for (path, seen) in [
            (r"C:\a\one.txt", Some(seen(10))),
            (r"C:\a\two.txt", Some(seen(2))),
            (r"C:\a\old.txt", None),
            (r"C:\a\two.txt", Some(seen(20))),
        ] {
            let recorded = delta.record(Path::new(path), seen.as_ref());
            unsaved.note(&recorded, seen.as_ref());
        }
        assert_eq!(unsaved.seq, 4);
        out.extend_from_slice(&unsaved.records);
        skipped(&mut out, r"c:\vm");
        cursors(
            &mut out,
            &[
                Some(Cursor {
                    journal: 7,
                    usn: 200,
                }),
                None,
            ],
        );
        let want = held(&delta);
        assert_eq!(
            want,
            [
                (r"C:\a\one.txt".to_owned(), 10),
                (r"C:\a\two.txt".to_owned(), 20)
            ]
        );
        // Read back into a delta of the index made again (the same ids).
        let again = main();
        let mut back = Delta::new(Arc::clone(&again));
        let (saved, good) = read(&out, built, 2, Some(&mut back)).unwrap();
        assert_eq!(good, out.len());
        assert_eq!(saved.changes, 4);
        assert_eq!(held(&back), want);
        assert!(again.is_gone(again_id(&again, r"C:\a\old.txt")));
        assert_eq!(saved.cursors.unwrap()[0].unwrap().usn, 200);
        assert_eq!(saved.skipped, [r"c:\vm"]);
        assert!(saved.rules.is_none() && saved.paths.is_none());

        // Written anew: the same again, and smaller.
        let mut anew = header(built, 2);
        dump(&mut anew, &delta);
        let third = main();
        let mut back = Delta::new(Arc::clone(&third));
        read(&anew, built, 2, Some(&mut back)).unwrap();
        assert_eq!(held(&back), want);
        assert!(third.is_gone(again_id(&third, r"C:\a\old.txt")));
        assert!(
            third.is_gone(again_id(&third, r"C:\a\one.txt")),
            "its copy stands for it"
        );
        assert!(anew.len() <= full_size(&delta, 0, 2));
    }

    /// A folder moved into one made since is one record, whatever it holds; the log reads back
    /// with it there, as written as the changes went and as written anew.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_moved_folder_reads_back_as_one_record() {
        let index = main();
        let mut delta = Delta::new(Arc::clone(&index));
        let mut unsaved = Unsaved::default();
        let folder = Seen {
            is_dir: true,
            hidden: false,
            cloud: false,
            attrs: 0,
            size: 0,
            modified: 1_700_000_000,
        };
        let recorded = delta.record(Path::new(r"C:\b"), Some(&folder));
        unsaved.note(&recorded, Some(&folder));
        let recorded = delta.record_move(Path::new(r"C:\a"), Path::new(r"C:\b\c"), &folder);
        assert!(matches!(recorded, Recorded::Moved { .. }), "{recorded:?}");
        unsaved.note(&recorded, Some(&folder));
        assert_eq!(unsaved.seq, 2, "one record for the move");
        let one = delta.find(Path::new(r"C:\b\c\one.txt")).unwrap();
        assert_eq!(delta.path_of(one), Path::new(r"C:\b\c\one.txt"));
        assert_eq!(delta.find(Path::new(r"C:\a\one.txt")), None);

        let built = 42;
        let mut out = header(built, 1);
        out.extend_from_slice(&unsaved.records);
        let again = main();
        let mut back = Delta::new(Arc::clone(&again));
        let (saved, good) = read(&out, built, 1, Some(&mut back)).unwrap();
        assert_eq!(good, out.len());
        assert_eq!(saved.changes, 2);
        assert!(!saved.older);
        assert_eq!(back.find(Path::new(r"C:\b\c\one.txt")), Some(one));
        assert_eq!(back.path_of(one), Path::new(r"C:\b\c\one.txt"));
        assert_eq!(held(&back), held(&delta));

        // Written anew: the same, the folder still moved.
        let mut anew = header(built, 1);
        dump(&mut anew, &delta);
        let third = main();
        let mut back = Delta::new(Arc::clone(&third));
        read(&anew, built, 1, Some(&mut back)).unwrap();
        assert_eq!(back.path_of(one), Path::new(r"C:\b\c\one.txt"));
        let moved = back.find(Path::new(r"C:\b\c")).unwrap();
        assert!(back.is_moved(moved));
        assert_eq!(back.find(Path::new(r"C:\a")), None);

        // A log of the format before moves is read, and marked to be written anew.
        let mut older = header(built, 1);
        older[..8].copy_from_slice(MAGIC_NO_MOVES);
        let (saved, _) = read(&older, built, 1, None).unwrap();
        assert!(saved.older);
    }

    fn index_built(index: &Index) -> u64 {
        crate::index::unix_secs(index.built_at())
    }

    fn again_id(index: &Index, path: &str) -> u32 {
        // Taken out: found by a pass over the ids.
        (0..u32::try_from(index.len()).unwrap())
            .find(|&id| index.path_of(id) == Path::new(path))
            .unwrap()
    }

    /// Another index's log, or a log of another set of roots, isn't read at all.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_log_belongs_to_one_index() {
        let index = main();
        let built = index_built(&index);
        let bytes = header(built, 2);
        let mut delta = Delta::new(Arc::clone(&index));
        assert!(read(&bytes, built + 1, 2, Some(&mut delta)).is_none());
        assert!(read(&bytes, built, 3, Some(&mut delta)).is_none());
        assert!(read(b"ARKECKP3", built, 2, Some(&mut delta)).is_none());
    }

    /// A record cut short (power lost while appending) or damaged ends the log there; what came
    /// before still counts, and appending goes on from where it ends.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_damaged_record_ends_the_log() {
        let index = main();
        let built = index_built(&index);
        let mut out = header(built, 1);
        cursors(&mut out, &[None]);
        let delta = Delta::new(Arc::clone(&index));
        let a = delta.find(Path::new(r"C:\a")).unwrap();
        put(&mut out, a, None, "new.txt", &seen(1));
        let whole = out.len();
        put(&mut out, a, None, "later.txt", &seen(1));
        let cut = &out[..out.len() - 3];
        let mut back = Delta::new(Arc::clone(&index));
        let (saved, good) = read(cut, built, 1, Some(&mut back)).unwrap();
        assert_eq!(good, whole);
        assert_eq!(saved.changes, 1, "the last one was cut");
        let mut damaged = out.clone();
        // A byte inside the first change's name.
        damaged[whole - 6] ^= 0x20;
        let mut back = Delta::new(Arc::clone(&index));
        let (saved, _) = read(&damaged, built, 1, Some(&mut back)).unwrap();
        assert_eq!(saved.changes, 0, "nothing after the damaged record");
        assert!(saved.cursors.is_some(), "what came before it stays");
        assert!(back.is_empty());
    }

    /// A log of the first format (changes by path) is read, its changes kept as paths.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_log_by_path_reads_back_as_paths() {
        let index = main();
        let built = index_built(&index);
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC_PATHS);
        out.extend_from_slice(&built.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        let mut payload = Vec::new();
        put_str(&mut payload, r"C:\a\new.txt");
        put_seen(&mut payload, &seen(5));
        frame(&mut out, ADDED, &payload);
        payload.clear();
        put_str(&mut payload, r"C:\a\old.txt");
        frame(&mut out, REMOVED, &payload);
        let mut delta = Delta::new(Arc::clone(&index));
        let (saved, _) = read(&out, built, 1, Some(&mut delta)).unwrap();
        assert_eq!(
            saved.paths,
            Some(vec![
                (PathBuf::from(r"C:\a\new.txt"), Some(seen(5))),
                (PathBuf::from(r"C:\a\old.txt"), None)
            ])
        );
        assert!(delta.is_empty(), "paths are recorded by the caller");
    }

    /// The rules record reads back as written.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn rules_read_back() {
        let followed = Followed {
            excluded: vec![PathBuf::from(r"D:\Media")],
            skip_build_dirs: true,
            added_back: vec!["winsxs".to_owned()],
        };
        let late = LateRules {
            left_out: vec![(5, None)],
            back: vec![9],
        };
        let index = main();
        let built = index_built(&index);
        let mut bytes = header(built, 1);
        rules(&mut bytes, &followed, &late);
        let mut delta = Delta::new(index);
        let (saved, _) = read(&bytes, built, 1, Some(&mut delta)).unwrap();
        assert_eq!(saved.rules, Some((followed, late)));
    }
}
