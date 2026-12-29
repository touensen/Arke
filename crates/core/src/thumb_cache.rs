// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Compressed thumbnails, kept in memory and on disk so a folder seen before fills at once.
//!
//! - A decoded thumbnail (RGBA, about 150 KB at 192 px) is stored compressed: JPEG when opaque
//!   (about 5 KB for a photo), lossless WebP when it has transparency. Decoding one takes about
//!   0.1–0.2 ms, against 7–30 ms or more for reading and scaling the original.
//! - Memory: least recently used entries go first once the byte budget is reached.
//! - Disk: a few large files under the cache folder, not one per thumbnail (tens of thousands of
//!   small files cost a file open, and with real-time antivirus a scan, on every read and write).
//!   Thumbnails are appended to the newest of up to [`SEGMENTS`] segment files, each record with
//!   its key (a hash collision reads as a miss) and a checksum (a record cut short or damaged
//!   reads as a miss). Where each one is lives in memory and in an index file saved now and then;
//!   what was appended after the last save is read again at the next start, so a crash loses at
//!   most a record cut short.
//! - Edited files get a new key (the key has modified time and size), and old entries age out:
//!   when the files are over their cap the oldest segment is deleted, after the thumbnails in it
//!   that were used since it filled up are appended again (least recently used go first, as a
//!   clock).
//! - One Arke at a time uses the folder (a lock file); another one keeps thumbnails in memory.
//! - The one-file-per-thumbnail folders of earlier versions are deleted, not read: reading them
//!   would cost what this saves, and the thumbnails come back as folders are seen.
//! - Windows' own thumbnail cache isn't used: a hit there costs about as much as decoding a small
//!   original, it goes through third-party thumbnail providers, and Disk Cleanup empties it.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use image::{ExtendedColorType, ImageEncoder};
use parking_lot::{Mutex, RwLock};

use crate::thumbs::Thumbnail;

/// JPEG quality for opaque thumbnails: no visible artifacts at thumbnail size.
const JPEG_QUALITY: u8 = 90;
/// Segment files the cap is split into (8 MB each at 256 MB): deleting the oldest frees that much
/// at once, and a file antivirus scans when it is opened stays small.
const SEGMENTS: u64 = 32;
/// Signature and format version at the start of a segment file, then its creation tick (8 bytes).
const SEGMENT_MAGIC: &[u8; 8] = b"ARKTSEG1";
/// Bytes before a segment's first record.
const SEGMENT_HEADER: u64 = 16;
/// Signature and format version of the index file.
const INDEX_MAGIC: &[u8; 8] = b"ARKTIDX1";
/// The index file, the lock file and the segment files' names (`thumbs-00000001.pack`).
const INDEX_NAME: &str = "thumbs.index";
const LOCK_NAME: &str = "thumbs.lock";
const SEGMENT_PREFIX: &str = "thumbs-";
const SEGMENT_SUFFIX: &str = ".pack";
/// Records appended between two saves of the index: what a start after a crash reads again at
/// most (about 6 MB).
const SAVE_EVERY: usize = 1024;
/// Bytes of a record before its key: length (4, of what follows), checksum (8), key length (4).
const RECORD_HEAD: usize = 16;
/// Longest record read back (a thumbnail is a few KB; anything longer is damage).
const RECORD_MAX: u32 = 16 << 20;

/// Which thumbnail: the source file as listed, and the size it is decoded at.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    /// Source file.
    pub path: PathBuf,
    /// Source modified time.
    pub modified: Option<SystemTime>,
    /// Source size in bytes.
    pub size: u64,
    /// Longest side the thumbnail is decoded at.
    pub px: u32,
}

impl ThumbKey {
    /// The key as bytes (stored in the cache file and hashed for its name).
    fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64);
        out.extend_from_slice(self.path.as_os_str().as_encoded_bytes());
        out.push(0);
        let nanos = self
            .modified
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(u128::MAX, |d| d.as_nanos());
        out.extend_from_slice(&nanos.to_le_bytes());
        out.extend_from_slice(&self.size.to_le_bytes());
        out.extend_from_slice(&self.px.to_le_bytes());
        out
    }
}

/// Compresses a thumbnail: JPEG when every pixel is opaque, lossless WebP otherwise.
pub fn encode(thumb: &Thumbnail) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let opaque = thumb
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .all(|p| p[3] == u8::MAX);
    if opaque {
        let rgb: Vec<u8> = thumb
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY)
            .write_image(&rgb, thumb.width, thumb.height, ExtendedColorType::Rgb8)
            .ok()?;
    } else {
        image::codecs::webp::WebPEncoder::new_lossless(&mut out)
            .write_image(
                &thumb.rgba,
                thumb.width,
                thumb.height,
                ExtendedColorType::Rgba8,
            )
            .ok()?;
    }
    Some(out)
}

