// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A JPEG XL picture's size (#1661), from the first bytes of its codestream, in a bare `.jxl`
//! stream or inside the container that wraps it. Nothing is decoded: the codestream starts with
//! a header of a few bits, which holds the size and the orientation the picture is shown at.
//!
//! Only a few dozen bytes are read, so a broken file can't make this read or allocate much: the
//! container's boxes are walked up to a fixed number, and every length is checked against the
//! file's before it is followed.

use std::io::{Read, Seek};

use crate::photo_header::read_at;

/// The signature box every container starts with.
pub(crate) const CONTAINER_SIGNATURE: [u8; 12] = [
    0, 0, 0, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A,
];
/// What a bare codestream, and the one inside a container, starts with.
const CODESTREAM_SIGNATURE: [u8; 2] = [0xFF, 0x0A];
/// Codestream bytes read: its signature, then at most 73 bits of header (two 30-bit sizes with
/// their selectors, the ratio, and the first flags of the metadata).
const HEAD: usize = 16;
/// Boxes walked through before giving up on finding the codestream.
const MAX_BOXES: usize = 32;
/// Ratios of width to height a header may give instead of the width, by its 3-bit code (1 to 7).
const RATIOS: [(u64, u64); 7] = [(1, 1), (12, 10), (4, 3), (3, 2), (16, 9), (5, 4), (2, 1)];

/// The size of the picture `r` holds (`len` bytes, its first bytes in `first`) as it is shown, the
/// orientation applied; `None` for a file that is not JPEG XL or is damaged.
pub(crate) fn size<R: Read + Seek + ?Sized>(
    r: &mut R,
    first: &[u8],
    len: u64,
) -> Option<(u32, u32)> {
    if first.starts_with(&CODESTREAM_SIGNATURE) {
        return codestream_size(first);
    }
    if first.starts_with(&CONTAINER_SIGNATURE) {
        return container_size(r, len);
    }
    None
}

/// The size from the codestream in the container's boxes: the one `jxlc` box, or the first
/// bytes of the `jxlp` boxes that hold it in parts.
fn container_size<R: Read + Seek + ?Sized>(r: &mut R, len: u64) -> Option<(u32, u32)> {
    let mut at = CONTAINER_SIGNATURE.len() as u64;
    let mut code: Vec<u8> = Vec::with_capacity(HEAD);
    for _ in 0..MAX_BOXES {
        let head = read_at(r, at, 16, len)?;
        let (Some(small), Some(kind)) = (head.first_chunk::<4>(), head.get(4..8)) else {
            break;
        };
        let (header_len, total) = match u32::from_be_bytes(*small) {
            // The box runs to the end of the file.
            0 => (8, len.checked_sub(at)?),
            1 => (
                16,
                u64::from_be_bytes(*head.get(8..16)?.first_chunk::<8>()?),
            ),
            n => (8, u64::from(n)),
        };
        if total < header_len {
            return None;
        }
        let body = at.checked_add(header_len)?;
        let body_len = total - header_len;
        let wanted = (HEAD - code.len()) as u64;
        match kind {
            b"jxlc" => {
                code.extend(read_at(r, body, body_len.min(wanted), len)?);
                break;
            }
            // A 4-byte index, then a part of the codestream.
            b"jxlp" => {
                let part = body_len.saturating_sub(4).min(wanted);
                code.extend(read_at(r, body.checked_add(4)?, part, len)?);
                if code.len() >= HEAD {
                    break;
                }
            }
            _ => {}
        }
        at = at.checked_add(total)?;
        if at >= len {
            break;
        }
    }
    codestream_size(&code)
}

/// Reads bits the way the codestream stores them: each byte from its lowest bit up.
struct Bits<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    /// The next `n` (at most 32) bits as a number, the first read the lowest; `None` past the end.
    fn take(&mut self, n: u32) -> Option<u32> {
        let mut value = 0u64;
        for bit in 0..n {
            let byte = *self.bytes.get(self.at / 8)?;
            value |= u64::from((byte >> (self.at % 8)) & 1) << bit;
            self.at += 1;
        }
        u32::try_from(value).ok()
    }

    fn flag(&mut self) -> Option<bool> {
        Some(self.take(1)? == 1)
    }

    /// A size that is 1 plus a number of 9, 13, 18 or 30 bits, as a 2-bit selector says.
    fn size(&mut self) -> Option<u64> {
        let width = [9, 13, 18, 30][usize::try_from(self.take(2)?).ok()?];
        Some(u64::from(self.take(width)?) + 1)
    }
}

