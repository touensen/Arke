// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Checkpoints: the latest journal positions and the changes since the build, saved now and
//! then (and when quitting) so a restart resumes instead of rebuilding. Also the rules the index
//! follows by now, when they changed since its build without a rebuild ([`super::align`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use super::delta_log::{self, delta_path};
use super::{CHECKPOINT_MAGIC, CHECKPOINT_MAGIC_V2, CHECKPOINTS, Followed, Shared};
use crate::dirsize::{CATEGORY_COUNT, Usage};
use crate::index::{Delta, Index, LateRules, Seen};
use crate::journal::Cursor;

/// Changes kept by path (`None`: gone), as an earlier version saved them.
type PathChanges = Vec<(PathBuf, Option<Seen>)>;

/// What a checkpoint of 0.14 and earlier holds ([`parse_checkpoint`]): the rules, the journal
/// positions, the changes and the skipped folders that changed.
type Parsed = (
    Option<(Followed, LateRules)>,
    Vec<Option<Cursor>>,
    PathChanges,
    Vec<String>,
);

/// The changes of a checkpoint of 0.14 and earlier: paths there with what was seen (a count,
/// then each path after its length, the folder byte, hidden in the low bit of the next with the
/// cloud mark and the attribute byte above, size, time), then the paths gone.
fn take_path_changes(r: &mut &[u8]) -> Option<PathChanges> {
    let path_of = |r: &mut &[u8]| -> Option<PathBuf> {
        let len = take_u32(r)?;
        if len > 64 * 1024 {
            return None;
        }
        let (text, rest) = r.split_at_checked(len)?;
        *r = rest;
        Some(PathBuf::from(String::from_utf8(text.to_vec()).ok()?))
    };
    let mut out = Vec::new();
    for _ in 0..take_u32(r)? {
        let path = path_of(&mut *r)?;
        let is_dir = take_u8(r)? != 0;
        let flags = take_u8(r)?;
        let seen = Seen {
            is_dir,
            hidden: flags & 1 != 0,
            cloud: flags & 2 != 0,
            attrs: flags >> 2,
            size: take_u64(r)?,
            modified: take_u64(r)?,
        };
        out.push((path, Some(seen)));
    }
    for _ in 0..take_u32(r)? {
        out.push((path_of(&mut *r)?, None));
    }
    Some(out)
}

/// A little-endian `u32` from the front of `r`, which then starts after it.
pub(super) fn take_u32(r: &mut &[u8]) -> Option<usize> {
    let (head, rest) = r.split_at_checked(4)?;
    *r = rest;
    Some(u32::from_le_bytes(head.try_into().ok()?) as usize)
}

pub(super) fn take_u64(r: &mut &[u8]) -> Option<u64> {
    let (head, rest) = r.split_at_checked(8)?;
    *r = rest;
    Some(u64::from_le_bytes(head.try_into().ok()?))
}

pub(super) fn take_u8(r: &mut &[u8]) -> Option<u8> {
    let (&first, rest) = r.split_first()?;
    *r = rest;
    Some(first)
}

pub(super) fn take_str(r: &mut &[u8]) -> Option<String> {
    let len = take_u32(r)?;
    let (text, rest) = r.split_at_checked(len)?;
    *r = rest;
    String::from_utf8(text.to_vec()).ok()
}

pub(super) fn put_str(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&(text.len() as u32).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
}