/// Decodes what [`encode`] made.
pub fn decode(bytes: &[u8]) -> Option<Thumbnail> {
    let rgba = crate::thumbs::load_any_image(bytes).ok()?.to_rgba8();
    Some(Thumbnail {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}

/// In-memory compressed thumbnails with a byte budget; least recently used go first.
struct Memory {
    map: HashMap<ThumbKey, (Arc<[u8]>, u64)>,
    bytes: usize,
    budget: usize,
    tick: u64,
}

impl Memory {
    fn get(&mut self, key: &ThumbKey) -> Option<Arc<[u8]>> {
        self.tick += 1;
        let tick = self.tick;
        self.map.get_mut(key).map(|(bytes, used)| {
            *used = tick;
            Arc::clone(bytes)
        })
    }

    fn insert(&mut self, key: ThumbKey, bytes: Arc<[u8]>) {
        self.tick += 1;
        self.bytes += bytes.len();
        if let Some((old, _)) = self.map.insert(key, (bytes, self.tick)) {
            self.bytes -= old.len();
        }
        if self.bytes > self.budget {
            // Down to 90% at once: sorting every insert would cost more than the decode it saves.
            let mut by_age: Vec<(u64, ThumbKey)> = self
                .map
                .iter()
                .map(|(k, (_, used))| (*used, k.clone()))
                .collect();
            by_age.sort_unstable_by_key(|(used, _)| *used);
            let target = self.budget / 10 * 9;
            for (_, key) in by_age {
                if self.bytes <= target {
                    break;
                }
                if let Some((old, _)) = self.map.remove(&key) {
                    self.bytes -= old.len();
                }
            }
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.bytes = 0;
    }

    /// Like [`Self::clear`], and also gives the table's memory back.
    fn release(&mut self) {
        self.map = HashMap::new();
        self.bytes = 0;
    }
}

/// A segment's file, opened when first needed: real-time antivirus may scan a large file when it
/// is opened, so only the segments read from are opened, and not while the cache is locked.
/// Shared with reads in progress, so deleting the segment doesn't cut them short.
type LazyFile = Arc<OnceLock<Option<Arc<File>>>>;

/// A segment's file, opened now if it isn't yet; `None` if it can't be.
fn segment_file(cell: &LazyFile, dir: &Path, seq: u32) -> Option<Arc<File>> {
    cell.get_or_init(|| {
        File::options()
            .read(true)
            .write(true)
            .open(segment_path(dir, seq))
            .ok()
            .map(Arc::new)
    })
    .clone()
}

/// A segment file: records appended after its header.
struct Segment {
    seq: u32,
    file: LazyFile,
    /// Bytes in it: where the next record goes.
    len: u64,
    /// Tick it was made at. What in the segment before it was used after this was used since
    /// that one filled up ([`Disk::trim`]).
    created: u64,
}

/// Where a thumbnail's record is.
struct Slot {
    seq: u32,
    offset: u32,
    /// Bytes of the record, its length field included.
    len: u32,
    /// Tick of its last write or read.
    used: AtomicU64,
}

impl Slot {
    const fn new(seq: u32, offset: u32, len: u32, used: u64) -> Self {
        Self {
            seq,
            offset,
            len,
            used: AtomicU64::new(used),
        }
    }
}

/// The open cache files.
struct Pack {
    /// Oldest first; records go to the last.
    segments: Vec<Segment>,
    /// By hash of the key ([`crate::hash::fnv1a`]).
    slots: HashMap<u64, Slot>,
    /// Number of the next segment made (above every one on disk).
    next_seq: u32,
    /// Changes since the index was last saved.
    unsaved: usize,
    /// Held while this Arke uses the folder ([`LOCK_NAME`]).
    _lock: File,
}

impl Pack {
    fn bytes(&self) -> u64 {
        self.segments.iter().map(|s| s.len).sum()
    }

    fn segment(&self, seq: u32) -> Option<&Segment> {
        self.segments.iter().find(|s| s.seq == seq)
    }

    /// Puts a record's place in, unless a later record of the same key has its place there.
    fn place(&mut self, hash: u64, slot: Slot) {
        let later = self
            .slots
            .get(&hash)
            .is_some_and(|old| (old.seq, old.offset) > (slot.seq, slot.offset));
        if !later {
            self.slots.insert(hash, slot);
        }
    }

    /// The index file's bytes: the segments (number, bytes covered, creation tick) and every
    /// slot, then a checksum of all that.
    fn index_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(32 + self.segments.len() * 20 + self.slots.len() * 28);
        out.extend_from_slice(INDEX_MAGIC);
        out.extend_from_slice(&(self.segments.len() as u64).to_le_bytes());
        for s in &self.segments {
            out.extend_from_slice(&s.seq.to_le_bytes());
            out.extend_from_slice(&s.len.to_le_bytes());
            out.extend_from_slice(&s.created.to_le_bytes());
        }
        out.extend_from_slice(&(self.slots.len() as u64).to_le_bytes());
        for (hash, slot) in &self.slots {
            out.extend_from_slice(&hash.to_le_bytes());
            out.extend_from_slice(&slot.seq.to_le_bytes());
            out.extend_from_slice(&slot.offset.to_le_bytes());
            out.extend_from_slice(&slot.len.to_le_bytes());
            out.extend_from_slice(&slot.used.load(Ordering::Relaxed).to_le_bytes());
        }
        let check = crate::hash::fnv1a(&out);
        out.extend_from_slice(&check.to_le_bytes());
        out
    }
}

/// What an index file says: bytes covered and creation tick per segment, and the slots.
struct SavedIndex {
    covered: HashMap<u32, (u64, u64)>,
    slots: Vec<(u64, Slot)>,
}

/// Reads [`Pack::index_bytes`]; `None` for anything else (damaged, another version).
fn parse_index(bytes: &[u8]) -> Option<SavedIndex> {
    let (body, check) = bytes.split_last_chunk::<8>()?;
    if crate::hash::fnv1a(body) != u64::from_le_bytes(*check) {
        return None;
    }
    let mut r = body.strip_prefix(INDEX_MAGIC)?;
    let mut take = |n: usize| -> Option<&[u8]> {
        let (head, rest) = r.split_at_checked(n)?;
        r = rest;
        Some(head)
    };
    let u32_at = |b: &[u8], at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
    };
    let u64_at = |b: &[u8], at: usize| -> Option<u64> {
        Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
    };
    let segments = usize::try_from(u64_at(take(8)?, 0)?).ok()?;
    let mut covered = HashMap::new();
    for _ in 0..segments {
        let s = take(20)?;
        covered.insert(u32_at(s, 0)?, (u64_at(s, 4)?, u64_at(s, 12)?));
    }
    let count = usize::try_from(u64_at(take(8)?, 0)?).ok()?;
    let mut slots = Vec::with_capacity(count.min(body.len() / 28));
    for _ in 0..count {
        let s = take(28)?;
        let slot = Slot::new(
            u32_at(s, 8)?,
            u32_at(s, 12)?,
            u32_at(s, 16)?,
            u64_at(s, 20)?,
        );
        slots.push((u64_at(s, 0)?, slot));
    }
    Some(SavedIndex { covered, slots })
}

/// A record: its length (of what follows), a checksum of what follows that, the key's length, the
/// key, the image. `None` past [`RECORD_MAX`].
fn record(key_bytes: &[u8], image: &[u8]) -> Option<Vec<u8>> {
    let len = u32::try_from(RECORD_HEAD - 4 + key_bytes.len() + image.len())
        .ok()
        .filter(|&len| len <= RECORD_MAX)?;
    let key_len = u32::try_from(key_bytes.len()).ok()?;
    let mut out = Vec::with_capacity(RECORD_HEAD + key_bytes.len() + image.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&[0; 8]);
    out.extend_from_slice(&key_len.to_le_bytes());
    out.extend_from_slice(key_bytes);
    out.extend_from_slice(image);
    let check = crate::hash::fnv1a(&out[12..]);
    out[4..12].copy_from_slice(&check.to_le_bytes());
    Some(out)
}

/// The key and image of a whole record ([`record`]), if it is well formed and its checksum holds.
fn parse_record(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let (len, rest) = bytes.split_first_chunk::<4>()?;
    if usize::try_from(u32::from_le_bytes(*len)).ok()? != rest.len() {
        return None;
    }
    let (check, body) = rest.split_first_chunk::<8>()?;
    if crate::hash::fnv1a(body) != u64::from_le_bytes(*check) {
        return None;
    }
    let (key_len, rest) = body.split_first_chunk::<4>()?;
    rest.split_at_checked(usize::try_from(u32::from_le_bytes(*key_len)).ok()?)
}

fn segment_path(dir: &Path, seq: u32) -> PathBuf {
    dir.join(format!("{SEGMENT_PREFIX}{seq:08}{SEGMENT_SUFFIX}"))
}

/// The number in a segment file's name.
fn segment_seq(name: &str) -> Option<u32> {
    name.strip_prefix(SEGMENT_PREFIX)?
        .strip_suffix(SEGMENT_SUFFIX)?
        .parse()
        .ok()
}

/// A folder of earlier versions' one file per thumbnail (`00` to `ff`).
fn is_old_folder(name: &str) -> bool {
    name.len() == 2 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(windows)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, offset)
}

#[cfg(unix)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, offset)
}

