// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Photo EXIF: date taken, camera, lens, exposure. Reads only the fields the preview
//! shows; not a full EXIF parser.
//!
//! Input is raw TIFF-structured data (from `image`'s `exif_metadata()`; a JPEG
//! `Exif\0\0` prefix is stripped). GPS is skipped on purpose so the preview never shows
//! where a photo was taken. Corrupt fields are skipped, never a panic.
//!
//! The same reader finds what the photo wall needs (#289: [`summary`], the shape and the day a
//! picture was taken) and where a camera's raw file keeps its JPEG previews (#333,
//! [`previews`]). Camera raw files are TIFF files with their own signatures (Olympus `IIRO`,
//! Panasonic `IIU`), which are read the same way.

use std::borrow::Cow;
use std::io::{Read, Seek};

use crate::photo_header::read_at;

/// Formatted capture info for the preview.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhotoInfo {
    /// "2026-05-01 13:22"
    pub taken: Option<String>,
    /// "Apple iPhone 15 Pro"
    pub camera: Option<String>,
    /// Lens model, e.g. "iPhone 15 Pro back camera 6.86mm f/1.78".
    pub lens: Option<String>,
    /// "1/125 s · f/1.8 · ISO 100 · 26 mm"
    pub exposure: Option<String>,
}

impl PhotoInfo {
    /// No capture info at all (the preview hides the section).
    pub const fn is_empty(&self) -> bool {
        self.taken.is_none()
            && self.camera.is_none()
            && self.lens.is_none()
            && self.exposure.is_none()
    }
}

const MAKE: u16 = 0x010F;
const MODEL: u16 = 0x0110;
const EXIF_IFD: u16 = 0x8769;
const EXPOSURE_TIME: u16 = 0x829A;
const F_NUMBER: u16 = 0x829D;
const ISO: u16 = 0x8827;
const DATE_TAKEN: u16 = 0x9003;
const FOCAL_LENGTH: u16 = 0x920A;
const FOCAL_35MM: u16 = 0xA405;
const LENS_MODEL: u16 = 0xA434;
const IMAGE_WIDTH: u16 = 0x0100;
const IMAGE_LENGTH: u16 = 0x0101;
const COMPRESSION: u16 = 0x0103;
const STRIP_OFFSETS: u16 = 0x0111;
const ORIENTATION: u16 = 0x0112;
const STRIP_BYTE_COUNTS: u16 = 0x0117;
const SUB_IFDS: u16 = 0x014A;
const JPEG_OFFSET: u16 = 0x0201;
const JPEG_LENGTH: u16 = 0x0202;
const PIXEL_X: u16 = 0xA002;
const PIXEL_Y: u16 = 0xA003;
/// Panasonic's full-size preview in IFD0 of an `.rw2` file: a whole JPEG as the field's value.
const JPG_FROM_RAW: u16 = 0x002E;
/// The Exif directory's maker note.
const MAKER_NOTE: u16 = 0x927C;
/// An Olympus or OM System maker note's camera settings directory.
const CAMERA_SETTINGS: u16 = 0x2020;
/// Where, and how long, the preview JPEG is, in those camera settings.
const PREVIEW_IMAGE_START: u16 = 0x0101;
const PREVIEW_IMAGE_LENGTH: u16 = 0x0102;
/// What a directory's picture is: bit 0 marks a small copy of another one in the file.
const SUBFILE_TYPE: u16 = 0x00FE;
const BITS_PER_SAMPLE: u16 = 0x0102;
/// How the numbers of a pixel are colours: 2 is red, green and blue.
const PHOTOMETRIC: u16 = 0x0106;
const SAMPLES_PER_PIXEL: u16 = 0x0115;
/// Whether a pixel's numbers lie side by side (1) or each colour apart.
const PLANAR: u16 = 0x011C;
/// What the program that made a DNG keeps for itself: Adobe's keeps the camera's maker note.
const DNG_PRIVATE: u16 = 0xC634;
/// A Nikon maker note's preview directory.
const NIKON_PREVIEW: u16 = 0x0011;
/// How many directories a file's chain and sub-directories are followed through at most.
const MAX_IFDS: usize = 16;

/// The day a photo was taken, from EXIF's `DateTimeOriginal` (#289).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CaptureDate {
    /// Year, as written (1800 to 9999).
    pub year: u16,
    /// Month, 1 to 12.
    pub month: u8,
    /// Day of the month, 1 to 31.
    pub day: u8,
}

impl CaptureDate {
    /// EXIF's `2026:05:01 13:22:10` (or with dashes); `None` for a blank date (`0000:00:00`, as
    /// cameras without a clock write) or one that can't be.
    pub fn parse(raw: &str) -> Option<Self> {
        let bytes = raw.as_bytes();
        if bytes.len() < 10 || !matches!(bytes[4], b':' | b'-') || !matches!(bytes[7], b':' | b'-')
        {
            return None;
        }
        let year: u16 = raw.get(0..4)?.parse().ok()?;
        let month: u8 = raw.get(5..7)?.parse().ok()?;
        let day: u8 = raw.get(8..10)?.parse().ok()?;
        ((1800..=9999).contains(&year) && (1..=12).contains(&month) && (1..=31).contains(&day))
            .then_some(Self { year, month, day })
    }
}

