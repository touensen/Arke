// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The saved index file: writing it, mapping it back without copying (validated on open), and
//! reading just its header.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::storage::{Column, NAME_CHUNK, Names, entry_name};
use super::{Index, MAX_ITEMS, NO_PARENT, Node, SKIPPED_WORDS};
use crate::journal::Cursor;

/// File format magic (a version mismatch fails to load and we just rebuild). 7 (0.10): 8-byte
/// nodes with the flags in the parent's top bits, each distinct name once with its char mask and
/// length, 4-byte sizes with the few of 4 GiB - 1 and more in a table of their own (see
/// [`Index::write_to`]).
/// 8 (0.11): the pruned bit on a file marks a cloud placeholder ([`FLAG_CLOUD`]); an index of 7
/// doesn't know them, so it is rebuilt. Names with Han characters carry their pinyin spellings
/// in the pool (#217, [`SPELLED`]), and the folders the rules skip have their totals when the
/// index was built from a listing (`skipped_ids`).
///
/// 9 (0.14.1): the columns of 8, then an extension area (see [`Index::write_to`]) that later
/// versions add to without a new format: a reader passes over the tags it doesn't know. 8 is
/// still read, so a saved index of 0.14 isn't rebuilt; the next save writes 9.
///
/// [`FLAG_CLOUD`]: super::FLAG_CLOUD
/// [`SPELLED`]: super::storage::SPELLED
pub(super) const MAGIC: &[u8; 8] = b"ARKEIDX9";
/// Format 8, read only.
const MAGIC_V8: &[u8; 8] = b"ARKEIDX8";

/// Extension tags this version writes ([`Index::extension`]).
pub mod tags {
    /// The rules the index follows (exclusions, build folders, default exclusions added back),
    /// as the index service keeps them.
    pub const RULES: u32 = 1;
}

impl Index {
    /// Writes to `w`. Format (little-endian): header (version, build time, roots, journal
    /// positions, name pool length, item count, big size count, name count, name mark count,
    /// skipped folder count), then each column contiguous and 8-aligned: the name pool (each
    /// distinct name once, with its char mask and length, see [`pool_entry`]), nodes (8 bytes,
    /// same as in-memory `Node`), sizes (4 bytes), mtimes, the ids and 8-byte sizes of the items
    /// of 4 GiB - 1 and more, the name marks, the attribute bytes, and the ids and totals of the
    /// skipped folders ([`SKIPPED_WORDS`] 8-byte words each). That lets [`Index::open`] map the
    /// file without copying. Then the extension area, 8-aligned: a count (`u32`, then 4 bytes of
    /// padding), and per extension its tag (`u32`, padding), length (`u64`) and bytes, each
    /// 8-aligned.
    ///
    /// [`pool_entry`]: super::storage::pool_entry
    pub fn write_to(&self, w: &mut impl Write) -> io::Result<()> {
        let mut w = Counting::new(w);
        self.head().put(&mut w)?;
        w.put(self.names.as_bytes())?;
        w.align()?;
        let mut buf = Vec::with_capacity(PIECE);
        w.column(&mut buf, self.nodes.iter().copied())?;
        w.column(&mut buf, self.sizes.iter().copied())?;
        w.column(&mut buf, self.mtimes.iter().copied())?;
        w.column(&mut buf, self.big_ids.iter().copied())?;
        w.column(&mut buf, self.big_sizes.iter().copied())?;
        w.column(&mut buf, self.name_marks.iter().copied())?;
        w.column(&mut buf, self.attrs.iter().copied())?;
        w.column(&mut buf, self.skipped_ids.iter().copied())?;
        w.column(&mut buf, self.skipped.iter().copied())?;
        put_extensions(&mut w, &self.extensions)
    }

