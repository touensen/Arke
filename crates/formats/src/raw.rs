// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Camera raw files' own previews (#333): the JPEG a camera keeps inside its raw file, found from
//! the file's structure alone, without a raw decoder.
//!
//! - TIFF-structured files (Canon CR2, Nikon NEF, Sony ARW, Adobe DNG, Olympus ORF, Panasonic
//!   RW2, Pentax PEF and the others below): the JPEGs the directories point to
//!   ([`crate::exif::previews`]); the largest one an ordinary decoder can show is taken
//!   (not the raw data some cameras keep in a lossless JPEG). IFD0's orientation says how to turn
//!   it, its EXIF what the camera was. Olympus and OM System name their full-size preview in the
//!   maker note instead (#2321), which is read the same way. Directories past [`HEAD`] (a DNG
//!   carries the camera's maker data after the picture) are read where they lie. A DNG converted
//!   without a JPEG preview shows the small uncompressed copy it has, or a Nikon's own JPEG from
//!   the maker note it kept (#2980).
//! - Fujifilm RAF: a whole JPEG, with its own EXIF, at an offset the header gives.
//! - Canon CR3: the JPEG in its `PRVW` box; orientation and EXIF from its `CMT1`/`CMT2` boxes.
//!
//! Every read is bounded: the file's first [`HEAD`] bytes for its structure, one directory at a
//! time for those past it, the start of each candidate for its frame header, and the chosen JPEG
//! itself only if it is at most [`MAX_PREVIEW`]. Damaged files give `None`, never a panic.

use std::io::{Read, Seek, SeekFrom};

use crate::exif::{self, PhotoInfo, PlainPicture};
use crate::photo_header::{box_body, jpeg_info, read_at};

/// Lowercase extensions of the raw files whose previews are read.
pub const RAW_EXTENSIONS: [&str; 20] = [
    "3fr", "arw", "cr2", "cr3", "dcr", "dng", "erf", "iiq", "kdc", "mef", "mos", "nef", "nrw",
    "orf", "pef", "raf", "raw", "rw2", "rwl", "srw",
];

/// How much of a raw file's start is read for its structure.
pub const HEAD: u64 = 1024 * 1024;
/// The largest preview read: a camera's full-size preview is 1 to 8 MB.
pub const MAX_PREVIEW: u64 = 32 * 1024 * 1024;
/// A JPEG shorter than this is no preview worth showing.
const MIN_PREVIEW: u64 = 512;
/// How far after a CR3's `PRVW` name its JPEG starts at most.
const PRVW_SEARCH: usize = 64;

/// Whether `ext` (lowercase, without the dot) is a camera raw file's.
pub fn is_raw_extension(ext: &str) -> bool {
    RAW_EXTENSIONS.contains(&ext)
}

/// A raw file's preview, and what the raw file says about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawPreview {
    /// It as a picture file: the JPEG as stored, or an uncompressed one in a TIFF of its own.
    pub picture: Vec<u8>,
    /// How to turn it (EXIF orientation, 1 to 8), when the raw file says and the picture may not.
    pub orientation: Option<u16>,
    /// The raw picture's size as stored (before the orientation), when the file gives it.
    pub size: Option<(u32, u32)>,
    /// The camera, lens and exposure from the raw file's EXIF.
    pub info: Option<PhotoInfo>,
}

/// The preview `r` (a camera's raw file) holds; `None` when there is none this can find or show.
pub fn embedded_preview<R: Read + Seek + ?Sized>(r: &mut R) -> Option<RawPreview> {
    let len = r.seek(SeekFrom::End(0)).ok()?;
    let head = read_at(r, 0, HEAD, len)?;
    if head.starts_with(b"FUJIFILMCCD-RAW") {
        return raf(r, &head, len);
    }
    if head.get(4..8) == Some(&b"ftyp"[..]) {
        return cr3(r, &head, len);
    }
    tiff(r, &head, len)
}