#[cfg(windows)]
fn write_at(file: &File, buf: &[u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_write(file, buf, offset)
}

#[cfg(unix)]
fn write_at(file: &File, buf: &[u8], offset: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::write_at(file, buf, offset)
}

/// In a browser a file has one position, so the threads take turns.
#[cfg(target_family = "wasm")]
static POSITION: Mutex<()> = Mutex::new(());

#[cfg(target_family = "wasm")]
fn read_at(mut file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    use std::io::{Read, Seek};
    let _turn = POSITION.lock();
    file.seek(io::SeekFrom::Start(offset))?;
    file.read(buf)
}

#[cfg(target_family = "wasm")]
fn write_at(mut file: &File, buf: &[u8], offset: u64) -> io::Result<usize> {
    use std::io::{Seek, Write};
    let _turn = POSITION.lock();
    file.seek(io::SeekFrom::Start(offset))?;
    file.write(buf)
}

/// Fills `buf` from `offset` on: several threads read one file at once, each at its own place.
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        match read_at(file, buf, offset) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                buf = &mut std::mem::take(&mut buf)[n..];
                offset += n as u64;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Writes all of `buf` at `offset`, wherever reads moved the file's position to.
fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        match write_at(file, buf, offset) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                buf = &buf[n..];
                offset += n as u64;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// The creation tick in a segment file's header; `None` if it isn't one.
fn segment_created(file: &File) -> Option<u64> {
    let mut head = [0u8; SEGMENT_HEADER as usize];
    read_exact_at(file, &mut head, 0).ok()?;
    let rest = head.strip_prefix(SEGMENT_MAGIC)?;
    Some(u64::from_le_bytes(<[u8; 8]>::try_from(rest).ok()?))
}

/// The cache folder: segment files, their index and a lock file, with a size cap.
struct Disk {
    dir: PathBuf,
    cap: u64,
    /// Bytes a segment grows to before the next one starts.
    segment_max: u64,
    /// `None` until opened ([`Disk::ready`]), and when the folder can't be used (another Arke has
    /// it, or it can't be made).
    pack: RwLock<Option<Pack>>,
    opened: OnceLock<()>,
    /// What the segment files hold ([`Pack::bytes`]), for the UI thread, which never waits on
    /// the cache's lock.
    bytes: AtomicU64,
    /// Counts writes and reads, for least recently used; saved with the index.
    tick: AtomicU64,
    trimming: AtomicBool,
    /// Records appended between two saves of the index ([`SAVE_EVERY`]).
    save_every: usize,
    /// One index save at a time ([`Disk::save_index`]).
    saving: Mutex<()>,
    /// Bumped by [`ThumbCache::clear`]; a trim started before it stops.
    generation: AtomicU64,
}

impl Disk {
    fn new(dir: PathBuf, cap: u64) -> Self {
        Self {
            dir,
            cap,
            segment_max: (cap / SEGMENTS).clamp(1, u64::from(u32::MAX / 2)),
            pack: RwLock::new(None),
            opened: OnceLock::new(),
            bytes: AtomicU64::new(0),
            tick: AtomicU64::new(0),
            trimming: AtomicBool::new(false),
            save_every: SAVE_EVERY,
            saving: Mutex::new(()),
            generation: AtomicU64::new(0),
        }
    }

    /// Opens the folder the first time it is called (the others wait for it).
    fn ready(&self) {
        self.opened.get_or_init(|| {
            let pack = self.open();
            *self.pack.write() = pack;
        });
    }

    /// Takes the folder and reads where everything is: the index (about 30 bytes per thumbnail),
    /// then the records appended after it was saved (at most [`SAVE_EVERY`]). Segment files the
    /// index knows aren't opened until read from.
    fn open(&self) -> Option<Pack> {
        if let Err(err) = fs::create_dir_all(&self.dir) {
            log::warn!("thumbnail cache {}: {err}", self.dir.display());
            return None;
        }
        let lock = File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(self.dir.join(LOCK_NAME))
            .ok()?;
        if lock.try_lock().is_err() {
            log::info!("thumbnail cache in use by another Arke: thumbnails stay in memory");
            return None;
        }
        self.drop_old_layout();
        let _ = fs::remove_file(self.dir.join(INDEX_NAME).with_extension("index.tmp"));
        let saved = fs::read(self.dir.join(INDEX_NAME))
            .ok()
            .and_then(|b| parse_index(&b));
        let mut seqs: Vec<u32> = fs::read_dir(&self.dir).map_or_else(
            |_| Vec::new(),
            |d| {
                d.flatten()
                    .filter_map(|e| segment_seq(&e.file_name().to_string_lossy()))
                    .collect()
            },
        );
        seqs.sort_unstable();
        // Above every segment there is, or the index names: a new one never takes an old name.
        let highest = saved
            .as_ref()
            .and_then(|s| s.covered.keys().max().copied())
            .max(seqs.last().copied());
        let mut pack = Pack {
            segments: Vec::with_capacity(seqs.len() + 1),
            slots: HashMap::new(),
            next_seq: highest.map_or(1, |s| s.saturating_add(1)),
            unsaved: 0,
            _lock: lock,
        };
        let mut tick = 0;
        // Segments with records past what the index covers, and their length.
        let mut to_scan = Vec::new();
        for seq in seqs {
            let path = segment_path(&self.dir, seq);
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            let file_len = meta.len();
            let known = saved
                .as_ref()
                .and_then(|s| s.covered.get(&seq).copied())
                .filter(|&(covered, _)| (SEGMENT_HEADER..=file_len).contains(&covered));
            let (len, created, file) = if let Some((covered, created)) = known {
                (covered, created, Arc::new(OnceLock::new()))
            } else {
                // Not in the index (made after it was saved): read all of it.
                let file = File::options().read(true).write(true).open(&path);
                let Some((file, created)) = file
                    .ok()
                    .and_then(|f| segment_created(&f).map(|created| (f, created)))
                else {
                    // Cut short when it was made, or not one of ours: nothing to read in it.
                    let _ = fs::remove_file(&path);
                    continue;
                };
                (
                    SEGMENT_HEADER,
                    created,
                    Arc::new(OnceLock::from(Some(Arc::new(file)))),
                )
            };
            if len < file_len {
                to_scan.push(pack.segments.len());
            }
            tick = tick.max(created);
            pack.segments.push(Segment {
                seq,
                file,
                len,
                created,
            });
        }
        // What the index has, where it is still there.
        for (hash, slot) in saved.map_or_default(|s| s.slots) {
            let inside = pack.segment(slot.seq).is_some_and(|s| {
                u64::from(slot.offset) >= SEGMENT_HEADER
                    && u64::from(slot.offset) + u64::from(slot.len) <= s.len
            });
            if inside {
                tick = tick.max(slot.used.load(Ordering::Relaxed));
                pack.place(hash, slot);
            }
        }
        // Then what was appended after it was saved.
        tick += 1;
        for k in to_scan {
            scan_tail(&mut pack, &self.dir, k, tick);
        }
        self.tick.store(tick + 1, Ordering::Relaxed);
        self.bytes.store(pack.bytes(), Ordering::Relaxed);
        Some(pack)
    }

    /// Deletes earlier versions' folders of one file per thumbnail, in the background (tens of
    /// thousands of files take seconds). They aren't read: that would cost what this saves.
    fn drop_old_layout(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let old: Vec<PathBuf> = entries
            .flatten()
            .filter(|e| {
                e.file_type().is_ok_and(|t| t.is_dir())
                    && is_old_folder(&e.file_name().to_string_lossy())
            })
            .map(|e| e.path())
            .collect();
        if old.is_empty() {
            return;
        }
        let spawned = std::thread::Builder::new()
            .name("thumb-cache-old".into())
            .spawn(move || {
                for dir in old {
                    let _ = fs::remove_dir_all(dir);
                }
            });
        if let Err(err) = spawned {
            log::error!("cannot spawn thread: {err}");
        }
    }

    #[expect(
        clippy::significant_drop_tightening,
        reason = "the locked pack is read to the end of the block"
    )]
    fn read(&self, key: &ThumbKey) -> Option<Vec<u8>> {
        self.ready();
        let key_bytes = key.bytes();
        let hash = crate::hash::fnv1a(&key_bytes);
        let (cell, seq, offset, len) = {
            let guard = self.pack.read();
            let pack = guard.as_ref()?;
            let slot = pack.slots.get(&hash)?;
            slot.used
                .store(self.tick.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
            let segment = pack.segment(slot.seq)?;
            (Arc::clone(&segment.file), slot.seq, slot.offset, slot.len)
        };
        let file = segment_file(&cell, &self.dir, seq)?;
        let mut bytes = vec![0; len as usize];
        read_exact_at(&file, &mut bytes, u64::from(offset)).ok()?;
        let (stored, image) = parse_record(&bytes)?;
        (stored == key_bytes).then(|| image.to_vec())
    }

    /// Appends `image` under `key`; whether the files are over their cap now. A record cut short
    /// by a crash is found at the next start and written over.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the locked pack is read to the end of the block"
    )]
    fn write(&self, key: &ThumbKey, image: &[u8]) -> io::Result<bool> {
        self.ready();
        let key_bytes = key.bytes();
        let record = record(&key_bytes, image).ok_or_else(|| io::Error::other("too big"))?;
        let (over, index) = {
            let mut guard = self.pack.write();
            let pack = guard
                .as_mut()
                .ok_or_else(|| io::Error::other("cache folder not in use"))?;
            let tick = self.tick.fetch_add(1, Ordering::Relaxed);
            self.append(pack, crate::hash::fnv1a(&key_bytes), &record, tick)?;
            pack.unsaved += 1;
            let index = (pack.unsaved >= self.save_every).then(|| {
                pack.unsaved = 0;
                pack.index_bytes()
            });
            let bytes = pack.bytes();
            self.bytes.store(bytes, Ordering::Relaxed);
            (bytes > self.cap, index)
        };
        if let Some(index) = index {
            self.save_index(&index);
        }
        Ok(over)
    }

    /// Appends a whole record, last used at tick `used`, to the newest segment, starting a new
    /// one when it is full. Under the cache's write lock.
    fn append(&self, pack: &mut Pack, hash: u64, record: &[u8], used: u64) -> io::Result<()> {
        let len = record.len() as u64;
        let full = pack
            .segments
            .last()
            .is_none_or(|s| s.len > SEGMENT_HEADER && s.len + len > self.segment_max);
        if full {
            let seq = pack.next_seq;
            let path = segment_path(&self.dir, seq);
            let file = File::options()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)?;
            // Now, not `used`: a kept thumbnail appended again keeps its older tick.
            let created = self.tick.fetch_add(1, Ordering::Relaxed);
            let mut head = [0u8; SEGMENT_HEADER as usize];
            head[..8].copy_from_slice(SEGMENT_MAGIC);
            head[8..].copy_from_slice(&created.to_le_bytes());
            if let Err(err) = write_all_at(&file, &head, 0) {
                drop(file);
                let _ = fs::remove_file(&path);
                return Err(err);
            }
            pack.next_seq = seq.saturating_add(1);
            pack.segments.push(Segment {
                seq,
                file: Arc::new(OnceLock::from(Some(Arc::new(file)))),
                len: SEGMENT_HEADER,
                created,
            });
        }
        let Some(segment) = pack.segments.last_mut() else {
            return Err(io::Error::other("no segment"));
        };
        let offset = u32::try_from(segment.len).map_err(io::Error::other)?;
        let record_len = u32::try_from(record.len()).map_err(io::Error::other)?;
        let file = segment_file(&segment.file, &self.dir, segment.seq)
            .ok_or_else(|| io::Error::other("segment file can't be opened"))?;
        write_all_at(&file, record, segment.len)?;
        segment.len += len;
        let seq = segment.seq;
        pack.slots
            .insert(hash, Slot::new(seq, offset, record_len, used));
        Ok(())
    }

    /// Writes the index ([`Pack::index_bytes`]) through a temporary file. One left behind, or an
    /// index older than the files, only means more records read again at the next start.
    fn save_index(&self, bytes: &[u8]) {
        let _one = self.saving.lock();
        let path = self.dir.join(INDEX_NAME);
        let tmp = path.with_extension("index.tmp");
        let saved = fs::write(&tmp, bytes).and_then(|()| fs::rename(&tmp, &path));
        if let Err(err) = saved {
            log::debug!("thumbnail cache index: {err}");
            let _ = fs::remove_file(&tmp);
        }
    }

    /// The index, if anything changed since it was saved.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the locked pack is read to the end of the block"
    )]
    fn unsaved_index(&self) -> Option<Vec<u8>> {
        let mut guard = self.pack.write();
        let pack = guard.as_mut()?;
        (pack.unsaved > 0).then(|| {
            pack.unsaved = 0;
            pack.index_bytes()
        })
    }

    /// Folders an earlier version's clear moved aside but didn't finish deleting (Arke quit
    /// meanwhile).
    fn remove_leftovers(&self) {
        let (Some(parent), Some(name)) = (self.dir.parent(), self.dir.file_name()) else {
            return;
        };
        let mut prefix = name.to_os_string();
        prefix.push(".old-");
        let prefix = prefix.to_string_lossy().into_owned();
        let Ok(entries) = fs::read_dir(parent) else {
            return;
        };
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }

    /// While the files are over their cap, deletes the oldest segment, after appending again the
    /// thumbnails in it that were used since it filled up (most recently used first, at most half
    /// a segment of them): least recently used go first, as a clock. Down to a segment below the
    /// cap, so it doesn't run again after every write. Reads go on meanwhile; writes wait only
    /// while one segment's kept thumbnails are appended.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the locked pack is read to the end of the block"
    )]
    fn trim(&self) {
        self.ready();
        self.remove_leftovers();
        let generation = self.generation.load(Ordering::Acquire);
        let target = self.cap.saturating_sub(self.segment_max);
        let mut removed_any = false;
        for _ in 0..2 * SEGMENTS {
            let oldest = {
                let guard = self.pack.read();
                let Some(pack) = guard.as_ref() else {
                    break;
                };
                if pack.bytes() <= target || pack.segments.len() < 2 {
                    break;
                }
                let (old, next) = (&pack.segments[0], &pack.segments[1]);
                let mut hot: Vec<(u64, u32, u32, u64)> = pack
                    .slots
                    .iter()
                    .filter_map(|(hash, s)| {
                        let used = s.used.load(Ordering::Relaxed);
                        (s.seq == old.seq && used >= next.created)
                            .then_some((*hash, s.offset, s.len, used))
                    })
                    .collect();
                hot.sort_unstable_by_key(|&(_, _, _, used)| std::cmp::Reverse(used));
                let mut room = self.segment_max / 2;
                hot.retain(|&(_, _, len, _)| {
                    let fits = u64::from(len) <= room;
                    if fits {
                        room -= u64::from(len);
                    }
                    fits
                });
                (old.seq, Arc::clone(&old.file), hot)
            };
            let (seq, cell, hot) = oldest;
            let file = if hot.is_empty() {
                None
            } else {
                segment_file(&cell, &self.dir, seq)
            };
            let mut kept: Vec<(u64, u32, Vec<u8>, u64)> = Vec::with_capacity(hot.len());
            if let Some(file) = &file {
                for &(hash, offset, len, used) in &hot {
                    let mut bytes = vec![0; len as usize];
                    if read_exact_at(file, &mut bytes, u64::from(offset)).is_ok()
                        && parse_record(&bytes).is_some()
                    {
                        kept.push((hash, offset, bytes, used));
                    }
                }
            }
            drop(file);
            drop(cell);
            {
                let mut guard = self.pack.write();
                let Some(pack) = guard.as_mut() else {
                    break;
                };
                if self.generation.load(Ordering::Acquire) != generation {
                    break;
                }
                for (hash, offset, bytes, used) in &kept {
                    // Not if it was written again meanwhile.
                    let same = pack
                        .slots
                        .get(hash)
                        .is_some_and(|s| s.seq == seq && s.offset == *offset);
                    if same && self.append(pack, *hash, bytes, *used).is_err() {
                        break;
                    }
                }
                pack.slots.retain(|_, s| s.seq != seq);
                pack.segments.retain(|s| s.seq != seq);
                pack.unsaved += 1;
                self.bytes.store(pack.bytes(), Ordering::Relaxed);
            }
            removed_any = true;
            if let Err(err) = fs::remove_file(segment_path(&self.dir, seq)) {
                log::debug!("thumbnail cache segment {seq}: {err}");
            }
        }
        if removed_any && let Some(index) = self.unsaved_index() {
            self.save_index(&index);
        }
        self.trimming.store(false, Ordering::Release);
    }
}

