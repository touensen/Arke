// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A picture's shape and the day it was taken, for the photo wall (#289): read from its header
//! ([`crate::photo_header`], a few small reads whatever the file's size) on a background thread,
//! and kept with the thumbnails' rules ([`crate::thumb_cache`]): in memory, and on disk in the
//! same files, under the same kind of key (the file, its modified time and size), so an edited file
//! is read again and a folder seen before lays out at once. What the file says is kept even when
//! it is "no size" (not a picture this reads), so such a file isn't read again until it changes;
//! a read that failed is not, since that says nothing about the file.

use std::path::Path;
use std::time::SystemTime;

pub use crate::exif::CaptureDate;
use crate::thumb_cache::{ThumbCache, ThumbKey};

/// The `px` these records are kept under in the thumbnail cache: no thumbnail is decoded at it.
/// Not `u32::MAX`, where earlier versions kept them: those may hold "no size" for a file whose
/// read had only failed (#2144), and would never be read again. Under this one every header is
/// read once more, and what the cache kept before ages out.
pub const RECORD_PX: u32 = u32::MAX - 1;
/// The record's format, its first byte.
const RECORD_VERSION: u8 = 1;
/// Bytes in a record: version, width, height, year, month, day.
const RECORD_LEN: usize = 1 + 4 + 4 + 2 + 1 + 1;

/// A picture's size as shown (its EXIF orientation applied) and the day it was taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhotoMeta {
    /// Width in pixels; 0 when the header couldn't be read.
    pub width: u32,
    /// Height in pixels; 0 when the header couldn't be read.
    pub height: u32,
    /// The day it was taken (EXIF), if the picture says.
    pub taken: Option<CaptureDate>,
}

impl PhotoMeta {
    /// Read, but nothing found: not a picture this reads, or a damaged one.
    pub const UNKNOWN: Self = Self {
        width: 0,
        height: 0,
        taken: None,
    };

    /// Width over height, when the size is known.
    pub fn aspect(&self) -> Option<f32> {
        (self.width > 0 && self.height > 0).then(|| self.width as f32 / self.height as f32)
    }

    fn encode(self) -> Vec<u8> {
        let (year, month, day) = self.taken.map_or((0, 0, 0), |t| (t.year, t.month, t.day));
        let mut out = Vec::with_capacity(RECORD_LEN);
        out.push(RECORD_VERSION);
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        out.extend_from_slice(&year.to_le_bytes());
        out.push(month);
        out.push(day);
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != RECORD_LEN || bytes[0] != RECORD_VERSION {
            return None;
        }
        let u32_at = |at: usize| -> Option<u32> {
            Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
        };
        let year = u16::from_le_bytes([bytes[9], bytes[10]]);
        let (month, day) = (bytes[11], bytes[12]);
        Some(Self {
            width: u32_at(1)?,
            height: u32_at(5)?,
            taken: (year != 0).then_some(CaptureDate { year, month, day }),
        })
    }
}

/// The picture at `path` (listed with `modified` and `size`), from `cache` or its header.
/// Background thread: it may read the disk.
pub fn load(
    cache: &ThumbCache,
    fs: &dyn crate::Fs,
    path: &Path,
    modified: Option<SystemTime>,
    size: u64,
) -> PhotoMeta {
    let key = ThumbKey {
        path: path.to_path_buf(),
        modified,
        size,
        px: RECORD_PX,
    };
    // Only what the file itself says is kept: a size, or that its header isn't one this reads. A
    // read that failed (a file another program holds or an antivirus scan is going over, a share
    // that didn't answer) says nothing about the file, so nothing is kept and it is read again
    // the next time (#2144): kept, it would show no size and no preview of the picture for good.
    cache
        .load_record(&key, || match read_header(fs, path) {
            Header::Found(meta) => Some(meta.encode()),
            Header::Unreadable => Some(PhotoMeta::UNKNOWN.encode()),
            Header::Failed(kind) => {
                note_failed(path, kind);
                None
            }
        })
        .and_then(|bytes| PhotoMeta::decode(&bytes))
        .unwrap_or(PhotoMeta::UNKNOWN)
}

/// How reading a picture's header went.
enum Header {
    Found(PhotoMeta),
    /// The file's own bytes say it isn't a picture this reads, or a damaged one.
    Unreadable,
    /// The file couldn't be read (opened, or a read failed): nothing is known of its header.
    Failed(std::io::ErrorKind),
}

/// Remembers whether a read failed, for what the header reader gives up on without saying why.
struct Watched<'a> {
    inner: &'a mut dyn crate::fs::ReadSeek,
    failed: Option<std::io::ErrorKind>,
}

impl std::io::Read for Watched<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf);
        if let Err(e) = &read {
            self.failed = Some(e.kind());
        }
        read
    }
}

impl std::io::Seek for Watched<'_> {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        let at = self.inner.seek(to);
        if let Err(e) = &at {
            self.failed = Some(e.kind());
        }
        at
    }
}

