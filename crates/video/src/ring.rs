// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The ring of frames a Linux video host shares with Arke: a few NV12 pictures in one memfd,
//! which the host writes ([`Writer`]) and Arke's renderer reads in place ([`Reader`]).
//!
//! The file is sealed against shrinking and growing before its descriptor leaves the host, so a
//! host can't take memory away under Arke's mapping (a read past the end of a file would end
//! Arke with `SIGBUS`); [`Reader::open`] refuses a file that isn't. Everything the reader learns
//! from the file (the slots' size, each frame's size and strides) is checked against the mapping
//! before it reads, so a host that writes nonsense gets a wrong picture or none, never a read
//! outside the mapping.
//!
//! Neither side sees half a frame: each slot has a lock word in the header, which the host holds
//! while it writes a frame and Arke while it reads one. The host never waits: it writes into a
//! slot that is neither being read nor the one it handed over last, and drops the frame if there
//! is none (with [`SLOTS`] slots there always is). Arke doesn't wait either: a slot being
//! written is skipped, and the picture it drew last stays.
//!
//! Layout, little or big endian as the machine is (both processes are on it):
//!
//! | Offset | What |
//! | --- | --- |
//! | 0 | magic `AKV1`, version, slots, 0, slot size (u64) |
//! | 64 | one u32 lock word per slot (at most [`MAX_SLOTS`]) |
//! | 128 + i × slot size | slot i: a 64-byte header, then the luma plane, then the interleaved chroma plane |
//!
//! A slot's header: serial (u64, new for each frame), position in seconds (f64), width and height,
//! the luma plane's stride, the chroma plane's offset from the end of the header and its stride
//! (all u32), and the color space ([`Color`]).

use std::io;
use std::os::fd::{AsRawFd as _, BorrowedFd, FromRawFd as _, OwnedFd, RawFd};
use std::sync::atomic::{AtomicU32, Ordering};

/// The slots a host makes: one Arke may be reading, the last one handed over (which Arke shows
/// next), and one to write into.
pub const SLOTS: usize = 3;
/// The most slots a ring may have.
pub const MAX_SLOTS: usize = 8;
/// The largest ring Arke maps (a few 8K frames).
const MAX_FILE: usize = 1 << 30;
const MAGIC: u32 = u32::from_le_bytes(*b"AKV1");
const VERSION: u32 = 1;
/// The ring's header, with the lock words.
const HEADER: usize = 128;
const LOCKS: usize = 64;
/// A slot's header.
const SLOT_HEADER: usize = 64;
/// Rows start on this boundary (the renderer copies them faster).
const ROW_ALIGN: usize = 64;
/// A lock word while the host writes its slot; otherwise it counts Arke's readers.
const WRITING: u32 = 1 << 31;

/// Which conversion turns a frame's YCbCr into RGB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Matrix {
    /// ITU-R BT.601 (standard definition).
    #[default]
    Bt601,
    /// ITU-R BT.709 (high definition).
    Bt709,
    /// ITU-R BT.2020 (ultra high definition).
    Bt2020,
}

/// A frame's color space: its matrix, and whether its values use the full 0 to 255 range or
/// video's 16 to 235 (chroma 16 to 240).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Color {
    /// See above.
    pub matrix: Matrix,
    /// See above.
    pub full_range: bool,
}

impl Color {
    fn to_bits(self) -> u32 {
        let matrix = match self.matrix {
            Matrix::Bt601 => 0,
            Matrix::Bt709 => 1,
            Matrix::Bt2020 => 2,
        };
        matrix | u32::from(self.full_range) << 8
    }

    fn from_bits(bits: u32) -> Self {
        Self {
            matrix: match bits & 0xff {
                1 => Matrix::Bt709,
                2 => Matrix::Bt2020,
                _ => Matrix::Bt601,
            },
            full_range: bits & 0x100 != 0,
        }
    }
}

/// Where a frame of a given size lies in its slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The frame's width in pixels.
    pub width: u32,
    /// The frame's height in pixels.
    pub height: u32,
    /// Bytes from one luma row to the next.
    pub y_stride: usize,
    /// Where the chroma plane starts, after the slot's header.
    pub cb_cr_offset: usize,
    /// Bytes from one chroma row to the next (each row holds Cb and Cr of
    /// [`Layout::chroma_width`] pixels).
    pub cb_cr_stride: usize,
}

