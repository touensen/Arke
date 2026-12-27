// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The pictures design files carry of themselves, for thumbnails (#365). Nothing is rendered: a
//! file without a picture of its own has none, and gets its usual icon.
//!
//! - Photoshop (PSD, and PSB for large documents): the JPEG thumbnail in image resource 1036, or
//!   1033 in files from Photoshop 4 (red and blue swapped). The resources sit after a short header,
//!   so a file of any size costs a few small reads.
//! - Illustrator (AI): the JPEG thumbnail in the file's XMP metadata (`xmpGImg:image`, base64),
//!   which Illustrator writes near the start of the file.
//!
//! Every length read from the file is checked against what is left and against a cap before
//! anything is allocated, so a damaged or hostile file can't make these read far or panic.

use std::io::{Read, Seek, SeekFrom};

/// Largest image resource section read through ([`psd_thumbnail`]). Photoshop's is tens of
/// kilobytes to a few megabytes (ICC profiles, XMP, paths); past this it isn't one.
pub const MAX_RESOURCES: u64 = 64 * 1024 * 1024;
/// Largest thumbnail resource read. Photoshop's is at most 160 px, a few kilobytes.
const MAX_THUMBNAIL: u32 = 8 * 1024 * 1024;
/// Largest base64 thumbnail taken from XMP. Illustrator's is at most 256 px.
const MAX_XMP_THUMBNAIL: usize = 8 * 1024 * 1024;
/// Most image resources walked before giving up (a real file has a few dozen).
const MAX_RESOURCE_COUNT: usize = 4096;

/// Image resource id of Photoshop's thumbnail (Photoshop 5 and later).
const THUMBNAIL: u16 = 1036;
/// Image resource id of Photoshop 4's thumbnail: the same, but in BGR order.
const THUMBNAIL_PS4: u16 = 1033;
/// A thumbnail resource's header: format, width, height, row bytes, total size, compressed size,
/// bits per pixel, planes.
const THUMBNAIL_HEADER: usize = 28;
/// The thumbnail resource's format for JPEG data (`kJpegRGB`); the other, raw RGB, isn't used.
const JPEG_RGB: u32 = 1;

/// A picture embedded in a design file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Embedded {
    /// The picture, a JPEG file.
    pub jpeg: Vec<u8>,
    /// Red and blue are swapped (Photoshop 4's thumbnail resource).
    pub bgr: bool,
}

/// Reads `len` bytes, or `None` if the stream ends first.
fn read_vec(r: &mut impl Read, len: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    r.take(len as u64).read_to_end(&mut out).ok()?;
    (out.len() == len).then_some(out)
}

fn read_array<const N: usize>(r: &mut impl Read) -> Option<[u8; N]> {
    let mut out = [0u8; N];
    r.read_exact(&mut out).ok()?;
    Some(out)
}

fn read_u16(r: &mut impl Read) -> Option<u16> {
    read_array::<2>(r).map(u16::from_be_bytes)
}

fn read_u32(r: &mut impl Read) -> Option<u32> {
    read_array::<4>(r).map(u32::from_be_bytes)
}

/// Moves `by` bytes forward.
fn skip(r: &mut impl Seek, by: u64) -> Option<()> {
    let by = i64::try_from(by).ok()?;
    r.seek(SeekFrom::Current(by)).ok().map(|_| ())
}

/// The thumbnail a Photoshop document (PSD or PSB) holds, from its image resources; `None` when
/// it is not one, or has none. Reads the header and walks the resources only.
pub fn psd_thumbnail(r: &mut (impl Read + Seek)) -> Option<Embedded> {
    // Signature, version (1 PSD, 2 PSB), 6 reserved bytes, channels, height, width, depth, mode.
    let header = read_array::<26>(r)?;
    if &header[..4] != b"8BPS" || !matches!(u16::from_be_bytes([header[4], header[5]]), 1 | 2) {
        return None;
    }
    // Color mode data (a palette, duotone settings): skipped. Its length is 4 bytes in both.
    let color_mode = read_u32(r)?;
    skip(r, u64::from(color_mode))?;
    let section = u64::from(read_u32(r)?);
    if section > MAX_RESOURCES {
        return None;
    }
    let mut left = section;
    let mut older = None;
    for _ in 0..MAX_RESOURCE_COUNT {
        // Signature (4), id (2), the shortest name (2: empty, padded) and the size (4).
        if left < 12 {
            break;
        }
        let signature = read_array::<4>(r)?;
        if !matches!(&signature, b"8BIM" | b"MeSa" | b"PHUT" | b"AgHg" | b"DCSR") {
            break;
        }
        let id = read_u16(r)?;
        // A Pascal string padded to an even length, its length byte included.
        let name_len = u64::from(read_array::<1>(r)?[0]);
        let name_padded = (name_len + 1).next_multiple_of(2);
        skip(r, name_padded - 1)?;
        let size = read_u32(r)?;
        let used = 4 + 2 + name_padded + 4;
        let data_padded = u64::from(size).next_multiple_of(2);
        let Some(rest) = left.checked_sub(used + data_padded) else {
            break;
        };
        left = rest;
        if matches!(id, THUMBNAIL | THUMBNAIL_PS4) && size <= MAX_THUMBNAIL {
            let data = read_vec(r, size as usize)?;
            skip(r, data_padded - u64::from(size))?;
            let jpeg = thumbnail_jpeg(&data);
            if id == THUMBNAIL {
                if let Some(jpeg) = jpeg {
                    return Some(Embedded { jpeg, bgr: false });
                }
            } else if older.is_none() {
                older = jpeg;
            }
        } else {
            skip(r, data_padded)?;
        }
    }
    older.map(|jpeg| Embedded { jpeg, bgr: true })
}