    /// The header [`Self::write_to`] writes for this index.
    fn head(&self) -> Head<'_> {
        Head {
            built_at: self.built_at,
            skipped_build_dirs: self.skipped_build_dirs,
            excluded_hash: self.excluded_hash,
            roots: &self.roots,
            cursors: &self.cursors,
            names_len: self.names.len(),
            count: self.nodes.len(),
            big_count: self.big_ids.len(),
            name_count: self.name_count,
            mark_count: self.name_marks.len(),
            skipped_count: self.skipped_ids.len(),
        }
    }

    /// Bytes [`Self::write_to`] writes.
    pub fn file_len(&self) -> usize {
        self.head().file_len(&self.extensions)
    }

    /// The bytes of extension `tag` of the saved file it was read from (or set since).
    pub fn extension(&self, tag: u32) -> Option<&[u8]> {
        self.extensions
            .iter()
            .find(|(t, _)| *t == tag)
            .map(|(_, bytes)| bytes.as_slice())
    }

    /// Sets extension `tag`, written with the index next time it is saved.
    pub fn set_extension(&mut self, tag: u32, bytes: Vec<u8>) {
        match self.extensions.iter_mut().find(|(t, _)| *t == tag) {
            Some(slot) => slot.1 = bytes,
            None => self.extensions.push((tag, bytes)),
        }
    }

    /// Reads from `r` into memory (a copy; used by tests and when mapping fails).
    pub fn read_from(r: &mut impl Read) -> io::Result<Self> {
        let mut bytes = Vec::new();
        r.read_to_end(&mut bytes)?;
        let layout = Layout::parse(&bytes)?;
        let le32 = |at: usize| {
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let le64 = |at: usize| {
            let mut b = [0u8; 8];
            b.copy_from_slice(&bytes[at..at + 8]);
            u64::from_le_bytes(b)
        };
        let names = std::str::from_utf8(&bytes[layout.names..layout.names + layout.names_len])
            .map_err(|_not_utf8| bad_format())?
            .to_string();
        let count = layout.count;
        let mut nodes = Vec::with_capacity(count);
        let mut sizes = Vec::with_capacity(count);
        let mut mtimes = Vec::with_capacity(count);
        let attrs = bytes[layout.attrs..layout.attrs + count].to_vec();
        for i in 0..count {
            let at = layout.nodes + i * 8;
            nodes.push(Node {
                up: le32(at),
                name: le32(at + 4),
            });
            sizes.push(le32(layout.sizes + i * 4));
            mtimes.push(le32(layout.mtimes + i * 4));
        }
        let big_ids: Vec<u32> = (0..layout.big_count)
            .map(|k| le32(layout.big_ids + k * 4))
            .collect();
        let big_sizes: Vec<u64> = (0..layout.big_count)
            .map(|k| le64(layout.big_sizes + k * 8))
            .collect();
        let name_marks: Vec<u32> = (0..layout.mark_count)
            .map(|k| le32(layout.name_marks + k * 4))
            .collect();
        let skipped_ids: Vec<u32> = (0..layout.skipped_count)
            .map(|k| le32(layout.skipped_ids + k * 4))
            .collect();
        let skipped: Vec<u64> = (0..layout.skipped_count * SKIPPED_WORDS)
            .map(|k| le64(layout.skipped + k * 8))
            .collect();
        validate(&nodes, names.as_bytes(), &name_marks, layout.name_count)?;
        validate_big(&big_ids, count)?;
        validate_big(&skipped_ids, count)?;
        let extensions = layout.extensions_of(&bytes);
        Ok(Self {
            extensions,
            roots: layout.roots,
            nodes: Column::Owned(nodes),
            sizes: Column::Owned(sizes),
            big_ids: Column::Owned(big_ids),
            big_sizes: Column::Owned(big_sizes),
            mtimes: Column::Owned(mtimes),
            attrs: Column::Owned(attrs),
            skipped_ids: Column::Owned(skipped_ids),
            skipped: Column::Owned(skipped),
            names: Names::Owned(names),
            name_marks: Column::Owned(name_marks),
            name_count: layout.name_count,
            built_at: layout.built_at,
            cursors: layout.cursors,
            skipped_build_dirs: layout.skipped_build_dirs,
            excluded_hash: layout.excluded_hash,
            dedup: None,
            children: None,
            since: super::gone::Since::default(),
            base: None,
        })
    }

    /// Maps the saved file read-only instead of copying it. Under memory pressure the OS can drop
    /// these pages and reread them from the file, with nothing going to the page file. The whole
    /// file is validated on open (ranges, encoding), so later reads stay in checked bounds.
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::open_with(path, |_| {})
    }

    /// [`Index::open`] that first hands `ahead` the mapping, before validating it, so a thread
    /// started there can read the file in with a few large reads ([`Readahead::run`]) while
    /// validation and the first search would otherwise wait on it page by page.
    pub fn open_with(path: &Path, ahead: impl FnOnce(Readahead)) -> io::Result<Self> {
        let file = std::fs::File::open(path)?;
        // SAFETY: Read-only mapping. Only Arke writes this file, and a new index is always written
        // to the other file (see index_service), so the mapped one never changes underneath us.
        let map = Arc::new(unsafe { memmap2::Mmap::map(&file)? });
        Self::from_map(map, ahead)
    }

    /// An index over `map`, the bytes of a saved file (mapped from one, or written into memory by
    /// a merge, [`Self::merged`]), validated as [`Self::open_with`] says.
    pub(super) fn from_map(
        map: Arc<memmap2::Mmap>,
        ahead: impl FnOnce(Readahead),
    ) -> io::Result<Self> {
        let layout = Layout::parse(&map)?;
        ahead(Readahead(Arc::clone(&map)));
        // The mapping starts on a page boundary and columns are 8-aligned, so typed slices are
        // aligned.
        let names = Names::Mapped {
            map: Arc::clone(&map),
            offset: layout.names,
            len: layout.names_len,
        };
        let column = |offset: usize| (Arc::clone(&map), offset, layout.count);
        let (m, o, n) = column(layout.nodes);
        let nodes: Column<Node> = Column::Mapped {
            map: m,
            offset: o,
            len: n,
        };
        let (m, o, n) = column(layout.sizes);
        let sizes: Column<u32> = Column::Mapped {
            map: m,
            offset: o,
            len: n,
        };
        let big_ids: Column<u32> = Column::Mapped {
            map: Arc::clone(&map),
            offset: layout.big_ids,
            len: layout.big_count,
        };
        let big_sizes: Column<u64> = Column::Mapped {
            map: Arc::clone(&map),
            offset: layout.big_sizes,
            len: layout.big_count,
        };
        let (m, o, n) = column(layout.mtimes);
        let mtimes: Column<u32> = Column::Mapped {
            map: m,
            offset: o,
            len: n,
        };
        let (m, o, n) = column(layout.attrs);
        let attrs: Column<u8> = Column::Mapped {
            map: m,
            offset: o,
            len: n,
        };
        let name_marks: Column<u32> = Column::Mapped {
            map: Arc::clone(&map),
            offset: layout.name_marks,
            len: layout.mark_count,
        };
        let skipped_ids: Column<u32> = Column::Mapped {
            map: Arc::clone(&map),
            offset: layout.skipped_ids,
            len: layout.skipped_count,
        };
        let skipped: Column<u64> = Column::Mapped {
            map: Arc::clone(&map),
            offset: layout.skipped,
            len: layout.skipped_count * SKIPPED_WORDS,
        };
        // The pool's bytes: `names` can't be read as text before this checked them.
        let pool = &map[layout.names..layout.names + layout.names_len];
        validate(&nodes, pool, &name_marks, layout.name_count)?;
        validate_big(&big_ids, layout.count)?;
        validate_big(&skipped_ids, layout.count)?;
        let extensions = layout.extensions_of(&map);
        Ok(Self {
            extensions,
            roots: layout.roots,
            nodes,
            sizes,
            big_ids,
            big_sizes,
            mtimes,
            attrs,
            skipped_ids,
            skipped,
            names,
            name_marks,
            name_count: layout.name_count,
            built_at: layout.built_at,
            cursors: layout.cursors,
            skipped_build_dirs: layout.skipped_build_dirs,
            excluded_hash: layout.excluded_hash,
            dedup: None,
            children: None,
            since: super::gone::Since::default(),
            base: None,
        })
    }

    /// Reads just the header of the saved file at `path` (its first page or so, whatever the
    /// file's size): enough to tell whether it fits the current settings and which of two files is
    /// newer. Checks the columns it announces fit in the file, but not their contents: that is
    /// [`Index::open`]'s job, for the one file actually used.
    pub fn read_header(path: &Path) -> io::Result<IndexHeader> {
        let file = std::fs::File::open(path)?;
        // SAFETY: Read-only mapping, as in `open`; only the header is read, and the mapping is gone
        // before this returns.
        let map = unsafe { memmap2::Mmap::map(&file)? };
        let layout = Layout::parse(&map)?;
        let rules = layout
            .extensions_of(&map)
            .into_iter()
            .find(|(tag, _)| *tag == tags::RULES)
            .map(|(_, bytes)| bytes);
        Ok(IndexHeader {
            rules,
            roots: layout.roots,
            built_at: UNIX_EPOCH + Duration::from_secs(layout.built_at),
            skipped_build_dirs: layout.skipped_build_dirs,
            excluded_hash: layout.excluded_hash,
        })
    }
}

