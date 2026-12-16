//! On-disk `mmap` + delta-log cache for extracted `.png` and `.mp4` metadata text.
//!
//! Stores deduplicated metadata text lines per `(path_key, mtime_secs, file_size)` so repeated
//! `content:` searches scan pre-extracted UTF-8 bytes with SIMD prefiltering instead of reopening
//! tens or hundreds of thousands of media files.
//!
//! Layout:
//! - Immutable base (`media-meta.bin` / `media-meta.alt.bin`): sorted 48-byte records pointing
//!   into a contiguous UTF-8 blob, mapped read-only with `memmap2::Mmap` (0 MB idle heap).
//!   Compaction alternates between the two filenames so a live Windows mapping is never overwritten.
//! - Append-only delta log (`media-meta.log`): CRC32-protected records flushed in batches while
//!   scanning (and on worker drop if cancelled mid-scan), merged into the overlay map.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read as _, Write as _};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crc32fast::Hasher;
use parking_lot::{Mutex, RwLock};

use crate::content::{ContentMatcher, DOCUMENT_TIME};
use crate::entry::Entry;
use crate::fs::Fs;
use crate::media_meta_text::{MAX_EXTRACTED_TEXT, MediaMetaKind, extract_text};

const BASE_MAGIC: &[u8; 8] = b"ARKEMMB1";
const BASE_FOOTER: &[u8; 8] = b"ARKEMME1";
const BASE_HEADER_LEN: usize = 32;
const BASE_RECORD_LEN: usize = 48;
const BASE_FOOTER_LEN: usize = 8;

const LOG_MAGIC: &[u8; 8] = b"ARKEMML1";
const LOG_HEADER_LEN: usize = 16;
const LOG_RECORD_HEADER_LEN: usize = 40;

const FLUSH_BATCH: usize = 256;
const FLUSH_BATCH_BYTES: usize = 1024 * 1024;

const COMPACT_ENTRIES: usize = 4_096;
const COMPACT_BYTES: u64 = 16 * 1024 * 1024;
const MID_SCAN_COMPACT_BYTES: u64 = 128 * 1024 * 1024;
const READAHEAD_MIN_BYTES: usize = 1024 * 1024;

/// 128-bit normalized path digest used as the persistent cache key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct PathKey {
    lo: u64,
    hi: u64,
}

fn path_key(path: &Path) -> PathKey {
    let norm = crate::path::key(path);
    let bytes = norm.as_bytes();
    let lo = crate::hash::fnv1a(bytes);
    let mut hi = 0x517c_c1b7_2722_0a95u64 ^ (bytes.len() as u64);
    for &b in bytes.iter().rev() {
        hi = (hi ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    PathKey { lo, hi }
}

fn entry_mtime_secs(entry: &Entry) -> i64 {
    entry
        .modified
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[derive(Clone)]
struct CachedValue {
    mtime_secs: i64,
    file_size: u64,
    text: Arc<str>,
}

struct BaseRecord {
    key: PathKey,
    mtime_secs: i64,
    file_size: u64,
    text_off: u64,
    text_len: u32,
}

struct MappedBase {
    map: Arc<memmap2::Mmap>,
    built_at_ms: u64,
    count: usize,
    blob_start: usize,
    blob_len: usize,
}

impl MappedBase {
    fn read_header(path: &Path) -> io::Result<u64> {
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        let mut buf = [0u8; BASE_HEADER_LEN];
        file.read_exact(&mut buf)?;
        let (built_at_ms, expected_len, _, _) = parse_base_header(&buf)?;
        if len != expected_len as u64 {
            return Err(bad_cache("base header length mismatch"));
        }
        Ok(built_at_ms)
    }

    fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        // SAFETY: Read-only mapping of an immutable cache file. Compaction always writes a
        // new alternate file via `.tmp` + rename before swapping and never overwrites a live mapping.
        let map = Arc::new(unsafe { memmap2::Mmap::map(&file)? });
        if map.len() < BASE_HEADER_LEN + BASE_FOOTER_LEN {
            return Err(bad_cache("base file too small"));
        }
        let header = map
            .get(..BASE_HEADER_LEN)
            .ok_or_else(|| bad_cache("missing base header"))?;
        let (built_at_ms, expected_len, count, blob_len) = parse_base_header(header)?;
        if map.len() != expected_len {
            return Err(bad_cache("base file truncated or corrupt"));
        }
        let blob_start = BASE_HEADER_LEN + count * BASE_RECORD_LEN;
        let blob_end = blob_start + blob_len;
        let footer = map
            .get(blob_end..expected_len)
            .ok_or_else(|| bad_cache("missing base footer"))?;
        if footer != BASE_FOOTER {
            return Err(bad_cache("invalid base footer"));
        }
        Ok(Self {
            map,
            built_at_ms,
            count,
            blob_start,
            blob_len,
        })
    }

    fn record_at(&self, index: usize) -> Option<BaseRecord> {
        let off = BASE_HEADER_LEN.checked_add(index.checked_mul(BASE_RECORD_LEN)?)?;
        let slice = self.map.get(off..off + BASE_RECORD_LEN)?;
        Some(BaseRecord {
            key: PathKey {
                lo: le_u64(slice, 0)?,
                hi: le_u64(slice, 8)?,
            },
            mtime_secs: le_i64(slice, 16)?,
            file_size: le_u64(slice, 24)?,
            text_off: le_u64(slice, 32)?,
            text_len: le_u32(slice, 40)?,
        })
    }

    fn text_range(&self, rec: &BaseRecord) -> Option<(usize, usize)> {
        let rel_start = usize::try_from(rec.text_off).ok()?;
        let len = usize::try_from(rec.text_len).ok()?;
        let rel_end = rel_start.checked_add(len)?;
        if rel_end > self.blob_len {
            return None;
        }
        let abs_start = self.blob_start.checked_add(rel_start)?;
        let abs_end = self.blob_start.checked_add(rel_end)?;
        Some((abs_start, abs_end))
    }

    fn get(&self, key: PathKey, mtime_secs: i64, file_size: u64) -> Option<&[u8]> {
        let mut lo = 0usize;
        let mut hi = self.count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let rec = self.record_at(mid)?;
            match rec.key.cmp(&key) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    if rec.mtime_secs != mtime_secs || rec.file_size != file_size {
                        return None;
                    }
                    let (start, end) = self.text_range(&rec)?;
                    return self.map.get(start..end);
                }
            }
        }
        None
    }

    fn iter_records(&self) -> impl Iterator<Item = (BaseRecord, usize, usize)> + '_ {
        (0..self.count).filter_map(|i| {
            let rec = self.record_at(i)?;
            let (start, end) = self.text_range(&rec)?;
            Some((rec, start, end))
        })
    }
}