fn read_header(fs: &dyn crate::Fs, path: &Path) -> Header {
    let mut file = match fs.open(path) {
        Ok(file) => file,
        Err(e) => return Header::Failed(e.kind()),
    };
    let mut watched = Watched {
        inner: &mut *file,
        failed: None,
    };
    let header = crate::photo_header::read(&mut watched);
    match (header, watched.failed) {
        (Some(header), _) => Header::Found(PhotoMeta {
            width: header.width,
            height: header.height,
            taken: header.taken,
        }),
        (None, Some(kind)) => Header::Failed(kind),
        (None, None) => Header::Unreadable,
    }
}

/// Failures [`note_failed`] already logged in this run.
static FAILED_LOGGED: crate::once::Seen = crate::once::Seen::new();

/// Logs a header that couldn't be read, once per run for each kind of failure: the picture shows
/// no size until a read works, and this says why.
fn note_failed(path: &Path, kind: std::io::ErrorKind) {
    if FAILED_LOGGED.first(&kind.to_string()) {
        log::info!(
            "photo header: could not read {} ({kind}); not remembered, read again next time",
            path.display()
        );
    }
}

/// The picture's header, read from the file; `None` when it can't be read. Background thread.
pub fn read(fs: &dyn crate::Fs, path: &Path) -> Option<PhotoMeta> {
    match read_header(fs, path) {
        Header::Found(meta) => Some(meta),
        Header::Unreadable | Header::Failed(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::photo_header::fixtures::{jpeg_head, tiff_block};

    #[test]
    fn records_round_trip_and_odd_ones_are_misses() {
        let meta = PhotoMeta {
            width: 4000,
            height: 3000,
            taken: Some(CaptureDate {
                year: 2026,
                month: 12,
                day: 6,
            }),
        };
        assert_eq!(PhotoMeta::decode(&meta.encode()), Some(meta));
        assert_eq!(
            PhotoMeta::decode(&PhotoMeta::UNKNOWN.encode()),
            Some(PhotoMeta::UNKNOWN)
        );
        assert_eq!(PhotoMeta::decode(&[]), None);
        assert_eq!(PhotoMeta::decode(&[9; RECORD_LEN]), None, "another version");
        assert_eq!(PhotoMeta::UNKNOWN.aspect(), None);
        assert_eq!(meta.aspect(), Some(4000. / 3000.));
    }

    /// Read once from the file, then from the cache: a second load doesn't read the file (it is
    /// gone), and an edited file (another size) is read again.
    #[test]
    fn a_header_is_read_once_and_kept() {
        let fs = crate::fake::FakeFs::new();
        let path = Path::new(r"C:\p\a.jpg");
        let tiff = tiff_block(4000, 3000, 6, "2026:12:24 10:00:00");
        fs.set_content(path, jpeg_head(4000, 3000, Some(&tiff)));
        let cache = ThumbCache::new(1 << 20, None);
        let first = load(&cache, fs.as_ref(), path, None, 100);
        assert_eq!((first.width, first.height), (3000, 4000));
        assert_eq!(first.taken.map(|t| t.day), Some(24));
        fs.set_content(path, Vec::new());
        assert_eq!(
            load(&cache, fs.as_ref(), path, None, 100),
            first,
            "from the cache"
        );
        assert_eq!(
            load(&cache, fs.as_ref(), path, None, 101),
            PhotoMeta::UNKNOWN,
            "changed: read again"
        );
    }

    /// A read that fails (the file can't be opened now) is not kept as "no size": the same file,
    /// listed the same way, is read again and gives its size once the read works (#2144). A
    /// header that is read but isn't a picture is kept, so that file is not read again.
    #[test]
    fn a_failed_read_is_not_remembered_but_a_bad_header_is() {
        let fs = crate::fake::FakeFs::new();
        let cache = ThumbCache::new(1 << 20, None);
        let busy = Path::new(r"C:\p\busy.jpg");
        // Nothing to open yet, as for a file another program holds.
        assert_eq!(
            load(&cache, fs.as_ref(), busy, None, 100),
            PhotoMeta::UNKNOWN
        );
        fs.set_content(busy, jpeg_head(4000, 3000, None));
        let meta = load(&cache, fs.as_ref(), busy, None, 100);
        assert_eq!((meta.width, meta.height), (4000, 3000), "read again");

        let broken = Path::new(r"C:\p\broken.jpg");
        fs.set_content(broken, vec![0x12; 200]);
        assert_eq!(
            load(&cache, fs.as_ref(), broken, None, 200),
            PhotoMeta::UNKNOWN
        );
        fs.set_content(broken, jpeg_head(4000, 3000, None));
        assert_eq!(
            load(&cache, fs.as_ref(), broken, None, 200),
            PhotoMeta::UNKNOWN,
            "what the file says is kept"
        );
    }
}
