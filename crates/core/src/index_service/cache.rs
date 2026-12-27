// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The saved index files: loading the newer usable one, installing an index, and saving to the
//! file not mapped.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use super::checkpoint::{followed_in_checkpoint, put_rules, take_rules};

/// The rules an index follows as its file's extension keeps them ([`Shared::stamp_rules`]).
fn followed_of(mut bytes: &[u8]) -> Option<Followed> {
    take_rules(&mut bytes).map(|(followed, _)| followed)
}
use super::{Followed, Rebuild, Shared, spawn};
use crate::index::{Delta, Index, IndexHeader, Seen};

impl Shared {
    /// Loads the saved index: picks the newer of `cache` and its alternate (see [`alt_path`]),
    /// mapped directly rather than copied into memory. The other one is deleted. Only the headers
    /// are read to choose; only the file used is validated (the older one only if the newer turns
    /// out damaged), and it is read ahead in the background ([`crate::index::Readahead::run`]).
    pub(super) fn load_cache(&self) {
        let Some(path) = &self.opts.cache else {
            return;
        };
        let rules = self.rules();
        let fingerprint = rules.fingerprint();
        // Other roots: unusable. Other rules are brought in line without a rebuild
        // ([`super::align`]) when it is known which ones it follows: those it was built with
        // (the same exclusions), or the ones its checkpoint says. Build folders skipped then and
        // gone into now are listed again, or the index rebuilt when they hold too much
        // (`Shared::align_held`).
        let (candidates, mut missing) = usable_caches(path, |header| {
            let built = crate::index::unix_secs(header.built_at);
            header.roots == self.opts.roots
                && (header.excluded_hash == fingerprint
                    || header.rules.as_deref().and_then(followed_of).is_some()
                    || followed_in_checkpoint(path, built, self.opts.roots.len()).is_some())
        });
        let mut best: Option<(Index, PathBuf)> = None;
        for candidate in candidates {
            let init = &self.opts.thread_init;
            let opened = Index::open_with(&candidate, |ahead| {
                spawn("index-readahead", init, move || {
                    ahead.run();
                });
            });
            match opened {
                Ok(index) => {
                    best = Some((index, candidate));
                    break;
                }
                Err(err) => {
                    if missing == Rebuild::NoIndex {
                        missing = Rebuild::Unreadable;
                    }
                    log::info!(
                        "global search index unusable, rebuilding {}: {err}",
                        candidate.display()
                    );
                }
            }
        }
        let Some((index, from)) = best else {
            *self.no_index.lock() = missing;
            return;
        };
        log::info!("loaded index: {} items ({})", index.len(), from.display());
        for other in [path.clone(), alt_path(path)] {
            if other != from {
                let _ = std::fs::remove_file(&other);
            }
        }
        *self.cache_file.lock() = Some(from);
        *self.last_full_walk.lock() = std::fs::read_to_string(walked_path(path))
            .ok()
            .and_then(|s| s.trim().parse().ok());
        // The rules it follows, as its file says (format 9; its log may say it follows others by
        // now). A file of format 8 doesn't say: the exclusions, if they are the ones now, and
        // none of the default ones, which an index saved before 0.14.1 doesn't know. Not known
        // when its exclusions are others: then only its log can say, or it is rebuilt.
        let saved = index
            .extension(crate::index::extension_tags::RULES)
            .and_then(followed_of);
        *self.followed.lock() = saved.or_else(|| {
            (index.excluded_hash() == fingerprint).then(|| {
                Followed::without_defaults(
                    rules.excluded.clone(),
                    index.skipped_build_dirs(),
                    &self.opts,
                )
            })
        });
        self.install(index, Vec::new());
    }