/// What a TIFF or EXIF block says about a picture's shape and day (#289): enough to lay it out
/// before it is decoded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// EXIF orientation, 1 to 8 (5 to 8 turn the picture sideways).
    pub orientation: Option<u16>,
    /// The day it was taken.
    pub taken: Option<CaptureDate>,
    /// Width and height as stored, before the orientation turns them: EXIF's pixel size, else
    /// the largest picture the directories describe.
    pub size: Option<(u32, u32)>,
}

impl Summary {
    /// The orientation swaps width and height.
    pub const fn turns_sideways(&self) -> bool {
        matches!(self.orientation, Some(5..=8))
    }

    /// The size as the picture is shown, the orientation applied.
    pub const fn upright_size(&self) -> Option<(u32, u32)> {
        match self.size {
            Some((w, h)) if self.turns_sideways() => Some((h, w)),
            other => other,
        }
    }
}

struct Tiff<'a> {
    data: &'a [u8],
    little: bool,
}

#[derive(Clone, Copy)]
struct Field {
    kind: u16,
    count: u32,
    /// The value itself (if it fits in 4 bytes) or its offset.
    value_at: usize,
}

impl<'a> Tiff<'a> {
    /// The TIFF structure in `raw` (a JPEG's `Exif\0\0` prefix skipped), with the signatures
    /// camera raw files use too: Olympus' `IIRO`/`IIRS`/`MMOR` and Panasonic's `IIU`.
    fn open(raw: &'a [u8]) -> Option<Self> {
        let data = raw.strip_prefix(b"Exif\0\0").unwrap_or(raw);
        let little = match data.get(..4)? {
            [b'I', b'I', 42 | 0x55, 0] | [b'I', b'I', b'R', b'O' | b'S'] => true,
            [b'M', b'M', 0, 42] | [b'M', b'M', b'O', b'R'] => false,
            _ => return None,
        };
        Some(Self { data, little })
    }

    /// Where IFD0 starts.
    fn first_ifd(&self) -> Option<usize> {
        usize::try_from(self.u32(4)?).ok()
    }

    /// Where the directory after the one at `at` starts (`None` at the end of the chain).
    fn next_ifd(&self, at: usize) -> Option<usize> {
        let count = usize::from(self.u16(at)?);
        let next = self.u32(at.checked_add(2)?.checked_add(count * 12)?)?;
        (next != 0).then(|| usize::try_from(next).ok()).flatten()
    }

    /// The directory a pointer field (`EXIF_IFD`) of `fields` names, or none.
    fn sub_ifd(&self, fields: &[(u16, Field)], tag: u16) -> Vec<(u16, Field)> {
        find(fields, tag)
            .and_then(|f| self.u32(f.value_at))
            .and_then(|at| usize::try_from(at).ok())
            .map_or_default(|at| self.ifd(at))
    }

    /// Where the SubIFDs of `fields` start (a raw file's full-size picture and previews).
    fn sub_ifds(&self, fields: &[(u16, Field)]) -> Vec<usize> {
        let Some(f) = find(fields, SUB_IFDS).filter(|f| matches!(f.kind, 4 | 13)) else {
            return Vec::new();
        };
        let count = usize::try_from(f.count).unwrap_or(0).min(MAX_IFDS);
        (0..count)
            .filter_map(|i| self.u32(f.value_at.checked_add(i * 4)?))
            .filter_map(|at| usize::try_from(at).ok())
            .collect()
    }

    fn u16(&self, at: usize) -> Option<u16> {
        let b: [u8; 2] = self.data.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if self.little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    }

    fn u32(&self, at: usize) -> Option<u32> {
        let b: [u8; 4] = self.data.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if self.little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    }

    /// Fields of one IFD as (tag, field).
    fn ifd(&self, at: usize) -> Vec<(u16, Field)> {
        let Some(count) = self.u16(at) else {
            return Vec::new();
        };
        (0..usize::from(count))
            .filter_map(|i| {
                let entry = at.checked_add(2)?.checked_add(i * 12)?;
                let tag = self.u16(entry)?;
                let kind = self.u16(entry.checked_add(2)?)?;
                let count = self.u32(entry.checked_add(4)?)?;
                let unit = match kind {
                    1 | 2 | 7 => 1,
                    3 => 2,
                    // 13: a pointer to a directory, as SubIFDs are written by some cameras.
                    4 | 9 | 13 => 4,
                    5 | 10 => 8,
                    _ => return None,
                };
                let size = usize::try_from(count).ok()?.checked_mul(unit)?;
                let value_at = if size <= 4 {
                    entry.checked_add(8)?
                } else {
                    usize::try_from(self.u32(entry.checked_add(8)?)?).ok()?
                };
                Some((
                    tag,
                    Field {
                        kind,
                        count,
                        value_at,
                    },
                ))
            })
            .collect()
    }

    fn ascii(&self, f: Field) -> Option<String> {
        if f.kind != 2 {
            return None;
        }
        let bytes = self
            .data
            .get(f.value_at..f.value_at.checked_add(usize::try_from(f.count).ok()?)?)?;
        let text = String::from_utf8_lossy(bytes);
        let text = text.trim_matches(|c: char| c == '\0' || c.is_whitespace());
        (!text.is_empty()).then(|| text.to_owned())
    }

    fn rational(&self, f: Field) -> Option<(u32, u32)> {
        if f.kind != 5 && f.kind != 10 {
            return None;
        }
        let (n, d) = (self.u32(f.value_at)?, self.u32(f.value_at.checked_add(4)?)?);
        (d != 0).then_some((n, d))
    }