/// What a saved index file's header says ([`Index::read_header`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexHeader {
    /// Root paths the index covers, in build order.
    pub roots: Vec<PathBuf>,
    /// When building it started.
    pub built_at: SystemTime,
    /// Whether build folders were skipped.
    pub skipped_build_dirs: bool,
    /// Exclusion list fingerprint ([`BuildRules::fingerprint`]).
    ///
    /// [`BuildRules::fingerprint`]: super::BuildRules::fingerprint
    pub excluded_hash: u32,
    /// The rules the index follows as it was saved ([`tags::RULES`]); `None` in format 8.
    pub rules: Option<Vec<u8>>,
}

/// A mapped index file that can be read into memory ahead of use ([`Index::open_with`]). Keeps
/// the mapping alive while it exists.
pub struct Readahead(Arc<memmap2::Mmap>);

impl Readahead {
    /// Asks Windows to read the whole file into memory with a few large reads
    /// (`PrefetchVirtualMemory`; the pages go to the file cache, not the working set), so the first
    /// search doesn't wait on the disk one page at a time. Skipped when the file would take more
    /// than a quarter of the free physical memory, where it would push out other programs' pages.
    /// Returns whether it was done. Can take as long as reading the file: call it on a background
    /// thread.
    pub fn run(&self) -> bool {
        read_ahead(&self.0)
    }
}

