// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A picture's shape and the day it was taken, from its first bytes (#289): what the photo wall
//! lays its pictures out with before any of them is decoded.
//!
//! Only headers are read, a few small reads per file whatever its size: a JPEG's segments up to
//! its frame header (its EXIF block among them), a PNG's header and chunks before the image data,
//! a WebP's chunks, a GIF's or BMP's fixed header, a JPEG XL's codestream header (#1661), the
//! start of a TIFF or a camera's raw file.
//! The orientation EXIF gives is applied, so the size is the one the picture is shown at.
//! Formats it doesn't know, and damaged headers, give `None`; nothing panics.

use std::io::{Read, Seek, SeekFrom};

use crate::exif::{self, CaptureDate, Summary};

/// A JPEG's EXIF block is one segment, at most this long.
const SEGMENT_MAX: u64 = 64 * 1024;
/// Segments walked through before giving up on finding a JPEG's frame header.
const MAX_SEGMENTS: usize = 128;
/// PNG and WebP chunks walked through at most.
const MAX_CHUNKS: usize = 64;
/// How much of a TIFF's start is read for its directories.
const TIFF_HEAD: u64 = 256 * 1024;
/// How much of a Canon CR3's start is searched for its TIFF blocks.
const CR3_HEAD: u64 = 512 * 1024;

/// A picture's shown size and capture day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhotoHeader {
    /// Width as shown (the EXIF orientation applied), in pixels.
    pub width: u32,
    /// Height as shown, in pixels.
    pub height: u32,
    /// The day it was taken, from EXIF; `None` without it.
    pub taken: Option<CaptureDate>,
}

impl PhotoHeader {
    fn from_summary(summary: &Summary) -> Option<Self> {
        let (width, height) = summary.upright_size()?;
        Some(Self {
            width,
            height,
            taken: summary.taken,
        })
    }
}

/// A JPEG's frame header and EXIF block, as far as the walk through its segments found them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JpegInfo {
    /// Width as stored (before the orientation), in pixels.
    pub width: u32,
    /// Height as stored, in pixels.
    pub height: u32,
    /// The frame header's marker (`0xC0` baseline, `0xC2` progressive, `0xC3` lossless...).
    pub frame: u8,
    /// Colour components (1 gray, 3 colour).
    pub components: u8,
    /// What its EXIF block says, if it has one.
    pub summary: Option<Summary>,
}

impl JpegInfo {
    /// Whether an ordinary decoder shows it as a picture: baseline or progressive, gray or
    /// colour. A camera's raw data in a lossless JPEG is not one.
    pub const fn viewable(&self) -> bool {
        matches!(self.frame, 0xC0..=0xC2) && matches!(self.components, 1 | 3)
    }
}

/// The header of the picture `r` holds; `None` for a format this doesn't read or a damaged one.
pub fn read<R: Read + Seek + ?Sized>(r: &mut R) -> Option<PhotoHeader> {
    let len = r.seek(SeekFrom::End(0)).ok()?;
    let first = read_at(r, 0, 96, len)?;
    match first.as_slice() {
        [0xFF, 0xD8, ..] => {
            let info = jpeg_info(r, 0, len)?;
            jpeg_header(&info)
        }
        [0x89, b'P', b'N', b'G', ..] => png(r, &first, len),
        [b'G', b'I', b'F', b'8', ..] => gif(&first),
        [b'B', b'M', ..] => bmp(&first),
        // JPEG XL: a bare codestream, or the container around one.
        [0xFF, 0x0A, ..] | [0, 0, 0, 0x0C, b'J', b'X', b'L', b' ', ..] => {
            let (width, height) = crate::jxl::size(r, &first, len)?;
            Some(PhotoHeader {
                width,
                height,
                taken: None,
            })
        }
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => webp(r, len),
        _ if first.starts_with(b"FUJIFILMCCD-RAW") => raf(r, &first, len),
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => cr3(r, len),
        _ => {
            let head = read_at(r, 0, TIFF_HEAD, len)?;
            PhotoHeader::from_summary(&exif::summary(&head)?)
        }
    }
}

/// Whether the JPEG XL picture `r` holds has an alpha channel (#3014); `None` for another file or
/// one that doesn't say so at its start.
pub fn jxl_has_alpha<R: Read + Seek + ?Sized>(r: &mut R) -> Option<bool> {
    let len = r.seek(SeekFrom::End(0)).ok()?;
    let first = read_at(r, 0, 96, len)?;
    crate::jxl::has_alpha(r, &first, len)
}