/// The size from a codestream's start (its signature first), shown as its orientation says.
fn codestream_size(code: &[u8]) -> Option<(u32, u32)> {
    let mut bits = Bits {
        bytes: code.strip_prefix(&CODESTREAM_SIGNATURE)?,
        at: 0,
    };
    // The size header: sizes in eights when it is small, else in full; a code for the usual
    // ratios gives the width from the height.
    let small = bits.flag()?;
    let height = if small {
        (u64::from(bits.take(5)?) + 1) * 8
    } else {
        bits.size()?
    };
    let ratio = bits.take(3)?;
    let width = match usize::try_from(ratio).ok()?.checked_sub(1) {
        Some(ix) => {
            let (num, den) = *RATIOS.get(ix)?;
            height * num / den
        }
        None if small => (u64::from(bits.take(5)?) + 1) * 8,
        None => bits.size()?,
    };
    // The image metadata: unless it is all usual values, then unless it has extra fields, its
    // first field is the orientation, 1 to 8 as in EXIF (5 and up turn the picture on its side).
    let turned = !bits.flag()? && bits.flag()? && bits.take(3)? >= 4;
    let (width, height) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
    if width == 0 || height == 0 {
        return None;
    }
    Some(if turned {
        (height, width)
    } else {
        (width, height)
    })
}

/// Test fixtures: headers of JPEG XL files built in code.
#[cfg(test)]
pub(crate) mod fixtures {
    use super::CONTAINER_SIGNATURE;

    /// Writes bits the way the codestream stores them.
    #[derive(Default)]
    pub(crate) struct BitWriter {
        bytes: Vec<u8>,
        at: usize,
    }

    impl BitWriter {
        pub(crate) fn put(&mut self, value: u32, n: u32) {
            for bit in 0..n {
                if self.at.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                let last = self.bytes.len() - 1;
                self.bytes[last] |= u8::try_from((value >> bit) & 1).unwrap() << (self.at % 8);
                self.at += 1;
            }
        }

        pub(crate) fn size(&mut self, value: u32) {
            let minus = value - 1;
            let (selector, width) = [(0, 9), (1, 13), (2, 18), (3, 30)]
                .into_iter()
                .find(|(_, width)| u64::from(minus) < 1 << width)
                .unwrap();
            self.put(selector, 2);
            self.put(minus, width);
        }

        /// The signature, then the bytes of the bits written.
        pub(crate) fn codestream(&self) -> Vec<u8> {
            let mut out = vec![0xFF, 0x0A];
            out.extend_from_slice(&self.bytes);
            out
        }
    }

    /// A codestream for a picture of `width` x `height` that spells out both sizes, with the
    /// orientation (1 to 8) in its metadata, or the metadata left to its usual values for 1.
    pub(crate) fn codestream(width: u32, height: u32, orientation: u32) -> Vec<u8> {
        let mut w = BitWriter::default();
        w.put(0, 1);
        w.size(height);
        w.put(0, 3);
        w.size(width);
        if orientation == 1 {
            w.put(1, 1);
        } else {
            // Not all default, with extra fields: the orientation comes first.
            w.put(0, 1);
            w.put(1, 1);
            w.put(orientation - 1, 3);
        }
        w.codestream()
    }

    /// A box of the container: size, name, body.
    pub(crate) fn boxed(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(body.len() + 8)
            .unwrap()
            .to_be_bytes()
            .to_vec();
        out.extend_from_slice(name);
        out.extend_from_slice(body);
        out
    }