/// Whether reading `len` bytes ahead is worth it with `available` bytes of physical memory free:
/// only when that takes at most a quarter of it.
#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "read_ahead prefetches on Windows only")
)]
pub(super) const fn worth_reading_ahead(len: u64, available: u64) -> bool {
    len <= available / 4
}

#[cfg(windows)]
pub(crate) fn read_ahead(bytes: &[u8]) -> bool {
    use windows::Win32::System::Memory::{PrefetchVirtualMemory, WIN32_MEMORY_RANGE_ENTRY};
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows::Win32::System::Threading::GetCurrentProcess;
    if bytes.is_empty() {
        return false;
    }
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..MEMORYSTATUSEX::default()
    };
    // SAFETY: `status` is a MEMORYSTATUSEX with its size set, as the call requires.
    if unsafe { GlobalMemoryStatusEx(&raw mut status) }.is_err()
        || !worth_reading_ahead(bytes.len() as u64, status.ullAvailPhys)
    {
        return false;
    }
    let range = WIN32_MEMORY_RANGE_ENTRY {
        VirtualAddress: bytes.as_ptr().cast_mut().cast(),
        NumberOfBytes: bytes.len(),
    };
    // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: The range is exactly the live, read-only mapping `bytes` borrows; prefetching only
    // reads its pages in and never writes them.
    unsafe { PrefetchVirtualMemory(process, &[range], 0) }.is_ok()
}

#[cfg(not(windows))]
pub(crate) const fn read_ahead(_bytes: &[u8]) -> bool {
    false
}

pub(super) fn bad_format() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "index format")
}

/// Checks the name pool is a run of well-formed UTF-8 entries (`name_count` of them, `marks` at
/// every [`NAME_CHUNK`]-th) and every node's parent and name are in bounds, so a corrupt file
/// can't make queries go out of range or misread names. A big index is checked by a few threads
/// at once (the work splits at the marks and into runs of nodes).
pub(super) fn validate(
    nodes: &[Node],
    pool: &[u8],
    marks: &[u32],
    name_count: usize,
) -> io::Result<()> {
    // Below a few MB, starting threads costs more than they save.
    let threads = if pool.len() + size_of_val(nodes) < 4 * 1024 * 1024 {
        1
    } else {
        std::thread::available_parallelism()
            .map_or(1, std::num::NonZero::get)
            .min(VALIDATE_THREADS)
    };
    validate_on(threads, nodes, pool, marks, name_count)
}

