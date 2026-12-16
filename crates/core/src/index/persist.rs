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
/// [`FLAG_CLOUD`]: super::FLAG_CLOUD
/// [`SPELLED`]: super::storage::SPELLED
pub(super) const MAGIC: &[u8; 8] = b"ARKEIDX8";

impl Index {
    /// Writes to `w`. Format (little-endian): header (version, build time, roots, journal
    /// positions, name pool length, item count, big size count, name count, name mark count,
    /// skipped folder count), then each column contiguous and 8-aligned: the name pool (each
    /// distinct name once, with its char mask and length, see [`pool_entry`]), nodes (8 bytes,
    /// same as in-memory `Node`), sizes (4 bytes), mtimes, the ids and 8-byte sizes of the items
    /// of 4 GiB - 1 and more, the name marks, the attribute bytes, and the ids and totals of the
    /// skipped folders ([`SKIPPED_WORDS`] 8-byte words each). That lets [`Index::open`] map the
    /// file without copying.
    ///
    /// [`pool_entry`]: super::storage::pool_entry
    pub fn write_to(&self, w: &mut impl Write) -> io::Result<()> {
        let mut w = Counting { w, pos: 0 };
        w.put(MAGIC)?;
        w.put(&self.built_at.to_le_bytes())?;
        // Options: lowest bit is skip-build-folders, the rest is the exclusion fingerprint.
        w.put(&(u32::from(self.skipped_build_dirs) | (self.excluded_hash << 1)).to_le_bytes())?;
        w.put(
            &u32::try_from(self.roots.len())
                .map_err(io::Error::other)?
                .to_le_bytes(),
        )?;
        for root in &self.roots {
            let s = root.to_string_lossy();
            w.put(
                &u32::try_from(s.len())
                    .map_err(io::Error::other)?
                    .to_le_bytes(),
            )?;
            w.put(s.as_bytes())?;
        }
        for i in 0..self.roots.len() {
            match self.cursor(i) {
                Some(c) => {
                    w.put(&[1])?;
                    w.put(&c.journal.to_le_bytes())?;
                    w.put(&c.usn.to_le_bytes())?;
                }
                None => w.put(&[0; 17])?,
            }
        }
        w.put(&(self.names.len() as u64).to_le_bytes())?;
        w.put(&(self.nodes.len() as u64).to_le_bytes())?;
        w.put(&(self.big_ids.len() as u64).to_le_bytes())?;
        w.put(&(self.name_count as u64).to_le_bytes())?;
        w.put(&(self.name_marks.len() as u64).to_le_bytes())?;
        w.put(&(self.skipped_ids.len() as u64).to_le_bytes())?;
        w.align()?;
        w.put(self.names.as_bytes())?;
        w.align()?;
        // Write in pieces instead of allocating hundreds of MB at once.
        let mut buf = Vec::with_capacity(64 * 1024 * 8);
        let flush = |buf: &mut Vec<u8>, w: &mut Counting<_>, force: bool| -> io::Result<()> {
            if force || buf.len() >= 64 * 1024 * 8 {
                w.put(buf)?;
                buf.clear();
            }
            Ok(())
        };
        for n in self.nodes.iter() {
            buf.extend_from_slice(&n.up.to_le_bytes());
            buf.extend_from_slice(&n.name.to_le_bytes());
            flush(&mut buf, &mut w, false)?;
        }
        flush(&mut buf, &mut w, true)?;
        w.align()?;
        for v in self.sizes.iter() {
            buf.extend_from_slice(&v.to_le_bytes());
            flush(&mut buf, &mut w, false)?;
        }
        flush(&mut buf, &mut w, true)?;
        w.align()?;
        for v in self.mtimes.iter() {
            buf.extend_from_slice(&v.to_le_bytes());
            flush(&mut buf, &mut w, false)?;
        }
        flush(&mut buf, &mut w, true)?;
        w.align()?;
        for v in self.big_ids.iter() {
            buf.extend_from_slice(&v.to_le_bytes());
            flush(&mut buf, &mut w, false)?;
        }
        flush(&mut buf, &mut w, true)?;
        w.align()?;
        for v in self.big_sizes.iter() {
            buf.extend_from_slice(&v.to_le_bytes());
            flush(&mut buf, &mut w, false)?;
        }
        flush(&mut buf, &mut w, true)?;
        w.align()?;
        for v in self.name_marks.iter() {
            buf.extend_from_slice(&v.to_le_bytes());
            flush(&mut buf, &mut w, false)?;
        }
        flush(&mut buf, &mut w, true)?;
        w.align()?;
        w.put(&self.attrs)?;
        w.align()?;
        for v in self.skipped_ids.iter() {
            buf.extend_from_slice(&v.to_le_bytes());
            flush(&mut buf, &mut w, false)?;
        }
        flush(&mut buf, &mut w, true)?;
        w.align()?;
        for v in self.skipped.iter() {
            buf.extend_from_slice(&v.to_le_bytes());
            flush(&mut buf, &mut w, false)?;
        }
        flush(&mut buf, &mut w, true)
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
        Ok(Self {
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
        Ok(Self {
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
        Ok(IndexHeader {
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

/// Counts bytes written (for alignment).
struct Counting<'a, W: Write> {
    w: &'a mut W,
    pos: usize,
}

impl<W: Write> Counting<'_, W> {
    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.w.write_all(bytes)?;
        self.pos += bytes.len();
        Ok(())
    }

    /// Pads with zeros to a multiple of 8.
    fn align(&mut self) -> io::Result<()> {
        let pad = (8 - self.pos % 8) % 8;
        self.put(&[0; 8][..pad])
    }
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
}

impl Layout {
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
        if take(8)? != MAGIC {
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
        // Nothing after the last column: a file of another layout doesn't pass for this one.
        if cur != b.len() {
            return Err(bad_format());
        }
        Ok(Self {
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