/// The rules an index follows and what changed in it for them, as a checkpoint keeps them.
pub(super) fn put_rules(out: &mut Vec<u8>, followed: &Followed, late: &LateRules) {
    out.push(u8::from(followed.skip_build_dirs));
    out.extend_from_slice(&(followed.excluded.len() as u32).to_le_bytes());
    for dir in &followed.excluded {
        put_str(out, &dir.to_string_lossy());
    }
    out.extend_from_slice(&(followed.added_back.len() as u32).to_le_bytes());
    for id in &followed.added_back {
        put_str(out, id);
    }
    out.extend_from_slice(&(late.left_out.len() as u32).to_le_bytes());
    for (id, usage) in &late.left_out {
        out.extend_from_slice(&id.to_le_bytes());
        match usage {
            Some(usage) => {
                out.push(1);
                for word in [usage.bytes, usage.on_disk, usage.files, usage.folders] {
                    out.extend_from_slice(&word.to_le_bytes());
                }
                out.push(u8::from(usage.partial));
                for word in usage.categories {
                    out.extend_from_slice(&word.to_le_bytes());
                }
            }
            None => out.push(0),
        }
    }
    out.extend_from_slice(&(late.back.len() as u32).to_le_bytes());
    for id in &late.back {
        out.extend_from_slice(&id.to_le_bytes());
    }
}

pub(super) fn take_rules(r: &mut &[u8]) -> Option<(Followed, LateRules)> {
    let skip_build_dirs = take_u8(r)? != 0;
    let mut excluded = Vec::new();
    for _ in 0..take_u32(r)? {
        excluded.push(PathBuf::from(take_str(r)?));
    }
    let mut added_back = Vec::new();
    for _ in 0..take_u32(r)? {
        added_back.push(take_str(r)?);
    }
    let mut late = LateRules::default();
    for _ in 0..take_u32(r)? {
        let id = u32::try_from(take_u32(r)?).ok()?;
        let usage = if take_u8(r)? == 1 {
            let mut usage = Usage {
                bytes: take_u64(r)?,
                on_disk: take_u64(r)?,
                files: take_u64(r)?,
                folders: take_u64(r)?,
                partial: take_u8(r)? != 0,
                ..Usage::default()
            };
            for slot in &mut usage.categories[..CATEGORY_COUNT] {
                *slot = take_u64(r)?;
            }
            Some(usage)
        } else {
            None
        };
        late.left_out.push((id, usage));
    }
    for _ in 0..take_u32(r)? {
        late.back.push(u32::try_from(take_u32(r)?).ok()?);
    }
    Some((
        Followed {
            excluded,
            skip_build_dirs,
            added_back,
        },
        late,
    ))
}

/// The rules the index built at `built_at` (Unix seconds) followed when the checkpoint beside
/// `cache` was written, if it was written for that index and has them (one from before 0.14.1
/// doesn't). Reads only the front of the file.
pub(super) fn followed_in_checkpoint(
    cache: &Path,
    built_at: u64,
    roots: usize,
) -> Option<Followed> {
    use std::io::Read as _;
    if let Ok(bytes) = std::fs::read(delta_path(cache))
        && let Some((saved, _)) = delta_log::read(&bytes, built_at, roots, None)
    {
        return saved.rules.map(|(followed, _)| followed);
    }
    let mut front = Vec::new();
    std::fs::File::open(checkpoint_path(cache))
        .ok()?
        .take(1 << 20)
        .read_to_end(&mut front)
        .ok()?;
    let mut r = front.as_slice();
    let (magic, rest) = r.split_at_checked(8)?;
    r = rest;
    if magic != CHECKPOINT_MAGIC || take_u64(&mut r)? != built_at {
        return None;
    }
    take_rules(&mut r).map(|(followed, _)| followed)
}