/// Up to `n` bytes at `at` (fewer at the end of the file); `None` when reading fails.
pub(crate) fn read_at<R: Read + Seek + ?Sized>(
    r: &mut R,
    at: u64,
    n: u64,
    len: u64,
) -> Option<Vec<u8>> {
    let n = n.min(len.checked_sub(at)?);
    r.seek(SeekFrom::Start(at)).ok()?;
    let mut buf = vec![0; usize::try_from(n).ok()?];
    r.read_exact(&mut buf).ok()?;
    Some(buf)
}

/// Walks the JPEG at `start` (ending by `end`) through its segments up to its frame header,
/// reading the EXIF block on the way. `None` when there is no JPEG there, or no frame header
/// before the image data.
pub fn jpeg_info<R: Read + Seek + ?Sized>(r: &mut R, start: u64, end: u64) -> Option<JpegInfo> {
    if read_at(r, start, 2, end)? != [0xFF, 0xD8] {
        return None;
    }
    let mut at = start + 2;
    let mut summary = None;
    for _ in 0..MAX_SEGMENTS {
        let head = read_at(r, at, 4, end)?;
        let [0xFF, marker, ..] = head[..] else {
            return None;
        };
        match marker {
            // Fill bytes before a marker.
            0xFF => {
                at += 1;
                continue;
            }
            // Markers without a length.
            0x01 | 0xD0..=0xD7 => {
                at += 2;
                continue;
            }
            // The image data or its end, with no frame header before: not a JPEG to read.
            0xD9 | 0xDA => return None,
            _ => {}
        }
        let len = u64::from(u16::from_be_bytes([*head.get(2)?, *head.get(3)?]));
        if len < 2 {
            return None;
        }
        // A frame header: SOF0 to SOF15, without DHT (C4), JPG (C8) and DAC (CC).
        if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let frame = read_at(r, at + 4, 6, end)?;
            let [_, h1, h0, w1, w0, components] = frame[..] else {
                return None;
            };
            return Some(JpegInfo {
                width: u32::from(u16::from_be_bytes([w1, w0])),
                height: u32::from(u16::from_be_bytes([h1, h0])),
                frame: marker,
                components,
                summary,
            });
        }
        if marker == 0xE1 && summary.is_none() && len - 2 <= SEGMENT_MAX {
            let body = read_at(r, at + 4, len - 2, end)?;
            if body.starts_with(b"Exif\0\0") {
                summary = exif::summary(&body);
            }
        }
        at += 2 + len;
    }
    None
}

fn jpeg_header(info: &JpegInfo) -> Option<PhotoHeader> {
    if info.width == 0 || info.height == 0 {
        return None;
    }
    let summary = info.summary.unwrap_or_default();
    let (width, height) = if summary.turns_sideways() {
        (info.height, info.width)
    } else {
        (info.width, info.height)
    };
    Some(PhotoHeader {
        width,
        height,
        taken: summary.taken,
    })
}