/// Reads the records of segment `k` after what is known of it (all of them without an index).
/// A damaged one is passed over; the file is cut after the last good one (what follows is a
/// record cut short by a crash), so the next record is written there.
fn scan_tail(pack: &mut Pack, dir: &Path, k: usize, tick: u64) {
    let Some(segment) = pack.segments.get(k) else {
        return;
    };
    let (seq, from) = (segment.seq, segment.len);
    let Some(file) = segment_file(&segment.file, dir, seq) else {
        return;
    };
    let file_len = file.metadata().map_or(0, |m| m.len());
    let mut reader = BufReader::with_capacity(1 << 16, &*file);
    if io::Seek::seek(&mut reader, io::SeekFrom::Start(from)).is_err() {
        return;
    }
    let mut at = from;
    // Where the last good record ends.
    let mut end = from;
    let mut found = Vec::new();
    loop {
        let mut len = [0u8; 4];
        if reader.read_exact(&mut len).is_err() {
            break;
        }
        let body = u32::from_le_bytes(len);
        let whole = 4 + u64::from(body);
        if body < (RECORD_HEAD - 4) as u32 || body > RECORD_MAX || at + whole > file_len {
            break;
        }
        let mut bytes = vec![0; whole as usize];
        bytes[..4].copy_from_slice(&len);
        if reader.read_exact(&mut bytes[4..]).is_err() {
            break;
        }
        let (Ok(offset), Ok(record_len)) = (u32::try_from(at), u32::try_from(whole)) else {
            break;
        };
        if let Some((key, _)) = parse_record(&bytes) {
            found.push((crate::hash::fnv1a(key), offset, record_len));
            end = at + whole;
        }
        at += whole;
    }
    drop(reader);
    if end < file_len {
        let _ = file.set_len(end);
    }
    if let Some(segment) = pack.segments.get_mut(k) {
        segment.len = end;
    }
    pack.unsaved += found.len();
    for (hash, offset, len) in found {
        pack.place(hash, Slot::new(seq, offset, len, tick));
    }
}