impl Shared {
    /// Saves a checkpoint: the latest journal position per root plus changes recorded since the
    /// build. After a reboot the journal has usually overwritten the build-time position; with this
    /// we resume from the latest one instead of rebuilding. Roots without the journal are watched,
    /// and what the watcher saw can't be seen again after a restart: saved here too, it is found
    /// after one (until then a fresh saved index was loaded without it). Skipped while a rebuild
    /// runs. While changes are waiting to be stat'ed it saves the positions up to which they are
    /// in the delta (`Shared::applied`): waiting for an empty queue instead, which a busy
    /// system drive hardly ever has, left the checkpoint where it was, and every start replayed
    /// from the same old position (#1389). `now`: whenever anything changed since the last one,
    /// not when [`CHECKPOINTS`] says (quitting). The index brought in line with other rules
    /// since the last one is always due: a restart must know.
    pub(super) fn save_checkpoint(&self, now: bool) {
        let Some(cache) = &self.opts.cache else {
            return;
        };
        // One at a time: the periodic one and the one at quit write the same files.
        let _saving = self.saving.lock();
        let watched = !self.opts.passive && self.has_unjournaled();
        // Take positions before checking the queue: anything arriving later has a newer position
        // and is replayed on restart, never lost.
        let latest = self.latest.lock().clone();
        let realigned = self.rules_unsaved.load(Ordering::Acquire);
        if !watched && !realigned && latest.iter().all(Option::is_none) {
            return;
        }
        if self.building.load(Ordering::Acquire) {
            return;
        }
        let quiet = self.pending.lock().is_empty() && !self.draining.load(Ordering::Acquire);
        // Changes still waiting (or being stat'ed) may be before `latest`: save the positions
        // whose changes are all in the delta instead; the rest are replayed after a restart.
        // What the watcher saw of the roots without the journal is in the next checkpoint.
        let cursors = if quiet {
            latest
        } else {
            self.applied.lock().1.clone()
        };
        let moved = cursors != *self.checkpointed.lock();
        let last = *self.last_checkpoint.lock();
        let changes = self
            .unsaved
            .lock()
            .seq
            .saturating_sub(last.map_or(0, |(_, seq)| seq));
        let due = realigned
            || if now {
                changes > 0 || moved
            } else {
                CHECKPOINTS.due(changes, moved, last.map(|(at, _)| at.elapsed()))
            };
        if !due {
            return;
        }
        // The index the delta (and so the log) belongs to.
        let Some(index) = self.delta.read().as_ref().map(|d| Arc::clone(d.main())) else {
            return;
        };
        let Some(followed) = self.followed.lock().clone() else {
            return;
        };
        // Cleared before taking what is saved: an alignment meanwhile sets it again.
        self.rules_unsaved.store(false, Ordering::Release);
        let built = crate::index::unix_secs(index.built_at());
        let roots = self.opts.roots.len();
        // One per root, `None` for one without the journal (and for every one before it follows).
        // Only for the log: `checkpointed` keeps `cursors` as they came, to compare with `latest`
        // (empty without the journal), or every tick would count as moved and none as current.
        let logged: Vec<Option<Cursor>> = (0..roots)
            .map(|i| cursors.get(i).copied().flatten())
            .collect();
        let path = delta_path(cache);
        let mut file = self.delta_file.lock();
        // What changed since the last save, appended; or everything, written anew: for another
        // index, after the delta changed in a way the log's records can't say, or once the log
        // has grown to twice what it holds.
        let appended = if file.built_at == Some(built) && !file.stale && path.exists() {
            let late = realigned.then(|| index.late_rules());
            self.delta_appended(&file, &index, late.map(|l| (&followed, l)), &logged, roots)
        } else {
            None
        };
        let written = if let Some((out, seq, skipped_seq)) = appended {
            append_to(&path, &out).map(|()| {
                file.len += out.len() as u64;
                (out.len(), seq, skipped_seq)
            })
        } else {
            // Another index installed meanwhile: its log is written at the next save.
            let Some((out, seq, skipped_seq)) =
                self.delta_anew(&index, built, &followed, &logged, roots)
            else {
                self.rules_unsaved.store(realigned, Ordering::Release);
                return;
            };
            let tmp = path.with_extension("delta.tmp");
            let result = std::fs::write(&tmp, &out).and_then(|()| std::fs::rename(&tmp, &path));
            result.map(|()| {
                file.built_at = Some(built);
                file.len = out.len() as u64;
                file.stale = false;
                // The log replaces the checkpoint of earlier versions.
                let _ = std::fs::remove_file(checkpoint_path(cache));
                (out.len(), seq, skipped_seq)
            })
        };
        match written {
            Ok((bytes, seq, skipped_seq)) => {
                file.seq = seq;
                file.skipped_seq = skipped_seq;
                drop(file);
                *self.checkpointed.lock() = cursors;
                *self.last_checkpoint.lock() = Some((Instant::now(), seq));
                self.checkpoint_writes.fetch_add(1, Ordering::Relaxed);
                self.checkpoint_bytes
                    .fetch_add(bytes as u64, Ordering::Relaxed);
            }
            Err(err) => {
                // Written anew next time: what was appended may be cut short.
                file.stale = true;
                drop(file);
                self.rules_unsaved.store(realigned, Ordering::Release);
                log::warn!("failed to save index changes {}: {err}", path.display());
            }
        }
    }