/// Most threads that validate an index on load.
const VALIDATE_THREADS: usize = 4;
/// Nodes a validating thread takes at a time.
const VALIDATE_NODES: usize = 64 * 1024;

/// [`validate`] on `threads` threads (this one included).
pub(super) fn validate_on(
    threads: usize,
    nodes: &[Node],
    pool: &[u8],
    marks: &[u32],
    name_count: usize,
) -> io::Result<()> {
    let count = nodes.len();
    let marks_ok = marks.len() == name_count.div_ceil(NAME_CHUNK)
        && pool.is_empty() == marks.is_empty()
        && marks.first().is_none_or(|&at| at == 0)
        && marks.windows(2).all(|w| w[0] < w[1])
        && marks
            .iter()
            .all(|&at| at.is_multiple_of(4) && (at as usize) < pool.len());
    if count > MAX_ITEMS || !marks_ok {
        return Err(bad_format());
    }
    let bad = AtomicBool::new(false);
    // Where entries start: a bit per 4-byte slot of the pool.
    let starts: Vec<AtomicU64> = (0..=(pool.len() / 4).div_ceil(64))
        .map(|_| AtomicU64::new(0))
        .collect();
    let next = AtomicUsize::new(0);
    run_on(threads, || {
        while !bad.load(Ordering::Relaxed) {
            let k = next.fetch_add(1, Ordering::Relaxed);
            let Some(&from) = marks.get(k) else {
                break;
            };
            let end = marks.get(k + 1).map_or(pool.len(), |&at| at as usize);
            let want = if k + 1 < marks.len() {
                NAME_CHUNK
            } else {
                name_count - k * NAME_CHUNK
            };
            if !pool_piece_ok(pool, from as usize, end, want, &starts) {
                bad.store(true, Ordering::Relaxed);
            }
        }
    });
    if bad.load(Ordering::Relaxed) {
        return Err(bad_format());
    }
    let starts: Vec<u64> = starts.into_iter().map(AtomicU64::into_inner).collect();
    let node_ok = |node: &Node| {
        let parent = node.parent();
        let at = node.name as usize;
        (parent == NO_PARENT || (parent as usize) < count)
            && at.is_multiple_of(4)
            && starts
                .get(at / 256)
                .is_some_and(|w| w & (1 << ((at / 4) % 64)) != 0)
    };
    let next = AtomicUsize::new(0);
    run_on(threads, || {
        while !bad.load(Ordering::Relaxed) {
            let first = next.fetch_add(VALIDATE_NODES, Ordering::Relaxed);
            let Some(run) = nodes.get(first..(first + VALIDATE_NODES).min(count)) else {
                break;
            };
            if run.is_empty() {
                break;
            }
            if !run.iter().all(&node_ok) {
                bad.store(true, Ordering::Relaxed);
            }
        }
    });
    if bad.load(Ordering::Relaxed) {
        return Err(bad_format());
    }
    Ok(())
}

/// One piece of the name pool (`from..end`, from a mark to the next): valid UTF-8, checked here
/// while it's in cache rather than the whole pool in a pass of its own, and exactly `want`
/// well-formed entries filling it. Notes where each entry starts in `starts`.
fn pool_piece_ok(pool: &[u8], from: usize, end: usize, want: usize, starts: &[AtomicU64]) -> bool {
    let Some(piece) = pool
        .get(from..end)
        .and_then(|b| std::str::from_utf8(b).ok())
    else {
        return false;
    };
    let flush = |(index, set): (usize, u64)| {
        if set != 0
            && let Some(cell) = starts.get(index)
        {
            cell.fetch_or(set, Ordering::Relaxed);
        }
    };
    // The word of `starts` being filled and its bits so far.
    let mut pending = (usize::MAX, 0u64);
    let (mut at, mut entries) = (0usize, 0usize);
    while at < piece.len() {
        // `from` is a multiple of 4, so alignment within the piece is alignment in the pool.
        let Some((_, next)) = entry_name(piece, at) else {
            return false;
        };
        let slot = (from + at) / 4;
        if slot / 64 != pending.0 {
            flush(pending);
            pending = (slot / 64, 0);
        }
        pending.1 |= 1 << (slot % 64);
        at = next;
        entries += 1;
    }
    flush(pending);
    at == piece.len() && entries == want
}

