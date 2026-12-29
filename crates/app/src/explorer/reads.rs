// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What the Details columns that show a value read from each file share (Dimensions, Length,
//! Bitrate): the files on screen are read on a background thread, what was read is kept, and a
//! sort by one of the columns waits for every file of the folder to be read before it reorders the
//! list, once.
//!
//! The columns share one store and one reader because a video has a size, a length and a bitrate
//! in the same details: a file is read once however many of the columns are showing it. A
//! picture's size comes from its header (the photo wall's reader and cache,
//! [`arke_core::photo_meta`]); a video's size, length and bitrate, and an audio file's length and
//! bitrate, from the system's media details the preview shows too (`explorer/preview/load.rs`).
//! Nothing is decoded.
//!
//! Only the rows on screen (and a few below them) are asked for, as thumbnails are, and only for
//! the columns shown; Details without them never reads a file. Files that can't be read, or have
//! no such value, show an empty cell. While the list is sorted by one of the columns the whole
//! folder is read (the rows on screen first), and the list is reordered when the last file is
//! known, so rows don't jump under the pointer as values come in. Until then the folder is in
//! name order. Online-only cloud files, servers and phones are never read.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use arke_core::filetype::{FileKind, can_read_media_length, can_read_photo_header, file_kind};
use arke_core::{Entry, Fs, Gen};
use gpui::Context;

use super::{AppEvent, Explorer, ViewMode, spawn_thread};
use crate::prefs::{Col, FileValue};
use crate::shell::Shell;

/// Rows below the ones on screen that are read too, so a slow scroll finds them filled in.
const READ_AHEAD_ROWS: usize = 12;
/// Rows read before the list has been measured (no height yet).
const FIRST_SCREEN_ROWS: usize = 60;
/// Files read between two answers to the window.
const BATCH: usize = 32;

/// What is read from one file; the default is "nothing" (an empty cell, last in a Length or
/// Bitrate sort).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Seen {
    /// Width and height of a picture or video (0 when it has none).
    pub(super) size: (u32, u32),
    /// Length of a video or audio file in milliseconds (0 when it has none).
    pub(super) millis: u64,
    /// Bits per second of a video or audio file (0 when it has none).
    pub(super) bitrate: u32,
}

/// One file read: the item's name, the file as listed, and what was read.
pub(super) type Found = (Arc<str>, Option<SystemTime>, u64, Seen);

/// What the columns want read: the files to read are those one of them has something to show for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Wants {
    size: bool,
    media: bool,
}

impl Wants {
    /// What the columns `wanted` picks show.
    fn of(wanted: impl Fn(Col) -> bool) -> Self {
        let mut wants = Self::default();
        for (col, value) in Col::READ {
            if wanted(col) {
                match value {
                    FileValue::Size => wants.size = true,
                    FileValue::Media => wants.media = true,
                }
            }
        }
        wants
    }

    const fn any(self) -> bool {
        self.size || self.media
    }

    /// Whether `entry` is a file one of the wanted columns has something to read from.
    fn reads(self, entry: &Entry) -> bool {
        // A song has no size, so Dimensions alone doesn't ask for it.
        (self.size && (can_read_photo_header(entry) || is_readable_video(entry)))
            || (self.media && can_read_media_length(entry))
    }
}

impl Seen {
    /// The size, the length and the bitrate, as the columns write them; without what it has none
    /// of.
    pub(super) fn texts(self) -> Vec<String> {
        let (width, height) = self.size;
        let size = (width > 0 && height > 0)
            .then(|| super::dimensions::dimensions_text(self.size).to_string());
        let length = (self.millis > 0).then(|| arke_core::media_info::format_duration(self.millis));
        let bitrate =
            (self.bitrate > 0).then(|| arke_core::media_info::format_bitrate(self.bitrate));
        size.into_iter().chain(length).chain(bitrate).collect()
    }
}

/// Whether `entry` is a file with a size in pixels, or a length and bitrate, to read.
pub(super) fn is_readable(entry: &Entry) -> bool {
    can_read_photo_header(entry) || can_read_media_length(entry)
}

fn is_readable_video(entry: &Entry) -> bool {
    can_read_media_length(entry) && file_kind(entry) == FileKind::Video
}

/// A value as read, with the file as it was listed then.
#[derive(Clone, Copy, Debug)]
struct Known {
    seen: Seen,
    modified: Option<SystemTime>,
    bytes: u64,
}

impl Known {
    /// Still the file `entry` lists.
    fn fits(&self, entry: &Entry) -> bool {
        self.modified == entry.modified && self.bytes == entry.size
    }
}