    fn short(&self, f: Field) -> Option<u32> {
        match f.kind {
            3 => self.u16(f.value_at).map(u32::from),
            4 => self.u32(f.value_at),
            _ => None,
        }
    }
}

fn find(fields: &[(u16, Field)], tag: u16) -> Option<Field> {
    fields.iter().find(|(t, _)| *t == tag).map(|(_, f)| *f)
}

/// Parses EXIF; `None` if there is nothing to show.
pub fn parse(raw: &[u8]) -> Option<PhotoInfo> {
    let tiff = Tiff::open(raw)?;
    let ifd0 = tiff.ifd(tiff.first_ifd()?);
    // A block holding the Exif fields themselves in its first directory (a Canon CR3's `CMT2`)
    // has no pointer to them.
    let exif = if find(&ifd0, EXIF_IFD).is_some() {
        tiff.sub_ifd(&ifd0, EXIF_IFD)
    } else {
        ifd0.clone()
    };

    let make = find(&ifd0, MAKE).and_then(|f| tiff.ascii(f));
    let model = find(&ifd0, MODEL).and_then(|f| tiff.ascii(f));
    let camera = match (make, model) {
        // The model often includes the make already ("Canon EOS R6"); don't repeat it.
        (Some(make), Some(model)) if model.to_lowercase().starts_with(&make.to_lowercase()) => {
            Some(model)
        }
        (Some(make), Some(model)) => Some(format!("{make} {model}")),
        (make, model) => make.or(model),
    };
    let taken = find(&exif, DATE_TAKEN)
        .and_then(|f| tiff.ascii(f))
        .map(|d| format_date(&d));
    let lens = find(&exif, LENS_MODEL).and_then(|f| tiff.ascii(f));

    let mut parts: Vec<String> = Vec::new();
    if let Some((n, d)) = find(&exif, EXPOSURE_TIME).and_then(|f| tiff.rational(f)) {
        parts.push(format_exposure(n, d));
    }
    if let Some((n, d)) = find(&exif, F_NUMBER).and_then(|f| tiff.rational(f)) {
        parts.push(format!("f/{}", trim_float(f64::from(n) / f64::from(d))));
    }
    if let Some(iso) = find(&exif, ISO).and_then(|f| tiff.short(f)) {
        parts.push(format!("ISO {iso}"));
    }
    // The 35mm-equivalent focal length reads better (a phone's 6.8 mm is really 24 mm).
    if let Some(mm) = find(&exif, FOCAL_35MM)
        .and_then(|f| tiff.short(f))
        .filter(|&mm| mm > 0)
    {
        parts.push(format!("{mm} mm"));
    } else if let Some((n, d)) = find(&exif, FOCAL_LENGTH).and_then(|f| tiff.rational(f)) {
        parts.push(format!("{} mm", trim_float(f64::from(n) / f64::from(d))));
    }
    let info = PhotoInfo {
        taken,
        camera,
        lens,
        exposure: (!parts.is_empty()).then(|| parts.join(" · ")),
    };
    (!info.is_empty()).then_some(info)
}

/// The picture's orientation, day taken and stored size from a TIFF or EXIF block (#289);
/// `None` when it isn't one. Fields that can't be read are left out.
pub fn summary(raw: &[u8]) -> Option<Summary> {
    let tiff = Tiff::open(raw)?;
    let ifd0 = tiff.ifd(tiff.first_ifd()?);
    let exif = tiff.sub_ifd(&ifd0, EXIF_IFD);
    let orientation = find(&ifd0, ORIENTATION)
        .and_then(|f| tiff.short(f))
        .and_then(|v| u16::try_from(v).ok())
        .filter(|v| (1..=8).contains(v));
    let taken = find(&exif, DATE_TAKEN)
        .or_else(|| find(&ifd0, DATE_TAKEN))
        .and_then(|f| tiff.ascii(f))
        .and_then(|text| CaptureDate::parse(&text));
    let pair = |fields: &[(u16, Field)], w: u16, h: u16| {
        let w = find(fields, w).and_then(|f| tiff.short(f))?;
        let h = find(fields, h).and_then(|f| tiff.short(f))?;
        (w > 0 && h > 0).then_some((w, h))
    };
    // The largest picture the directories describe: a raw file's IFD0 may be a small preview,
    // its full size in a SubIFD.
    let largest = || {
        std::iter::once(pair(&ifd0, IMAGE_WIDTH, IMAGE_LENGTH))
            .chain(
                tiff.sub_ifds(&ifd0)
                    .into_iter()
                    .map(|at| pair(&tiff.ifd(at), IMAGE_WIDTH, IMAGE_LENGTH)),
            )
            .flatten()
            .max_by_key(|(w, h)| u64::from(*w) * u64::from(*h))
    };
    let size = pair(&exif, PIXEL_X, PIXEL_Y)
        .or_else(|| pair(&ifd0, PIXEL_X, PIXEL_Y))
        .or_else(largest);
    Some(Summary {
        orientation,
        taken,
        size,
    })
}