/// The JPEG in a thumbnail resource, when it holds one.
fn thumbnail_jpeg(data: &[u8]) -> Option<Vec<u8>> {
    let header = data.get(..THUMBNAIL_HEADER)?;
    let format = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    let jpeg = data.get(THUMBNAIL_HEADER..)?;
    (format == JPEG_RGB && jpeg.starts_with(&[0xFF, 0xD8])).then(|| jpeg.to_vec())
}

/// The XMP name of a thumbnail's picture (`xmpGImg:image`, the base64 of a JPEG).
const XMP_IMAGE: &[u8] = b"xmpGImg:image";

/// The thumbnail in the XMP metadata among `bytes` (Illustrator's, in the head of an `.ai` file),
/// written as an element or an attribute; `None` when there is none or it is not a JPEG.
pub fn xmp_thumbnail(bytes: &[u8]) -> Option<Embedded> {
    let mut from = 0;
    while let Some(at) = find(bytes.get(from..)?, XMP_IMAGE) {
        let after = from + at + XMP_IMAGE.len();
        from = after;
        let Some((start, end)) = xmp_value(bytes, after) else {
            continue;
        };
        let Some(text) = bytes.get(start..end) else {
            continue;
        };
        if let Some(jpeg) = base64(text).filter(|j| j.starts_with(&[0xFF, 0xD8])) {
            return Some(Embedded { jpeg, bgr: false });
        }
    }
    None
}

/// Where the value of the element or attribute whose name ends at `at` starts and ends: the text
/// up to the closing tag of `<xmpGImg:image>…`, or inside the quotes of `xmpGImg:image="…"`.
fn xmp_value(bytes: &[u8], at: usize) -> Option<(usize, usize)> {
    let rest = bytes.get(at..)?;
    let lead = rest.iter().take_while(|b| b.is_ascii_whitespace()).count();
    let (start, end_byte) = match *rest.get(lead)? {
        b'>' => (at + lead + 1, b'<'),
        b'=' => {
            let after_eq = rest.get(lead + 1..)?;
            let gap = after_eq
                .iter()
                .take_while(|b| b.is_ascii_whitespace())
                .count();
            let quote = *after_eq.get(gap).filter(|q| matches!(**q, b'"' | b'\''))?;
            (at + lead + 1 + gap + 1, quote)
        }
        _ => return None,
    };
    let len = bytes
        .get(start..)?
        .iter()
        .take(MAX_XMP_THUMBNAIL + 1)
        .position(|&b| b == end_byte)?;
    Some((start, start + len))
}