/// Memory and disk cache of compressed thumbnails, shared by the loader threads.
pub struct ThumbCache {
    memory: Mutex<Memory>,
    disk: Option<Arc<Disk>>,
}

impl ThumbCache {
    /// `memory_budget` in bytes of compressed data; `disk`: the cache folder and its cap in bytes
    /// (`None`: memory only). Nothing on disk is touched until it is first needed.
    pub fn new(memory_budget: usize, disk: Option<(PathBuf, u64)>) -> Self {
        Self {
            memory: Mutex::new(Memory {
                map: HashMap::new(),
                bytes: 0,
                budget: memory_budget,
                tick: 0,
            }),
            disk: disk.map(|(dir, cap)| Arc::new(Disk::new(dir, cap))),
        }
    }

    /// Compressed thumbnail in memory, without touching the disk (cheap enough for the UI thread).
    pub fn in_memory(&self, key: &ThumbKey) -> Option<Arc<[u8]>> {
        self.memory.lock().get(key)
    }

    /// Whether the thumbnail of `key` is kept, in memory or in the cache folder, as far as can be
    /// told without touching the disk or waiting (the UI thread may ask): the folder's index once
    /// it was opened, and not while a write holds it. A record found damaged when it is read is a
    /// miss then; a key whose hash another one's matches reads as kept, and is then made.
    pub fn holds(&self, key: &ThumbKey) -> bool {
        if self.memory.lock().map.contains_key(key) {
            return true;
        }
        let Some(disk) = &self.disk else {
            return false;
        };
        if disk.opened.get().is_none() {
            return false;
        }
        let hash = crate::hash::fnv1a(&key.bytes());
        disk.pack.try_read().is_some_and(|pack| {
            pack.as_ref()
                .is_some_and(|pack| pack.slots.contains_key(&hash))
        })
    }

    /// Bytes of compressed thumbnails held in memory.
    pub fn memory_bytes(&self) -> usize {
        self.memory.lock().bytes
    }

    /// Frees the memory layer and keeps the cache folder, so thumbnails come back from disk.
    pub fn release_memory(&self) {
        self.memory.lock().release();
    }

    /// The thumbnail from memory, else from disk, else made by `source` and stored in both. On a
    /// background thread (it may read the disk and decode).
    pub fn load(
        &self,
        key: &ThumbKey,
        source: impl FnOnce() -> Option<Thumbnail>,
    ) -> Option<Thumbnail> {
        if let Some(thumb) = self.in_memory(key).and_then(|bytes| decode(&bytes)) {
            return Some(thumb);
        }
        if let Some(disk) = &self.disk
            && let Some(bytes) = disk.read(key)
            && let Some(thumb) = decode(&bytes)
        {
            self.memory.lock().insert(key.clone(), bytes.into());
            return Some(thumb);
        }
        let thumb = source()?;
        if let Some(bytes) = encode(&thumb) {
            if let Some(disk) = &self.disk {
                Self::store(disk, key, &bytes);
            }
            self.memory.lock().insert(key.clone(), bytes.into());
        }
        Some(thumb)
    }

    /// A small record that isn't a picture (a photo's size and day for the photo wall,
    /// [`crate::photo_meta`]), kept by the same rules: from memory, else from disk, else made by
    /// `source` and stored in both. Its key's `px` must be one no thumbnail is decoded at. On a
    /// background thread (it may read the disk).
    pub fn load_record(
        &self,
        key: &ThumbKey,
        source: impl FnOnce() -> Option<Vec<u8>>,
    ) -> Option<Arc<[u8]>> {
        if let Some(bytes) = self.in_memory(key) {
            return Some(bytes);
        }
        if let Some(disk) = &self.disk
            && let Some(bytes) = disk.read(key)
        {
            let bytes: Arc<[u8]> = bytes.into();
            self.memory.lock().insert(key.clone(), Arc::clone(&bytes));
            return Some(bytes);
        }
        let bytes: Arc<[u8]> = source()?.into();
        if let Some(disk) = &self.disk {
            Self::store(disk, key, &bytes);
        }
        self.memory.lock().insert(key.clone(), Arc::clone(&bytes));
        Some(bytes)
    }

    fn store(disk: &Arc<Disk>, key: &ThumbKey, bytes: &[u8]) {
        match disk.write(key, bytes) {
            Ok(true) => Self::trim_in_background(disk),
            Ok(false) => {}
            Err(err) => log::debug!("thumbnail cache write: {err}"),
        }
    }

    fn trim_in_background(disk: &Arc<Disk>) {
        if disk.trimming.swap(true, Ordering::AcqRel) {
            return;
        }
        let disk = Arc::clone(disk);
        let spawned = std::thread::Builder::new()
            .name("thumb-cache-trim".into())
            .spawn(move || disk.trim());
        if let Err(err) = spawned {
            log::error!("cannot spawn thread: {err}");
        }
    }