/// Where a TIFF-structured file (a camera's raw file) keeps JPEG pictures, as (offset, length)
/// in the file (#333, #2321): the JPEG fields and single JPEG strips of IFD0, the directories
/// chained after it and their SubIFDs, Panasonic's full-size preview, and the preview an Olympus
/// or OM System maker note names. `head` is the file's start, `len` the file's length. A
/// directory is read where it lies: from `head` when it is inside it (no read), else with one
/// bounded read, so a file whose directories or maker note lie far into it (a DNG that carries
/// the camera's maker data) is seen whole. Which candidate is a viewable preview (not the raw data
/// in a lossless JPEG) is for the caller to check.
///
/// A DNG converted from another raw file may have none of those (#2980): its preview is then an
/// uncompressed picture in a directory, and a Nikon's own JPEG lies in the maker note the
/// converter kept.
pub fn previews<R: Read + Seek + ?Sized>(r: &mut R, head: &[u8], len: u64) -> Previews {
    let mut out = Previews::default();
    let Some(tiff) = Tiff::open(head).filter(|_| !head.starts_with(b"Exif\0\0")) else {
        return out;
    };
    let Some(first) = tiff.u32(4) else {
        return out;
    };
    let frame = Frame {
        base: 0,
        little: tiff.little,
    };
    let mut walk = Walk { r, head, len };
    let mut queue = vec![u64::from(first)];
    let mut seen: Vec<u64> = Vec::new();
    while let Some(at) = queue.pop() {
        if seen.contains(&at) || seen.len() >= MAX_IFDS {
            continue;
        }
        seen.push(at);
        let Some(dir) = walk.dir(frame, at) else {
            continue;
        };
        walk.jpeg_fields(&dir, &mut out.jpegs);
        out.jpegs.extend(walk.kept_nikon_preview(&dir));
        out.plain.extend(walk.plain_picture(&dir));
        // The maker note lives in the Exif directory.
        if let Some(exif_at) = walk.pointer(&dir, EXIF_IFD)
            && !seen.contains(&exif_at)
            && seen.len() < MAX_IFDS
        {
            seen.push(exif_at);
            if let Some(exif) = walk.dir(frame, exif_at)
                && let Some(found) = walk.maker_note_preview(&exif)
            {
                out.jpegs.push(found);
            }
        }
        queue.extend(walk.sub_ifds(&dir));
        queue.extend(dir.next);
    }
    out
}

/// The pictures a raw file's directories name ([`previews`]).
#[derive(Debug, Default)]
pub struct Previews {
    /// Where JPEGs may be: (offset, length) in the file.
    pub jpegs: Vec<(u64, u64)>,
    /// Small copies stored uncompressed.
    pub plain: Vec<PlainPicture>,
}

/// A small copy of the photo stored uncompressed: red, green and blue, a byte each, row by row.
#[derive(Debug)]
pub struct PlainPicture {
    /// In pixels.
    pub width: u32,
    /// In pixels.
    pub height: u32,
    /// Its rows in order, in pieces: (offset, length) in the file.
    pub strips: Vec<(u64, u64)>,
}

/// Where offsets inside a directory count from, and its byte order.
#[derive(Clone, Copy)]
struct Frame {
    base: u64,
    little: bool,
}

/// One directory entry, its value located in the file.
#[derive(Clone, Copy)]
struct Entry {
    kind: u16,
    count: u32,
    /// Where the value lies in the file (the entry's own value field when `inline`).
    value: u64,
    /// The entry's four value bytes, the value itself when `inline`.
    raw: [u8; 4],
    inline: bool,
}

struct Dir {
    frame: Frame,
    fields: Vec<(u16, Entry)>,
    /// Where the directory chained after this one starts.
    next: Option<u64>,
}

impl Dir {
    fn get(&self, tag: u16) -> Option<Entry> {
        self.fields.iter().find(|(t, _)| *t == tag).map(|(_, e)| *e)
    }
}

fn read16(b: &[u8], at: usize, little: bool) -> Option<u16> {
    let b: [u8; 2] = b.get(at..at.checked_add(2)?)?.try_into().ok()?;
    Some(if little {
        u16::from_le_bytes(b)
    } else {
        u16::from_be_bytes(b)
    })
}

fn read32(b: &[u8], at: usize, little: bool) -> Option<u32> {
    let b: [u8; 4] = b.get(at..at.checked_add(4)?)?.try_into().ok()?;
    Some(if little {
        u32::from_le_bytes(b)
    } else {
        u32::from_be_bytes(b)
    })
}

/// Reads a file's directories on demand: from its start (`head`) when they lie in it, else from
/// the file with a bounded read.
struct Walk<'a, R: ?Sized> {
    r: &'a mut R,
    head: &'a [u8],
    len: u64,
}