impl Layout {
    /// The layout a host uses for frames of `width` × `height`.
    pub fn new(width: u32, height: u32) -> Self {
        let y_stride = (width as usize).next_multiple_of(ROW_ALIGN);
        let cb_cr_stride = (2 * chroma(width) as usize).next_multiple_of(ROW_ALIGN);
        Self {
            width,
            height,
            y_stride,
            cb_cr_offset: (y_stride * height as usize).next_multiple_of(ROW_ALIGN),
            cb_cr_stride,
        }
    }

    /// The chroma plane's width: half the frame's, rounded up.
    pub fn chroma_width(&self) -> u32 {
        chroma(self.width)
    }

    /// The chroma plane's height.
    pub fn chroma_height(&self) -> u32 {
        chroma(self.height)
    }

    /// The bytes after the slot's header the planes take.
    fn data_len(&self) -> usize {
        self.cb_cr_offset + self.cb_cr_stride * self.chroma_height() as usize
    }

    /// Whether the planes are consistent and fit in `room` bytes after the slot's header.
    fn fits(&self, room: usize) -> bool {
        self.width > 0
            && self.height > 0
            && self.y_stride >= self.width as usize
            && self.cb_cr_stride >= 2 * self.chroma_width() as usize
            && self
                .y_stride
                .checked_mul(self.height as usize)
                .is_some_and(|luma| luma <= self.cb_cr_offset)
            && self
                .cb_cr_stride
                .checked_mul(self.chroma_height() as usize)
                .and_then(|c| c.checked_add(self.cb_cr_offset))
                .is_some_and(|end| end <= room)
    }
}

/// Half of `n`, rounded up: the chroma planes' size.
fn chroma(n: u32) -> u32 {
    n.div_ceil(2)
}

/// A shared mapping of a whole file, unmapped when dropped.
struct Map {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: the mapping is plain shared memory, valid until dropped from any thread. Concurrent
// access goes through the lock words, which are only touched atomically.
unsafe impl Send for Map {}
// SAFETY: as above.
unsafe impl Sync for Map {}

impl Map {
    /// Maps `len` bytes of `fd`, shared, for reading and writing.
    fn new(fd: RawFd, len: usize) -> io::Result<Self> {
        // SAFETY: a new mapping chosen by the kernel; nothing existing is replaced.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            ptr: ptr.cast(),
            len,
        })
    }

    /// The address `len` bytes at `offset` start at, which must lie within the mapping.
    fn at(&self, offset: usize, len: usize) -> *mut u8 {
        assert!(offset.checked_add(len).is_some_and(|end| end <= self.len));
        self.ptr.wrapping_add(offset)
    }

    /// The lock word of slot `index` (< [`MAX_SLOTS`]).
    fn lock(&self, index: usize) -> &AtomicU32 {
        assert!(index < MAX_SLOTS);
        let word = self.at(LOCKS + 4 * index, 4);
        // SAFETY: the lock words lie within the header, which every mapping holds (checked when
        // it is made), 4-byte aligned on a page-aligned mapping; they live as long as `self`.
        // Both processes only ever touch them atomically.
        unsafe { AtomicU32::from_ptr(word.cast()) }
    }

    /// Copies `N` bytes at `offset` (within the mapping).
    fn read<const N: usize>(&self, offset: usize) -> [u8; N] {
        let from = self.at(offset, N);
        let mut bytes = [0; N];
        // SAFETY: in bounds (`at`); a copy of bytes another process may change, whatever they
        // are.
        unsafe {
            std::ptr::copy_nonoverlapping(from, bytes.as_mut_ptr(), N);
        }
        bytes
    }

    /// Writes `bytes` at `offset` (within the mapping).
    fn write(&self, offset: usize, bytes: &[u8]) {
        let to = self.at(offset, bytes.len());
        // SAFETY: in bounds (`at`); the caller holds the slot's lock or owns the header.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len());
        }
    }

    fn u32_at(&self, offset: usize) -> u32 {
        u32::from_ne_bytes(self.read(offset))
    }

    fn u64_at(&self, offset: usize) -> u64 {
        u64::from_ne_bytes(self.read(offset))
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: the mapping `new` made, unmapped once; nothing borrows from it any more (the
        // slices handed out borrow `self`).
        unsafe {
            libc::munmap(self.ptr.cast(), self.len);
        }
    }
}