fn parse_base_header(header: &[u8]) -> io::Result<(u64, usize, usize, usize)> {
    if header.len() < BASE_HEADER_LEN || &header[..8] != BASE_MAGIC {
        return Err(bad_cache("invalid base magic"));
    }
    let built_at_ms = le_u64(header, 8).ok_or_else(|| bad_cache("bad built_at_ms"))?;
    let count_u64 = le_u64(header, 16).ok_or_else(|| bad_cache("bad count"))?;
    let blob_len_u64 = le_u64(header, 24).ok_or_else(|| bad_cache("bad blob_len"))?;
    let count = usize::try_from(count_u64).map_err(|_| bad_cache("count overflow"))?;
    let blob_len = usize::try_from(blob_len_u64).map_err(|_| bad_cache("blob_len overflow"))?;
    let records_len = count
        .checked_mul(BASE_RECORD_LEN)
        .ok_or_else(|| bad_cache("records size overflow"))?;
    let total = BASE_HEADER_LEN
        .checked_add(records_len)
        .and_then(|v| v.checked_add(blob_len))
        .and_then(|v| v.checked_add(BASE_FOOTER_LEN))
        .ok_or_else(|| bad_cache("base size overflow"))?;
    Ok((built_at_ms, total, count, blob_len))
}

#[derive(Default)]
struct BaseSlot {
    base: Option<Arc<MappedBase>>,
    path: Option<PathBuf>,
}

/// Runtime counters for cache effectiveness diagnostics and testing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheStats {
    /// Number of entries currently stored in the mapped base file.
    pub base_entries: usize,
    /// Number of entries currently buffered in the in-memory/log overlay.
    pub overlay_entries: usize,
    /// Total cache hits served without opening the media file.
    pub hits: u64,
    /// Total cache misses requiring media file extraction.
    pub misses: u64,
}