/// Runs `work` on `threads` threads, this one included, and waits for them. Threads that can't
/// be started leave their share to the others (`work` takes its pieces from a shared counter).
fn run_on(threads: usize, work: impl Fn() + Sync) {
    std::thread::scope(|scope| {
        for _ in 1..threads {
            let started = std::thread::Builder::new()
                .name("index-validate".into())
                .spawn_scoped(scope, &work);
            if started.is_err() {
                break;
            }
        }
        work();
    });
}

/// Checks the ids of big sizes are ascending and in range (so the lookup's binary search holds).
pub(super) fn validate_big(ids: &[u32], count: usize) -> io::Result<()> {
    let ascending = ids.windows(2).all(|w| w[0] < w[1]);
    if !ascending || ids.last().is_some_and(|&id| id as usize >= count) {
        return Err(bad_format());
    }
    Ok(())
}

/// Bytes a column is written in at a time ([`Counting::column`]): writes in pieces instead of
/// allocating hundreds of MB at once.
pub(super) const PIECE: usize = 512 * 1024;

/// Counts bytes written (for alignment).
pub(super) struct Counting<'a, W: Write> {
    w: &'a mut W,
    pos: usize,
}

impl<'a, W: Write> Counting<'a, W> {
    pub(super) const fn new(w: &'a mut W) -> Self {
        Self { w, pos: 0 }
    }

    /// Bytes written so far.
    pub(super) const fn written(&self) -> usize {
        self.pos
    }

    pub(super) fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.w.write_all(bytes)?;
        self.pos += bytes.len();
        Ok(())
    }

    /// Pads with zeros to a multiple of 8.
    pub(super) fn align(&mut self) -> io::Result<()> {
        let pad = (8 - self.pos % 8) % 8;
        self.put(&[0; 8][..pad])
    }

    /// Writes a column's values, [`PIECE`] bytes at a time through `buf` (empty, kept between
    /// columns), then pads to 8.
    pub(super) fn column<T: Le>(
        &mut self,
        buf: &mut Vec<u8>,
        values: impl IntoIterator<Item = T>,
    ) -> io::Result<()> {
        for value in values {
            value.put(buf);
            if buf.len() >= PIECE {
                self.put(buf)?;
                buf.clear();
            }
        }
        self.put(buf)?;
        buf.clear();
        self.align()
    }
}

/// A column value as the saved file has it (little-endian).
pub(super) trait Le: Copy {
    fn put(self, out: &mut Vec<u8>);
}

impl Le for u8 {
    fn put(self, out: &mut Vec<u8>) {
        out.push(self);
    }
}

impl Le for u32 {
    fn put(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_le_bytes());
    }
}

impl Le for u64 {
    fn put(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_le_bytes());
    }
}

impl Le for Node {
    fn put(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.up.to_le_bytes());
        out.extend_from_slice(&self.name.to_le_bytes());
    }
}

/// The header of a saved file: what comes before the name pool. Everything a writer needs to
/// know before the first column, so a merge that writes as it goes ([`super::MergePlan`]) works
/// it out first.
pub(super) struct Head<'a> {
    pub(super) built_at: u64,
    pub(super) skipped_build_dirs: bool,
    pub(super) excluded_hash: u32,
    pub(super) roots: &'a [PathBuf],
    /// Same order as `roots`; shorter: the rest have none.
    pub(super) cursors: &'a [Option<Cursor>],
    pub(super) names_len: usize,
    pub(super) count: usize,
    pub(super) big_count: usize,
    pub(super) name_count: usize,
    pub(super) mark_count: usize,
    pub(super) skipped_count: usize,
}

