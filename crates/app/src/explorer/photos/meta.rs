// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The photo wall's knowledge of its pictures' shapes and days (#289), read from their headers on
//! a background thread ([`arke_core::photo_meta`], cached with the thumbnails' rules).
//!
//! The reader goes through the folder's pictures nearest to what is on screen first (it follows the
//! scroll), sends what it found in batches, and stops when the folder or the view changes. A
//! listing that changes only reads what is new.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use arke_core::Entry;
use arke_core::photo_meta::PhotoMeta;

use super::super::{AppEvent, spawn_thread};

/// A batch goes back at least this often while reading.
const BATCH_EVERY: Duration = Duration::from_millis(40);
/// Or once it has this many.
const BATCH_MAX: usize = 64;

/// A picture's header as read, with the file as it was listed then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Known {
    pub(crate) meta: PhotoMeta,
    modified: Option<SystemTime>,
    size: u64,
}

impl Known {
    /// Still the file `entry` lists.
    fn fits(&self, entry: &Entry) -> bool {
        self.modified == entry.modified && self.size == entry.size
    }
}

/// One header read: the item's name, the file as listed, what was found.
pub(crate) type Found = (Arc<str>, Option<SystemTime>, u64, PhotoMeta);

/// The reader running now.
struct Job {
    id: u64,
    cancel: Arc<AtomicBool>,
    /// The list item the screen starts at: the reader goes on from there.
    focus: Arc<AtomicUsize>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// What the wall knows of the current folder's pictures.
#[derive(Default)]
pub(crate) struct Headers {
    dir: Option<PathBuf>,
    by_name: HashMap<Arc<str>, Known>,
    /// Goes up whenever something was learned, so the wall is laid out again.
    pub(crate) revision: u64,
    /// The list last looked through for pictures to read.
    checked: Option<Arc<Vec<Entry>>>,
    job: Option<Job>,
    next_id: u64,
}

impl Headers {
    /// What is known of `entry`'s picture, if it is still the same file.
    pub(crate) fn get(&self, entry: &Entry) -> Option<PhotoMeta> {
        self.by_name
            .get(&entry.name)
            .filter(|k| k.fits(entry))
            .map(|k| k.meta)
    }

    /// Forgets everything: another folder.
    fn reset(&mut self, dir: Option<PathBuf>) {
        self.dir = dir;
        self.by_name.clear();
        self.checked = None;
        self.job = None;
        self.revision += 1;
    }

    /// The screen starts at list item `first` now: the reader goes on from there.
    pub(crate) fn focus(&self, first: usize) {
        if let Some(job) = &self.job {
            job.focus.store(first, Ordering::Relaxed);
        }
    }

    /// Stops reading (the view or the folder changed); what is known stays.
    pub(crate) fn stop(&mut self) {
        self.job = None;
        self.checked = None;
    }

    /// The wall shows `list` of `dir`, from item `first` on screen: reads the headers it doesn't
    /// know yet, nearest first. `allowed`: pictures in this folder may be read at all (the
    /// thumbnails' rule: local disks, network ones only when asked).
    pub(crate) fn want(
        &mut self,
        dir: &std::path::Path,
        list: &Arc<Vec<Entry>>,
        first: usize,
        allowed: bool,
        (fs, tx): (&Arc<dyn arke_core::Fs>, &flume::Sender<AppEvent>),
    ) {
        if self.dir.as_deref() != Some(dir) {
            self.reset(Some(dir.to_path_buf()));
        }
        if let Some(job) = &self.job {
            job.focus.store(first, Ordering::Relaxed);
        }
        if !allowed
            || self
                .checked
                .as_ref()
                .is_some_and(|checked| Arc::ptr_eq(checked, list))
        {
            return;
        }
        self.checked = Some(Arc::clone(list));
        let missing: Vec<(usize, Arc<str>, Option<SystemTime>, u64)> = list
            .iter()
            .enumerate()
            .filter(|(_, e)| arke_core::filetype::can_read_photo_header(e) && self.get(e).is_none())
            .map(|(ix, e)| (ix, Arc::clone(&e.name), e.modified, e.size))
            .collect();
        if missing.is_empty() {
            self.job = None;
            return;
        }
        self.next_id += 1;
        let job = Job {
            id: self.next_id,
            cancel: Arc::default(),
            focus: Arc::new(AtomicUsize::new(first)),
        };
        let (id, cancel, focus) = (job.id, Arc::clone(&job.cancel), Arc::clone(&job.focus));
        // Replacing the old one stops it.
        self.job = Some(job);
        let fs = Arc::clone(fs);
        let tx = tx.clone();
        let dir = dir.to_path_buf();
        spawn_thread("photo-headers", move || {
            read_all(&missing, &dir, fs.as_ref(), (&cancel, &focus), |batch| {
                tx.send(AppEvent::PhotoHeaders { job: id, batch }).is_ok()
            });
        });
    }

    /// A batch the reader `job` sent; whether it was this folder's and anything was learned.
    pub(crate) fn take(&mut self, job: u64, batch: Vec<Found>) -> bool {
        if self.job.as_ref().is_none_or(|j| j.id != job) {
            return false;
        }
        for (name, modified, size, meta) in batch {
            self.by_name.insert(
                name,
                Known {
                    meta,
                    modified,
                    size,
                },
            );
        }
        self.revision += 1;
        true
    }

    /// Tests: what the reader learned so far.
    #[cfg(test)]
    pub(crate) fn known_count(&self) -> usize {
        self.by_name.len()
    }
}

/// Reads the headers of `items` (list index, name, modified, size) of `dir`, nearest to `focus`
/// first, until done or `cancel`; `send` gets each batch and says whether anyone still listens.
/// Background thread.
fn read_all(
    items: &[(usize, Arc<str>, Option<SystemTime>, u64)],
    dir: &std::path::Path,
    fs: &dyn arke_core::Fs,
    (cancel, focus): (&AtomicBool, &AtomicUsize),
    mut send: impl FnMut(Vec<Found>) -> bool,
) {
    let cache = crate::media::thumb_cache();
    let mut done = vec![false; items.len()];
    let mut left = items.len();
    let mut cursor = 0;
    let mut seen_focus = usize::MAX;
    let mut batch: Vec<Found> = Vec::new();
    let mut last_batch = Instant::now();
    while left > 0 {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let at = focus.load(Ordering::Relaxed);
        if at != seen_focus {
            seen_focus = at;
            cursor = items.partition_point(|(ix, ..)| *ix < at);
        }
        // The next one not read yet from the cursor on, round to the start.
        let mut k = cursor % items.len();
        while done[k] {
            k = (k + 1) % items.len();
        }
        done[k] = true;
        left -= 1;
        cursor = k + 1;
        let (_, name, modified, size) = &items[k];
        let meta = arke_core::photo_meta::load(cache, fs, &dir.join(&**name), *modified, *size);
        batch.push((Arc::clone(name), *modified, *size, meta));
        if batch.len() >= BATCH_MAX || last_batch.elapsed() >= BATCH_EVERY {
            if !send(std::mem::take(&mut batch)) {
                return;
            }
            last_batch = Instant::now();
        }
    }
    if !batch.is_empty() {
        send(batch);
    }
}