/// Thread-safe persistent metadata cache for `.png` and `.mp4` files.
pub struct MediaMetaCache {
    cache_path: PathBuf,
    loaded: OnceLock<()>,
    io_lock: Mutex<()>,
    base: RwLock<BaseSlot>,
    overlay: RwLock<HashMap<PathKey, CachedValue>>,
    overlay_non_empty: AtomicBool,
    overlay_bytes: AtomicU64,
    log_bytes: AtomicU64,
    compacting: AtomicBool,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl MediaMetaCache {
    /// Creates a lazy cache handle backed by `cache_path` (e.g. `media-meta.bin`).
    /// Does not perform any file system I/O until the first search or compaction.
    pub fn new(cache_path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            cache_path,
            loaded: OnceLock::new(),
            io_lock: Mutex::new(()),
            base: RwLock::new(BaseSlot::default()),
            overlay: RwLock::new(HashMap::new()),
            overlay_non_empty: AtomicBool::new(false),
            overlay_bytes: AtomicU64::new(0),
            log_bytes: AtomicU64::new(0),
            compacting: AtomicBool::new(false),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        })
    }

    /// Creates a per-thread worker handle, loading the on-disk cache once if needed.
    pub fn worker(self: &Arc<Self>) -> CacheWorker {
        self.ensure_loaded();
        let base = self.base.read().base.as_ref().map(Arc::clone);
        CacheWorker {
            cache: Arc::clone(self),
            base,
            pending: Vec::new(),
            pending_bytes: 0,
        }
    }

    /// Returns a snapshot of cache occupancy and hit/miss counts.
    pub fn stats(&self) -> CacheStats {
        self.ensure_loaded();
        let base_entries = self.base.read().base.as_ref().map_or(0, |b| b.count);
        let overlay_entries = self.overlay.read().len();
        CacheStats {
            base_entries,
            overlay_entries,
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
        }
    }

    fn ensure_loaded(&self) {
        self.loaded.get_or_init(|| self.load_inner());
    }

    fn load_inner(&self) {
        let primary = self.cache_path.clone();
        let alt = alt_path(&self.cache_path);
        let log = log_path(&self.cache_path);

        let mut candidates: Vec<(u64, PathBuf)> = Vec::new();
        for path in [&primary, &alt] {
            if let Ok(built_at) = MappedBase::read_header(path) {
                candidates.push((built_at, path.clone()));
            }
        }
        candidates.sort_by_key(|(ts, _)| std::cmp::Reverse(*ts));

        let mut opened: Option<(Arc<MappedBase>, PathBuf)> = None;
        for (_, path) in candidates {
            match MappedBase::open(&path) {
                Ok(mapped) => {
                    let mapped = Arc::new(mapped);
                    if mapped.map.len() >= READAHEAD_MIN_BYTES {
                        let map_copy = Arc::clone(&mapped.map);
                        let _ = std::thread::Builder::new()
                            .name("media-meta-readahead".into())
                            .spawn(move || {
                                let _ = crate::index::read_ahead(&map_copy);
                            });
                    }
                    opened = Some((mapped, path));
                    break;
                }
                Err(err) => {
                    log::info!("media meta cache base unreadable ({}): {err}", path.display());
                }
            }
        }

        let overlay_map = replay_log(&log);
        let log_len = std::fs::metadata(&log).map_or(0, |m| m.len());
        let ov_bytes: u64 = overlay_map.values().map(|v| v.text.len() as u64).sum();
        let has_overlay = !overlay_map.is_empty();

        {
            let _io = self.io_lock.lock();
            {
                let mut base_guard = self.base.write();
                if let Some((mapped, path)) = &opened {
                    *base_guard = BaseSlot {
                        base: Some(Arc::clone(mapped)),
                        path: Some(path.clone()),
                    };
                }
                let mut ov_guard = self.overlay.write();
                *ov_guard = overlay_map;
                self.overlay_bytes.store(ov_bytes, Ordering::Release);
                self.overlay_non_empty.store(has_overlay, Ordering::Release);
                self.log_bytes.store(log_len, Ordering::Release);
            }
        }

        let keep = opened.as_ref().map(|(_, p)| p);
        for candidate in [&primary, &alt] {
            if keep != Some(candidate) {
                let _ = std::fs::remove_file(candidate);
            }
        }
    }

    fn insert_batch(self: &Arc<Self>, batch: Vec<(PathKey, CachedValue)>) {
        if batch.is_empty() {
            return;
        }
        let encoded = encode_log_records(&batch);
        let log = log_path(&self.cache_path);
        let mut added_bytes = 0u64;
        for (_, v) in &batch {
            added_bytes = added_bytes.saturating_add(v.text.len() as u64);
        }

        let trigger_compact = {
            let _io = self.io_lock.lock();
            if let Err(err) = append_log_bytes(&log, &encoded, &self.log_bytes) {
                log::warn!("failed to append media meta log {}: {err}", log.display());
            }
            let mut ov = self.overlay.write();
            for (k, v) in batch {
                if let Some(prev) = ov.insert(k, v) {
                    added_bytes = added_bytes.saturating_sub(prev.text.len() as u64);
                }
            }
            let new_ov_bytes = self
                .overlay_bytes
                .load(Ordering::Relaxed)
                .saturating_add(added_bytes);
            self.overlay_bytes.store(new_ov_bytes, Ordering::Release);
            self.overlay_non_empty.store(true, Ordering::Release);
            new_ov_bytes >= MID_SCAN_COMPACT_BYTES
        };

        if trigger_compact {
            self.maybe_compact();
        }
    }

    /// Triggers an asynchronous compaction into a new mapped base file when the delta overlay
    /// or log exceeds the configured threshold.
    pub fn maybe_compact(self: &Arc<Self>) {
        if !self.overlay_non_empty.load(Ordering::Acquire) {
            return;
        }
        let need = self.overlay.read().len() >= COMPACT_ENTRIES
            || self.log_bytes.load(Ordering::Relaxed) >= COMPACT_BYTES
            || self.overlay_bytes.load(Ordering::Relaxed) >= MID_SCAN_COMPACT_BYTES;
        if !need {
            return;
        }
        if self
            .compacting
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let cache = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("media-meta-compact".into())
            .spawn(move || {
                struct CompactGuard<'a>(&'a AtomicBool);
                impl Drop for CompactGuard<'_> {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::Release);
                    }
                }
                let _guard = CompactGuard(&cache.compacting);
                if let Err(err) = cache.compact_now() {
                    log::warn!("media meta cache compaction failed: {err}");
                }
            });
        if let Err(err) = spawned {
            self.compacting.store(false, Ordering::Release);
            log::warn!("failed to spawn media-meta-compact thread: {err}");
        }
    }

    /// Synchronously compacts the mapped base file and delta overlay into a new alternate base.
    /// Returns `Ok(true)` if a new base file was written, or `Ok(false)` if nothing needed compaction.
    pub fn compact_now(&self) -> io::Result<bool> {
        self.ensure_loaded();
        let (base_snap, base_path_snap) = {
            let guard = self.base.read();
            (guard.base.as_ref().map(Arc::clone), guard.path.clone())
        };
        let overlay_snap: HashMap<PathKey, CachedValue> = self.overlay.read().clone();
        if overlay_snap.is_empty() {
            return Ok(false);
        }

        let target = if base_path_snap.as_deref() == Some(self.cache_path.as_path()) {
            alt_path(&self.cache_path)
        } else {
            self.cache_path.clone()
        };
        let prev_ts = base_snap.as_ref().map(|b| b.built_at_ms);
        let (compacted_versions, merged) = build_merge_list(base_snap.as_deref(), overlay_snap);

        let tmp = tmp_path(&target);
        if let Err(err) = write_base_file(&tmp, base_snap.as_deref(), prev_ts, &merged) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        drop(merged);
        drop(base_snap);

        if let Err(err) = std::fs::rename(&tmp, &target) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        let new_base = Arc::new(MappedBase::open(&target)?);
        self.commit_compacted_base(new_base, target, compacted_versions);
        Ok(true)
    }

    fn commit_compacted_base(
        &self,
        new_base: Arc<MappedBase>,
        target: PathBuf,
        compacted_versions: Vec<(PathKey, i64, u64)>,
    ) {
        let log = log_path(&self.cache_path);
        let (old_base, old_path) = {
            let _io = self.io_lock.lock();
            let (old_base, old_path, remaining_copy) = {
                let mut base_guard = self.base.write();
                let mut ov_guard = self.overlay.write();

                let old_base = base_guard.base.take();
                let old_path = base_guard.path.take();
                *base_guard = BaseSlot {
                    base: Some(new_base),
                    path: Some(target.clone()),
                };

                for (key, mtime_secs, file_size) in compacted_versions {
                    if let Some(cur) = ov_guard.get(&key)
                        && cur.mtime_secs == mtime_secs
                        && cur.file_size == file_size
                    {
                        ov_guard.remove(&key);
                    }
                }

                let rem_bytes: u64 = ov_guard.values().map(|v| v.text.len() as u64).sum();
                let has_rem = !ov_guard.is_empty();
                self.overlay_bytes.store(rem_bytes, Ordering::Release);
                self.overlay_non_empty.store(has_rem, Ordering::Release);

                let remaining_copy: Vec<(PathKey, CachedValue)> = if has_rem {
                    ov_guard.iter().map(|(&k, v)| (k, v.clone())).collect()
                } else {
                    Vec::new()
                };
                (old_base, old_path, remaining_copy)
            };

            if remaining_copy.is_empty() {
                let _ = std::fs::remove_file(&log);
                self.log_bytes.store(0, Ordering::Release);
            } else {
                let _ = rewrite_log(&log, &remaining_copy, &self.log_bytes);
            }
            (old_base, old_path)
        };

        drop(old_base);
        if let Some(old_path) = old_path
            && old_path != target
        {
            let _ = std::fs::remove_file(&old_path);
        }
    }
}