/// The host's end: makes the ring and writes frames into it.
pub struct Writer {
    map: Map,
    file: OwnedFd,
    layout: Layout,
    slot_size: usize,
    /// The slot handed over last, which isn't written into next.
    last: Option<usize>,
    serial: u64,
}

/// A slot's planes, for the host to fill.
pub struct PlanesMut<'a> {
    /// Where they lie.
    pub layout: Layout,
    /// The luma plane: `height` rows of `y_stride` bytes.
    pub y: &'a mut [u8],
    /// The chroma plane: half as many rows (rounded up) of `cb_cr_stride` bytes, Cb and Cr
    /// interleaved.
    pub cb_cr: &'a mut [u8],
}

impl PlanesMut<'_> {
    /// Copies an NV12 picture of the slot's size whose rows are `y_stride` and `cb_cr_stride`
    /// bytes apart (a decoder's strides, often wider than the picture). Rows the planes given
    /// are too short for are left as they were.
    pub fn copy_from(&mut self, y: &[u8], y_stride: usize, cb_cr: &[u8], cb_cr_stride: usize) {
        let layout = self.layout;
        copy_rows(
            y,
            y_stride,
            self.y,
            layout.y_stride,
            layout.width as usize,
            layout.height as usize,
        );
        copy_rows(
            cb_cr,
            cb_cr_stride,
            self.cb_cr,
            layout.cb_cr_stride,
            2 * layout.chroma_width() as usize,
            layout.chroma_height() as usize,
        );
    }
}

/// Copies `rows` rows of `width` bytes from rows `from_stride` apart to rows `to_stride` apart.
fn copy_rows(
    from: &[u8],
    from_stride: usize,
    to: &mut [u8],
    to_stride: usize,
    width: usize,
    rows: usize,
) {
    if from_stride == 0 || to_stride == 0 {
        return;
    }
    for (source, target) in from
        .chunks(from_stride)
        .zip(to.chunks_mut(to_stride))
        .take(rows)
    {
        if let (Some(source), Some(target)) = (source.get(..width), target.get_mut(..width)) {
            target.copy_from_slice(source);
        }
    }
}