impl Head<'_> {
    /// Writes the header (version, build time, options, roots, journal positions, then the
    /// columns' lengths), padded to 8.
    pub(super) fn put<W: Write>(&self, w: &mut Counting<'_, W>) -> io::Result<()> {
        w.put(MAGIC)?;
        w.put(&self.built_at.to_le_bytes())?;
        // Options: lowest bit is skip-build-folders, the rest is the exclusion fingerprint.
        w.put(&(u32::from(self.skipped_build_dirs) | (self.excluded_hash << 1)).to_le_bytes())?;
        w.put(
            &u32::try_from(self.roots.len())
                .map_err(io::Error::other)?
                .to_le_bytes(),
        )?;
        for root in self.roots {
            let s = root.to_string_lossy();
            w.put(
                &u32::try_from(s.len())
                    .map_err(io::Error::other)?
                    .to_le_bytes(),
            )?;
            w.put(s.as_bytes())?;
        }
        for i in 0..self.roots.len() {
            match self.cursors.get(i).copied().flatten() {
                Some(c) => {
                    w.put(&[1])?;
                    w.put(&c.journal.to_le_bytes())?;
                    w.put(&c.usn.to_le_bytes())?;
                }
                None => w.put(&[0; 17])?,
            }
        }
        for len in [
            self.names_len,
            self.count,
            self.big_count,
            self.name_count,
            self.mark_count,
            self.skipped_count,
        ] {
            w.put(&(len as u64).to_le_bytes())?;
        }
        w.align()
    }

    /// Bytes of the whole file with this header and `extensions` after the columns: what
    /// [`Layout::parse`] reads, worked out without writing it.
    pub(super) fn file_len(&self, extensions: &[(u32, Vec<u8>)]) -> usize {
        let up = |n: usize| n.div_ceil(8) * 8;
        let roots: usize = self
            .roots
            .iter()
            .map(|r| 4 + r.to_string_lossy().len() + 17)
            .sum();
        let mut len = up(8 + 8 + 4 + 4 + roots + 6 * 8);
        for section in [
            self.names_len,
            self.count * 8,
            self.count * 4,
            self.count * 4,
            self.big_count * 4,
            self.big_count * 8,
            self.mark_count * 4,
            self.count,
            self.skipped_count * 4,
            self.skipped_count * SKIPPED_WORDS * 8,
        ] {
            len = up(len + section);
        }
        len += 8;
        for (_, bytes) in extensions {
            len = up(len + 16 + bytes.len());
        }
        len
    }
}

/// Writes the extension area (format 9): a count (`u32`, then 4 bytes of padding), and per
/// extension its tag (`u32`, padding), length (`u64`) and bytes, each 8-aligned.
pub(super) fn put_extensions<W: Write>(
    w: &mut Counting<'_, W>,
    extensions: &[(u32, Vec<u8>)],
) -> io::Result<()> {
    w.put(
        &u32::try_from(extensions.len())
            .map_err(io::Error::other)?
            .to_le_bytes(),
    )?;
    w.put(&[0; 4])?;
    for (tag, bytes) in extensions {
        w.put(&tag.to_le_bytes())?;
        w.put(&[0; 4])?;
        w.put(&(bytes.len() as u64).to_le_bytes())?;
        w.put(bytes)?;
        w.align()?;
    }
    Ok(())
}

/// Header and column offsets of a saved file (all checked to be within the file).
pub(super) struct Layout {
    roots: Vec<PathBuf>,
    cursors: Vec<Option<Cursor>>,
    built_at: u64,
    skipped_build_dirs: bool,
    excluded_hash: u32,
    count: usize,
    /// Items of 4 GiB - 1 and more.
    big_count: usize,
    /// Entries in the name pool.
    name_count: usize,
    /// Name marks.
    mark_count: usize,
    pub(super) names: usize,
    names_len: usize,
    nodes: usize,
    sizes: usize,
    mtimes: usize,
    big_ids: usize,
    big_sizes: usize,
    name_marks: usize,
    attrs: usize,
    /// Skipped folders with totals (`Index::skipped_ids`).
    skipped_count: usize,
    skipped_ids: usize,
    skipped: usize,
    /// Extensions (format 9): tag, offset, length.
    extensions: Vec<(u32, usize, usize)>,
}

impl Layout {
    /// The extensions' bytes, copied out of `b` (they are small).
    fn extensions_of(&self, b: &[u8]) -> Vec<(u32, Vec<u8>)> {
        self.extensions
            .iter()
            .map(|&(tag, at, len)| (tag, b[at..at + len].to_vec()))
            .collect()
    }
}

