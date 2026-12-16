//! The Details view's Dimensions column (#151): a picture's width and height ("4000 × 3000"),
//! as File Explorer's column shows them. Off by default.
//!
//! The sizes come from the picture headers, read on a background thread with the photo wall's
//! reader and cache ([`arke_core::photo_meta::load`]): a few small reads whatever the file's size,
//! nothing is decoded, and a picture read once (or seen by the wall) is not read again until it
//! changes. Only the rows on screen (and a few below them) are asked for, as thumbnails are, and
//! only while the column is shown; Details without it never reads a header. Non-pictures show an
//! empty cell, as do pictures that can't be read.
//!
//! Sorting by Dimensions needs every picture's size, so while the list is sorted by it the whole
//! folder is read (the rows on screen first), and the list is reordered once, when the last header
//! is known, so rows don't jump under the pointer as sizes come in. Until then the folder is in
//! name order. Pictures count by pixels (width times height); everything else counts as 0.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use arke_core::{Entry, Gen, SortColumn};
use gpui::{Context, SharedString};

use super::{AppEvent, Explorer, ViewMode, spawn_thread};
use crate::prefs::Col;

/// Rows below the ones on screen that are read too, so a slow scroll finds them filled in.
const READ_AHEAD_ROWS: usize = 12;
/// Rows read before the list has been measured (no height yet).
const FIRST_SCREEN_ROWS: usize = 60;
/// Headers read between two answers to the window.
const BATCH: usize = 32;

/// One header read: the item's name, the file as listed, its width and height (0 when unreadable).
pub(crate) type Found = (Arc<str>, Option<SystemTime>, u64, (u32, u32));

/// A picture's size as read, with the file as it was listed then.
#[derive(Clone, Copy, Debug)]
struct Known {
    size_px: (u32, u32),
    modified: Option<SystemTime>,
    bytes: u64,
}

impl Known {
    /// Still the file `entry` lists.
    fn fits(&self, entry: &Entry) -> bool {
        self.modified == entry.modified && self.bytes == entry.size
    }
}

/// What the Dimensions column knows of the current folder's pictures.
#[derive(Default)]
pub(super) struct Dimensions {
    dir: Option<PathBuf>,
    /// Tells this folder's reads from an earlier folder's.
    token: u64,
    /// Set to stop the reads running now.
    cancel: Arc<AtomicBool>,
    known: HashMap<Arc<str>, Known>,
    /// Asked for, not answered yet.
    pending: HashSet<Arc<str>>,
    /// Goes up whenever something was learned.
    revision: u64,
    /// The listing (generation, version) the whole folder was last looked through for a sort: every
    /// picture in it is known or asked for, so it needn't be looked through again.
    scanned: Option<(Gen, u64)>,
    /// The listing whose every readable picture is known, which a sort by Dimensions waits for.
    settled: Option<(Gen, u64)>,
    /// Headers asked for since the start (tests check that a hidden column asks for none).
    reads: usize,
}