fn build_merge_list(
    base_snap: Option<&MappedBase>,
    overlay_snap: HashMap<PathKey, CachedValue>,
) -> (Vec<(PathKey, i64, u64)>, Vec<MergeItem>) {
    let mut merged: Vec<MergeItem> =
        Vec::with_capacity(base_snap.map_or(0, |b| b.count) + overlay_snap.len());
    if let Some(base) = base_snap {
        for (rec, start, end) in base.iter_records() {
            if !overlay_snap.contains_key(&rec.key) {
                merged.push(MergeItem {
                    key: rec.key,
                    mtime_secs: rec.mtime_secs,
                    file_size: rec.file_size,
                    text: MergeText::Base { start, end },
                });
            }
        }
    }
    let mut compacted_versions: Vec<(PathKey, i64, u64)> = Vec::with_capacity(overlay_snap.len());
    for (key, val) in overlay_snap {
        compacted_versions.push((key, val.mtime_secs, val.file_size));
        merged.push(MergeItem {
            key,
            mtime_secs: val.mtime_secs,
            file_size: val.file_size,
            text: MergeText::Overlay(val.text),
        });
    }
    merged.sort_unstable_by_key(|m| m.key);
    (compacted_versions, merged)
}

/// Per-worker handle to [`MediaMetaCache`] holding a base snapshot and batching newly extracted
/// metadata writes before flushing to the delta log and overlay.
pub struct CacheWorker {
    cache: Arc<MediaMetaCache>,
    base: Option<Arc<MappedBase>>,
    pending: Vec<(PathKey, CachedValue)>,
    pending_bytes: usize,
}

impl CacheWorker {
    /// Looks up `(path, entry.modified, entry.size)` in the metadata cache and runs `matcher` over
    /// its cached UTF-8 lines. On a cache miss, extracts text from `fs`, evaluates `matcher`, and
    /// buffers the extracted text into the cache unless cancelled or timed out.
    pub fn search_file(
        &mut self,
        fs: &dyn Fs,
        path: &Path,
        entry: &Entry,
        kind: MediaMetaKind,
        matcher: &ContentMatcher,
        cancel: &AtomicBool,
    ) -> Option<String> {
        let key = path_key(path);
        let mtime_secs = entry_mtime_secs(entry);
        let file_size = entry.size;

        if self.cache.overlay_non_empty.load(Ordering::Acquire) {
            let cached_text = {
                let ov = self.cache.overlay.read();
                ov.get(&key)
                    .filter(|v| v.mtime_secs == mtime_secs && v.file_size == file_size)
                    .map(|v| Arc::clone(&v.text))
            };
            if let Some(text) = cached_text {
                self.cache.hits.fetch_add(1, Ordering::Relaxed);
                return matcher.match_utf8_bytes(text.as_bytes());
            }
        }

        if let Some(base) = &self.base
            && let Some(bytes) = base.get(key, mtime_secs, file_size)
        {
            self.cache.hits.fetch_add(1, Ordering::Relaxed);
            return matcher.match_utf8_bytes(bytes);
        }

        self.cache.misses.fetch_add(1, Ordering::Relaxed);
        let reader = fs.open(path).ok()?;
        let deadline = Instant::now() + DOCUMENT_TIME;
        let mut stop = || cancel.load(Ordering::Relaxed) || Instant::now() >= deadline;
        let extracted = std::panic::catch_unwind(AssertUnwindSafe(|| {
            extract_text(reader, kind, &mut stop)
        }))
        .ok()
        .flatten()?;

        let hit = matcher.match_utf8_bytes(extracted.as_bytes());
        let len = extracted.len();
        self.pending.push((
            key,
            CachedValue {
                mtime_secs,
                file_size,
                text: Arc::from(extracted),
            },
        ));
        self.pending_bytes = self.pending_bytes.saturating_add(len);
        if self.pending.len() >= FLUSH_BATCH || self.pending_bytes >= FLUSH_BATCH_BYTES {
            self.flush();
        }
        hit
    }

    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut self.pending);
        self.pending_bytes = 0;
        self.cache.insert_batch(batch);
    }
}