    /// The rules the index follows as its file's extension keeps them (format 9's extension area,
    /// [`crate::index::extension_tags::RULES`]), so its file says which rules it follows
    /// whatever becomes of its log. `None` before they are known.
    pub(super) fn rules_extension(&self) -> Option<Vec<u8>> {
        let followed = self.followed.lock().clone()?;
        let mut bytes = Vec::new();
        put_rules(&mut bytes, &followed, &crate::index::LateRules::default());
        Some(bytes)
    }

    /// Installs a loaded, built, refreshed or merged index, with the table of each folder's
    /// children that lets a search visit just a subtree (built here, on the service's thread, so
    /// no search waits for it), and a delta of its own over it. Recorded into that again by
    /// path: `carried` (changes the new index took over without, below roots that were away),
    /// then the changes recorded while it was made ([`Shared::replay`]), whose ids in the old
    /// delta mean nothing in the new one. Its log is written anew.
    pub(super) fn install(&self, mut index: Index, carried: Vec<(PathBuf, Option<Seen>)>) {
        index.index_children();
        let index = Arc::new(index);
        let mut delta = Delta::new(Arc::clone(&index));
        let again = |delta: &mut Delta, changes: Vec<(PathBuf, Option<Seen>)>| {
            for (path, seen) in &changes {
                delta.record_filling(path, seen.as_ref());
            }
            changes.len()
        };
        // Nearly all of them before the delta's lock is taken (a long build leaves many):
        // searches go on in the old index meanwhile. What comes after them is still kept.
        let mut recorded = again(&mut delta, carried);
        let so_far = self.replay.lock().as_mut().map(std::mem::take);
        recorded += again(&mut delta, so_far.unwrap_or_default());
        let replaced = {
            // Held while the index is swapped: the thread recording changes waits, then records
            // into the new delta.
            let mut current = self.delta_mut();
            let rest = self.replay.lock().take().unwrap_or_default();
            recorded += again(&mut delta, rest);
            let old_index = self.index.write().replace(Arc::clone(&index));
            // The log's records were the old delta's: it is written anew for this one.
            self.unsaved.lock().start_over();
            (current.replace(Arc::new(delta)), old_index)
        };
        // Let go outside the locks: nothing waits while the old index is unmapped.
        drop(replaced);
        if recorded > 0 {
            log::debug!("global search: {recorded} changes recorded again into the new index");
        }
        (self.on_change)();
    }

    /// Writes `index` to the cache file not currently mapped and maps it instead (the in-memory
    /// copy can then go). Returns the index to use and the file it replaces.
    pub(super) fn save_and_map(&self, index: Index) -> (Index, Option<PathBuf>) {
        let mut index = index;
        if let Some(bytes) = self.rules_extension() {
            index.set_extension(crate::index::extension_tags::RULES, bytes);
        }
        if let Some(saved) = self.write_and_map(|w| index.write_to(w), index.len()) {
            return saved;
        }
        if index.heap_bytes() > 0 {
            // Not saved (or not read back): it stays in memory, so give back the room set aside.
            index.shrink_to_fit();
        }
        (index, None)
    }

    /// Writes a saved index with `write` (of `items` items) to the cache file not currently
    /// mapped, and maps it: the index to use and the file it replaces. `None` when there is no
    /// cache file, or it couldn't be written or read back. What every new saved index goes
    /// through: a build's ([`Self::save_and_map`]) and a merge's, written as it is worked out.
    pub(super) fn write_and_map(
        &self,
        write: impl FnOnce(&mut io::BufWriter<std::fs::File>) -> io::Result<()>,
        items: usize,
    ) -> Option<(Index, Option<PathBuf>)> {
        let path = self.opts.cache.as_ref()?;
        // The currently mapped file can't be overwritten: write the other one and map that
        // instead (the in-memory copy can then be released).
        let current = self.cache_file.lock().clone();
        let target = if current.as_deref() == Some(path.as_path()) {
            alt_path(path)
        } else {
            path.clone()
        };
        if let Err(err) = save_with(&target, write) {
            log::warn!("failed to save index file {}: {err}", target.display());
            return None;
        }
        match Index::open(&target) {
            Ok(mapped) if mapped.len() == items => {
                let bytes = std::fs::metadata(&target).map_or(0, |m| m.len());
                self.index_bytes_written
                    .fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
                let replaced = self.cache_file.lock().replace(target);
                Some((mapped, replaced))
            }
            Ok(_) => {
                log::warn!("index file read back differently: {}", target.display());
                None
            }
            Err(err) => {
                log::warn!("cannot reread index file {}: {err}", target.display());
                None
            }
        }
    }
}