    /// Bytes the cache files use; opens them the first time (call off the UI thread).
    pub fn disk_bytes(&self) -> u64 {
        let Some(disk) = &self.disk else {
            return 0;
        };
        disk.ready();
        disk.bytes.load(Ordering::Relaxed)
    }

    /// Bytes the cache files use if they were opened already; never touches the disk (UI thread).
    pub fn counted_disk_bytes(&self) -> Option<u64> {
        let disk = self.disk.as_ref()?;
        disk.opened.get()?;
        Some(disk.bytes.load(Ordering::Relaxed))
    }

    /// Opens the cache files in the background, trimming them if they are over the cap (at
    /// startup, so Settings can show their size, a smaller cap applies, and the first thumbnail
    /// doesn't wait for the index).
    pub fn count_in_background(&self) {
        if let Some(disk) = &self.disk {
            Self::trim_in_background(disk);
        }
    }

    /// Empties memory and the cache files.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the locked pack is read to the end of the block"
    )]
    pub fn clear(&self) -> io::Result<()> {
        self.memory.lock().clear();
        let Some(disk) = &self.disk else {
            return Ok(());
        };
        disk.ready();
        disk.generation.fetch_add(1, Ordering::AcqRel);
        let old: Vec<u32> = {
            let mut guard = disk.pack.write();
            let Some(pack) = guard.as_mut() else {
                return Ok(());
            };
            pack.slots.clear();
            pack.unsaved = 0;
            disk.bytes.store(0, Ordering::Relaxed);
            pack.segments.drain(..).map(|s| s.seq).collect()
        };
        // The index first: one left behind would point into the segments made after this.
        let mut result = remove_if_there(&disk.dir.join(INDEX_NAME));
        for seq in old {
            let removed = remove_if_there(&segment_path(&disk.dir, seq));
            if result.is_ok() {
                result = removed;
            }
        }
        result
    }

    /// The cache folder (`None`: memory only).
    pub fn dir(&self) -> Option<&Path> {
        self.disk.as_ref().map(|d| d.dir.as_path())
    }
}