    /// The records to append to the log `file` of `index`'s delta for what changed since it was
    /// written (the rules too, when given), which are taken from [`Shared::unsaved`]: `None`
    /// when the log would then be over twice what it holds, or the delta changed in a way its
    /// records can't say, or is another index's by now: it is better written anew. With the
    /// changes' and the skipped folders' sequence numbers.
    fn delta_appended(
        &self,
        file: &delta_log::DeltaFile,
        index: &Arc<Index>,
        rules: Option<(&Followed, LateRules)>,
        cursors: &[Option<Cursor>],
        roots: usize,
    ) -> Option<(Vec<u8>, u64, u64)> {
        let mut out = Vec::new();
        if let Some((followed, late)) = rules {
            delta_log::rules(&mut out, followed, &late);
        }
        let (skipped_seq, held) = {
            let skipped = self.skipped.lock();
            for (key, _) in skipped
                .changed
                .iter()
                .filter(|(_, s)| **s > file.skipped_seq)
            {
                delta_log::skipped(&mut out, key);
            }
            (skipped.seq, skipped.changed.len())
        };
        let full = {
            let guard = self.delta.read();
            let full = guard
                .as_ref()
                .filter(|d| Arc::ptr_eq(d.main(), index))
                .map(|delta| delta_log::full_size(delta, held, roots) as u64);
            drop(guard);
            full?
        };
        // The records fit the log as long as the delta wasn't made again since it was written:
        // that sets `anew`, in the delta's lock, before any record for the new one.
        let mut unsaved = self.unsaved.lock();
        let grown = file.len + (out.len() + unsaved.records.len()) as u64;
        if unsaved.anew || grown > 2 * full {
            return None;
        }
        out.append(&mut unsaved.records);
        // The positions last, after the changes they are past: a log cut short (power lost before
        // the cache reached the disk, or read while it is being appended to) then keeps the
        // earlier positions, and the journal brings the changes again; positions ahead of changes
        // that didn't make it would lose them until the next build.
        delta_log::cursors(&mut out, cursors);
        Some((out, unsaved.seq, skipped_seq))
    }

    /// The whole log for `index`, built at `built`: its rules, positions and its delta as it is
    /// ([`delta_log::dump`]), which takes the place of the records not written yet; with the
    /// changes' and the skipped folders' sequence numbers. `None` if the delta is another
    /// index's by now.
    fn delta_anew(
        &self,
        index: &Arc<Index>,
        built: u64,
        followed: &Followed,
        cursors: &[Option<Cursor>],
        roots: usize,
    ) -> Option<(Vec<u8>, u64, u64)> {
        let mut out = delta_log::header(built, roots);
        delta_log::rules(&mut out, followed, &index.late_rules());
        let skipped_seq = {
            let skipped = self.skipped.lock();
            for key in skipped.changed.keys() {
                delta_log::skipped(&mut out, key);
            }
            skipped.seq
        };
        // Held while it is written out: no change comes between the delta and its records.
        let guard = self.delta.read();
        let delta = guard.as_ref().filter(|d| Arc::ptr_eq(d.main(), index))?;
        let seq = {
            let mut unsaved = self.unsaved.lock();
            unsaved.records = Vec::new();
            unsaved.anew = false;
            unsaved.seq
        };
        delta_log::dump(&mut out, delta);
        drop(guard);
        // The positions last, as in `delta_appended`.
        delta_log::cursors(&mut out, cursors);
        Some((out, seq, skipped_seq))
    }