impl Drop for CacheWorker {
    fn drop(&mut self) {
        self.flush();
    }
}

enum MergeText {
    Base { start: usize, end: usize },
    Overlay(Arc<str>),
}

struct MergeItem {
    key: PathKey,
    mtime_secs: i64,
    file_size: u64,
    text: MergeText,
}

impl MergeItem {
    fn text_len(&self) -> usize {
        match &self.text {
            MergeText::Base { start, end } => end - start,
            MergeText::Overlay(s) => s.len(),
        }
    }
}

fn write_base_file(
    path: &Path,
    base_snap: Option<&MappedBase>,
    prev_built_at_ms: Option<u64>,
    merged: &[MergeItem],
) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let count = u64::try_from(merged.len()).map_err(|_| bad_cache("record count overflow"))?;
    let mut blob_len = 0u64;
    for item in merged {
        blob_len = blob_len
            .checked_add(u64::try_from(item.text_len()).map_err(|_| bad_cache("len overflow"))?)
            .ok_or_else(|| bad_cache("blob_len overflow"))?;
    }
    let min_next = prev_built_at_ms.map_or(0, |p| p.saturating_add(1));
    let built_at_ms = now_ms().max(min_next);

    let file = File::create(path)?;
    let mut w = BufWriter::new(file);

    w.write_all(BASE_MAGIC)?;
    w.write_all(&built_at_ms.to_le_bytes())?;
    w.write_all(&count.to_le_bytes())?;
    w.write_all(&blob_len.to_le_bytes())?;

    let mut running_off = 0u64;
    let mut rec_buf = [0u8; BASE_RECORD_LEN];
    for item in merged {
        let len = item.text_len();
        let len_u32 = u32::try_from(len).map_err(|_| bad_cache("text_len > u32::MAX"))?;
        rec_buf[0..8].copy_from_slice(&item.key.lo.to_le_bytes());
        rec_buf[8..16].copy_from_slice(&item.key.hi.to_le_bytes());
        rec_buf[16..24].copy_from_slice(&item.mtime_secs.to_le_bytes());
        rec_buf[24..32].copy_from_slice(&item.file_size.to_le_bytes());
        rec_buf[32..40].copy_from_slice(&running_off.to_le_bytes());
        rec_buf[40..44].copy_from_slice(&len_u32.to_le_bytes());
        rec_buf[44..48].copy_from_slice(&0u32.to_le_bytes());
        w.write_all(&rec_buf)?;
        running_off += u64::from(len_u32);
    }

    for item in merged {
        let bytes: &[u8] = match &item.text {
            MergeText::Base { start, end } => {
                let base = base_snap.ok_or_else(|| bad_cache("missing base snapshot"))?;
                base.map
                    .get(*start..*end)
                    .ok_or_else(|| bad_cache("base slice out of bounds"))?
            }
            MergeText::Overlay(s) => s.as_bytes(),
        };
        w.write_all(bytes)?;
    }

    w.write_all(BASE_FOOTER)?;
    w.flush()
}

fn encode_log_records(batch: &[(PathKey, CachedValue)]) -> Vec<u8> {
    let total: usize = batch
        .iter()
        .map(|(_, v)| LOG_RECORD_HEADER_LEN + v.text.len())
        .sum();
    let mut out = Vec::with_capacity(total);
    let mut hdr = [0u8; LOG_RECORD_HEADER_LEN];
    for (key, val) in batch {
        let Ok(len_u32) = u32::try_from(val.text.len()) else {
            continue;
        };
        let bytes = val.text.as_bytes();
        hdr[0..8].copy_from_slice(&key.lo.to_le_bytes());
        hdr[8..16].copy_from_slice(&key.hi.to_le_bytes());
        hdr[16..24].copy_from_slice(&val.mtime_secs.to_le_bytes());
        hdr[24..32].copy_from_slice(&val.file_size.to_le_bytes());
        hdr[32..36].copy_from_slice(&len_u32.to_le_bytes());
        let mut hasher = Hasher::new();
        hasher.update(&hdr[0..36]);
        hasher.update(bytes);
        let crc = hasher.finalize();
        hdr[36..40].copy_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&hdr);
        out.extend_from_slice(bytes);
    }
    out
}