    /// A container with a `jxlc` box holding `code`, after a `ftyp` box.
    pub(crate) fn container(code: &[u8]) -> Vec<u8> {
        let mut out = CONTAINER_SIGNATURE.to_vec();
        out.extend(boxed(b"ftyp", b"jxl \0\0\0\0jxl "));
        out.extend(boxed(b"jxlc", code));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::{BitWriter, boxed, codestream, container};
    use super::*;
    use std::io::Cursor;

    fn of(bytes: &[u8]) -> Option<(u32, u32)> {
        let first = &bytes[..bytes.len().min(96)];
        size(&mut Cursor::new(bytes), first, bytes.len() as u64)
    }

    /// Sizes that fit each of the four selectors, a small header counted in eights, and the
    /// ratios that give the width from the height.
    #[test]
    fn a_bare_codestream_gives_its_size() {
        assert_eq!(of(&codestream(300, 200, 1)), Some((300, 200)));
        assert_eq!(of(&codestream(4000, 3000, 1)), Some((4000, 3000)));
        assert_eq!(of(&codestream(100_000, 70_000, 1)), Some((100_000, 70_000)));
        assert_eq!(of(&codestream(1, 1, 1)), Some((1, 1)));
        // Bytes worked out by hand, not by the fixtures: a height of 30 eights (240), the ratio
        // 4:3 (320 wide), then the metadata with its usual values.
        assert_eq!(of(&[0xFF, 0x0A, 0xFB, 0x02]), Some((320, 240)));

        // 480 spelled out (eights only go up to 256), with the ratio 4:3 giving the width.
        let mut four_three = BitWriter::default();
        four_three.put(0, 1);
        four_three.size(480);
        four_three.put(3, 3);
        four_three.put(1, 1);
        assert_eq!(of(&four_three.codestream()), Some((640, 480)));
        // The largest in eights: 32 of them.
        let mut small = BitWriter::default();
        small.put(1, 1);
        small.put(31, 5);
        small.put(1, 3);
        small.put(1, 1);
        assert_eq!(of(&small.codestream()), Some((256, 256)));

        // 1920 x 1080 spelled out for the height, 16:9 for the width.
        let mut wide = BitWriter::default();
        wide.put(0, 1);
        wide.size(1080);
        wide.put(5, 3);
        wide.put(1, 1);
        assert_eq!(of(&wide.codestream()), Some((1920, 1080)));

        // Small, with the width in eights too.
        let mut both = BitWriter::default();
        both.put(1, 1);
        both.put(3, 5);
        both.put(0, 3);
        both.put(9, 5);
        both.put(1, 1);
        assert_eq!(of(&both.codestream()), Some((80, 32)));
    }

    /// A sideways orientation (5 to 8) swaps the sides, as the picture is shown.
    #[test]
    fn the_orientation_turns_the_size() {
        assert_eq!(of(&codestream(300, 200, 3)), Some((300, 200)));
        assert_eq!(of(&codestream(300, 200, 4)), Some((300, 200)));
        assert_eq!(of(&codestream(300, 200, 5)), Some((200, 300)));
        assert_eq!(of(&codestream(300, 200, 6)), Some((200, 300)));
        assert_eq!(of(&codestream(300, 200, 8)), Some((200, 300)));
    }

    #[test]
    fn a_container_gives_the_size_of_the_codestream_in_it() {
        let code = codestream(1200, 800, 1);
        assert_eq!(of(&container(&code)), Some((1200, 800)));

        // In parts: the first holds two bytes of it, the rest follow in the next boxes.
        let mut parts = CONTAINER_SIGNATURE.to_vec();
        for (ix, piece) in [&code[..2], &code[2..5], &code[5..]]
            .into_iter()
            .enumerate()
        {
            let mut body = u32::try_from(ix).unwrap().to_be_bytes().to_vec();
            body.extend_from_slice(piece);
            parts.extend(boxed(b"jxlp", &body));
        }
        assert_eq!(of(&parts), Some((1200, 800)));

        // A box of the file's end (size 0) and one with an extended size are followed too.
        let mut open = CONTAINER_SIGNATURE.to_vec();
        open.extend_from_slice(&0u32.to_be_bytes());
        open.extend_from_slice(b"jxlc");
        open.extend_from_slice(&code);
        assert_eq!(of(&open), Some((1200, 800)));
        let mut extended = CONTAINER_SIGNATURE.to_vec();
        extended.extend_from_slice(&1u32.to_be_bytes());
        extended.extend_from_slice(b"jxlc");
        extended.extend_from_slice(&(16 + code.len() as u64).to_be_bytes());
        extended.extend_from_slice(&code);
        assert_eq!(of(&extended), Some((1200, 800)));
    }

    /// Damaged and cut files give nothing, and a box that claims more than the file holds, or
    /// runs in a circle, doesn't send the reader anywhere.
    #[test]
    fn damaged_files_give_nothing() {
        assert_eq!(of(b""), None);
        assert_eq!(of(&[0xFF]), None);
        assert_eq!(of(&[0xFF, 0x0A]), None, "no header");
        let code = codestream(300, 200, 1);
        assert_eq!(of(&code[..3]), None, "cut in the header");
        assert_eq!(of(&CONTAINER_SIGNATURE), None, "no box");
        // A size header with no width, the ratio saying it is spelled out.
        let mut ratio_eight = BitWriter::default();
        ratio_eight.put(0, 1);
        ratio_eight.size(10);
        ratio_eight.put(0, 3);
        assert_eq!(of(&ratio_eight.codestream()), None, "cut before the width");
        // A box longer than the file, one shorter than its own header, and no codestream at all.
        let mut long = CONTAINER_SIGNATURE.to_vec();
        long.extend_from_slice(&u32::MAX.to_be_bytes());
        long.extend_from_slice(b"jxlc");
        long.extend_from_slice(&code);
        assert_eq!(of(&long), Some((300, 200)), "what is there is read");
        let mut short = CONTAINER_SIGNATURE.to_vec();
        short.extend_from_slice(&4u32.to_be_bytes());
        short.extend_from_slice(b"jxlc");
        assert_eq!(of(&short), None);
        let mut none = CONTAINER_SIGNATURE.to_vec();
        for _ in 0..40 {
            none.extend(boxed(b"free", &[0; 8]));
        }
        none.extend(boxed(b"jxlc", &code));
        assert_eq!(of(&none), None, "past the boxes walked");
        let mut huge = CONTAINER_SIGNATURE.to_vec();
        huge.extend_from_slice(&1u32.to_be_bytes());
        huge.extend_from_slice(b"free");
        huge.extend_from_slice(&u64::MAX.to_be_bytes());
        assert_eq!(of(&huge), None, "an extended size that wraps");
        assert_eq!(of(b"GIF89a"), None, "not JPEG XL");
    }
}