/// Every file an index service keeps beside its saved index `cache`: the index, its alternate,
/// its log of changes, the older checkpoint, the roots left out and when it was last walked.
pub(super) fn saved_files(cache: &Path) -> [PathBuf; 6] {
    [
        cache.to_path_buf(),
        alt_path(cache),
        super::delta_log::delta_path(cache),
        super::checkpoint::checkpoint_path(cache),
        super::left_out::left_out_path(cache),
        walked_path(cache),
    ]
}

/// When the saved index was last walked in full (not refreshed), in Unix seconds as text.
pub(super) fn walked_path(cache: &Path) -> PathBuf {
    cache.with_extension("walked")
}

/// Alternate save name (`index.bin` -> `index.alt.bin`). The mapped file can't be
/// overwritten, so saves alternate between the two names.
pub(super) fn alt_path(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .map_or_default(|s| s.to_string_lossy().into_owned());
    let name = match path.extension() {
        Some(ext) => format!("{stem}.alt.{}", ext.to_string_lossy()),
        None => format!("{stem}.alt"),
    };
    path.with_file_name(name)
}

/// The saved files (`cache` and its alternate) whose header `fits` the current settings, newest
/// first (on a tie `cache` first), and why there's no usable one if none fits. Reads only each
/// file's header ([`Index::read_header`]), however big the files are.
pub(super) fn usable_caches(
    cache: &Path,
    fits: impl Fn(&IndexHeader) -> bool,
) -> (Vec<PathBuf>, Rebuild) {
    let mut usable: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut missing = Rebuild::NoIndex;
    for candidate in [cache.to_path_buf(), alt_path(cache)] {
        match Index::read_header(&candidate) {
            Ok(header) if fits(&header) => usable.push((header.built_at, candidate)),
            Ok(_) => missing = Rebuild::SettingsChanged,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                if missing == Rebuild::NoIndex {
                    missing = Rebuild::Unreadable;
                }
                log::info!(
                    "global search index unusable, rebuilding {}: {err}",
                    candidate.display()
                );
            }
        }
    }
    // Stable: equal times keep `cache` first.
    usable.sort_by_key(|(built_at, _)| std::cmp::Reverse(*built_at));
    (usable.into_iter().map(|(_, path)| path).collect(), missing)
}

/// Not flushed to disk like settings (`fs::replace_file`): the index is large and rebuilt when a
/// power loss leaves it unreadable (its magic check fails on load).
#[cfg(test)]
pub(super) fn save(path: &Path, index: &Index) -> io::Result<()> {
    save_with(path, |w| index.write_to(w))
}

/// Writes a saved index with `write` to a temporary file beside `path`, then puts it in its
/// place; the temporary file goes when `write` fails (a merge stopped halfway).
pub(super) fn save_with(
    path: &Path,
    write: impl FnOnce(&mut io::BufWriter<std::fs::File>) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    if let Err(err) = write_file(&tmp, write) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    std::fs::rename(&tmp, path)
}

/// Creates `path` and writes it with `write`, through a buffer.
fn write_file(
    path: &Path,
    write: impl FnOnce(&mut io::BufWriter<std::fs::File>) -> io::Result<()>,
) -> io::Result<()> {
    let mut w = io::BufWriter::new(std::fs::File::create(path)?);
    write(&mut w)?;
    io::Write::flush(&mut w)
}