    /// Loads the checkpoint (after the saved index): if it belongs to the same index, puts its
    /// changes back in the delta (taking what they remove out of the index), the rules the
    /// index follows by now, and records the latest positions for `choose_sources`. One written
    /// before 0.14.1 has no rules: the index then follows the ones it was built with.
    pub(super) fn load_checkpoint(&self) {
        let Some(cache) = &self.opts.cache else {
            return;
        };
        let Some(index) = self.delta.read().as_ref().map(|d| Arc::clone(d.main())) else {
            return;
        };
        let built = crate::index::unix_secs(index.built_at());
        let roots = self.opts.roots.len();
        if let Ok(bytes) = std::fs::read(delta_path(cache)) {
            // Read into a delta of its own, installed once read.
            let mut delta = Delta::new(Arc::clone(&index));
            if let Some((saved, good)) = delta_log::read(&bytes, built, roots, Some(&mut delta)) {
                let cursors = saved
                    .cursors
                    .filter(|c| c.len() == roots)
                    .unwrap_or_else(|| vec![None; roots]);
                log::info!(
                    "resuming index from its log of changes ({} changes, {} KB, journal \
                     positions for {} of {} roots)",
                    saved.changes,
                    bytes.len() >> 10,
                    cursors.iter().flatten().count(),
                    cursors.len()
                );
                // Written by an earlier 0.14.1 build (by path, or before moves): written anew in
                // this format.
                let older = saved.paths.is_some() || saved.older;
                self.step("start: putting the log's changes back");
                self.resume_with(
                    &index,
                    delta,
                    saved.rules,
                    cursors,
                    saved.paths,
                    saved.skipped,
                );
                self.step("start: noting where the log ends");
                let mut file = self.delta_file.lock();
                file.built_at = Some(built);
                file.len = good as u64;
                file.seq = self.unsaved.lock().seq;
                file.skipped_seq = self.skipped.lock().seq;
                // A damaged end: appending after it would be lost too.
                file.stale = good < bytes.len() || older;
                if !file.stale {
                    // The delta is as the log says: appending goes on (installing the index
                    // asked for it to be written anew).
                    self.unsaved.lock().anew = false;
                }
                drop(file);
                return;
            }
        }
        // An earlier version's checkpoint: read once, then replaced by the log.
        let Ok(bytes) = std::fs::read(checkpoint_path(cache)) else {
            return;
        };
        match parse_checkpoint(&bytes, built, roots) {
            Some((rules, cursors, changes, skipped)) => {
                // How many roots have a position tells a report whether the journal was followed
                // when it was written (none: the roots were watched).
                log::info!(
                    "resuming index from checkpoint ({} changes, journal positions for {} of {} \
                     roots)",
                    changes.len(),
                    cursors.iter().flatten().count(),
                    cursors.len()
                );
                let delta = Delta::new(Arc::clone(&index));
                self.resume_with(&index, delta, rules, cursors, Some(changes), skipped);
                // The first save writes the log anew.
                self.delta_file.lock().stale = true;
            }
            None => log::info!("global search: checkpoint doesn't match index, ignored"),
        }
    }