fn u32_be(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// The largest viewable JPEG the directories point to, else the largest uncompressed small copy.
fn tiff<R: Read + Seek + ?Sized>(r: &mut R, head: &[u8], len: u64) -> Option<RawPreview> {
    let summary = exif::summary(head)?;
    let previews = exif::previews(r, head, len);
    let picture = match largest_jpeg(r, len, previews.jpegs) {
        Some((offset, length)) => read_at(r, offset, length, len)?,
        None => previews
            .plain
            .iter()
            .filter_map(|plain| {
                let bytes = plain_bytes(plain)?;
                (bytes <= MAX_PREVIEW).then_some((bytes, plain))
            })
            .max_by_key(|&(bytes, _)| bytes)
            .and_then(|(_, plain)| plain_file(r, len, plain))?,
    };
    Some(RawPreview {
        picture,
        orientation: summary.orientation,
        size: summary.size,
        info: exif::parse(head),
    })
}

/// Where the largest of `candidates` an ordinary decoder can show lies.
fn largest_jpeg<R: Read + Seek + ?Sized>(
    r: &mut R,
    len: u64,
    candidates: Vec<(u64, u64)>,
) -> Option<(u64, u64)> {
    candidates
        .into_iter()
        .filter(|&(offset, length)| {
            (MIN_PREVIEW..=MAX_PREVIEW).contains(&length)
                && offset.checked_add(length).is_some_and(|end| end <= len)
        })
        .filter_map(|(offset, length)| {
            let info = jpeg_info(r, offset, offset + length)?;
            info.viewable().then(|| {
                (
                    u64::from(info.width) * u64::from(info.height),
                    offset,
                    length,
                )
            })
        })
        .max_by_key(|&(area, _, length)| (area, length))
        .map(|(_, offset, length)| (offset, length))
}

/// How many bytes the pixels of `plain` take.
fn plain_bytes(plain: &PlainPicture) -> Option<u64> {
    u64::from(plain.width)
        .checked_mul(u64::from(plain.height))?
        .checked_mul(3)
        .filter(|&bytes| bytes > 0)
}

/// `plain` as a TIFF file of its own, its rows in one strip, for the decoder every picture goes
/// through.
fn plain_file<R: Read + Seek + ?Sized>(
    r: &mut R,
    len: u64,
    plain: &PlainPicture,
) -> Option<Vec<u8>> {
    const SHORT: u16 = 3;
    const LONG: u16 = 4;
    const ENTRIES: u16 = 9;
    let bytes = plain_bytes(plain)?;
    // The directory at 8, its three sample sizes after it, then the pixels.
    let sizes_at = 8 + 2 + u32::from(ENTRIES) * 12 + 4;
    let pixels_at = sizes_at + 6;
    let entries: [(u16, u16, u32, u32); ENTRIES as usize] = [
        (0x0100, LONG, 1, plain.width),
        (0x0101, LONG, 1, plain.height),
        (0x0102, SHORT, 3, sizes_at),
        (0x0103, SHORT, 1, 1),
        (0x0106, SHORT, 1, 2),
        (0x0111, LONG, 1, pixels_at),
        (0x0115, SHORT, 1, 3),
        (0x0116, LONG, 1, plain.height),
        (0x0117, LONG, 1, u32::try_from(bytes).ok()?),
    ];
    let mut out = b"II*\0\x08\0\0\0".to_vec();
    out.extend(ENTRIES.to_le_bytes());
    for (tag, kind, count, value) in entries {
        out.extend(tag.to_le_bytes());
        out.extend(kind.to_le_bytes());
        out.extend(count.to_le_bytes());
        out.extend(value.to_le_bytes());
    }
    out.extend(0u32.to_le_bytes());
    for _ in 0..3 {
        out.extend(8u16.to_le_bytes());
    }
    let mut left = bytes;
    for &(at, length) in &plain.strips {
        // A strip may be longer than its rows, never the picture.
        let take = length.min(left);
        let strip = read_at(r, at, take, len).filter(|s| s.len() as u64 == take)?;
        out.extend(strip);
        left -= take;
    }
    (left == 0).then_some(out)
}

/// Fujifilm: the JPEG's offset and length are at 84 and 88 of the header, big-endian.
fn raf<R: Read + Seek + ?Sized>(r: &mut R, head: &[u8], len: u64) -> Option<RawPreview> {
    let offset = u64::from(u32_be(head, 84)?);
    let length = u64::from(u32_be(head, 88)?);
    if !(MIN_PREVIEW..=MAX_PREVIEW).contains(&length) || offset.checked_add(length)? > len {
        return None;
    }
    jpeg_info(r, offset, offset + length).filter(super::photo_header::JpegInfo::viewable)?;
    Some(RawPreview {
        picture: read_at(r, offset, length, len)?,
        // The JPEG carries its own EXIF, orientation included.
        orientation: None,
        size: None,
        info: None,
    })
}

/// Canon CR3: the `PRVW` box's JPEG, its length in the four bytes before it.
fn cr3<R: Read + Seek + ?Sized>(r: &mut R, head: &[u8], len: u64) -> Option<RawPreview> {
    let name = head.windows(4).position(|w| w == b"PRVW")?;
    let search = head.get(name + 4..(name + 4 + PRVW_SEARCH).min(head.len()))?;
    let soi = name + 4 + search.windows(2).position(|w| w == [0xFF, 0xD8])?;
    let length = u64::from(u32_be(head, soi.checked_sub(4)?)?);
    let offset = soi as u64;
    if !(MIN_PREVIEW..=MAX_PREVIEW).contains(&length) || offset.checked_add(length)? > len {
        return None;
    }
    jpeg_info(r, offset, offset + length).filter(super::photo_header::JpegInfo::viewable)?;
    let main = box_body(head, *b"CMT1");
    let exif_fields = box_body(head, *b"CMT2");
    let summary = main.and_then(exif::summary).unwrap_or_default();
    let camera = main.and_then(exif::parse);
    let shot = exif_fields.and_then(exif::parse);
    let info = match (camera, shot) {
        (Some(camera), Some(shot)) => Some(PhotoInfo {
            camera: camera.camera,
            ..shot
        }),
        (camera, shot) => shot.or(camera),
    };
    Some(RawPreview {
        picture: read_at(r, offset, length, len)?,
        orientation: summary.orientation,
        size: summary.size,
        info,
    })
}

/// Test fixtures: raw files' structure around a JPEG, built in code.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures {
    /// A little-endian TIFF-structured raw file: IFD0 with an orientation and a small preview
    /// (`thumb`) through its JPEG fields, and a SubIFD with the bigger one (`preview`) as a
    /// single JPEG strip; the raw data's lossless JPEG (`sensor`) in a third directory chained
    /// after IFD0.
    pub fn tiff_raw(orientation: u16, thumb: &[u8], preview: &[u8], sensor: &[u8]) -> Vec<u8> {
        fn entry(out: &mut Vec<u8>, tag: u16, kind: u16, count: u32, value: u32) {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&count.to_le_bytes());
            out.extend_from_slice(&value.to_le_bytes());
        }
        let len = |b: &[u8]| u32::try_from(b.len()).unwrap_or(0);
        // header 8 | IFD0 (4 entries) | SubIFD (3 entries) | IFD1 (3 entries) | data
        let ifd0_at = 8u32;
        let sub_at = ifd0_at + 2 + 4 * 12 + 4;
        let ifd1_at = sub_at + 2 + 3 * 12 + 4;
        let thumb_at = ifd1_at + 2 + 3 * 12 + 4;
        let preview_at = thumb_at + len(thumb);
        let sensor_at = preview_at + len(preview);
        let mut out = b"II*\0".to_vec();
        out.extend_from_slice(&ifd0_at.to_le_bytes());
        out.extend_from_slice(&4u16.to_le_bytes());
        entry(&mut out, 0x0112, 3, 1, u32::from(orientation));
        entry(&mut out, 0x014A, 4, 1, sub_at);
        entry(&mut out, 0x0201, 4, 1, thumb_at);
        entry(&mut out, 0x0202, 4, 1, len(thumb));
        out.extend_from_slice(&ifd1_at.to_le_bytes());
        out.extend_from_slice(&3u16.to_le_bytes());
        entry(&mut out, 0x0103, 3, 1, 7);
        entry(&mut out, 0x0111, 4, 1, preview_at);
        entry(&mut out, 0x0117, 4, 1, len(preview));
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&3u16.to_le_bytes());
        entry(&mut out, 0x0103, 3, 1, 7);
        entry(&mut out, 0x0111, 4, 1, sensor_at);
        entry(&mut out, 0x0117, 4, 1, len(sensor));
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(thumb);
        out.extend_from_slice(preview);
        out.extend_from_slice(sensor);
        out
    }

    /// Which header an Olympus or OM System maker note starts with.
    #[derive(Clone, Copy)]
    pub enum MakerHeader {
        /// `OLYMP\0`: offsets from the TIFF start, the file's byte order.
        Old,
        /// `OLYMPUS\0II\x03\0`: offsets from the note's start.
        Olympus,
        /// `OM SYSTEM\0\0\0II\x04\0`: offsets from the note's start.
        OmSystem,
    }

    fn entry(out: &mut Vec<u8>, little: bool, (tag, kind, count, value): (u16, u16, u32, u32)) {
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
        out.extend_from_slice(&u16b(tag));
        out.extend_from_slice(&u16b(kind));
        out.extend_from_slice(&u32b(count));
        out.extend_from_slice(&u32b(value));
    }

    /// A raw file of an Olympus or OM System camera: IFD0 with only the Exif pointer, the Exif
    /// directory with the maker note, and in the note the camera settings naming `preview` (which
    /// lies inside the note, as the cameras write it). `gap` zero bytes lie between IFD0 and the
    /// Exif directory, to push the maker data past the file's first megabyte. `maker_little` is the
    /// byte order of a new-style header (the old one has the file's). With `gap` 0 the Exif
    /// pointer's value is at byte 18, the `MakerNote` entry's offset at 36, and the camera
    /// settings pointer at `44 + header length + 10`.
    pub fn orf_raw(
        header: MakerHeader,
        file_little: bool,
        maker_little: bool,
        gap: usize,
        preview: &[u8],
    ) -> Vec<u8> {
        let u16b = |v: u16, little: bool| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let u32b = |v: u32, little: bool| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let to32 = |n: usize| u32::try_from(n).unwrap_or(0);
        let little_of_maker = match header {
            MakerHeader::Old => file_little,
            _ => maker_little,
        };
        let order: &[u8] = if little_of_maker { b"II" } else { b"MM" };
        let mut head: Vec<u8> = match header {
            MakerHeader::Old => b"OLYMP\0\x01\0".to_vec(),
            MakerHeader::Olympus => b"OLYMPUS\0".to_vec(),
            MakerHeader::OmSystem => b"OM SYSTEM\0\0\0".to_vec(),
        };
        if !matches!(header, MakerHeader::Old) {
            head.extend_from_slice(order);
            let version: u16 = if matches!(header, MakerHeader::Olympus) {
                3
            } else {
                4
            };
            head.extend_from_slice(&u16b(version, little_of_maker));
        }
        // header 8 | IFD0 (1 entry) | gap | Exif IFD (1 entry) | note
        let exif_at = to32(8 + 2 + 12 + 4 + gap);
        let note_at = exif_at + 2 + 12 + 4;
        let maker_dir = to32(head.len());
        let settings_dir = maker_dir + 2 + 12 + 4;
        let preview_rel = settings_dir + 2 + 2 * 12 + 4;
        let base = if matches!(header, MakerHeader::Old) {
            0
        } else {
            note_at
        };
        let note_len = preview_rel + to32(preview.len());

        let mut out = if file_little {
            b"II*\0".to_vec()
        } else {
            b"MM\0*".to_vec()
        };
        out.extend_from_slice(&u32b(8, file_little));
        out.extend_from_slice(&u16b(1, file_little));
        entry(&mut out, file_little, (0x8769, 4, 1, exif_at));
        out.extend_from_slice(&[0; 4]);
        out.resize(out.len() + gap, 0);
        out.extend_from_slice(&u16b(1, file_little));
        entry(&mut out, file_little, (0x927C, 7, note_len, note_at));
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&head);
        out.extend_from_slice(&u16b(1, little_of_maker));
        let rel = |n: u32| note_at + n - base;
        entry(
            &mut out,
            little_of_maker,
            (0x2020, 13, 1, rel(settings_dir)),
        );
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&u16b(2, little_of_maker));
        entry(&mut out, little_of_maker, (0x0101, 4, 1, rel(preview_rel)));
        entry(
            &mut out,
            little_of_maker,
            (0x0102, 4, 1, to32(preview.len())),
        );
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(preview);
        out
    }

    /// A little-endian DNG-like file whose only preview is in a SubIFD (a single JPEG strip) that
    /// lies `gap` bytes into the file.
    pub fn far_subifd(gap: usize, preview: &[u8]) -> Vec<u8> {
        let len = |b: &[u8]| u32::try_from(b.len()).unwrap_or(0);
        let sub_at = u32::try_from(8 + 2 + 12 + 4 + gap).unwrap_or(0);
        let preview_at = sub_at + 2 + 3 * 12 + 4;
        let mut out = b"II*\0".to_vec();
        out.extend_from_slice(&8u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        entry(&mut out, true, (0x014A, 4, 1, sub_at));
        out.extend_from_slice(&[0; 4]);
        out.resize(out.len() + gap, 0);
        out.extend_from_slice(&3u16.to_le_bytes());
        entry(&mut out, true, (0x0103, 3, 1, 7));
        entry(&mut out, true, (0x0111, 4, 1, preview_at));
        entry(&mut out, true, (0x0117, 4, 1, len(preview)));
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(preview);
        out
    }

    /// A big-endian DNG as a converter writes it without a JPEG preview: IFD0 is a small copy of
    /// the photo, `width` × `height` pixels of `rgb` in `strips` strips; with `nikon`, its private
    /// data keeps a Nikon maker note that names that JPEG.
    pub fn converted_dng(
        orientation: u16,
        (width, height): (u32, u32),
        rgb: &[u8],
        strips: usize,
        nikon: Option<&[u8]>,
    ) -> Vec<u8> {
        let to32 = |n: usize| u32::try_from(n).unwrap_or(0);
        // A SHORT value lies in the first two of the entry's four value bytes.
        let short = |v: u16| u32::from(v) << 16;
        let per = rgb.len().div_ceil(strips);
        let entries: u16 = 12;
        let sizes_at = 8 + 2 + usize::from(entries) * 12 + 4;
        let offsets_at = sizes_at + 6;
        let lengths_at = offsets_at + strips * 4;
        let pixels_at = lengths_at + strips * 4;
        let private_at = pixels_at + rgb.len();
        let private = nikon.map_or_default(private_data);
        let list = |at: usize, value: usize| to32(if strips == 1 { value } else { at });
        let mut out = b"MM\0*\0\0\0\x08".to_vec();
        out.extend(entries.to_be_bytes());
        for (tag, kind, count, value) in [
            (0x00FE, 4, 1, 1),
            (0x0100, 4, 1, width),
            (0x0101, 4, 1, height),
            (0x0102, 3, 3, to32(sizes_at)),
            (0x0103, 3, 1, short(1)),
            (0x0106, 3, 1, short(2)),
            (0x0111, 4, to32(strips), list(offsets_at, pixels_at)),
            (0x0112, 3, 1, short(orientation)),
            (0x0115, 3, 1, short(3)),
            (0x0117, 4, to32(strips), list(lengths_at, rgb.len())),
            (0x011C, 3, 1, short(1)),
            (0xC634, 1, to32(private.len()), to32(private_at)),
        ] {
            entry(&mut out, false, (tag, kind, count, value));
        }
        out.extend([0; 4]);
        out.extend([0, 8, 0, 8, 0, 8]);
        for at in 0..strips {
            out.extend(to32(pixels_at + at * per).to_be_bytes());
        }
        for strip in rgb.chunks(per) {
            out.extend(to32(strip.len()).to_be_bytes());
        }
        out.extend(rgb);
        out.extend(private);
        out
    }

    /// The private data of a converted DNG: another record of an odd length, then the maker note
    /// of a Nikon whose preview directory names `jpeg`.
    fn private_data(jpeg: &[u8]) -> Vec<u8> {
        let to32 = |n: usize| u32::try_from(n).unwrap_or(0);
        // In the note's own TIFF block: header 8 | directory (1 entry) | preview directory (2).
        let preview_dir = 8 + 2 + 12 + 4;
        let jpeg_at = preview_dir + 2 + 2 * 12 + 4;
        let mut note = b"II\0\0\0\0Nikon\0\x02\x10\0\0II*\0\x08\0\0\0".to_vec();
        note.extend(1u16.to_le_bytes());
        entry(&mut note, true, (0x0011, 4, 1, to32(preview_dir)));
        note.extend([0; 4]);
        note.extend(2u16.to_le_bytes());
        entry(&mut note, true, (0x0201, 4, 1, to32(jpeg_at)));
        entry(&mut note, true, (0x0202, 4, 1, to32(jpeg.len())));
        note.extend([0; 4]);
        note.extend(jpeg);
        let mut out = b"Adobe\0".to_vec();
        out.extend(b"SR2 \0\0\0\x03abc\0");
        out.extend(b"MakN");
        out.extend(to32(note.len()).to_be_bytes());
        out.extend(note);
        out
    }

    /// A Fujifilm RAF: the header, then `jpeg` at the offset it names.
    pub fn raf(jpeg: &[u8]) -> Vec<u8> {
        let mut out = b"FUJIFILMCCD-RAW 0201FF383501".to_vec();
        out.resize(100, 0);
        let offset = 100u32;
        out[84..88].copy_from_slice(&offset.to_be_bytes());
        out[88..92].copy_from_slice(&u32::try_from(jpeg.len()).unwrap_or(0).to_be_bytes());
        out.extend_from_slice(jpeg);
        out
    }

    /// A Canon CR3's start: `ftyp`, a `CMT1` box with `cmt1` (a TIFF block), then the `PRVW` box
    /// with `jpeg`.
    pub fn cr3(cmt1: &[u8], jpeg: &[u8]) -> Vec<u8> {
        let size = |n: usize| u32::try_from(n).unwrap_or(0).to_be_bytes();
        let mut out = Vec::new();
        out.extend_from_slice(&size(16));
        out.extend_from_slice(b"ftypcrx \0\0\0\x01");
        out.extend_from_slice(&size(8 + cmt1.len()));
        out.extend_from_slice(b"CMT1");
        out.extend_from_slice(cmt1);
        out.extend_from_slice(&size(8 + 16 + jpeg.len()));
        out.extend_from_slice(b"PRVW");
        out.extend_from_slice(&[0, 0, 0, 0, 0, 1]);
        out.extend_from_slice(&[0x06, 0x54, 0x04, 0x38, 0, 1]);
        out.extend_from_slice(&size(jpeg.len()));
        out.extend_from_slice(jpeg);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::{MakerHeader, converted_dng, cr3, far_subifd, orf_raw, raf, tiff_raw};
    use super::*;
    use crate::photo_header::fixtures::{jpeg_head, tiff_block};
    use std::io::Cursor;

    /// A JPEG of `w`×`h` padded to at least the smallest preview.
    fn jpeg(w: u16, h: u16) -> Vec<u8> {
        let mut out = jpeg_head(w, h, None);
        let end = out.split_off(out.len() - 2);
        out.resize(usize::try_from(MIN_PREVIEW).unwrap() + 100, 0);
        out.extend(end);
        out
    }

    fn lossless(w: u16, h: u16) -> Vec<u8> {
        let mut out = jpeg(w, h);
        let sof = out.windows(2).position(|x| x == [0xFF, 0xC0]).unwrap();
        out[sof + 1] = 0xC3;
        out
    }

    #[test]
    fn a_tiff_raw_gives_its_largest_viewable_preview_and_orientation() {
        let preview = jpeg(1620, 1080);
        let file = tiff_raw(8, &jpeg(160, 120), &preview, &lossless(6000, 4000));
        let got = embedded_preview(&mut Cursor::new(file)).unwrap();
        assert_eq!(
            got.picture, preview,
            "the bigger preview, not the sensor data"
        );
        assert_eq!(got.orientation, Some(8));
    }

    #[test]
    fn a_raf_gives_the_jpeg_its_header_names() {
        let preview = jpeg(1920, 1280);
        let got = embedded_preview(&mut Cursor::new(raf(&preview))).unwrap();
        assert_eq!(got.picture, preview);
        assert_eq!(got.orientation, None);
    }

    #[test]
    fn a_cr3_gives_its_prvw_jpeg_and_cmt1_orientation() {
        let preview = jpeg(1620, 1080);
        let cmt1 = tiff_block(6000, 4000, 6, "2026:03:04 05:06:07");
        let got = embedded_preview(&mut Cursor::new(cr3(&cmt1, &preview))).unwrap();
        assert_eq!(got.picture, preview);
        assert_eq!(got.orientation, Some(6));
        assert_eq!(got.size, Some((6000, 4000)));
    }

    fn head_len() -> usize {
        usize::try_from(HEAD).unwrap()
    }

    /// Every maker note header, in each byte order it can have, leads to the preview it names (#2321).
    #[test]
    fn an_olympus_maker_note_names_the_preview() {
        let preview = jpeg(4000, 3000);
        for file_little in [true, false] {
            for maker_little in [true, false] {
                for header in [
                    MakerHeader::Old,
                    MakerHeader::Olympus,
                    MakerHeader::OmSystem,
                ] {
                    let file = orf_raw(header, file_little, maker_little, 0, &preview);
                    let got = embedded_preview(&mut Cursor::new(file)).unwrap();
                    assert_eq!(got.picture, preview, "file little {file_little}");
                }
            }
        }
    }

    /// A DNG's directories and maker data past the first megabyte are read where they are.
    #[test]
    fn directories_past_the_head_are_read() {
        let preview = jpeg(1620, 1080);
        let far = far_subifd(head_len() + 4096, &preview);
        assert!(far.len() > head_len());
        let got = embedded_preview(&mut Cursor::new(far)).unwrap();
        assert_eq!(got.picture, preview);
        for header in [MakerHeader::Olympus, MakerHeader::OmSystem] {
            let file = orf_raw(header, true, true, head_len() + 4096, &preview);
            let got = embedded_preview(&mut Cursor::new(file)).unwrap();
            assert_eq!(got.picture, preview);
        }
    }

    /// #2980: a DNG converted without a JPEG preview has the Nikon's from the note it keeps, else
    /// its small uncompressed copy.
    #[test]
    fn a_converted_dng_gives_the_nikon_preview_or_its_small_copy() {
        let rgb: Vec<u8> = (0..4 * 3 * 3).collect();
        let preview = jpeg(640, 424);
        let file = converted_dng(6, (4, 3), &rgb, 1, Some(&preview));
        let got = embedded_preview(&mut Cursor::new(file.clone())).unwrap();
        assert_eq!(got.picture, preview);
        assert_eq!(got.orientation, Some(6));
        for end in 0..file.len() {
            let _ = embedded_preview(&mut Cursor::new(file[..end].to_vec()));
        }

        for strips in [1, 3] {
            let file = converted_dng(6, (4, 3), &rgb, strips, None);
            let got = embedded_preview(&mut Cursor::new(file.clone())).unwrap();
            assert!(got.picture.starts_with(b"II*\0") && got.picture.ends_with(&rgb));
            assert_eq!(got.orientation, Some(6), "{strips} strips");
            let short = file[..file.len() - 1].to_vec();
            assert_eq!(embedded_preview(&mut Cursor::new(short)), None);
        }
    }

    /// A maker note's preview cut short by the end of the file is not shown.
    #[test]
    fn a_cut_maker_note_preview_is_not_shown() {
        let mut file = orf_raw(MakerHeader::OmSystem, true, true, 0, &jpeg(4000, 3000));
        file.truncate(file.len() - 10);
        assert_eq!(embedded_preview(&mut Cursor::new(file)), None);
    }

    /// Offsets outside the file, loops, and cut files give nothing and never panic.
    #[test]
    fn damaged_maker_data_gives_nothing() {
        let preview = jpeg(4000, 3000);
        let put = |file: &mut Vec<u8>, at: usize, value: u32| {
            file[at..at + 4].copy_from_slice(&value.to_le_bytes());
        };
        let header = 12;
        let settings_ptr = 44 + header + 10;
        let base = orf_raw(MakerHeader::Olympus, true, true, 0, &preview);
        assert!(embedded_preview(&mut Cursor::new(base.clone())).is_some());
        // (where, what): the Exif pointer, the note's offset, the settings pointer and the
        // preview's start and length, each outside the file; then loops.
        let cases: [(usize, u32); 8] = [
            (18, u32::MAX),
            (36, u32::MAX),
            (settings_ptr, u32::MAX),
            (settings_ptr + 18, u32::MAX),
            (settings_ptr + 30, u32::MAX),
            // The settings directory is the maker directory itself.
            (settings_ptr, u32::try_from(header).unwrap()),
            // The note starts at the Exif directory; the Exif pointer is IFD0.
            (36, 26),
            (18, 8),
        ];
        for (at, value) in cases {
            let mut file = base.clone();
            put(&mut file, at, value);
            assert_eq!(
                embedded_preview(&mut Cursor::new(file)),
                None,
                "{at} -> {value}"
            );
        }
        // Cut anywhere: no panic.
        for end in 0..base.len() {
            let _ = embedded_preview(&mut Cursor::new(base[..end].to_vec()));
        }
    }

    #[test]
    fn files_without_a_preview_give_nothing() {
        assert_eq!(embedded_preview(&mut Cursor::new(b"II*\0".to_vec())), None);
        assert_eq!(embedded_preview(&mut Cursor::new(Vec::<u8>::new())), None);
        // Only the sensor's lossless JPEG.
        let file = tiff_raw(1, &[], &[], &lossless(100, 100));
        assert_eq!(embedded_preview(&mut Cursor::new(file)), None);
        // A preview pointing past the end of the file.
        let mut cut = tiff_raw(1, &[], &jpeg(100, 100), &[]);
        cut.truncate(cut.len() - 10);
        assert_eq!(embedded_preview(&mut Cursor::new(cut)), None);
        assert!(is_raw_extension("cr3") && is_raw_extension("nef"));
        assert!(!is_raw_extension("jpg") && !is_raw_extension("NEF"));
    }
}