impl Layout {
    #[expect(
        clippy::too_many_lines,
        reason = "the file's fields, one after another"
    )]
    pub(super) fn parse(b: &[u8]) -> io::Result<Self> {
        let mut pos = 0usize;
        let mut take = |len: usize| -> io::Result<&[u8]> {
            let end = pos
                .checked_add(len)
                .filter(|&e| e <= b.len())
                .ok_or_else(bad_format)?;
            let out = &b[pos..end];
            pos = end;
            Ok(out)
        };
        let magic = take(8)?;
        let v9 = magic == MAGIC;
        if !v9 && magic != MAGIC_V8 {
            return Err(bad_format());
        }
        let u64_at = |s: &[u8]| {
            let mut a = [0u8; 8];
            a.copy_from_slice(s);
            u64::from_le_bytes(a)
        };
        let u32_at = |s: &[u8]| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize;
        let built_at = u64_at(take(8)?);
        let options = u32_at(take(4)?);
        let root_count = u32_at(take(4)?);
        let mut roots = Vec::new();
        for _ in 0..root_count {
            let len = u32_at(take(4)?);
            let s = std::str::from_utf8(take(len)?).map_err(|_not_utf8| bad_format())?;
            roots.push(PathBuf::from(s));
        }
        let mut cursors = Vec::with_capacity(roots.len());
        for _ in 0..roots.len() {
            let c = take(17)?;
            cursors.push((c[0] == 1).then(|| Cursor {
                journal: u64_at(&c[1..9]),
                usn: u64_at(&c[9..17]).cast_signed(),
            }));
        }
        let names_len = usize::try_from(u64_at(take(8)?)).map_err(|_too_big| bad_format())?;
        let count = usize::try_from(u64_at(take(8)?)).map_err(|_too_big| bad_format())?;
        let big_count = usize::try_from(u64_at(take(8)?)).map_err(|_too_big| bad_format())?;
        let name_count = usize::try_from(u64_at(take(8)?)).map_err(|_too_big| bad_format())?;
        let mark_count = usize::try_from(u64_at(take(8)?)).map_err(|_too_big| bad_format())?;
        let skipped_count = usize::try_from(u64_at(take(8)?)).map_err(|_too_big| bad_format())?;
        let align = |pos: &mut usize| *pos = pos.div_ceil(8) * 8;
        let mut sections = [0usize; 10];
        let sizes_of = [
            Some(names_len),
            count.checked_mul(8),
            count.checked_mul(4),
            count.checked_mul(4),
            big_count.checked_mul(4),
            big_count.checked_mul(8),
            mark_count.checked_mul(4),
            Some(count),
            skipped_count.checked_mul(4),
            skipped_count.checked_mul(SKIPPED_WORDS * 8),
        ];
        let mut cur = pos;
        for (slot, len) in sections.iter_mut().zip(sizes_of) {
            align(&mut cur);
            *slot = cur;
            cur = cur
                .checked_add(len.ok_or_else(bad_format)?)
                .filter(|&e| e <= b.len())
                .ok_or_else(bad_format)?;
        }
        let mut extensions = Vec::new();
        if v9 {
            // The extension area: a count, then each tag, length and bytes, 8-aligned.
            let le32 = |at: usize| -> io::Result<u32> {
                b.get(at..at + 4)
                    .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
                    .ok_or_else(bad_format)
            };
            let le64 = |at: usize| -> io::Result<u64> {
                b.get(at..at + 8).map(u64_at).ok_or_else(bad_format)
            };
            align(&mut cur);
            let count = le32(cur)? as usize;
            cur += 8;
            for _ in 0..count {
                let tag = le32(cur)?;
                let len = usize::try_from(le64(cur + 8)?).map_err(|_too_big| bad_format())?;
                let at = cur + 16;
                let end = at
                    .checked_add(len)
                    .filter(|&e| e <= b.len())
                    .ok_or_else(bad_format)?;
                extensions.push((tag, at, len));
                cur = end;
                align(&mut cur);
            }
        }
        // Nothing after the last column (or extension): a file of another layout doesn't pass
        // for this one.
        if cur != b.len() {
            return Err(bad_format());
        }
        Ok(Self {
            extensions,
            roots,
            cursors,
            built_at,
            skipped_build_dirs: options & 1 != 0,
            excluded_hash: u32::try_from(options >> 1).unwrap_or(0),
            count,
            big_count,
            name_count,
            mark_count,
            names: sections[0],
            names_len,
            nodes: sections[1],
            sizes: sections[2],
            mtimes: sections[3],
            big_ids: sections[4],
            big_sizes: sections[5],
            name_marks: sections[6],
            attrs: sections[7],
            skipped_count,
            skipped_ids: sections[8],
            skipped: sections[9],
        })
    }
}