/// What the Dimensions, Length and Bitrate columns know of the current folder's files.
#[derive(Default)]
pub(super) struct Reads {
    dir: Option<PathBuf>,
    /// Tells this folder's reads from an earlier folder's.
    token: u64,
    /// Set to stop the reads running now.
    cancel: Arc<AtomicBool>,
    known: HashMap<Arc<str>, Known>,
    /// Asked for, not answered yet; whether a sort is waiting for it.
    pending: HashMap<Arc<str>, bool>,
    /// How many of `pending` a sort waits for.
    sort_pending: usize,
    /// Goes up whenever something was learned.
    revision: u64,
    /// The listing (generation, version) the whole folder was last looked through for a sort, and
    /// for which values: every file in it that has them is known or asked for, so it needn't be
    /// looked through again.
    scanned: Option<(Gen, u64)>,
    scanned_for: Wants,
    /// The listing whose every file a sort needs is known, which a sort by the columns waits for.
    settled: Option<(Gen, u64)>,
    /// Files asked for since the start (tests check that hidden columns ask for none).
    asked_for: usize,
}

impl Reads {
    /// Another folder: forget everything and stop reading.
    fn reset(&mut self, dir: PathBuf) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
        self.dir = Some(dir);
        self.token += 1;
        self.known.clear();
        self.pending.clear();
        self.sort_pending = 0;
        self.scanned = None;
        self.settled = None;
        self.revision += 1;
    }

    /// Nothing wants the values now (columns hidden, sort changed): stop reading what was asked
    /// for. What is known stays.
    fn stop(&mut self) {
        if !self.pending.is_empty() {
            self.cancel.store(true, Ordering::Relaxed);
            self.pending.clear();
            self.sort_pending = 0;
        }
        self.scanned = None;
        self.settled = None;
    }

    /// The flag the next reads watch: fresh once the last one was used to stop them.
    fn live_cancel(&mut self) -> Arc<AtomicBool> {
        if self.cancel.load(Ordering::Relaxed) {
            self.cancel = Arc::default();
        }
        Arc::clone(&self.cancel)
    }

    /// What was read of `entry`, if it is still the file that was read.
    pub(super) fn of(&self, entry: &Entry) -> Option<Seen> {
        self.known
            .get(&entry.name)
            .filter(|k| k.fits(entry))
            .map(|k| k.seen)
    }

    /// Every value known, by name, for a sort by the columns.
    pub(super) fn values(&self) -> impl Iterator<Item = (&Arc<str>, Seen)> {
        self.known.iter().map(|(name, k)| (name, k.seen))
    }

    /// The values' version a sort by the columns can use for the listing (`generation`,
    /// `version`): `None` while some file is still to be read.
    pub(super) fn sort_revision(&self, generation: Gen, version: u64) -> Option<u64> {
        (self.settled == Some((generation, version))).then_some(self.revision)
    }

    /// The list was put in order by the values: the same files, in a new version of the listing,
    /// are still all known.
    pub(super) fn ordered(&mut self, generation: Gen, version: u64) {
        if self.settled.is_some() {
            self.settled = Some((generation, version));
            self.scanned = Some((generation, version));
        }
    }

    /// Asks for `entry` in `batch` if `wants` have something to read from it and it is not known
    /// or asked for; `for_sort`: a sort waits for it. What a file gives is all of its values, so a
    /// known file is known for every column.
    fn ask(&mut self, batch: &mut Vec<Entry>, entry: &Entry, wants: Wants, for_sort: bool) {
        if !wants.reads(entry) {
            return;
        }
        if let Some(waited) = self.pending.get_mut(&entry.name) {
            // Asked for the rows on screen, now a sort needs it too.
            if for_sort && !*waited {
                *waited = true;
                self.sort_pending += 1;
            }
        } else if self.of(entry).is_none() {
            self.pending.insert(Arc::clone(&entry.name), for_sort);
            self.sort_pending += usize::from(for_sort);
            batch.push(entry.clone());
        }
    }

    /// Tests: files asked for since the folder was opened.
    #[cfg(test)]
    pub(super) const fn asked(&self) -> usize {
        self.asked_for
    }
}