/// Where `needle` first appears in `haystack`.
fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Base64 (standard alphabet) as XMP writes it: whitespace and XML character references such as
/// `&#xA;` between the characters are skipped. `None` for anything else that isn't base64.
fn base64(text: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut acc = 0u32;
    let mut bits = 0u32;
    let mut i = 0;
    while let Some(&c) = text.get(i) {
        i += 1;
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b'&' => {
                // A character reference (a line break), up to its `;`.
                let end = text.get(i..)?.iter().take(10).position(|&b| b == b';')?;
                i += end + 1;
                continue;
            }
            c if c.is_ascii_whitespace() => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A tiny stand-in for a JPEG: what these readers check is the start.
    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 0xFF, 0xD9];

    fn resource(id: u16, name: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = b"8BIM".to_vec();
        out.extend_from_slice(&id.to_be_bytes());
        out.push(u8::try_from(name.len()).unwrap());
        out.extend_from_slice(name);
        if (name.len() + 1) % 2 == 1 {
            out.push(0);
        }
        out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
        out.extend_from_slice(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn thumbnail_resource(jpeg: &[u8]) -> Vec<u8> {
        let mut data = Vec::new();
        for v in [
            JPEG_RGB,
            160,
            90,
            480,
            43200,
            u32::try_from(jpeg.len()).unwrap(),
        ] {
            data.extend_from_slice(&v.to_be_bytes());
        }
        data.extend_from_slice(&24u16.to_be_bytes());
        data.extend_from_slice(&1u16.to_be_bytes());
        data.extend_from_slice(jpeg);
        data
    }

    /// A Photoshop file of `version` with these image resources and some image data after them.
    fn psd(version: u16, color_mode: &[u8], resources: &[Vec<u8>]) -> Vec<u8> {
        let mut out = b"8BPS".to_vec();
        out.extend_from_slice(&version.to_be_bytes());
        out.extend_from_slice(&[0; 6]);
        out.extend_from_slice(&3u16.to_be_bytes());
        out.extend_from_slice(&1000u32.to_be_bytes());
        out.extend_from_slice(&2000u32.to_be_bytes());
        out.extend_from_slice(&8u16.to_be_bytes());
        out.extend_from_slice(&3u16.to_be_bytes());
        out.extend_from_slice(&u32::try_from(color_mode.len()).unwrap().to_be_bytes());
        out.extend_from_slice(color_mode);
        let all: Vec<u8> = resources.concat();
        out.extend_from_slice(&u32::try_from(all.len()).unwrap().to_be_bytes());
        out.extend(all);
        out.extend_from_slice(&[0xAB; 64]);
        out
    }

    fn read(bytes: &[u8]) -> Option<Embedded> {
        psd_thumbnail(&mut Cursor::new(bytes))
    }

    #[test]
    fn the_thumbnail_resource_is_found_among_others() {
        let file = psd(
            1,
            &[7; 768],
            &[
                resource(1005, b"", &[1; 16]),
                resource(1039, b"ICC", &[2; 301]),
                resource(THUMBNAIL, b"", &thumbnail_resource(JPEG)),
                resource(1060, b"", b"<x:xmpmeta/>"),
            ],
        );
        assert_eq!(
            read(&file),
            Some(Embedded {
                jpeg: JPEG.to_vec(),
                bgr: false
            })
        );
        // A large document (PSB) lays its resources out the same way.
        let big = psd(
            2,
            &[],
            &[resource(THUMBNAIL, b"x", &thumbnail_resource(JPEG))],
        );
        assert_eq!(read(&big).map(|e| e.jpeg), Some(JPEG.to_vec()));
    }

    #[test]
    fn photoshop_4_thumbnails_are_bgr_and_lose_to_the_newer_one() {
        let old = psd(
            1,
            &[],
            &[resource(THUMBNAIL_PS4, b"", &thumbnail_resource(JPEG))],
        );
        assert_eq!(read(&old).map(|e| e.bgr), Some(true));
        let both = psd(
            1,
            &[],
            &[
                resource(THUMBNAIL_PS4, b"", &thumbnail_resource(&[0xFF, 0xD8, 9])),
                resource(THUMBNAIL, b"", &thumbnail_resource(JPEG)),
            ],
        );
        assert_eq!(
            read(&both),
            Some(Embedded {
                jpeg: JPEG.to_vec(),
                bgr: false
            })
        );
    }

    #[test]
    fn files_without_a_thumbnail_have_none() {
        assert_eq!(read(&psd(1, &[], &[resource(1005, b"", &[1; 16])])), None);
        assert_eq!(read(&psd(1, &[], &[])), None);
        // Raw RGB thumbnails (format 0) aren't decoded.
        let mut raw = thumbnail_resource(JPEG);
        raw[..4].copy_from_slice(&0u32.to_be_bytes());
        assert_eq!(read(&psd(1, &[], &[resource(THUMBNAIL, b"", &raw)])), None);
        // Not a Photoshop file, or a version that doesn't exist.
        assert_eq!(read(b"GIF89a"), None);
        let mut v3 = psd(
            1,
            &[],
            &[resource(THUMBNAIL, b"", &thumbnail_resource(JPEG))],
        );
        v3[5] = 3;
        assert_eq!(read(&v3), None);
    }

    /// Cut anywhere, or with lengths that point past the end or overflow, a file reads as having
    /// no thumbnail; nothing panics and nothing huge is allocated.
    #[test]
    fn damaged_files_never_panic() {
        let file = psd(
            1,
            &[7; 10],
            &[
                resource(1005, b"abc", &[1; 17]),
                resource(THUMBNAIL, b"", &thumbnail_resource(JPEG)),
            ],
        );
        for cut in 0..file.len() {
            let _ = read(&file[..cut]);
        }
        for at in 26..file.len().min(120) {
            for byte in [0x00, 0x7F, 0xFF] {
                let mut bad = file.clone();
                bad[at] = byte;
                let _ = read(&bad);
            }
        }
        // A resource section claiming 4 GB, and a thumbnail resource claiming 4 GB.
        let mut huge = psd(
            1,
            &[],
            &[resource(THUMBNAIL, b"", &thumbnail_resource(JPEG))],
        );
        huge[30..34].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(read(&huge), None);
        let mut claim = psd(
            1,
            &[],
            &[resource(THUMBNAIL, b"", &thumbnail_resource(JPEG))],
        );
        let size_at = 34 + 4 + 2 + 2;
        claim[size_at..size_at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(read(&claim), None);
        // A color mode section claiming more than the file has.
        let mut color = file;
        color[26..30].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(read(&color), None);
    }

    fn b64(bytes: &[u8]) -> String {
        const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |n, (i, &b)| n | (u32::from(b) << (16 - 8 * i)));
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(char::from(ABC[(n >> (18 - 6 * i)) as usize & 63]));
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    /// Illustrator's XMP: the picture as an element, its base64 broken into lines by character
    /// references; other packets write it as an attribute.
    #[test]
    fn the_xmp_thumbnail_is_read_from_an_element_or_an_attribute() {
        let encoded = b64(JPEG);
        let (head, tail) = encoded.split_at(5);
        let element = format!(
            "%PDF-1.6\n%\u{e2}\u{e3}\n1 0 obj<</Type/Metadata>>stream\n<x:xmpmeta xmlns:xmpGImg=\"http://ns.adobe.com/xap/1.0/g/img/\">\
             <xmp:Thumbnails><rdf:Alt><rdf:li rdf:parseType=\"Resource\">\
             <xmpGImg:width>256</xmpGImg:width><xmpGImg:format>JPEG</xmpGImg:format>\
             <xmpGImg:image>{head}&#xA;{tail}</xmpGImg:image></rdf:li></rdf:Alt></xmp:Thumbnails>"
        );
        assert_eq!(
            xmp_thumbnail(element.as_bytes()).map(|e| e.jpeg),
            Some(JPEG.to_vec())
        );
        let attribute = format!("<rdf:li xmpGImg:width='256' xmpGImg:image = '{encoded}'/>");
        assert_eq!(
            xmp_thumbnail(attribute.as_bytes()).map(|e| e.jpeg),
            Some(JPEG.to_vec())
        );
    }

    #[test]
    fn xmp_without_a_usable_thumbnail_has_none() {
        assert_eq!(xmp_thumbnail(b"%PDF-1.4 no metadata here"), None);
        assert_eq!(
            xmp_thumbnail(b"<xmpGImg:image>not base64!</xmpGImg:image>"),
            None
        );
        // Base64 of something that isn't a JPEG.
        let png = format!("<xmpGImg:image>{}</xmpGImg:image>", b64(b"\x89PNG\r\n"));
        assert_eq!(xmp_thumbnail(png.as_bytes()), None);
        // Cut before the value ends, or the name with nothing after it.
        let cut = format!("<xmpGImg:image>{}", b64(JPEG));
        assert_eq!(xmp_thumbnail(cut.as_bytes()), None);
        assert_eq!(xmp_thumbnail(b"xmpGImg:image"), None);
        assert_eq!(xmp_thumbnail(b"xmpGImg:image="), None);
        assert_eq!(xmp_thumbnail(b"<xmpGImg:image>&#xA"), None);
        // A name that only starts the same is passed over for the real one after it.
        let later = format!(
            "xmpGImg:imagery <xmpGImg:image>{}</xmpGImg:image>",
            b64(JPEG)
        );
        assert_eq!(
            xmp_thumbnail(later.as_bytes()).map(|e| e.jpeg),
            Some(JPEG.to_vec())
        );
    }

    #[test]
    fn base64_decodes_with_and_without_padding() {
        assert_eq!(base64(b"TWFu").as_deref(), Some(&b"Man"[..]));
        assert_eq!(base64(b"TWE=").as_deref(), Some(&b"Ma"[..]));
        assert_eq!(base64(b"TQ==").as_deref(), Some(&b"M"[..]));
        assert_eq!(base64(b"TW\r\n Fu").as_deref(), Some(&b"Man"[..]));
        assert_eq!(base64(b"TW&#10;Fu").as_deref(), Some(&b"Man"[..]));
        assert_eq!(base64(b""), None);
        assert_eq!(base64(b"TW*u"), None);
    }
}