impl<'a, R: Read + Seek + ?Sized> Walk<'a, R> {
    /// Up to `n` bytes at `at`, fewer at the end of the file.
    fn bytes_upto(&mut self, at: u64, n: u64) -> Option<Cow<'a, [u8]>> {
        let head: &'a [u8] = self.head;
        let end = at.checked_add(n)?.min(self.len);
        if at > end {
            return None;
        }
        if end <= head.len() as u64 {
            let range = usize::try_from(at).ok()?..usize::try_from(end).ok()?;
            return head.get(range).map(Cow::Borrowed);
        }
        read_at(self.r, at, n, self.len).map(Cow::Owned)
    }

    /// Exactly `n` bytes at `at`.
    fn bytes(&mut self, at: u64, n: u64) -> Option<Cow<'a, [u8]>> {
        self.bytes_upto(at, n).filter(|b| b.len() as u64 == n)
    }

    /// The directory at `at`; entries of a kind this doesn't know are left out.
    fn dir(&mut self, frame: Frame, at: u64) -> Option<Dir> {
        let little = frame.little;
        let count = read16(&self.bytes(at, 2)?, 0, little)?;
        let size = 2 + u64::from(count) * 12;
        let buf = self.bytes_upto(at, size + 4)?;
        if (buf.len() as u64) < size {
            return None;
        }
        let next = read32(&buf, usize::try_from(size).ok()?, little)
            .filter(|&n| n != 0)
            .and_then(|n| frame.base.checked_add(u64::from(n)));
        let fields = (0..usize::from(count))
            .filter_map(|i| {
                let entry = 2 + i * 12;
                let tag = read16(&buf, entry, little)?;
                let kind = read16(&buf, entry + 2, little)?;
                let count = read32(&buf, entry + 4, little)?;
                let raw: [u8; 4] = buf.get(entry + 8..entry + 12)?.try_into().ok()?;
                let unit: u64 = match kind {
                    1 | 2 | 7 => 1,
                    3 => 2,
                    4 | 9 | 13 => 4,
                    5 | 10 => 8,
                    _ => return None,
                };
                let inline = u64::from(count).checked_mul(unit)? <= 4;
                let value = if inline {
                    at.checked_add(u64::try_from(entry + 8).ok()?)?
                } else {
                    let offset = if little {
                        u32::from_le_bytes(raw)
                    } else {
                        u32::from_be_bytes(raw)
                    };
                    frame.base.checked_add(u64::from(offset))?
                };
                Some((
                    tag,
                    Entry {
                        kind,
                        count,
                        value,
                        raw,
                        inline,
                    },
                ))
            })
            .collect();
        Some(Dir {
            frame,
            fields,
            next,
        })
    }

    /// A SHORT or LONG entry's number.
    fn number(&mut self, little: bool, e: Entry) -> Option<u64> {
        let width = match e.kind {
            3 => 2,
            4 | 13 => 4,
            _ => return None,
        };
        let buf: Cow<'_, [u8]> = if e.inline {
            Cow::Borrowed(&e.raw[..])
        } else {
            self.bytes(e.value, width)?
        };
        if width == 2 {
            read16(&buf, 0, little).map(u64::from)
        } else {
            read32(&buf, 0, little).map(u64::from)
        }
    }

    /// The number of `dir`'s entry `tag`.
    fn tag(&mut self, dir: &Dir, tag: u16) -> Option<u64> {
        let e = dir.get(tag)?;
        self.number(dir.frame.little, e)
    }

    /// Where `dir`'s pointer entry `tag` leads in the file.
    fn pointer(&mut self, dir: &Dir, tag: u16) -> Option<u64> {
        dir.frame.base.checked_add(self.tag(dir, tag)?)
    }

    /// Where the SubIFDs of `dir` start.
    fn sub_ifds(&mut self, dir: &Dir) -> Vec<u64> {
        let Some(e) = dir.get(SUB_IFDS).filter(|e| matches!(e.kind, 4 | 13)) else {
            return Vec::new();
        };
        let n = usize::try_from(e.count).unwrap_or(0).min(MAX_IFDS);
        let buf: Cow<'_, [u8]> = if e.inline {
            Cow::Borrowed(&e.raw[..])
        } else if let Some(b) = self.bytes(e.value, n as u64 * 4) {
            b
        } else {
            return Vec::new();
        };
        (0..n)
            .filter_map(|i| read32(&buf, i * 4, dir.frame.little))
            .filter_map(|o| dir.frame.base.checked_add(u64::from(o)))
            .collect()
    }

    /// The JPEG places one directory names: its JPEG fields, a single JPEG strip, Panasonic's
    /// full-size preview.
    fn jpeg_fields(&mut self, dir: &Dir, out: &mut Vec<(u64, u64)>) {
        let at = |base: u64, v: u64| base.checked_add(v);
        if let (Some(offset), Some(len)) = (
            self.tag(dir, JPEG_OFFSET)
                .and_then(|v| at(dir.frame.base, v)),
            self.tag(dir, JPEG_LENGTH),
        ) {
            out.push((offset, len));
        }
        let one_strip = dir.get(STRIP_OFFSETS).is_some_and(|e| e.count == 1);
        if one_strip
            && matches!(self.tag(dir, COMPRESSION), Some(6 | 7))
            && let (Some(offset), Some(len)) = (
                self.tag(dir, STRIP_OFFSETS)
                    .and_then(|v| at(dir.frame.base, v)),
                self.tag(dir, STRIP_BYTE_COUNTS),
            )
        {
            out.push((offset, len));
        }
        if let Some(e) = dir.get(JPG_FROM_RAW).filter(|e| e.kind == 7 && e.count > 4) {
            out.push((e.value, u64::from(e.count)));
        }
    }

    /// The numbers of `dir`'s entry `tag`, a list of at most `most`; empty when it isn't one.
    fn list(&mut self, dir: &Dir, tag: u16, most: u32) -> Vec<u64> {
        let Some(e) = dir.get(tag).filter(|e| e.count <= most) else {
            return Vec::new();
        };
        let width: usize = match e.kind {
            3 => 2,
            4 => 4,
            _ => return Vec::new(),
        };
        let n = usize::try_from(e.count).unwrap_or(0);
        let buf: Cow<'_, [u8]> = if e.inline {
            Cow::Borrowed(&e.raw[..])
        } else if let Some(b) = self.bytes(e.value, n as u64 * width as u64) {
            b
        } else {
            return Vec::new();
        };
        (0..n)
            .filter_map(|i| {
                if width == 2 {
                    read16(&buf, i * width, dir.frame.little).map(u64::from)
                } else {
                    read32(&buf, i * width, dir.frame.little).map(u64::from)
                }
            })
            .collect()
    }

    /// The uncompressed small copy of the photo `dir` describes, if that is what it describes.
    fn plain_picture(&mut self, dir: &Dir) -> Option<PlainPicture> {
        let is = |found: Option<u64>, wanted: u64| found == Some(wanted);
        let small_copy = self.tag(dir, SUBFILE_TYPE)? & 1 == 1;
        let rgb = is(self.tag(dir, COMPRESSION), 1)
            && is(self.tag(dir, PHOTOMETRIC), 2)
            && is(self.tag(dir, SAMPLES_PER_PIXEL), 3)
            && self.list(dir, BITS_PER_SAMPLE, 3) == [8, 8, 8]
            // Left out, the three lie side by side too.
            && self.tag(dir, PLANAR).is_none_or(|v| v == 1);
        if !small_copy || !rgb {
            return None;
        }
        let width = u32::try_from(self.tag(dir, IMAGE_WIDTH)?).ok()?;
        let height = u32::try_from(self.tag(dir, IMAGE_LENGTH)?).ok()?;
        // A strip is a row at least.
        let offsets = self.list(dir, STRIP_OFFSETS, height);
        let lengths = self.list(dir, STRIP_BYTE_COUNTS, height);
        if offsets.is_empty() || offsets.len() != lengths.len() {
            return None;
        }
        let strips = offsets
            .into_iter()
            .map(|at| dir.frame.base.checked_add(at))
            .zip(lengths)
            .map(|(at, len)| Some((at?, len)))
            .collect::<Option<_>>()?;
        Some(PlainPicture {
            width,
            height,
            strips,
        })
    }

    /// The preview a Nikon maker note names, in a DNG that keeps the note as its converter stored
    /// it: the private data's `MakN` record.
    fn kept_nikon_preview(&mut self, dir: &Dir) -> Option<(u64, u64)> {
        let data = dir.get(DNG_PRIVATE).filter(|e| e.kind == 1 && !e.inline)?;
        let end = data.value.checked_add(u64::from(data.count))?;
        // `Adobe\0`, then records: a name, a big-endian length, and as much data.
        if *self.bytes(data.value, 6)? != *b"Adobe\0" {
            return None;
        }
        let mut at = data.value + 6;
        let mut note = None;
        for _ in 0..MAX_IFDS {
            let record = self.bytes(at, 8).filter(|_| at + 8 <= end)?;
            // The note's byte order and where it was in the camera's file come before it.
            if record.starts_with(b"MakN") {
                note = Some(at + 8 + 6);
                break;
            }
            let length = u64::from(read32(&record, 4, false)?);
            // Records start at even places.
            at = at.checked_add(8 + length + length % 2)?;
        }
        let note = note?;
        // `Nikon\0` and a version, then a TIFF block of its own.
        let base = note + 10;
        let header = self.bytes(note, 18)?;
        let little = match header.get(10..14)? {
            b"II*\0" => true,
            b"MM\0*" => false,
            _ => return None,
        };
        if !header.starts_with(b"Nikon\0") {
            return None;
        }
        let frame = Frame { base, little };
        let first = base.checked_add(u64::from(read32(&header, 14, little)?))?;
        let maker = self.dir(frame, first)?;
        let preview_at = self.pointer(&maker, NIKON_PREVIEW)?;
        let preview = self.dir(frame, preview_at)?;
        let offset = self.pointer(&preview, JPEG_OFFSET)?;
        Some((offset, self.tag(&preview, JPEG_LENGTH)?))
    }

    /// The preview an Olympus or OM System maker note (the Exif directory's `MakerNote`) names in
    /// its camera settings: `PreviewImageStart` and `PreviewImageLength`.
    fn maker_note_preview(&mut self, exif: &Dir) -> Option<(u64, u64)> {
        let note = exif.get(MAKER_NOTE).filter(|e| e.kind == 7 && !e.inline)?;
        let header = self.bytes_upto(note.value, u64::from(note.count).min(MAKER_HEADER))?;
        let (start, frame) = olympus_header(&header, note.value, exif.frame)?;
        let maker = self.dir(frame, start)?;
        let settings_at = self.pointer(&maker, CAMERA_SETTINGS)?;
        let settings = self.dir(frame, settings_at)?;
        let offset = self.pointer(&settings, PREVIEW_IMAGE_START)?;
        Some((offset, self.tag(&settings, PREVIEW_IMAGE_LENGTH)?))
    }
}