impl Explorer {
    /// Before each render: while Dimensions, Length or Bitrate is shown (Details) or the list is
    /// sorted by one of them, read the files on screen, or the whole folder for the sort, on a background
    /// thread.
    pub(super) fn sync_reads(&mut self, cx: &mut Context<Self>) {
        let details = self.view_mode == ViewMode::Details;
        let shown = Wants::of(|col| details && self.col_shown(col));
        let sorted = Wants::of(|col| col.sort_column().is_some_and(|by| self.sort.uses(by)));
        if self.search.mode || !(shown.any() || sorted.any()) {
            self.reads.stop();
            return;
        }
        let Some(model) = &self.model else { return };
        let (dir, listing) = (model.path.clone(), (model.generation, model.version));
        let all = Arc::clone(&model.entries);
        if self.reads.dir.as_deref() != Some(dir.as_path()) {
            self.reads.reset(dir.clone());
        }
        // Network and remote folders are left alone, as their thumbnails are: it would read every
        // file from the server.
        if !self.media_ok(&dir, cx) {
            self.reads.stop();
            return;
        }
        let mut batch: Vec<Entry> = Vec::new();
        // The rows on screen first (and a little below them).
        if shown.any()
            && let Some(view) = self.view()
        {
            let rows = self.rows_on_screen(&self.scroll);
            let rows = if rows.is_empty() {
                0..FIRST_SCREEN_ROWS
            } else {
                rows.start..rows.end + READ_AHEAD_ROWS
            };
            let items: Vec<usize> = rows.filter_map(|row| self.item_at_row(row)).collect();
            for entry in items.into_iter().filter_map(|ix| view.get(ix)) {
                self.reads.ask(&mut batch, entry, shown, false);
            }
        }
        let mut now_settled = None;
        if sorted.any() {
            if self.reads.scanned != Some(listing) || self.reads.scanned_for != sorted {
                for entry in all.iter() {
                    self.reads.ask(&mut batch, entry, sorted, true);
                }
                // Looked through: every file the sort needs is known or asked for now.
                self.reads.scanned = Some(listing);
                self.reads.scanned_for = sorted;
            }
            if self.reads.sort_pending == 0 {
                now_settled = Some(listing);
            }
        }
        let was_settled = self.reads.settled;
        self.reads.settled = now_settled;
        if !batch.is_empty() {
            self.reads.asked_for += batch.len();
            let cancel = self.reads.live_cancel();
            let token = self.reads.token;
            let fs = Arc::clone(&self.services.fs);
            let shell = Arc::clone(&self.services.shell);
            let tx = self.events_tx.clone();
            spawn_thread("media-reads", move || {
                read_all(
                    &batch,
                    &dir,
                    fs.as_ref(),
                    shell.as_ref(),
                    &cancel,
                    |found| tx.send(AppEvent::MediaReads { token, found }).is_ok(),
                );
            });
        }
        if was_settled != now_settled && sorted.any() {
            // Every value is known (or the listing changed): order the list by them.
            self.ensure_sorted(cx);
        }
    }

    /// Values a reader found.
    pub(super) fn reads_arrived(&mut self, token: u64, found: Vec<Found>, cx: &mut Context<Self>) {
        let state = &mut self.reads;
        if state.token != token {
            return;
        }
        for (name, modified, bytes, seen) in found {
            if state.pending.remove(&name) == Some(true) {
                state.sort_pending = state.sort_pending.saturating_sub(1);
            }
            state.known.insert(
                name,
                Known {
                    seen,
                    modified,
                    bytes,
                },
            );
        }
        state.revision += 1;
        // The next frame fills the cells in, and settles a sort that was waiting for the last one.
        cx.notify();
    }
}

/// What the file at `path`, listed as `entry`, gives: a picture's size from its header, a video's or audio file's
/// details from the system. Background thread.
pub(super) fn read_one(fs: &dyn Fs, shell: &dyn Shell, path: &Path, entry: &Entry) -> Seen {
    if can_read_photo_header(entry) {
        let cache = crate::media::thumb_cache();
        let meta = arke_core::photo_meta::load(cache, fs, path, entry.modified, entry.size);
        return Seen {
            size: (meta.width, meta.height),
            millis: 0,
            bitrate: 0,
        };
    }
    super::preview::media_details_of(shell, path, entry).map_or_default(|details| Seen {
        // A song with a cover picture can come with that picture's size.
        size: details
            .resolution()
            .filter(|_| is_readable_video(entry))
            .unwrap_or_default(),
        millis: details.duration_ms.unwrap_or_default(),
        bitrate: details.bitrate.unwrap_or_default(),
    })
}

/// Reads `items` of `dir` in order, until done or `cancel`; `send` gets each batch and says
/// whether anyone still listens. Background thread.
fn read_all(
    items: &[Entry],
    dir: &Path,
    fs: &dyn Fs,
    shell: &dyn Shell,
    cancel: &AtomicBool,
    mut send: impl FnMut(Vec<Found>) -> bool,
) {
    for chunk in items.chunks(BATCH) {
        let mut found: Vec<Found> = Vec::with_capacity(chunk.len());
        for entry in chunk {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            found.push((
                Arc::clone(&entry.name),
                entry.modified,
                entry.size,
                read_one(fs, shell, &dir.join(&*entry.name), entry),
            ));
        }
        if !send(found) {
            return;
        }
    }
}