fn remove_if_there(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    struct TempDir(
        PathBuf,
        #[expect(dead_code, reason = "held for its Drop, which deletes the folder")]
        tempfile::TempDir,
    );

    impl TempDir {
        fn new(tag: &str) -> Self {
            let guard = tempfile::Builder::new()
                .prefix(&format!("arke-thumbcache-{tag}-"))
                .tempdir()
                .unwrap();
            Self(guard.path().to_path_buf(), guard)
        }
    }

    fn key(name: &str, px: u32) -> ThumbKey {
        ThumbKey {
            path: PathBuf::from(format!(r"C:\pics\{name}")),
            modified: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            size: 1234,
            px,
        }
    }

    /// A smooth gradient, like a photo (noise would compress badly and isn't what thumbnails are).
    fn photo(w: u32, h: u32, alpha: u8) -> Thumbnail {
        let mut rgba = Vec::new();
        for y in 0..h {
            for x in 0..w {
                rgba.extend_from_slice(&[(x * 255 / w) as u8, (y * 255 / h) as u8, 128, alpha]);
            }
        }
        Thumbnail {
            width: w,
            height: h,
            rgba,
        }
    }

    /// The cache files at `dir`, never saving the index (tests that want it set `save_every`).
    fn disk(dir: &Path, cap: u64) -> Disk {
        let mut disk = Disk::new(dir.to_path_buf(), cap);
        disk.save_every = usize::MAX;
        disk
    }

    /// Segment files in `dir`.
    fn segments_in(dir: &Path) -> usize {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| segment_seq(&e.file_name().to_string_lossy()).is_some())
            .count()
    }

    #[test]
    fn opaque_thumbnails_become_small_jpegs() {
        let thumb = photo(192, 128, 255);
        let bytes = encode(&thumb).unwrap();
        assert!(bytes.starts_with(&[0xFF, 0xD8]), "JPEG");
        assert!(bytes.len() < thumb.rgba.len() / 10, "{} bytes", bytes.len());
        let back = decode(&bytes).unwrap();
        assert_eq!((back.width, back.height), (192, 128));
        assert!(back.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    }

    #[test]
    fn transparent_thumbnails_stay_exact() {
        let thumb = photo(64, 48, 100);
        let bytes = encode(&thumb).unwrap();
        assert!(bytes.starts_with(b"RIFF"), "WebP");
        assert_eq!(decode(&bytes).unwrap(), thumb);
    }

    #[test]
    fn a_second_load_comes_from_memory_and_then_from_disk() {
        let tmp = TempDir::new("layers");
        let cache = ThumbCache::new(1 << 20, Some((tmp.0.clone(), 1 << 20)));
        let k = key("a.jpg", 192);
        let made = cache.load(&k, || Some(photo(192, 128, 255))).unwrap();
        assert_eq!((made.width, made.height), (192, 128));
        // Memory: the source isn't asked again.
        assert!(cache.in_memory(&k).is_some());
        assert!(cache.load(&k, || panic!("decoded again")).is_some());
        // A new process (empty memory) reads it from disk, once the first one let go of it.
        drop(cache);
        let fresh = ThumbCache::new(1 << 20, Some((tmp.0, 1 << 20)));
        assert!(fresh.in_memory(&k).is_none());
        let from_disk = fresh.load(&k, || panic!("decoded again")).unwrap();
        assert_eq!((from_disk.width, from_disk.height), (192, 128));
        assert!(fresh.in_memory(&k).is_some());
    }

    /// What is kept is told without reading the disk: in memory, or in the folder's index once it
    /// was opened; another size or an edited file isn't.
    #[test]
    fn what_is_kept_is_told_without_reading_the_disk() {
        let tmp = TempDir::new("holds");
        let cache = ThumbCache::new(1 << 20, Some((tmp.0.clone(), 1 << 20)));
        let k = key("a.jpg", 192);
        assert!(!cache.holds(&k), "nothing kept yet");
        cache.load(&k, || Some(photo(192, 128, 255))).unwrap();
        assert!(cache.holds(&k), "in memory");
        assert!(!cache.holds(&key("a.jpg", 256)), "another size");
        // A new process: the folder isn't opened until a thumbnail is read or made.
        drop(cache);
        let fresh = ThumbCache::new(1 << 20, Some((tmp.0, 1 << 20)));
        assert!(!fresh.holds(&k), "the folder isn't opened to tell");
        assert!(fresh.load(&key("b.jpg", 192), || None).is_none());
        assert!(fresh.holds(&k), "in the folder's index");
        assert!(fresh.in_memory(&k).is_none(), "and not read for it");
        let mut edited = k;
        edited.size += 1;
        assert!(!fresh.holds(&edited), "an edited file");
    }

    #[test]
    fn an_edited_file_or_another_size_is_a_miss() {
        let tmp = TempDir::new("keys");
        let cache = ThumbCache::new(1 << 20, Some((tmp.0, 1 << 20)));
        let k = key("a.jpg", 192);
        cache.load(&k, || Some(photo(32, 32, 255)));
        let mut edited = k.clone();
        edited.size += 1;
        let mut bigger = k;
        bigger.px = 256;
        for other in [edited, bigger] {
            let mut asked = false;
            cache.load(&other, || {
                asked = true;
                Some(photo(32, 32, 255))
            });
            assert!(asked, "{other:?}");
        }
    }

    #[test]
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the locked pack is read to the end of the block"
    )]
    fn a_record_of_another_key_reads_as_a_miss() {
        let tmp = TempDir::new("collision");
        let disk = disk(&tmp.0, 1 << 20);
        let (a, b) = (key("a.jpg", 192), key("b.jpg", 192));
        disk.write(&a, b"image").unwrap();
        // Pretend b hashes to a's record.
        {
            let mut guard = disk.pack.write();
            let pack = guard.as_mut().unwrap();
            let s = &pack.slots[&crate::hash::fnv1a(&a.bytes())];
            let same = Slot::new(s.seq, s.offset, s.len, 0);
            pack.slots.insert(crate::hash::fnv1a(&b.bytes()), same);
        }
        assert_eq!(disk.read(&b), None);
        disk.write(&b, b"other").unwrap();
        assert_eq!(disk.read(&b).as_deref(), Some(&b"other"[..]));
        assert_eq!(disk.read(&a).as_deref(), Some(&b"image"[..]));
    }

    /// A record cut short (a crash while writing) reads as a miss and the next one is written
    /// where it started; one damaged later reads as a miss, and those after it are still found.
    #[test]
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the locked pack is read to the end of the block"
    )]
    fn cut_or_damaged_records_read_as_misses() {
        let tmp = TempDir::new("damage");
        let (a, b, c) = (key("a.jpg", 192), key("b.jpg", 192), key("c.jpg", 192));
        let path = {
            let disk = disk(&tmp.0, 1 << 20);
            disk.write(&a, b"aaaa").unwrap();
            disk.write(&b, b"bbbb").unwrap();
            let guard = disk.pack.read();
            let pack = guard.as_ref().unwrap();
            assert_eq!(pack.segments.len(), 1);
            segment_path(&tmp.0, pack.segments[0].seq)
        };
        // Part of a record at the end, as a crash leaves it.
        let good = fs::metadata(&path).unwrap().len();
        let part = record(&c.bytes(), b"cccc").unwrap();
        let file = File::options().write(true).open(&path).unwrap();
        write_all_at(&file, &part[..20], good).unwrap();
        drop(file);
        {
            let disk = disk(&tmp.0, 1 << 20);
            assert_eq!(disk.read(&a).as_deref(), Some(&b"aaaa"[..]));
            assert_eq!(disk.read(&b).as_deref(), Some(&b"bbbb"[..]));
            assert_eq!(disk.read(&c), None);
            assert_eq!(
                fs::metadata(&path).unwrap().len(),
                good,
                "the part is cut off"
            );
            disk.write(&c, b"cccc").unwrap();
        }
        // A byte of b's image changes on disk.
        let at = fs::read(&path)
            .unwrap()
            .windows(4)
            .position(|w| w == b"bbbb")
            .unwrap();
        let file = File::options().write(true).open(&path).unwrap();
        write_all_at(&file, b"x", at as u64).unwrap();
        drop(file);
        let disk = disk(&tmp.0, 1 << 20);
        assert_eq!(disk.read(&a).as_deref(), Some(&b"aaaa"[..]));
        assert_eq!(disk.read(&b), None, "its checksum doesn't hold");
        assert_eq!(disk.read(&c).as_deref(), Some(&b"cccc"[..]));
    }

    /// The index is saved now and then; a restart reads it and then only the records after it,
    /// and finds every thumbnail either way, also with the index damaged or gone.
    #[test]
    fn a_restart_finds_everything_with_or_without_the_index() {
        let tmp = TempDir::new("index");
        let keys: Vec<ThumbKey> = (0..10).map(|i| key(&format!("{i}.jpg"), 192)).collect();
        let image = |i: usize| format!("image {i}").into_bytes();
        let open = || {
            let mut disk = Disk::new(tmp.0.clone(), 1 << 20);
            disk.save_every = 4;
            disk
        };
        {
            let disk = open();
            for (i, k) in keys.iter().enumerate() {
                disk.write(k, &image(i)).unwrap();
            }
        }
        let index = tmp.0.join(INDEX_NAME);
        let saved = parse_index(&fs::read(&index).unwrap()).unwrap();
        assert_eq!(saved.slots.len(), 8, "saved after the 4th and the 8th");
        let all_there = |disk: Disk| {
            for (i, k) in keys.iter().enumerate() {
                assert_eq!(disk.read(k), Some(image(i)), "{i}");
            }
        };
        all_there(open());
        // Damaged, then gone: every segment is read again.
        let mut bytes = fs::read(&index).unwrap();
        bytes[10] ^= 1;
        fs::write(&index, &bytes).unwrap();
        all_there(open());
        fs::remove_file(&index).unwrap();
        all_there(open());
    }

    /// Over the cap, the oldest segment goes, but what in it was used since it filled up is kept.
    #[test]
    fn the_oldest_segment_goes_first_but_what_was_used_stays() {
        let tmp = TempDir::new("trim");
        // Segments of 2,500 bytes: two records of 1,060 each.
        let disk = disk(&tmp.0, 2_500 * SEGMENTS);
        let keys: Vec<ThumbKey> = (0..SEGMENTS * 2 + 16)
            .map(|i| key(&format!("{i:03}.jpg"), 192))
            .collect();
        let image = vec![7u8; 1000];
        let mut over = false;
        for (i, k) in keys.iter().enumerate() {
            over |= disk.write(k, &image).unwrap();
            // Used again after the next segment started.
            if i == 2 {
                assert!(disk.read(&keys[0]).is_some());
            }
        }
        assert!(over);
        assert!(disk.bytes.load(Ordering::Relaxed) > disk.cap);
        disk.trimming.store(true, Ordering::Release);
        disk.trim();
        let after = disk.bytes.load(Ordering::Relaxed);
        assert!(after <= disk.cap - disk.segment_max, "{after}");
        assert_eq!(after, disk.pack.read().as_ref().unwrap().bytes());
        assert!(
            disk.read(&keys[0]).is_some(),
            "used since its segment filled up"
        );
        assert!(disk.read(&keys[1]).is_none(), "the least recently used");
        assert!(disk.read(keys.last().unwrap()).is_some());
        assert!(!disk.trimming.load(Ordering::Acquire));
        assert_eq!(
            segments_in(&tmp.0),
            disk.pack.read().as_ref().unwrap().segments.len(),
            "the files of the segments that went are gone"
        );
        // A restart sees the same.
        drop(disk);
        let disk = self::disk(&tmp.0, 2_500 * SEGMENTS);
        assert!(disk.read(&keys[0]).is_some());
        assert!(disk.read(&keys[1]).is_none());
    }

    /// One Arke at a time: a second one keeps thumbnails in memory and leaves the files alone.
    #[test]
    fn a_second_arke_leaves_the_folder_alone() {
        let tmp = TempDir::new("lock");
        let first = ThumbCache::new(1 << 20, Some((tmp.0.clone(), 1 << 20)));
        let k = key("a.jpg", 192);
        first.load(&k, || Some(photo(64, 64, 255)));
        let second = ThumbCache::new(1 << 20, Some((tmp.0.clone(), 1 << 20)));
        let mut asked = false;
        let made = second.load(&k, || {
            asked = true;
            Some(photo(64, 64, 255))
        });
        assert!(
            made.is_some() && asked,
            "not read from the first one's files"
        );
        assert!(second.in_memory(&k).is_some());
        assert_eq!(second.disk_bytes(), 0);
        assert!(first.disk_bytes() > 0);
        drop((first, second));
        let third = ThumbCache::new(1 << 20, Some((tmp.0, 1 << 20)));
        assert!(third.load(&k, || panic!("decoded again")).is_some());
    }

    /// Earlier versions' folders of one file per thumbnail are deleted, not read.
    #[test]
    fn earlier_versions_files_are_deleted() {
        let tmp = TempDir::new("old");
        let old = tmp.0.join("ab");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("ab12cd34ef567890"), b"ARKT1").unwrap();
        let other = tmp.0.join("notes");
        fs::create_dir_all(&other).unwrap();
        let cache = ThumbCache::new(1 << 20, Some((tmp.0, 1 << 20)));
        assert_eq!(cache.disk_bytes(), 0);
        let start = std::time::Instant::now();
        while old.exists() {
            assert!(start.elapsed() < Duration::from_secs(5), "still there");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(other.exists(), "only the cache's own folders");
    }

    #[test]
    fn memory_drops_the_least_recently_used_first() {
        let cache = ThumbCache::new(1000, None);
        let (a, b, c) = (key("a", 1), key("b", 1), key("c", 1));
        cache.memory.lock().insert(a.clone(), vec![0; 400].into());
        cache.memory.lock().insert(b.clone(), vec![0; 400].into());
        // Using a makes b the oldest.
        assert!(cache.in_memory(&a).is_some());
        cache.memory.lock().insert(c.clone(), vec![0; 400].into());
        assert!(cache.in_memory(&a).is_some());
        assert!(cache.in_memory(&b).is_none());
        assert!(cache.in_memory(&c).is_some());
        assert!(cache.memory.lock().bytes <= 900);
    }

    #[test]
    fn writes_count_toward_the_cap() {
        let tmp = TempDir::new("count");
        let cache = ThumbCache::new(1 << 20, Some((tmp.0, 1 << 20)));
        assert_eq!(cache.counted_disk_bytes(), None, "not opened yet");
        assert_eq!(cache.disk_bytes(), 0);
        assert_eq!(cache.counted_disk_bytes(), Some(0));
        let k = key("a.jpg", 192);
        cache.load(&k, || Some(photo(64, 64, 255)));
        let one = cache.disk_bytes();
        assert!(one > SEGMENT_HEADER);
        assert_eq!(cache.counted_disk_bytes(), Some(one));
        // Written again: the newer record is read; the older one's room goes with its segment.
        cache.memory.lock().clear();
        let disk = Arc::clone(cache.disk.as_ref().unwrap());
        let bytes = encode(&photo(32, 32, 255)).unwrap();
        ThumbCache::store(&disk, &k, &bytes);
        assert!(cache.disk_bytes() > one);
        assert_eq!(disk.read(&k), Some(bytes));
    }

    #[test]
    fn clear_empties_memory_and_the_files() {
        let tmp = TempDir::new("clear");
        let cache = ThumbCache::new(1 << 20, Some((tmp.0.clone(), 1 << 20)));
        let k = key("a.jpg", 192);
        cache.load(&k, || Some(photo(64, 64, 255)));
        assert!(cache.disk_bytes() > 0);
        cache.clear().unwrap();
        assert_eq!(
            cache.counted_disk_bytes(),
            Some(0),
            "counted as empty at once"
        );
        assert!(cache.in_memory(&k).is_none());
        assert_eq!(segments_in(&tmp.0), 0);
        assert!(!tmp.0.join(INDEX_NAME).exists());
        let mut asked = false;
        cache.load(&k, || {
            asked = true;
            Some(photo(64, 64, 255))
        });
        assert!(asked);
        assert_eq!(segments_in(&tmp.0), 1, "written again");
        // Clearing an empty cache is fine.
        cache.clear().unwrap();
        cache.clear().unwrap();
        assert_eq!(ThumbCache::new(1, None).clear().ok(), Some(()));
    }

    /// What an earlier version's clear left when Arke quit before its background delete ended.
    #[test]
    fn a_clear_cut_short_by_an_earlier_version_is_finished() {
        let tmp = TempDir::new("leftover");
        let aside = tmp.0.join("thumbs.old-123-456");
        fs::create_dir_all(aside.join("ab")).unwrap();
        let unrelated = tmp.0.join("thumbs-notes");
        fs::create_dir_all(&unrelated).unwrap();
        let cache = ThumbCache::new(1 << 20, Some((tmp.0.join("thumbs"), 1 << 20)));
        let disk = Arc::clone(cache.disk.as_ref().unwrap());
        disk.trimming.store(true, Ordering::Release);
        disk.trim();
        assert!(!aside.exists());
        assert!(unrelated.exists(), "only the cache's own leftovers");
    }

    /// Disk speed of the cache through its public calls only, so the same test runs on every
    /// branch and runs compare (`cargo test --release -p arke-core -- --ignored --nocapture
    /// thumb_cache_disk_speed`): 5,000 thumbnails of a photo written, then a fresh cache (a new
    /// start) counts its files and reads them all back. With the memory layer off, what differs
    /// between branches is the disk: encoding and decoding alone are timed too, to subtract. The
    /// folder is made under `%TEMP%` (`ARKE_THUMB_BENCH_DIR` for another disk) and removed.
    #[test]
    #[ignore = "benchmark; run manually"]
    #[expect(
        clippy::print_stdout,
        reason = "a benchmark run by hand prints its timings"
    )]
    fn thumb_cache_disk_speed() {
        const COUNT: usize = 5000;
        let base =
            std::env::var_os("ARKE_THUMB_BENCH_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
        let guard = tempfile::Builder::new()
            .prefix("arke-thumb-bench-")
            .tempdir_in(&base)
            .unwrap();
        let dir = guard.path().join("thumbs");
        let keys: Vec<ThumbKey> = (0..COUNT)
            .map(|i| key(&format!("{i:05}.jpg"), 192))
            .collect();
        let thumb = photo(192, 128, 255);
        let per = |d: std::time::Duration| d / COUNT as u32;

        let cache = ThumbCache::new(0, Some((dir.clone(), 1 << 30)));
        let t = std::time::Instant::now();
        for k in &keys {
            cache.load(k, || Some(thumb.clone()));
        }
        let write = t.elapsed();
        drop(cache);

        let t = std::time::Instant::now();
        let fresh = ThumbCache::new(0, Some((dir, 1 << 30)));
        let bytes = fresh.disk_bytes();
        let open = t.elapsed();
        let t = std::time::Instant::now();
        let hits = keys
            .iter()
            .filter(|k| fresh.load(k, || None).is_some())
            .count();
        let read = t.elapsed();

        let t = std::time::Instant::now();
        let mut encoded = Vec::new();
        for _ in 0..COUNT {
            encoded = encode(&thumb).unwrap();
        }
        let encoding = t.elapsed();
        let t = std::time::Instant::now();
        for _ in 0..COUNT {
            std::hint::black_box(decode(&encoded));
        }
        let decoding = t.elapsed();
        println!(
            "{COUNT} thumbnails of {} bytes: write {write:.2?} ({:.1?} each, encoding {:.1?} of \
             it), new start counts {bytes} bytes in {open:.2?}, read {hits} in {read:.2?} \
             ({:.1?} each, decoding {:.1?} of it)",
            encoded.len(),
            per(write),
            per(encoding),
            per(read),
            per(decoding),
        );
        drop(fresh);
    }

    #[test]
    fn a_failed_source_stores_nothing() {
        let tmp = TempDir::new("fail");
        let cache = ThumbCache::new(1 << 20, Some((tmp.0, 1 << 20)));
        assert_eq!(cache.load(&key("broken.jpg", 192), || None), None);
        assert_eq!(cache.disk_bytes(), 0);
    }
}