fn append_log_bytes(path: &Path, encoded: &[u8], log_bytes: &AtomicU64) -> io::Result<()> {
    if encoded.is_empty() {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let existing = file.metadata()?.len();
    let mut new_len = existing;
    if existing == 0 {
        let mut head = [0u8; LOG_HEADER_LEN];
        head[0..8].copy_from_slice(LOG_MAGIC);
        file.write_all(&head)?;
        new_len += LOG_HEADER_LEN as u64;
    }
    file.write_all(encoded)?;
    new_len += encoded.len() as u64;
    log_bytes.store(new_len, Ordering::Release);
    Ok(())
}

fn rewrite_log(
    log_path: &Path,
    remaining: &[(PathKey, CachedValue)],
    log_bytes: &AtomicU64,
) -> io::Result<()> {
    let encoded = encode_log_records(remaining);
    let tmp = tmp_path(log_path);
    {
        let mut file = File::create(&tmp)?;
        let mut head = [0u8; LOG_HEADER_LEN];
        head[0..8].copy_from_slice(LOG_MAGIC);
        file.write_all(&head)?;
        file.write_all(&encoded)?;
        file.flush()?;
    }
    if let Err(err) = std::fs::rename(&tmp, log_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    log_bytes.store((LOG_HEADER_LEN + encoded.len()) as u64, Ordering::Release);
    Ok(())
}

fn replay_log(path: &Path) -> HashMap<PathKey, CachedValue> {
    let mut out = HashMap::new();
    let Ok(bytes) = std::fs::read(path) else {
        return out;
    };
    if bytes.len() < LOG_HEADER_LEN || &bytes[..8] != LOG_MAGIC {
        let _ = std::fs::remove_file(path);
        return out;
    }
    let mut pos = LOG_HEADER_LEN;
    while pos + LOG_RECORD_HEADER_LEN <= bytes.len() {
        let hdr = &bytes[pos..pos + LOG_RECORD_HEADER_LEN];
        let Some(lo) = le_u64(hdr, 0) else {
            break;
        };
        let Some(hi) = le_u64(hdr, 8) else {
            break;
        };
        let Some(mtime_secs) = le_i64(hdr, 16) else {
            break;
        };
        let Some(file_size) = le_u64(hdr, 24) else {
            break;
        };
        let Some(text_len_u32) = le_u32(hdr, 32) else {
            break;
        };
        let Some(expected_crc) = le_u32(hdr, 36) else {
            break;
        };
        let Ok(text_len) = usize::try_from(text_len_u32) else {
            break;
        };
        if text_len > MAX_EXTRACTED_TEXT {
            break;
        }
        let text_start = pos + LOG_RECORD_HEADER_LEN;
        let Some(text_end) = text_start.checked_add(text_len) else {
            break;
        };
        let Some(text_bytes) = bytes.get(text_start..text_end) else {
            break;
        };
        let mut hasher = Hasher::new();
        hasher.update(&hdr[0..36]);
        hasher.update(text_bytes);
        if hasher.finalize() != expected_crc {
            break;
        }
        let Ok(text) = std::str::from_utf8(text_bytes) else {
            break;
        };
        out.insert(
            PathKey { lo, hi },
            CachedValue {
                mtime_secs,
                file_size,
                text: Arc::from(text),
            },
        );
        pos = text_end;
    }
    if pos < bytes.len()
        && let Ok(file) = OpenOptions::new().write(true).open(path)
    {
        let _ = file.set_len(pos as u64);
    }
    out
}

fn alt_path(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .map_or_default(|s| s.to_string_lossy().into_owned());
    let name = match path.extension() {
        Some(ext) => format!("{stem}.alt.{}", ext.to_string_lossy()),
        None => format!("{stem}.alt"),
    };
    path.with_file_name(name)
}

fn log_path(path: &Path) -> PathBuf {
    path.with_extension("log")
}

fn tmp_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    path.with_file_name(format!("{name}.tmp"))
}

fn le_u32(slice: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = slice.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn le_u64(slice: &[u8], off: usize) -> Option<u64> {
    let bytes: [u8; 8] = slice.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

fn le_i64(slice: &[u8], off: usize) -> Option<i64> {
    let bytes: [u8; 8] = slice.get(off..off + 8)?.try_into().ok()?;
    Some(i64::from_le_bytes(bytes))
}

fn bad_cache(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::EntryKind;
    use crate::fs::{DirIter, ReadSeek, RealFs, WatchCallback};
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    struct CountingFs {
        inner: RealFs,
        opens: AtomicUsize,
    }

    impl CountingFs {
        fn new() -> Self {
            Self {
                inner: RealFs,
                opens: AtomicUsize::new(0),
            }
        }

        fn opens(&self) -> usize {
            self.opens.load(Ordering::Relaxed)
        }
    }

    impl Fs for CountingFs {
        fn read_dir(&self, path: &Path) -> io::Result<DirIter> {
            self.inner.read_dir(path)
        }

        fn stat(&self, path: &Path) -> io::Result<Entry> {
            self.inner.stat(path)
        }

        fn watch(&self, path: &Path, on_event: WatchCallback) -> io::Result<Box<dyn Send>> {
            self.inner.watch(path, on_event)
        }

        fn read(&self, path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
            self.opens.fetch_add(1, Ordering::Relaxed);
            self.inner.read(path, max_len)
        }

        fn read_head(&self, path: &Path, len: u64) -> io::Result<Vec<u8>> {
            self.inner.read_head(path, len)
        }

        fn open_sequential(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
            self.opens.fetch_add(1, Ordering::Relaxed);
            self.inner.open_sequential(path)
        }

        fn open(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
            self.opens.fetch_add(1, Ordering::Relaxed);
            self.inner.open(path)
        }
    }

    fn png_chunk(chunk_type: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(chunk_type);
        out.extend_from_slice(data);
        out.extend_from_slice(&[0u8; 4]);
        out
    }

    fn make_png(prompt_text: Option<&str>) -> Vec<u8> {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend(png_chunk(b"IHDR", &[0u8; 13]));
        if let Some(prompt_text) = prompt_text {
            let payload = serde_json::json!({
                "1": { "inputs": { "text": prompt_text } }
            })
            .to_string();
            let mut chunk = b"prompt\0".to_vec();
            chunk.extend_from_slice(payload.as_bytes());
            png.extend(png_chunk(b"tEXt", &chunk));
        }
        png.extend(png_chunk(b"IDAT", &[0xAA; 64]));
        png.extend(png_chunk(b"IEND", &[]));
        png
    }

    fn entry_for(name: &str, len: usize, secs: u64) -> Entry {
        Entry::new(
            name,
            EntryKind::File,
            len as u64,
            Some(UNIX_EPOCH + Duration::from_secs(secs)),
            0,
        )
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "end-to-end cache lifecycle test across cold, overlay, mmap, invalidation, and A/B swap"
    )]
    fn overlay_compaction_mmap_invalidation_and_ab_swap() {
        let dir = tempfile::tempdir().unwrap();
        let cache_file = dir.path().join("media-meta.bin");
        let a_path = dir.path().join("a.png");
        let b_path = dir.path().join("b.png");
        let empty_path = dir.path().join("empty.png");

        let a_bytes = make_png(Some("slime girl in gothic bar"));
        let b_bytes = make_png(Some("knight in shining armor"));
        let empty_bytes = make_png(None);
        std::fs::write(&a_path, &a_bytes).unwrap();
        std::fs::write(&b_path, &b_bytes).unwrap();
        std::fs::write(&empty_path, &empty_bytes).unwrap();

        let a_entry = entry_for("a.png", a_bytes.len(), 1_700_000_001);
        let b_entry = entry_for("b.png", b_bytes.len(), 1_700_000_002);
        let empty_entry = entry_for("empty.png", empty_bytes.len(), 1_700_000_003);

        let fs = CountingFs::new();
        let cancel = AtomicBool::new(false);
        let slime = ContentMatcher::new("slime girl").unwrap();
        let knight = ContentMatcher::new("shining armor").unwrap();

        let cache = MediaMetaCache::new(cache_file.clone());
        {
            let mut worker = cache.worker();
            assert_eq!(
                worker
                    .search_file(&fs, &a_path, &a_entry, MediaMetaKind::Png, &slime, &cancel)
                    .as_deref(),
                Some("slime girl in gothic bar")
            );
            assert_eq!(
                worker.search_file(&fs, &b_path, &b_entry, MediaMetaKind::Png, &slime, &cancel),
                None
            );
            assert_eq!(
                worker.search_file(
                    &fs,
                    &empty_path,
                    &empty_entry,
                    MediaMetaKind::Png,
                    &slime,
                    &cancel
                ),
                None
            );
        }
        assert_eq!(fs.opens(), 3);
        assert_eq!(cache.stats().overlay_entries, 3);
        assert!(log_path(&cache_file).exists());

        // Second search hits the in-memory overlay with zero file opens (including empty PNG).
        {
            let mut worker = cache.worker();
            assert_eq!(
                worker
                    .search_file(
                        &fs,
                        &b_path,
                        &b_entry,
                        MediaMetaKind::Png,
                        &knight,
                        &cancel
                    )
                    .as_deref(),
                Some("knight in shining armor")
            );
            assert_eq!(
                worker.search_file(
                    &fs,
                    &empty_path,
                    &empty_entry,
                    MediaMetaKind::Png,
                    &knight,
                    &cancel
                ),
                None
            );
        }
        assert_eq!(fs.opens(), 3, "overlay hits must not reopen files");

        // Compact into mmap base and verify log removal.
        assert!(cache.compact_now().unwrap());
        let stats = cache.stats();
        assert_eq!(stats.base_entries, 3);
        assert_eq!(stats.overlay_entries, 0);
        assert!(!log_path(&cache_file).exists());
        drop(cache);

        // Reopen fresh cache from disk and search via Mmap with zero opens.
        let reopened = MediaMetaCache::new(cache_file.clone());
        {
            let mut worker = reopened.worker();
            assert_eq!(
                worker
                    .search_file(&fs, &a_path, &a_entry, MediaMetaKind::Png, &slime, &cancel)
                    .as_deref(),
                Some("slime girl in gothic bar")
            );
            assert_eq!(
                worker
                    .search_file(
                        &fs,
                        &b_path,
                        &b_entry,
                        MediaMetaKind::Png,
                        &knight,
                        &cancel
                    )
                    .as_deref(),
                Some("knight in shining armor")
            );
            assert_eq!(
                worker.search_file(
                    &fs,
                    &empty_path,
                    &empty_entry,
                    MediaMetaKind::Png,
                    &slime,
                    &cancel
                ),
                None
            );
        }
        assert_eq!(fs.opens(), 3, "mmap base hits must not reopen files");

        // 1) Invalidate by size change (same mtime); 2) invalidate by mtime change (same size).
        let a_new = make_png(Some("fox girl in café!!"));
        assert_ne!(a_new.len(), a_bytes.len());
        std::fs::write(&a_path, &a_new).unwrap();
        let a_entry_size_changed = entry_for("a.png", a_new.len(), 1_700_000_001);

        let b_same_len = make_png(Some("mage  in shining spells"));
        assert_eq!(b_same_len.len(), b_bytes.len());
        std::fs::write(&b_path, &b_same_len).unwrap();
        let b_entry_mtime_changed = entry_for("b.png", b_same_len.len(), 1_700_000_999);

        let fox = ContentMatcher::new("fox girl").unwrap();
        let spell = ContentMatcher::new("shining spell").unwrap();
        {
            let mut worker = reopened.worker();
            assert_eq!(
                worker
                    .search_file(
                        &fs,
                        &a_path,
                        &a_entry_size_changed,
                        MediaMetaKind::Png,
                        &fox,
                        &cancel
                    )
                    .as_deref(),
                Some("fox girl in café!!")
            );
            assert_eq!(
                worker
                    .search_file(
                        &fs,
                        &b_path,
                        &b_entry_mtime_changed,
                        MediaMetaKind::Png,
                        &spell,
                        &cancel
                    )
                    .as_deref(),
                Some("mage  in shining spells")
            );
            // Unchanged empty_png stays a cache hit.
            assert_eq!(
                worker.search_file(
                    &fs,
                    &empty_path,
                    &empty_entry,
                    MediaMetaKind::Png,
                    &fox,
                    &cancel
                ),
                None
            );
        }
        assert_eq!(fs.opens(), 5, "only modified files were reopened");

        // Second compaction swaps to alternate base file while first base was mapped.
        assert!(reopened.compact_now().unwrap());
        assert_eq!(reopened.stats().base_entries, 3);
        assert_eq!(reopened.stats().overlay_entries, 0);
        assert!(alt_path(&cache_file).exists());
        assert!(!cache_file.exists());
    }

    #[test]
    fn corrupt_log_tail_recovers_and_heals_for_future_appends() {
        let dir = tempfile::tempdir().unwrap();
        let cache_file = dir.path().join("media-meta.bin");
        let a_path = dir.path().join("a.png");
        let b_path = dir.path().join("b.png");

        let a_bytes = make_png(Some("recovered entry"));
        let b_bytes = make_png(Some("second entry"));
        std::fs::write(&a_path, &a_bytes).unwrap();
        std::fs::write(&b_path, &b_bytes).unwrap();
        let a_entry = entry_for("a.png", a_bytes.len(), 1_700_000_010);
        let b_entry = entry_for("b.png", b_bytes.len(), 1_700_000_011);

        let fs = CountingFs::new();
        let cancel = AtomicBool::new(false);
        let rec_matcher = ContentMatcher::new("recovered").unwrap();
        let second_matcher = ContentMatcher::new("second entry").unwrap();

        let cache = MediaMetaCache::new(cache_file.clone());
        {
            let mut worker = cache.worker();
            assert!(
                worker
                    .search_file(
                        &fs,
                        &a_path,
                        &a_entry,
                        MediaMetaKind::Png,
                        &rec_matcher,
                        &cancel
                    )
                    .is_some()
            );
        }
        drop(cache);

        // Append garbage tail simulating an interrupted crash write.
        let mut corrupt = OpenOptions::new()
            .append(true)
            .open(log_path(&cache_file))
            .unwrap();
        corrupt.write_all(b"partial-corrupt-record-tail").unwrap();
        drop(corrupt);

        // Reopen: recovers `a.png`, truncates garbage tail, then inserts `b.png`.
        let recovered = MediaMetaCache::new(cache_file.clone());
        {
            let mut worker = recovered.worker();
            assert_eq!(
                worker
                    .search_file(
                        &fs,
                        &a_path,
                        &a_entry,
                        MediaMetaKind::Png,
                        &rec_matcher,
                        &cancel
                    )
                    .as_deref(),
                Some("recovered entry")
            );
            assert_eq!(fs.opens(), 1, "recovered record must hit cache");
            assert!(
                worker
                    .search_file(
                        &fs,
                        &b_path,
                        &b_entry,
                        MediaMetaKind::Png,
                        &second_matcher,
                        &cancel
                    )
                    .is_some()
            );
        }
        assert_eq!(fs.opens(), 2);
        drop(recovered);

        // Reopen again: both `a.png` and newly appended `b.png` survive!
        let again = MediaMetaCache::new(cache_file);
        let mut worker = again.worker();
        assert!(
            worker
                .search_file(
                    &fs,
                    &a_path,
                    &a_entry,
                    MediaMetaKind::Png,
                    &rec_matcher,
                    &cancel
                )
                .is_some()
        );
        assert!(
            worker
                .search_file(
                    &fs,
                    &b_path,
                    &b_entry,
                    MediaMetaKind::Png,
                    &second_matcher,
                    &cancel
                )
                .is_some()
        );
        assert_eq!(fs.opens(), 2, "self-healed log must serve both entries");
    }

    #[test]
    fn cancelled_extraction_does_not_poison_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache_file = dir.path().join("media-meta.bin");
        let a_path = dir.path().join("a.png");
        let a_bytes = make_png(Some("late prompt"));
        std::fs::write(&a_path, &a_bytes).unwrap();
        let a_entry = entry_for("a.png", a_bytes.len(), 1_700_000_020);

        let fs = CountingFs::new();
        let matcher = ContentMatcher::new("late prompt").unwrap();
        let cache = MediaMetaCache::new(cache_file);
        {
            let mut worker = cache.worker();
            let cancelled = AtomicBool::new(true);
            assert_eq!(
                worker.search_file(
                    &fs,
                    &a_path,
                    &a_entry,
                    MediaMetaKind::Png,
                    &matcher,
                    &cancelled
                ),
                None
            );
        }
        assert_eq!(cache.stats().overlay_entries, 0);

        {
            let mut worker = cache.worker();
            let active = AtomicBool::new(false);
            assert_eq!(
                worker
                    .search_file(&fs, &a_path, &a_entry, MediaMetaKind::Png, &matcher, &active)
                    .as_deref(),
                Some("late prompt")
            );
        }
        assert_eq!(cache.stats().overlay_entries, 1);
    }
}