fn u32_be(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn u32_le(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn u16_le(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

/// The header's size, then the chunks before the image data for an `eXIf` one.
fn png<R: Read + Seek + ?Sized>(r: &mut R, first: &[u8], len: u64) -> Option<PhotoHeader> {
    if first.get(12..16)? != b"IHDR" {
        return None;
    }
    let (width, height) = (u32_be(first, 16)?, u32_be(first, 20)?);
    if width == 0 || height == 0 {
        return None;
    }
    let mut summary = Summary::default();
    let mut at = 8u64;
    for _ in 0..MAX_CHUNKS {
        let Some(chunk) = read_at(r, at, 8, len).filter(|c| c.len() == 8) else {
            break;
        };
        let size = u64::from(u32_be(&chunk, 0)?);
        match &chunk[4..8] {
            b"IDAT" | b"IEND" => break,
            b"eXIf" if size <= SEGMENT_MAX => {
                if let Some(found) = read_at(r, at + 8, size, len).and_then(|b| exif::summary(&b)) {
                    summary = found;
                }
                break;
            }
            _ => {}
        }
        at += 12 + size;
    }
    Some(PhotoHeader {
        width: if summary.turns_sideways() {
            height
        } else {
            width
        },
        height: if summary.turns_sideways() {
            width
        } else {
            height
        },
        taken: summary.taken,
    })
}

fn gif(first: &[u8]) -> Option<PhotoHeader> {
    let width = u32::from(u16_le(first, 6)?);
    let height = u32::from(u16_le(first, 8)?);
    (width > 0 && height > 0).then_some(PhotoHeader {
        width,
        height,
        taken: None,
    })
}

fn bmp(first: &[u8]) -> Option<PhotoHeader> {
    let info = u32_le(first, 14)?;
    let (width, height) = if info == 12 {
        // OS/2's header: 16-bit sizes.
        (u32::from(u16_le(first, 18)?), u32::from(u16_le(first, 20)?))
    } else {
        // Negative heights are top-down bitmaps.
        let w = i32::from_le_bytes(first.get(18..22)?.try_into().ok()?);
        let h = i32::from_le_bytes(first.get(22..26)?.try_into().ok()?);
        (w.unsigned_abs(), h.unsigned_abs())
    };
    (width > 0 && height > 0).then_some(PhotoHeader {
        width,
        height,
        taken: None,
    })
}

/// The size from the image chunk (or the extended header's canvas), the orientation and day from
/// an `EXIF` chunk.
fn webp<R: Read + Seek + ?Sized>(r: &mut R, len: u64) -> Option<PhotoHeader> {
    let mut size: Option<(u32, u32)> = None;
    let mut summary = Summary::default();
    let mut extended = false;
    let mut at = 12u64;
    for _ in 0..MAX_CHUNKS {
        let Some(chunk) = read_at(r, at, 18, len).filter(|c| c.len() >= 8) else {
            break;
        };
        let body = u64::from(u32_le(&chunk, 4)?);
        match &chunk[0..4] {
            b"VP8X" => {
                extended = true;
                let c = &chunk[8..];
                let w = u32::from_le_bytes([*c.get(4)?, *c.get(5)?, *c.get(6)?, 0]) + 1;
                let h = u32::from_le_bytes([*c.get(7)?, *c.get(8)?, *c.get(9)?, 0]) + 1;
                size = Some((w, h));
            }
            b"VP8 " if size.is_none() => {
                let frame = read_at(r, at + 8, 10, len)?;
                if frame.get(3..6)? != [0x9D, 0x01, 0x2A] {
                    return None;
                }
                let w = u32::from(u16_le(&frame, 6)? & 0x3FFF);
                let h = u32::from(u16_le(&frame, 8)? & 0x3FFF);
                size = Some((w, h));
            }
            b"VP8L" if size.is_none() => {
                let bits = read_at(r, at + 8, 5, len)?;
                if bits.first() != Some(&0x2F) {
                    return None;
                }
                let v = u32_le(&bits, 1)?;
                size = Some(((v & 0x3FFF) + 1, ((v >> 14) & 0x3FFF) + 1));
            }
            b"EXIF" if body <= SEGMENT_MAX => {
                if let Some(found) = read_at(r, at + 8, body, len).and_then(|b| exif::summary(&b)) {
                    summary = found;
                }
            }
            _ => {}
        }
        // Without the extended header there is no EXIF chunk to look for.
        if size.is_some() && !extended {
            break;
        }
        at += 8 + body + (body & 1);
    }
    let (w, h) = size.filter(|(w, h)| *w > 0 && *h > 0)?;
    let summary = Summary {
        size: Some((w, h)),
        ..summary
    };
    PhotoHeader::from_summary(&summary)
}

/// Fujifilm's raw file: a whole JPEG, with its EXIF, at an offset its header gives.
fn raf<R: Read + Seek + ?Sized>(r: &mut R, first: &[u8], len: u64) -> Option<PhotoHeader> {
    let offset = u64::from(u32_be(first, 84)?);
    let length = u64::from(u32_be(first, 88)?);
    let end = offset.checked_add(length)?.min(len);
    jpeg_header(&jpeg_info(r, offset, end)?)
}

/// Canon's CR3: an ISO media file whose `CMT1` box is a TIFF block with IFD0 (size, orientation)
/// and whose `CMT2` box holds the Exif fields (the day). Other files of the family (HEIC) have
/// neither and give `None`.
fn cr3<R: Read + Seek + ?Sized>(r: &mut R, len: u64) -> Option<PhotoHeader> {
    let head = read_at(r, 0, CR3_HEAD, len)?;
    let main = exif::summary(box_body(&head, *b"CMT1")?)?;
    let taken = box_body(&head, *b"CMT2")
        .and_then(exif::summary)
        .and_then(|s| s.taken);
    PhotoHeader::from_summary(&Summary {
        taken: main.taken.or(taken),
        ..main
    })
}

/// The body of the first box named `name` in `bytes` (its 4-byte big-endian size comes before the
/// name, and counts the 8 bytes of both).
pub(crate) fn box_body(bytes: &[u8], name: [u8; 4]) -> Option<&[u8]> {
    // `at` is at least 4: the size comes before the name.
    let fits = |at: usize| {
        u32_be(bytes, at - 4)
            .and_then(|size| usize::try_from(size).ok())
            .filter(|&size| size >= 8 && at - 4 + size <= bytes.len())
    };
    let (at, size) = bytes
        .windows(4)
        .enumerate()
        .skip(4)
        .filter(|(_, w)| w.starts_with(&name))
        .find_map(|(at, _)| fits(at).map(|size| (at, size)))?;
    bytes.get(at + 4..at - 4 + size)
}

/// Test fixtures: small pictures' headers built in code (no binary files are kept for them).
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures {
    /// A TIFF block (big-endian) with IFD0's orientation and size, and an Exif IFD with the day
    /// taken, as a JPEG's APP1 or a raw file's start holds it.
    pub fn tiff_block(width: u32, height: u32, orientation: u16, date: &str) -> Vec<u8> {
        struct W(Vec<u8>);
        impl W {
            fn u16(&mut self, v: u16) {
                self.0.extend_from_slice(&v.to_be_bytes());
            }
            fn u32(&mut self, v: u32) {
                self.0.extend_from_slice(&v.to_be_bytes());
            }
            fn entry(&mut self, tag: u16, kind: u16, count: u32, value: u32) {
                self.u16(tag);
                self.u16(kind);
                self.u32(count);
                self.u32(value);
            }
        }
        let mut date = date.as_bytes().to_vec();
        date.push(0);
        let ifd0_at = 8u32;
        let ifd0_len = 2 + 4 * 12 + 4;
        let exif_at = ifd0_at + ifd0_len;
        let exif_len = 2 + 12 + 4;
        let date_at = exif_at + exif_len;
        let mut w = W(b"MM\0*".to_vec());
        w.u32(ifd0_at);
        w.u16(4);
        w.entry(0x0100, 4, 1, width);
        w.entry(0x0101, 4, 1, height);
        // A SHORT sits in the first two bytes of the value field.
        w.entry(0x0112, 3, 1, u32::from(orientation) << 16);
        w.entry(0x8769, 4, 1, exif_at);
        w.u32(0);
        w.u16(1);
        w.entry(0x9003, 2, u32::try_from(date.len()).unwrap_or(0), date_at);
        w.u32(0);
        w.0.extend_from_slice(&date);
        w.0
    }

    /// The start of a JPEG `width`×`height` with that EXIF block: SOI, APP1, a quantization
    /// table segment, then the baseline frame header (no image data: only headers are read).
    pub fn jpeg_head(width: u16, height: u16, exif: Option<&[u8]>) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        if let Some(tiff) = exif {
            let mut body = b"Exif\0\0".to_vec();
            body.extend_from_slice(tiff);
            out.extend_from_slice(&[0xFF, 0xE1]);
            out.extend_from_slice(&u16::try_from(body.len() + 2).unwrap_or(0).to_be_bytes());
            out.extend(body);
        }
        // DQT with one 8-bit table.
        out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
        out.extend(std::iter::repeat_n(1u8, 64));
        out.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::{jpeg_head, tiff_block};
    use super::*;
    use std::io::Cursor;

    fn header(bytes: Vec<u8>) -> Option<PhotoHeader> {
        read(&mut Cursor::new(bytes))
    }

    #[test]
    fn a_jpeg_gives_its_size_turned_by_its_orientation_and_its_day() {
        let tiff = tiff_block(4000, 3000, 6, "2026:12:24 18:30:00");
        let got = header(jpeg_head(4000, 3000, Some(&tiff))).unwrap();
        assert_eq!(
            (got.width, got.height),
            (3000, 4000),
            "portrait after rotation"
        );
        assert_eq!(
            got.taken,
            Some(CaptureDate {
                year: 2026,
                month: 12,
                day: 24
            })
        );
        let plain = header(jpeg_head(640, 480, None)).unwrap();
        assert_eq!((plain.width, plain.height, plain.taken), (640, 480, None));
    }

    #[test]
    fn png_gif_bmp_and_webp_give_their_size() {
        // PNG: signature, IHDR (13 bytes), then IDAT.
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&300u32.to_be_bytes());
        png.extend_from_slice(&200u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        png.extend_from_slice(&0u32.to_be_bytes());
        png.extend_from_slice(b"IDAT\0\0\0\0");
        let got = header(png).unwrap();
        assert_eq!((got.width, got.height), (300, 200));

        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&120u16.to_le_bytes());
        gif.extend_from_slice(&90u16.to_le_bytes());
        gif.extend_from_slice(&[0; 8]);
        assert_eq!(header(gif).map(|h| (h.width, h.height)), Some((120, 90)));

        let mut bmp = b"BM".to_vec();
        bmp.extend_from_slice(&[0; 12]);
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&64i32.to_le_bytes());
        bmp.extend_from_slice(&(-48i32).to_le_bytes());
        bmp.extend_from_slice(&[0; 16]);
        assert_eq!(header(bmp).map(|h| (h.width, h.height)), Some((64, 48)));

        // A lossless WebP: VP8L, signature byte, then 14-bit width-1 and height-1.
        let mut webp = b"RIFF\0\0\0\0WEBPVP8L".to_vec();
        webp.extend_from_slice(&5u32.to_le_bytes());
        let bits: u32 = (800 - 1) | ((600 - 1) << 14);
        webp.push(0x2F);
        webp.extend_from_slice(&bits.to_le_bytes());
        webp.push(0);
        assert_eq!(header(webp).map(|h| (h.width, h.height)), Some((800, 600)));
    }

    /// JPEG XL, bare or in its container, gives the size as shown: a sideways orientation in its
    /// metadata swaps the sides (#1661).
    #[test]
    fn a_jpeg_xl_file_gives_its_size() {
        use crate::jxl::fixtures::{codestream, container};
        let upright = codestream(4000, 3000, 1);
        let got = header(upright).unwrap();
        assert_eq!((got.width, got.height, got.taken), (4000, 3000, None));
        let sideways = codestream(4000, 3000, 6);
        assert_eq!(
            header(container(&sideways)).map(|h| (h.width, h.height)),
            Some((3000, 4000))
        );
    }

    /// A raw file's start is a TIFF: the size is EXIF's or the largest directory's, the day
    /// EXIF's.
    #[test]
    fn a_tiff_structured_raw_file_gives_its_size_and_day() {
        let got = header(tiff_block(6000, 4000, 1, "2025:01:02 03:04:05")).unwrap();
        assert_eq!((got.width, got.height), (6000, 4000));
        assert_eq!(
            got.taken.map(|t| (t.year, t.month, t.day)),
            Some((2025, 1, 2))
        );
    }

    #[test]
    fn unknown_and_damaged_headers_give_nothing() {
        assert_eq!(header(b"hello, world".to_vec()), None);
        assert_eq!(header(Vec::new()), None);
        // A JPEG cut off before its frame header.
        let mut cut = jpeg_head(640, 480, None);
        cut.truncate(40);
        assert_eq!(header(cut), None);
        // A blank camera date is no date.
        let tiff = tiff_block(10, 10, 1, "0000:00:00 00:00:00");
        assert_eq!(header(jpeg_head(10, 10, Some(&tiff))).unwrap().taken, None);
    }

    /// The lossless JPEG a raw file keeps its sensor data in isn't taken for a picture.
    #[test]
    fn only_baseline_and_progressive_jpegs_are_viewable() {
        let mut lossless = jpeg_head(100, 100, None);
        let sof = lossless.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        lossless[sof + 1] = 0xC3;
        let info = jpeg_info(&mut Cursor::new(&lossless), 0, lossless.len() as u64).unwrap();
        assert!(!info.viewable());
        let good = jpeg_head(100, 100, None);
        let info = jpeg_info(&mut Cursor::new(&good), 0, good.len() as u64).unwrap();
        assert!(info.viewable());
    }
}