/// How much of a maker note's start tells which header it has.
const MAKER_HEADER: u64 = 16;

/// Where the directory of an Olympus or OM System maker note at `note` starts, and what its
/// offsets count from: the old `OLYMP\0` header (eight bytes, offsets from the TIFF start, the
/// file's byte order), `OLYMPUS\0` and `OM SYSTEM\0` headers (twelve and sixteen bytes, their own
/// byte order after the name, offsets from the note's start).
fn olympus_header(header: &[u8], note: u64, outer: Frame) -> Option<(u64, Frame)> {
    let order = |at: usize| match header.get(at..at.checked_add(2)?)? {
        b"II" => Some(true),
        b"MM" => Some(false),
        _ => None,
    };
    let own = |little: bool| Frame { base: note, little };
    if header.starts_with(b"OLYMPUS\0") {
        Some((note.checked_add(12)?, own(order(8)?)))
    } else if header.starts_with(b"OM SYSTEM\0") {
        Some((note.checked_add(16)?, own(order(12)?)))
    } else if header.starts_with(b"OLYMP\0") {
        Some((note.checked_add(8)?, outer))
    } else {
        None
    }
}

/// The small JPEG a photo's EXIF block carries as its thumbnail (IFD1's `JPEGInterchangeFormat`
/// and its length, about 160 px on its long side from cameras and phones), as bytes of `raw` (the
/// block, its `Exif\0\0` prefix skipped or not). Only the directory after IFD0 is looked at, as
/// EXIF has it. `None` when there is none, or its place lies outside `raw` (a damaged block, or
/// one cut short) or doesn't start like a JPEG.
pub fn preview_jpeg(raw: &[u8]) -> Option<&[u8]> {
    let tiff = Tiff::open(raw)?;
    let ifd1 = tiff.next_ifd(tiff.first_ifd()?)?;
    let fields = tiff.ifd(ifd1);
    let value = |tag: u16| {
        find(&fields, tag)
            .and_then(|f| tiff.short(f))
            .and_then(|v| usize::try_from(v).ok())
    };
    let (at, len) = (value(JPEG_OFFSET)?, value(JPEG_LENGTH)?);
    let jpeg = tiff.data.get(at..at.checked_add(len)?)?;
    jpeg.starts_with(&[0xFF, 0xD8]).then_some(jpeg)
}