impl Writer {
    /// A new ring for frames of `width` × `height`, in a sealed memfd.
    pub fn new(width: u32, height: u32) -> io::Result<Self> {
        let layout = Layout::new(width, height);
        if !layout.fits(usize::MAX) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "no frame size"));
        }
        let slot_size = (SLOT_HEADER + layout.data_len()).next_multiple_of(4096);
        let len = HEADER + SLOTS * slot_size;
        if len > MAX_FILE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "frames too large",
            ));
        }
        // SAFETY: a NUL-terminated name and flags; returns a new descriptor or -1.
        let fd = unsafe {
            libc::memfd_create(
                c"arke-video-frames".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `memfd_create` just returned this descriptor, owned by nothing else.
        let file = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: sets the size of the file this descriptor is open on.
        if unsafe { libc::ftruncate(file.as_raw_fd(), len.try_into().unwrap_or(libc::off_t::MAX)) }
            != 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: seals the file this writer owns.
        let sealed = unsafe {
            libc::fcntl(
                file.as_raw_fd(),
                libc::F_ADD_SEALS,
                libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL,
            )
        };
        if sealed != 0 {
            return Err(io::Error::last_os_error());
        }
        let map = Map::new(file.as_raw_fd(), len)?;
        let mut header = [0u8; 24];
        header[0..4].copy_from_slice(&MAGIC.to_ne_bytes());
        header[4..8].copy_from_slice(&VERSION.to_ne_bytes());
        header[8..12].copy_from_slice(&(SLOTS as u32).to_ne_bytes());
        header[16..24].copy_from_slice(&(slot_size as u64).to_ne_bytes());
        map.write(0, &header);
        Ok(Self {
            map,
            file,
            layout,
            slot_size,
            last: None,
            serial: 0,
        })
    }

    /// The ring's descriptor, to hand to Arke.
    pub fn fd(&self) -> BorrowedFd<'_> {
        use std::os::fd::AsFd as _;
        self.file.as_fd()
    }

    /// Where its frames lie.
    pub fn layout(&self) -> Layout {
        self.layout
    }

    /// Writes a frame at `position` seconds: `fill` fills its planes. Returns the slot it went
    /// into, to report to Arke; `None` when every slot is busy (Arke reads the one, the other
    /// was handed over last), and the frame is dropped.
    pub fn write(
        &mut self,
        position: f64,
        color: Color,
        fill: impl FnOnce(PlanesMut<'_>),
    ) -> Option<usize> {
        let start = self.last.map_or(0, |last| last + 1);
        let slot = (0..SLOTS)
            .map(|i| (start + i) % SLOTS)
            .filter(|&slot| Some(slot) != self.last)
            .find(|&slot| {
                self.map
                    .lock(slot)
                    .compare_exchange(0, WRITING, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
            })?;
        let base = HEADER + slot * self.slot_size;
        let data = base + SLOT_HEADER;
        let layout = self.layout;
        let luma = self.map.at(data, layout.cb_cr_offset);
        // SAFETY: the luma plane's room lies within the mapping (`at`), and this writer holds
        // the slot's lock, so nothing else touches it until it is let go; it ends where the
        // chroma plane starts.
        let y = unsafe { std::slice::from_raw_parts_mut(luma, layout.cb_cr_offset) };
        let chroma_len = layout.data_len() - layout.cb_cr_offset;
        let chroma = self.map.at(data + layout.cb_cr_offset, chroma_len);
        // SAFETY: as above, the chroma plane right after the luma plane's room.
        let cb_cr = unsafe { std::slice::from_raw_parts_mut(chroma, chroma_len) };
        fill(PlanesMut { layout, y, cb_cr });
        self.serial += 1;
        let mut header = [0u8; 40];
        header[0..8].copy_from_slice(&self.serial.to_ne_bytes());
        header[8..16].copy_from_slice(&position.to_ne_bytes());
        header[16..20].copy_from_slice(&layout.width.to_ne_bytes());
        header[20..24].copy_from_slice(&layout.height.to_ne_bytes());
        header[24..28].copy_from_slice(&(layout.y_stride as u32).to_ne_bytes());
        header[28..32].copy_from_slice(&(layout.cb_cr_offset as u32).to_ne_bytes());
        header[32..36].copy_from_slice(&(layout.cb_cr_stride as u32).to_ne_bytes());
        header[36..40].copy_from_slice(&color.to_bits().to_ne_bytes());
        self.map.write(base, &header);
        self.map.lock(slot).store(0, Ordering::Release);
        self.last = Some(slot);
        Some(slot)
    }
}

/// A frame as Arke reads it, in place.
#[derive(Debug)]
pub struct Frame<'a> {
    /// New for each frame the host writes: the same serial is the same picture.
    pub serial: u64,
    /// Its position, in seconds.
    pub position: f64,
    /// Where its planes lie.
    pub layout: Layout,
    /// The luma plane (see [`PlanesMut`]).
    pub y: &'a [u8],
    /// The chroma plane.
    pub cb_cr: &'a [u8],
    /// Its color space.
    pub color: Color,
}

/// Arke's end: reads the frames of a ring a host shares.
pub struct Reader {
    map: Map,
    slots: usize,
    slot_size: usize,
}