    /// Puts back what was saved with `index` (the log, or an earlier version's checkpoint): the
    /// rules it follows by now, the changes (`delta`, read from the log, with the changes kept by
    /// path in an earlier format recorded into it), the skipped folders that changed, and the
    /// journal positions to resume from.
    fn resume_with(
        &self,
        index: &Arc<Index>,
        mut delta: Delta,
        rules: Option<(Followed, LateRules)>,
        cursors: Vec<Option<Cursor>>,
        paths: Option<PathChanges>,
        skipped: Vec<String>,
    ) {
        if let Some((followed, late)) = rules {
            index.restore_late_rules(&late);
            *self.followed.lock() = Some(followed);
        }
        // After the rules: what is inside a folder they leave out now isn't recorded.
        if let Some(paths) = paths {
            let put = delta.record_all(paths);
            log::debug!("global search: {put} changes kept by path recorded again");
        }
        {
            let mut current = self.delta_mut();
            // Still this index's (nothing else installed one meanwhile).
            if current
                .as_ref()
                .is_some_and(|d| Arc::ptr_eq(d.main(), index))
            {
                *current = Some(Arc::new(delta));
            }
        }
        let mut changes = self.skipped.lock();
        for key in skipped {
            changes.seq += 1;
            let seq = changes.seq;
            changes.changed.insert(key, seq);
        }
        drop(changes);
        self.checkpointed.lock().clone_from(&cursors);
        *self.resumed_from.lock() = cursors;
    }
}

/// A checkpoint of 0.14 and earlier: the rules (format 3 only), the journal positions, the
/// changes by path and the skipped folders that changed; `None` if it isn't one of the index
/// built at `built` with `roots` roots.
fn parse_checkpoint(bytes: &[u8], built: u64, roots: usize) -> Option<Parsed> {
    let mut r = bytes;
    let (magic, rest) = r.split_at_checked(8)?;
    r = rest;
    let with_rules = match magic {
        m if m == CHECKPOINT_MAGIC => true,
        m if m == CHECKPOINT_MAGIC_V2 => false,
        _ => return None,
    };
    if take_u64(&mut r)? != built {
        return None;
    }
    let rules = if with_rules {
        Some(take_rules(&mut r)?)
    } else {
        None
    };
    let count = take_u32(&mut r)?;
    if count != roots {
        return None;
    }
    let mut cursors = Vec::with_capacity(count);
    for _ in 0..count {
        let (c, rest) = r.split_at_checked(17)?;
        r = rest;
        cursors.push((c[0] == 1).then(|| Cursor {
            journal: u64::from_le_bytes(c[1..9].try_into().unwrap_or_default()),
            usn: i64::from_le_bytes(c[9..17].try_into().unwrap_or_default()),
        }));
    }
    let changes = take_path_changes(&mut r)?;
    let mut skipped = Vec::new();
    for _ in 0..take_u32(&mut r)? {
        skipped.push(take_str(&mut r)?);
    }
    Some((rules, cursors, changes, skipped))
}

/// Appends `out` to the log at `path`. Not flushed to disk: a record cut short by a power loss
/// ends the log there, and the journal is replayed from the positions before it.
fn append_to(path: &Path, out: &[u8]) -> std::io::Result<()> {
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, out))
}

/// Journal checkpoint file name (`index.bin` -> `index.checkpoint`). Shared by both saved
/// files; it records which index it belongs to.
pub(super) fn checkpoint_path(cache: &Path) -> PathBuf {
    cache.with_extension("checkpoint")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rules an index follows and what changed in it for them read back as written.
    #[test]
    fn rules_read_back_as_written() {
        let followed = Followed {
            excluded: vec![PathBuf::from(r"D:\Media"), PathBuf::from("/data/vm")],
            skip_build_dirs: true,
            added_back: vec!["cache".to_owned(), "winsxs".to_owned()],
        };
        let mut usage = Usage {
            bytes: 120,
            on_disk: 8192,
            files: 2,
            folders: 1,
            ..Usage::default()
        };
        usage.categories[0] = 120;
        let late = LateRules {
            left_out: vec![(7, Some(usage)), (9, None)],
            back: vec![3],
        };
        let mut bytes = Vec::new();
        put_rules(&mut bytes, &followed, &late);
        bytes.push(42);
        let mut r = bytes.as_slice();
        assert_eq!(take_rules(&mut r), Some((followed, late)));
        assert_eq!(r, [42], "the rest starts after them");
        assert!(take_rules(&mut &bytes[..5]).is_none(), "cut short");
    }
}