/// "2026:05:01 13:22:10" -> "2026-05-01 13:22"
fn format_date(raw: &str) -> String {
    let mut out = raw.to_owned();
    if raw.len() >= 10 && raw.as_bytes()[4] == b':' && raw.as_bytes()[7] == b':' {
        out.replace_range(4..5, "-");
        out.replace_range(7..8, "-");
    }
    if out.len() >= 16 && out.is_char_boundary(16) {
        out.truncate(16);
    }
    out
}

/// 1/125 s, 0.5 s, 2 s
fn format_exposure(n: u32, d: u32) -> String {
    if n == 0 {
        return "0 s".to_owned();
    }
    if n < d {
        let denominator = (f64::from(d) / f64::from(n)).round();
        format!("1/{denominator} s")
    } else {
        format!("{} s", trim_float(f64::from(n) / f64::from(d)))
    }
}

/// At most one decimal, trailing zeros dropped (1.8, 2, 5.6).
fn trim_float(v: f64) -> String {
    let mut s = format!("{v:.1}");
    if s.ends_with(".0") {
        s.truncate(s.len() - 2);
    }
    s
}

/// Test fixtures: EXIF blocks built in code, so no binary files are kept for them.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures {
    use super::{
        DATE_TAKEN, EXIF_IFD, EXPOSURE_TIME, F_NUMBER, FOCAL_35MM, ISO, LENS_MODEL, MAKE, MODEL,
    };

    /// Builds a minimal big-endian EXIF: IFD0 with make, model and the Exif IFD pointer;
    /// the Exif IFD with date, exposure etc.
    pub fn sample() -> Vec<u8> {
        struct W(Vec<u8>);
        impl W {
            fn u16(&mut self, v: u16) {
                self.0.extend_from_slice(&v.to_be_bytes());
            }
            fn u32(&mut self, v: u32) {
                self.0.extend_from_slice(&v.to_be_bytes());
            }
        }
        // Layout: header 8 | IFD0 (3 entries) | Exif IFD (6 entries) | data
        let ifd0_at = 8u32;
        let ifd0_len = 2 + 3 * 12 + 4;
        let exif_at = ifd0_at + ifd0_len;
        let exif_len = 2 + 6 * 12 + 4;
        let data_at = exif_at + exif_len;
        let make = b"Canon\0";
        let model = b"Canon EOS R6\0";
        let date = b"2026:05:01 13:22:10\0";
        let lens = b"RF24-105mm\0";
        let make_at = data_at;
        let model_at = make_at + make.len() as u32;
        let taken_at = model_at + model.len() as u32;
        let lens_at = taken_at + date.len() as u32;
        let exposure_at = lens_at + lens.len() as u32;
        let fnum_at = exposure_at + 8;

        let mut w = W(b"MM\0*".to_vec());
        w.u32(ifd0_at);
        w.u16(3);
        for (tag, kind, count, value) in [
            (MAKE, 2, make.len() as u32, make_at),
            (MODEL, 2, model.len() as u32, model_at),
            (EXIF_IFD, 4, 1, exif_at),
        ] {
            w.u16(tag);
            w.u16(kind);
            w.u32(count);
            w.u32(value);
        }
        w.u32(0);
        w.u16(6);
        for (tag, kind, count, value) in [
            (EXPOSURE_TIME, 5, 1, exposure_at),
            (F_NUMBER, 5, 1, fnum_at),
            // A SHORT sits in the first two bytes of the value field.
            (ISO, 3, 1, 400 << 16),
            (DATE_TAKEN, 2, date.len() as u32, taken_at),
            (FOCAL_35MM, 3, 1, 50 << 16),
            (LENS_MODEL, 2, lens.len() as u32, lens_at),
        ] {
            w.u16(tag);
            w.u16(kind);
            w.u32(count);
            w.u32(value);
        }
        w.u32(0);
        for s in [&make[..], &model[..], &date[..], &lens[..]] {
            w.0.extend_from_slice(s);
        }
        w.u32(1);
        w.u32(125);
        w.u32(28);
        w.u32(10);
        let mut out = b"Exif\0\0".to_vec();
        out.extend(w.0);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::sample;
    use super::*;

    #[test]
    fn reads_the_fields_we_show() {
        let info = parse(&sample()).unwrap();
        assert_eq!(info.taken.as_deref(), Some("2026-05-01 13:22"));
        assert_eq!(info.camera.as_deref(), Some("Canon EOS R6"));
        assert_eq!(info.lens.as_deref(), Some("RF24-105mm"));
        assert_eq!(
            info.exposure.as_deref(),
            Some("1/125 s · f/2.8 · ISO 400 · 50 mm")
        );
    }

    #[test]
    fn capture_dates_are_read_and_blank_ones_left_out() {
        let day = |year, month, day| Some(CaptureDate { year, month, day });
        assert_eq!(CaptureDate::parse("2026:05:01 13:22:10"), day(2026, 5, 1));
        assert_eq!(CaptureDate::parse("2026-12-31"), day(2026, 12, 31));
        assert_eq!(CaptureDate::parse("0000:00:00 00:00:00"), None);
        assert_eq!(CaptureDate::parse("2026:13:01 00:00:00"), None);
        assert_eq!(CaptureDate::parse("garbage"), None);
        assert_eq!(CaptureDate::parse(""), None);
    }

    /// The photo wall's summary: the day from the Exif IFD; no orientation or size in the sample.
    #[test]
    fn the_summary_has_the_day_taken() {
        let s = summary(&sample()).unwrap();
        assert_eq!(s.taken, CaptureDate::parse("2026:05:01"));
        assert_eq!((s.orientation, s.size), (None, None));
        assert!(!s.turns_sideways());
        assert_eq!(summary(b"not a tiff"), None);
        // Olympus' and Panasonic's signatures read as TIFF too.
        assert!(Tiff::open(b"IIRO\x08\0\0\0").is_some());
        assert!(Tiff::open(b"IIU\0\x08\0\0\0").is_some());
        let nothing = b"nothing";
        let mut file = std::io::Cursor::new(&nothing[..]);
        let found = previews(&mut file, nothing, nothing.len() as u64);
        assert!(found.jpegs.is_empty() && found.plain.is_empty());
    }

    /// A TIFF block (with the `Exif\0\0` prefix) whose IFD0 holds one orientation field and whose
    /// IFD1 says the preview is `len` bytes at `at`, followed by `preview`.
    fn with_preview(little: bool, at: u32, len: u32, preview: &[u8]) -> Vec<u8> {
        let u16b = |v: u16| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let u32b = |v: u32| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let mut w = b"Exif\0\0".to_vec();
        w.extend_from_slice(if little { b"II*\0" } else { b"MM\0*" });
        w.extend_from_slice(&u32b(8));
        // IFD0 at 8: one field, then IFD1 at 8 + 2 + 12 + 4 = 26.
        w.extend_from_slice(&u16b(1));
        w.extend_from_slice(&u16b(ORIENTATION));
        w.extend_from_slice(&u16b(3));
        w.extend_from_slice(&u32b(1));
        w.extend_from_slice(&u16b(6));
        w.extend_from_slice(&[0, 0]);
        w.extend_from_slice(&u32b(26));
        // IFD1: the JPEG's offset and length, as LONGs; the data follows at 26 + 2 + 24 + 4 = 56.
        w.extend_from_slice(&u16b(2));
        for (tag, value) in [(JPEG_OFFSET, at), (JPEG_LENGTH, len)] {
            w.extend_from_slice(&u16b(tag));
            w.extend_from_slice(&u16b(4));
            w.extend_from_slice(&u32b(1));
            w.extend_from_slice(&u32b(value));
        }
        w.extend_from_slice(&u32b(0));
        w.extend_from_slice(preview);
        w
    }

    /// IFD1's JPEG is found in either byte order, and nothing past the block is taken.
    #[test]
    fn the_preview_in_ifd1_is_found() {
        let preview = [0xFF, 0xD8, 1, 2, 3, 0xFF, 0xD9];
        for little in [true, false] {
            let block = with_preview(little, 56, 7, &preview);
            assert_eq!(preview_jpeg(&block), Some(&preview[..]), "little: {little}");
            assert_eq!(summary(&block).unwrap().orientation, Some(6));
            // Longer than the block, past its end, or not a JPEG: none.
            assert_eq!(preview_jpeg(&with_preview(little, 56, 8, &preview)), None);
            assert_eq!(
                preview_jpeg(&with_preview(little, u32::MAX, 7, &preview)),
                None
            );
            assert_eq!(preview_jpeg(&with_preview(little, 57, 6, &preview)), None);
            // Cut anywhere: none, and no panic.
            for end in 0..block.len() {
                assert_eq!(preview_jpeg(&block[..end]), None, "cut at {end}");
            }
        }
        // No IFD1 at all.
        assert_eq!(preview_jpeg(&sample()), None);
        assert_eq!(preview_jpeg(b"not a tiff"), None);
    }

    #[test]
    fn broken_data_is_ignored() {
        assert_eq!(parse(b""), None);
        assert_eq!(parse(b"II*\0\xff\xff\xff\xff"), None);
        let mut cut = sample();
        cut.truncate(40);
        // Readable fields are used, unreadable ones skipped, no panic.
        let _ = parse(&cut);
        assert_eq!(format_exposure(1, 2), "1/2 s");
        assert_eq!(format_exposure(2, 1), "2 s");
    }
}