impl Reader {
    /// Maps the ring of `fd`, which must be a memfd sealed against shrinking, with a header that
    /// makes sense for its size. The descriptor may be closed afterwards; the mapping stays.
    pub fn open(fd: BorrowedFd<'_>) -> io::Result<Self> {
        let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
        // SAFETY: reads the seals of a descriptor; fails (EINVAL) on anything but a memfd.
        let seals = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GET_SEALS) };
        if seals < 0 {
            return Err(io::Error::last_os_error());
        }
        if seals & libc::F_SEAL_SHRINK == 0 {
            return Err(invalid("frames' memory not sealed"));
        }
        let len = std::fs::File::from(fd.try_clone_to_owned()?)
            .metadata()?
            .len();
        let len = usize::try_from(len).map_err(|_overflow| invalid("frames' memory too large"))?;
        if !(HEADER..=MAX_FILE).contains(&len) {
            return Err(invalid("frames' memory of the wrong size"));
        }
        let map = Map::new(fd.as_raw_fd(), len)?;
        let slots = map.u32_at(8) as usize;
        let slot_size = usize::try_from(map.u64_at(16)).unwrap_or(usize::MAX);
        let fits = slot_size
            .checked_mul(slots)
            .and_then(|all| all.checked_add(HEADER))
            .is_some_and(|end| end <= len);
        if map.u32_at(0) != MAGIC
            || map.u32_at(4) != VERSION
            || !(1..=MAX_SLOTS).contains(&slots)
            || slot_size < SLOT_HEADER
            || !fits
        {
            return Err(invalid("not a ring of frames"));
        }
        Ok(Self {
            map,
            slots,
            slot_size,
        })
    }

    /// How many slots the ring has.
    pub fn slots(&self) -> usize {
        self.slots
    }

    /// Reads the frame in slot `index` with `read`, holding the slot so the host doesn't write
    /// into it meanwhile. `None` when the host is writing into it right now, the slot is out of
    /// range, or holds nothing that reads as a frame.
    pub fn read<R>(&self, index: usize, read: impl FnOnce(&Frame<'_>) -> R) -> Option<R> {
        if index >= self.slots {
            return None;
        }
        let lock = self.map.lock(index);
        let mut word = lock.load(Ordering::Relaxed);
        loop {
            if word & WRITING != 0 || word >= WRITING - 1 {
                return None;
            }
            match lock.compare_exchange_weak(word, word + 1, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => break,
                Err(now) => word = now,
            }
        }
        let result = self.read_held(index, read);
        lock.fetch_sub(1, Ordering::Release);
        result
    }

    /// [`Reader::read`] with the slot held.
    fn read_held<R>(&self, index: usize, read: impl FnOnce(&Frame<'_>) -> R) -> Option<R> {
        let base = HEADER + index * self.slot_size;
        let header: [u8; 40] = self.map.read(base);
        let word = |at: usize| u32::from_ne_bytes(header[at..at + 4].try_into().unwrap_or([0; 4]));
        let serial = u64::from_ne_bytes(header[0..8].try_into().unwrap_or([0; 8]));
        if serial == 0 {
            // Nothing written yet.
            return None;
        }
        let layout = Layout {
            width: word(16),
            height: word(20),
            y_stride: word(24) as usize,
            cb_cr_offset: word(28) as usize,
            cb_cr_stride: word(32) as usize,
        };
        if !layout.fits(self.slot_size - SLOT_HEADER) {
            return None;
        }
        let data = base + SLOT_HEADER;
        let luma_len = layout.y_stride * layout.height as usize;
        let luma = self.map.at(data, luma_len);
        // SAFETY: within the mapping (`at`; `fits` checked that the luma rows end before the
        // chroma plane, which ends within the slot); the slot is held, so the host doesn't write
        // it while it is borrowed.
        let y = unsafe { std::slice::from_raw_parts(luma, luma_len) };
        let chroma_len = layout.cb_cr_stride * layout.chroma_height() as usize;
        let chroma = self.map.at(data + layout.cb_cr_offset, chroma_len);
        // SAFETY: as above.
        let cb_cr = unsafe { std::slice::from_raw_parts(chroma, chroma_len) };
        Some(read(&Frame {
            serial,
            position: f64::from_ne_bytes(header[8..16].try_into().unwrap_or([0; 8])),
            layout,
            y,
            cb_cr,
            color: Color::from_bits(word(36)),
        }))
    }
}

/// Closes a descriptor a host handed over (a ring Arke is done with).
pub fn close(handle: u64) {
    let Ok(fd) = RawFd::try_from(handle) else {
        return;
    };
    if fd < 0 {
        return;
    }
    // SAFETY: the caller hands over a descriptor it owns and closes it once (the session's
    // bookkeeping); nothing uses the number afterwards.
    drop(unsafe { OwnedFd::from_raw_fd(fd) });
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsFd as _;

    use super::*;

    /// Fills a frame whose luma is `value` everywhere and whose chroma is `value + 1`.
    fn fill(value: u8) -> impl FnOnce(PlanesMut<'_>) {
        move |planes: PlanesMut<'_>| {
            let l = planes.layout;
            for row in planes.y.chunks_mut(l.y_stride).take(l.height as usize) {
                row[..l.width as usize].fill(value);
            }
            for row in planes
                .cb_cr
                .chunks_mut(l.cb_cr_stride)
                .take(l.chroma_height() as usize)
            {
                row[..2 * l.chroma_width() as usize].fill(value + 1);
            }
        }
    }

    /// Rows are aligned, and odd sizes round the chroma planes up.
    #[test]
    fn layout_rounds_and_aligns() {
        let l = Layout::new(1920, 1080);
        assert_eq!(l.y_stride, 1920);
        assert_eq!(l.cb_cr_stride, 1920);
        assert_eq!(l.cb_cr_offset, 1920 * 1080);
        let odd = Layout::new(101, 51);
        assert_eq!((odd.chroma_width(), odd.chroma_height()), (51, 26));
        assert_eq!(odd.y_stride, 128);
        assert_eq!(odd.cb_cr_stride, 128);
        assert_eq!(odd.cb_cr_offset % ROW_ALIGN, 0);
        assert!(odd.cb_cr_offset >= 128 * 51);
        assert!(odd.fits(odd.data_len()));
        assert!(!odd.fits(odd.data_len() - 1));
        assert!(!Layout::new(0, 10).fits(usize::MAX));
        let narrow = Layout {
            y_stride: 100,
            ..odd
        };
        assert!(!narrow.fits(usize::MAX));
    }

    /// A decoder's picture with wider rows than the ring's comes through row by row: each row's
    /// pixels land at the ring's stride, the decoder's padding doesn't, and odd sizes keep their
    /// last chroma column and row.
    #[test]
    fn decoder_strides_are_copied_row_by_row() {
        let (width, height) = (5u32, 3u32);
        let (y_stride, cb_cr_stride) = (8, 8);
        // Luma: row r, column c is 10r + c; padding is 0xEE. Chroma: 100 + 10r + c.
        let mut y = vec![0xEE; y_stride * 3];
        for r in 0..3 {
            for c in 0..5 {
                y[r * y_stride + c] = (10 * r + c) as u8;
            }
        }
        let mut cb_cr = vec![0xEE; cb_cr_stride * 2];
        for r in 0..2 {
            for c in 0..6 {
                cb_cr[r * cb_cr_stride + c] = (100 + 10 * r + c) as u8;
            }
        }
        let mut writer = Writer::new(width, height).unwrap();
        let reader = Reader::open(writer.fd()).unwrap();
        let slot = writer
            .write(0., Color::default(), |mut p| {
                p.copy_from(&y, y_stride, &cb_cr, cb_cr_stride);
            })
            .unwrap();
        reader
            .read(slot, |frame| {
                let l = frame.layout;
                assert_eq!(l.y_stride, 64);
                for r in 0..3 {
                    let row = &frame.y[r * l.y_stride..][..5];
                    assert_eq!(row, &y[r * y_stride..][..5]);
                    assert_eq!(frame.y[r * l.y_stride + 5], 0, "no padding copied");
                }
                for r in 0..2 {
                    let row = &frame.cb_cr[r * l.cb_cr_stride..][..6];
                    assert_eq!(row, &cb_cr[r * cb_cr_stride..][..6]);
                }
            })
            .unwrap();
        // A plane shorter than the picture: what's there is copied, nothing panics.
        writer.write(0., Color::default(), |mut p| {
            p.copy_from(&y[..10], y_stride, &[], 8);
        });
    }

    /// What the host writes, Arke reads back: the planes, the position, the color space, and a
    /// new serial for each frame.
    #[test]
    fn frames_written_read_back() {
        let mut writer = Writer::new(64, 36).unwrap();
        let reader = Reader::open(writer.fd()).unwrap();
        assert_eq!(reader.slots(), SLOTS);
        assert_eq!(reader.read(0, |_| ()), None, "nothing written yet");
        let color = Color {
            matrix: Matrix::Bt709,
            full_range: false,
        };
        let first = writer.write(1.5, color, fill(10)).unwrap();
        let second = writer.write(1.54, color, fill(20)).unwrap();
        assert_ne!(first, second);
        let (serial, y, cb_cr, position, read_color) = reader
            .read(second, |f| {
                (
                    f.serial,
                    f.y[f.layout.y_stride * 35 + 63],
                    f.cb_cr[f.layout.cb_cr_stride * 17 + 63],
                    f.position,
                    f.color,
                )
            })
            .unwrap();
        assert_eq!((y, cb_cr, position, read_color), (20, 21, 1.54, color));
        let older = reader.read(first, |f| f.serial).unwrap();
        assert!(serial > older);
        assert_eq!(reader.read(SLOTS, |_| ()), None);
    }

    /// The host never writes into the slot Arke reads, nor the one it handed over last; with
    /// both taken it still has one, and only a ring with every slot taken drops a frame.
    #[test]
    fn the_host_keeps_out_of_slots_in_use() {
        let mut writer = Writer::new(16, 16).unwrap();
        let reader = Reader::open(writer.fd()).unwrap();
        let color = Color::default();
        let last = writer.write(0., color, fill(1)).unwrap();
        let read = (last + 1) % SLOTS;
        writer.map.lock(read).fetch_add(1, Ordering::Acquire);
        for value in 2..8 {
            let slot = writer.write(0., color, fill(value)).unwrap();
            assert_ne!(slot, read);
        }
        // Arke holds a second slot too (two windows drawing): the only one left is the last.
        let both = (0..SLOTS)
            .find(|&s| s != read && Some(s) != writer.last)
            .unwrap();
        writer.map.lock(both).fetch_add(1, Ordering::Acquire);
        assert_eq!(writer.write(0., color, fill(9)), None);
        writer.map.lock(read).fetch_sub(1, Ordering::Release);
        assert_eq!(writer.write(0., color, fill(9)), Some(read));
        // While the host writes a slot, Arke skips it.
        writer.map.lock(both).fetch_sub(1, Ordering::Release);
        writer.map.lock(both).store(WRITING, Ordering::Release);
        assert_eq!(reader.read(both, |_| ()), None);
    }

    /// Arke maps only a sealed ring with a header that fits its file.
    #[test]
    fn only_a_sealed_ring_is_read() {
        let file = tempfile::tempfile().unwrap();
        file.set_len(1 << 16).unwrap();
        assert!(Reader::open(file.as_fd()).is_err(), "not a memfd");
        let writer = Writer::new(8, 8).unwrap();
        // A header claiming more slots than the file holds.
        writer.map.write(8, &(MAX_SLOTS as u32).to_ne_bytes());
        assert!(Reader::open(writer.fd()).is_err());
        writer.map.write(8, &(SLOTS as u32).to_ne_bytes());
        assert!(Reader::open(writer.fd()).is_ok());
        writer.map.write(0, b"XXXX");
        assert!(Reader::open(writer.fd()).is_err());
        // The seals hold: the host can't shrink the file under Arke's mapping.
        // SAFETY: changes the size of a descriptor this test owns (and fails, as it should).
        let shrunk = unsafe { libc::ftruncate(writer.fd().as_raw_fd(), 0) };
        assert_ne!(shrunk, 0);
    }

    /// A frame whose header doesn't fit its slot is not read.
    #[test]
    fn a_nonsense_frame_is_not_read() {
        let mut writer = Writer::new(32, 32).unwrap();
        let reader = Reader::open(writer.fd()).unwrap();
        let slot = writer.write(0., Color::default(), fill(3)).unwrap();
        let base = HEADER + slot * writer.slot_size;
        writer.map.write(base + 20, &100_000u32.to_ne_bytes());
        assert_eq!(reader.read(slot, |_| ()), None);
    }

    #[test]
    fn colors_survive_their_bits() {
        for matrix in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020] {
            for full_range in [false, true] {
                let color = Color { matrix, full_range };
                assert_eq!(Color::from_bits(color.to_bits()), color);
            }
        }
    }

    /// A handed-over descriptor is closed by [`close`].
    #[test]
    fn handles_close() {
        let writer = Writer::new(8, 8).unwrap();
        let fd = writer.fd().try_clone_to_owned().unwrap();
        let raw = std::os::fd::IntoRawFd::into_raw_fd(fd);
        close(raw as u64);
        // SAFETY: asks about a descriptor number; fails with EBADF once it is closed.
        let flags = unsafe { libc::fcntl(raw, libc::F_GETFD) };
        assert_eq!(flags, -1);
    }
}