impl Dimensions {
    /// Another folder: forget everything and stop reading.
    fn reset(&mut self, dir: PathBuf) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
        self.dir = Some(dir);
        self.token += 1;
        self.known.clear();
        self.pending.clear();
        self.scanned = None;
        self.settled = None;
        self.revision += 1;
    }

    /// Nothing wants the sizes now (column hidden, sort changed): stop reading what was asked for.
    /// What is known stays.
    fn stop(&mut self) {
        if !self.pending.is_empty() {
            self.cancel.store(true, Ordering::Relaxed);
            self.pending.clear();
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

    fn of(&self, entry: &Entry) -> Option<(u32, u32)> {
        self.known
            .get(&entry.name)
            .filter(|k| k.fits(entry))
            .map(|k| k.size_px)
    }

    /// Whether `entry` is a picture whose header is worth asking for: readable, not known, not
    /// asked for already.
    fn missing(&self, entry: &Entry) -> bool {
        arke_core::filetype::can_read_photo_header(entry)
            && self.of(entry).is_none()
            && !self.pending.contains(&entry.name)
    }

    /// Pixel counts of the pictures known, by name, for a sort by Dimensions.
    pub(super) fn pixel_counts(&self) -> HashMap<Arc<str>, u64> {
        self.known
            .iter()
            .map(|(name, k)| {
                (
                    Arc::clone(name),
                    u64::from(k.size_px.0) * u64::from(k.size_px.1),
                )
            })
            .collect()
    }

    /// The pixel counts' version a sort by Dimensions can use for the listing (`generation`,
    /// `version`): `None` while some picture's header is still to come.
    pub(super) fn sort_revision(&self, generation: Gen, version: u64) -> Option<u64> {
        (self.settled == Some((generation, version))).then_some(self.revision)
    }

    /// The list was put in order by the pixel counts: the same pictures, in a new version of the
    /// listing, are still all known.
    pub(super) fn ordered(&mut self, generation: Gen, version: u64) {
        if self.settled.is_some() {
            self.settled = Some((generation, version));
            self.scanned = Some((generation, version));
        }
    }
}

/// "4000 × 3000".
fn dimensions_text((width, height): (u32, u32)) -> SharedString {
    format!("{width} \u{d7} {height}").into()
}

impl Explorer {
    /// The column's text for `entry`: its width and height once read; empty for anything else.
    pub(super) fn dimensions_text(&self, entry: &Entry) -> SharedString {
        self.dimensions
            .of(entry)
            .filter(|&(w, h)| w > 0 && h > 0)
            .map_or_else(|| SharedString::from(""), dimensions_text)
    }

    /// Before each render: while the column is shown (Details) or the list is sorted by it, read
    /// the headers of the pictures on screen, or of the whole folder for the sort, on a
    /// background thread.
    pub(super) fn sync_dimensions(&mut self, cx: &mut Context<Self>) {
        let sorting = self.sort.uses(SortColumn::Dimensions);
        let shown = self.col_shown(Col::Dimensions) && self.view_mode == ViewMode::Details;
        if self.search.mode || !(sorting || shown) {
            self.dimensions.stop();
            return;
        }
        let Some(model) = &self.model else { return };
        let (dir, listing) = (model.path.clone(), (model.generation, model.version));
        let all = Arc::clone(&model.entries);
        if self.dimensions.dir.as_deref() != Some(dir.as_path()) {
            self.dimensions.reset(dir.clone());
        }
        // Network and remote folders are left alone, as their thumbnails are: it would read every
        // picture's header from the server.
        if !self.media_ok(&dir, cx) {
            self.dimensions.stop();
            return;
        }
        let mut batch: Vec<(Arc<str>, Option<SystemTime>, u64)> = Vec::new();
        let mut ask = |dims: &mut Dimensions, entry: &Entry| {
            if dims.missing(entry) {
                dims.pending.insert(Arc::clone(&entry.name));
                batch.push((Arc::clone(&entry.name), entry.modified, entry.size));
            }
        };
        // The rows on screen first (and a little below them).
        if shown && let Some(view) = self.view() {
            let rows = self.rows_on_screen(&self.scroll);
            let rows = if rows.is_empty() {
                0..FIRST_SCREEN_ROWS
            } else {
                rows.start..rows.end + READ_AHEAD_ROWS
            };
            let items: Vec<usize> = rows.filter_map(|row| self.item_at_row(row)).collect();
            for entry in items.into_iter().filter_map(|ix| view.get(ix)) {
                ask(&mut self.dimensions, entry);
            }
        }
        let mut now_settled = None;
        if sorting {
            if self.dimensions.scanned != Some(listing) {
                for entry in all.iter() {
                    ask(&mut self.dimensions, entry);
                }
                // Looked through: every picture is known or asked for now.
                self.dimensions.scanned = Some(listing);
            }
            if self.dimensions.pending.is_empty() {
                now_settled = Some(listing);
            }
        }
        let was_settled = self.dimensions.settled;
        self.dimensions.settled = now_settled;
        if !batch.is_empty() {
            self.dimensions.reads += batch.len();
            let cancel = self.dimensions.live_cancel();
            let fs = Arc::clone(&self.services.fs);
            let tx = self.events_tx.clone();
            let token = self.dimensions.token;
            spawn_thread("dimension-headers", move || {
                read_all(&batch, &dir, fs.as_ref(), &cancel, |found| {
                    tx.send(AppEvent::Dimensions { token, found }).is_ok()
                });
            });
        }
        if was_settled != now_settled && sorting {
            // Every size is known (or the listing changed): order the list by them.
            self.ensure_sorted(cx);
        }
    }

    /// Headers a reader found.
    pub(super) fn dimensions_arrived(
        &mut self,
        token: u64,
        found: Vec<Found>,
        cx: &mut Context<Self>,
    ) {
        if self.dimensions.token != token {
            return;
        }
        for (name, modified, bytes, size_px) in found {
            self.dimensions.pending.remove(&name);
            self.dimensions.known.insert(
                name,
                Known {
                    size_px,
                    modified,
                    bytes,
                },
            );
        }
        self.dimensions.revision += 1;
        // The next frame fills the cells in, and settles a sort that was waiting for the last one.
        cx.notify();
    }

    /// Tests: headers asked for since the folder was opened.
    #[cfg(test)]
    pub(crate) fn dimension_reads_for_test(&self) -> usize {
        self.dimensions.reads
    }
}

/// Reads the headers of `items` (name, modified, size) of `dir` in order, until done or `cancel`;
/// `send` gets each batch and says whether anyone still listens. Background thread.
fn read_all(
    items: &[(Arc<str>, Option<SystemTime>, u64)],
    dir: &std::path::Path,
    fs: &dyn arke_core::Fs,
    cancel: &AtomicBool,
    mut send: impl FnMut(Vec<Found>) -> bool,
) {
    let cache = crate::media::thumb_cache();
    for chunk in items.chunks(BATCH) {
        let mut found: Vec<Found> = Vec::with_capacity(chunk.len());
        for (name, modified, size) in chunk {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let meta = arke_core::photo_meta::load(cache, fs, &dir.join(&**name), *modified, *size);
            found.push((
                Arc::clone(name),
                *modified,
                *size,
                (meta.width, meta.height),
            ));
        }
        if !send(found) {
            return;
        }
    }
}
