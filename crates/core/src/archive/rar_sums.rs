// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The sizes and CRC-32s a RAR states for its files, read from its headers.
//!
//! Nothing is decompressed here. What Windows' decoders make of a RAR is held against these:
//! tar.exe can write a damaged file and only warn about it (#1423, see [`super::bsdtar`]), and
//! archiveint.dll returns a file whose CRC-32 is wrong as if nothing were the matter.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

const RAR5: [u8; 8] = *b"Rar!\x1a\x07\x01\x00";
const RAR4: [u8; 7] = *b"Rar!\x1a\x07\x00";
/// Largest RAR5 header its format allows.
const HEADER_MAX: u64 = 2 * 1024 * 1024;

/// What a RAR says its files are.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Sums {
    /// Size and CRC-32 of every file. Files are told by these alone: names come out of tar.exe
    /// changed, and a damaged file matches none of them.
    known: HashSet<(u64, u32)>,
    /// The sizes in `known`: tells a file of a size no file has (cut short or grown) from one with
    /// only the content different.
    sizes: HashSet<u64>,
    /// Files in the archive.
    pub(super) files: usize,
    /// Links in the archive, which are never extracted.
    pub(super) links: usize,
}

/// What the headers of a RAR tell of its files.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Stated {
    /// The sums of every file.
    Sums(Sums),
    /// Files, or the headers themselves, are encrypted. The RAR5 reader of older Windows doesn't
    /// know encryption and passes the encrypted bytes on as the content (#2639).
    Locked,
    /// Not every file's sums: volumes missing, BLAKE2 checksums only, damaged, or not a RAR.
    Unsure,
}

impl Stated {
    pub(super) fn sums(self) -> Option<Sums> {
        match self {
            Self::Sums(sums) => Some(sums),
            Self::Locked | Self::Unsure => None,
        }
    }
}

impl Sums {
    /// Whether the archive has a file of this size and CRC-32.
    pub(super) fn has(&self, size: u64, crc: u32) -> bool {
        self.known.contains(&(size, crc))
    }

    /// Whether the archive has a file of this size, whatever its CRC-32.
    pub(super) fn has_size(&self, size: u64) -> bool {
        self.sizes.contains(&size)
    }

    fn add(&mut self, entry: Entry) -> Option<()> {
        match entry {
            Entry::Folder | Entry::Part => {}
            Entry::Link => self.links += 1,
            Entry::File { size, crc } => {
                // Nothing to check in an empty file.
                let crc = crc.or_else(|| (size == 0).then_some(0))?;
                self.known.insert((size, crc));
                self.sizes.insert(size);
                self.files += 1;
            }
        }
        Some(())
    }
}

enum Entry {
    Folder,
    Link,
    /// A part of a file that goes on in the next volume. The last part states the whole file's
    /// size and CRC-32, the ones before it only the part's CRC-32.
    Part,
    File {
        size: u64,
        /// `None`: the archive has another kind of checksum.
        crc: Option<u32>,
    },
}

/// What the RAR in `volumes` (all of a set's, in order) states.
pub(super) fn read<P: AsRef<Path>>(volumes: &[P]) -> Stated {
    let mut sums = Sums::default();
    let mut more = true;
    for volume in volumes {
        let parsed = File::open(volume).and_then(|file| {
            let len = file.metadata()?.len();
            parse(BufReader::new(file), len, &mut sums)
        });
        match parsed {
            Ok(Parsed::End { more: goes_on }) => more = goes_on,
            Ok(Parsed::Locked) => return Stated::Locked,
            Ok(Parsed::Unsure) | Err(_) => return Stated::Unsure,
        }
    }
    if more {
        Stated::Unsure
    } else {
        Stated::Sums(sums)
    }
}

/// How far going through one volume came.
enum Parsed {
    /// To its end.
    End {
        /// The set goes on in the next volume.
        more: bool,
    },
    /// To something encrypted.
    Locked,
    /// To something it can't make out or vouch for.
    Unsure,
}

/// Whether the RAR at `path` (the first volume of a set) is solid: each file is decoded on from the
/// ones before it, so passing over one costs as much as reading it.
pub(super) fn is_solid(path: &Path) -> bool {
    /// More than the main header takes, which comes first.
    const HEAD: u64 = 64;
    let mut head = Vec::new();
    let read = File::open(path).and_then(|file| file.take(HEAD).read_to_end(&mut head));
    read.is_ok() && solid(&head).unwrap_or(false)
}

/// What the main header at the start of a RAR says; `None` when there is none.
fn solid(head: &[u8]) -> Option<bool> {
    const MAIN5: u64 = 1;
    const SOLID5: u64 = 0x04;
    const MAIN4: u8 = 0x73;
    const SOLID4: u16 = 0x0008;

    if let Some(header) = head.strip_prefix(&RAR5) {
        let mut fields = Fields(header);
        let _crc = fields.u32()?;
        let _size = fields.number()?;
        let kind = fields.number()?;
        let flags = fields.number()?;
        // The sizes of what may follow the header's own fields.
        for present in [1, 2] {
            if flags & present != 0 {
                fields.number()?;
            }
        }
        return Some(kind == MAIN5 && fields.number()? & SOLID5 != 0);
    }
    let mut fields = Fields(head.strip_prefix(&RAR4)?);
    let _crc = fields.u16()?;
    let kind = fields.u8()?;
    Some(kind == MAIN4 && fields.u16()? & SOLID4 != 0)
}

/// Adds one volume's to `sums`.
fn parse(mut reader: impl Read + Seek, len: u64, sums: &mut Sums) -> io::Result<Parsed> {
    let mut mark = [0; 8];
    reader.read_exact(&mut mark)?;
    if mark == RAR5 {
        parse5(reader, len, sums)
    } else if mark.starts_with(&RAR4) {
        reader.seek(SeekFrom::Start(RAR4.len() as u64))?;
        parse4(reader, len, sums)
    } else {
        Ok(Parsed::Unsure)
    }
}

/// Reads fields off a header; `None` past its end.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.take(2)?.try_into().ok().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.take(4)?.try_into().ok().map(u32::from_le_bytes)
    }

    /// RAR5's numbers: seven bits a byte, the lowest first.
    fn number(&mut self) -> Option<u64> {
        let mut out = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.u8()?;
            out |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(out);
            }
        }
        None
    }
}

// ───────────────────────── RAR5 ─────────────────────────

fn parse5(mut reader: impl Read + Seek, len: u64, sums: &mut Sums) -> io::Result<Parsed> {
    let mut at = RAR5.len() as u64;
    while at < len {
        reader.seek(SeekFrom::Start(at))?;
        let mut crc = [0; 4];
        reader.read_exact(&mut crc)?;
        // The header's size, as it is in the file: its CRC covers it too.
        let mut header = Vec::new();
        while header.len() < 4 && header.last().is_none_or(|b| b & 0x80 != 0) {
            let mut byte = [0];
            reader.read_exact(&mut byte)?;
            header.push(byte[0]);
        }
        let size_len = header.len();
        let Some(size) = Fields(&header).number().filter(|s| *s <= HEADER_MAX) else {
            return Ok(Parsed::Unsure);
        };
        (&mut reader).take(size).read_to_end(&mut header)?;
        if header.len() as u64 != size_len as u64 + size
            || crc32fast::hash(&header) != u32::from_le_bytes(crc)
        {
            return Ok(Parsed::Unsure);
        }
        let Some((block, data)) = block5(&header[size_len..]) else {
            return Ok(Parsed::Unsure);
        };
        match block {
            Block::Entry(entry) => {
                if sums.add(entry).is_none() {
                    return Ok(Parsed::Unsure);
                }
            }
            Block::Other => {}
            Block::End { more } => return Ok(Parsed::End { more }),
            Block::Locked => return Ok(Parsed::Locked),
            Block::Unfit => return Ok(Parsed::Unsure),
        }
        let Some(next) = (at + 4 + header.len() as u64).checked_add(data) else {
            return Ok(Parsed::Unsure);
        };
        at = next;
    }
    Ok(Parsed::Unsure)
}

enum Block {
    Entry(Entry),
    Other,
    End {
        /// The set goes on in the next volume.
        more: bool,
    },
    /// Encrypted.
    Locked,
    /// The sums can't be had.
    Unfit,
}

/// A RAR5 header after its size, and how much data follows it.
fn block5(header: &[u8]) -> Option<(Block, u64)> {
    const FILE: u64 = 2;
    const ENCRYPTION: u64 = 4;
    const END: u64 = 5;
    const GOES_ON: u64 = 0x10;

    let mut fields = Fields(header);
    let kind = fields.number()?;
    let flags = fields.number()?;
    let extra = if flags & 1 == 0 { 0 } else { fields.number()? };
    let data = if flags & 2 == 0 { 0 } else { fields.number()? };
    let block = match kind {
        FILE => {
            let cut = header.len().checked_sub(usize::try_from(extra).ok()?)?;
            match file5(fields, header.get(cut..)?)? {
                Block::Locked => Block::Locked,
                _ if flags & GOES_ON != 0 => Block::Entry(Entry::Part),
                block => block,
            }
        }
        ENCRYPTION => Block::Locked,
        END => Block::End {
            more: fields.number()? & 1 != 0,
        },
        _ => Block::Other,
    };
    Some((block, data))
}

/// A RAR5 file header's own fields, and its extra records.
fn file5(mut fields: Fields<'_>, extra: &[u8]) -> Option<Block> {
    const FOLDER: u64 = 1;
    const TIME: u64 = 2;
    const CRC: u64 = 4;
    const SIZE_UNKNOWN: u64 = 8;
    /// Extra records
    const ENCRYPTED: u64 = 1;
    const REDIRECTION: u64 = 5;
    /// A redirection that stands for the content of another file, not a link.
    const COPY: u64 = 5;

    let flags = fields.number()?;
    let size = fields.number()?;
    let _attributes = fields.number()?;
    if flags & TIME != 0 {
        fields.u32()?;
    }
    let crc = if flags & CRC == 0 {
        None
    } else {
        Some(fields.u32()?)
    };
    if flags & FOLDER != 0 {
        return Some(Block::Entry(Entry::Folder));
    }
    let mut records = Fields(extra);
    while !records.0.is_empty() {
        let len = usize::try_from(records.number()?).ok()?;
        let mut record = Fields(records.take(len)?);
        match record.number()? {
            ENCRYPTED => return Some(Block::Locked),
            REDIRECTION if record.number()? != COPY => {
                return Some(Block::Entry(Entry::Link));
            }
            _ => {}
        }
    }
    if flags & SIZE_UNKNOWN != 0 {
        return Some(Block::Unfit);
    }
    Some(Block::Entry(Entry::File { size, crc }))
}

// ───────────────────────── RAR4 ─────────────────────────

fn parse4(mut reader: impl Read + Seek, len: u64, sums: &mut Sums) -> io::Result<Parsed> {
    /// A header's fields that every block has.
    const COMMON: usize = 7;
    let mut goes_on = false;
    let mut at = RAR4.len() as u64;
    while at < len {
        reader.seek(SeekFrom::Start(at))?;
        let mut header = vec![0; COMMON];
        reader.read_exact(&mut header)?;
        let size = usize::from(u16::from_le_bytes([header[5], header[6]]));
        if size < COMMON {
            return Ok(Parsed::Unsure);
        }
        header.resize(size, 0);
        reader.read_exact(&mut header[COMMON..])?;
        let Some((block, data)) = block4(&header) else {
            return Ok(Parsed::Unsure);
        };
        match block {
            Block::Entry(entry) => {
                goes_on = matches!(entry, Entry::Part);
                if sums.add(entry).is_none() {
                    return Ok(Parsed::Unsure);
                }
            }
            Block::Other => {}
            Block::End { more } => return Ok(Parsed::End { more }),
            Block::Locked => return Ok(Parsed::Locked),
            Block::Unfit => return Ok(Parsed::Unsure),
        }
        let Some(next) = (at + size as u64).checked_add(data) else {
            return Ok(Parsed::Unsure);
        };
        at = next;
    }
    // Old archives have no end block: their last one ends with the file.
    Ok(if at == len {
        Parsed::End { more: goes_on }
    } else {
        Parsed::Unsure
    })
}

/// A whole RAR4 header, and how much data follows it.
fn block4(header: &[u8]) -> Option<(Block, u64)> {
    const MAIN: u8 = 0x73;
    const FILE: u8 = 0x74;
    const END: u8 = 0x7b;
    /// Of the main header
    const HEADERS_ENCRYPTED: u16 = 0x0080;
    /// Of the end
    const MORE_VOLUMES: u16 = 0x0001;
    /// Of a file
    const GOES_ON: u16 = 0x0002;
    const ENCRYPTED: u16 = 0x0004;
    const FOLDER: u16 = 0x00e0;
    const BIG: u16 = 0x0100;
    const HAS_DATA: u16 = 0x8000;
    const UNIX: u8 = 3;

    let mut fields = Fields(header);
    let stated = fields.u16()?;
    let kind = fields.u8()?;
    let flags = fields.u16()?;
    let _size = fields.u16()?;
    if kind != FILE {
        let data = if flags & HAS_DATA == 0 {
            0
        } else {
            u64::from(fields.u32()?)
        };
        let block = match kind {
            MAIN if flags & HEADERS_ENCRYPTED != 0 => Block::Locked,
            END => Block::End {
                more: flags & MORE_VOLUMES != 0,
            },
            _ => Block::Other,
        };
        return Some((block, data));
    }
    // The low half of the header's CRC-32.
    if crc32fast::hash(&header[2..]) & 0xffff != u32::from(stated) {
        return None;
    }
    let packed = fields.u32()?;
    let unpacked = fields.u32()?;
    let host = fields.u8()?;
    let crc = fields.u32()?;
    let _time = fields.u32()?;
    let _version_and_method = fields.u16()?;
    let _name_len = fields.u16()?;
    let attributes = fields.u32()?;
    let (high_packed, high_unpacked) = if flags & BIG == 0 {
        (0, 0)
    } else {
        (fields.u32()?, fields.u32()?)
    };
    let whole = |high: u32, low: u32| u64::from(high) << 32 | u64::from(low);
    let data = whole(high_packed, packed);
    let block = if flags & ENCRYPTED != 0 {
        Block::Locked
    } else if flags & GOES_ON != 0 {
        Block::Entry(Entry::Part)
    } else if flags & FOLDER == FOLDER {
        Block::Entry(Entry::Folder)
    } else if host == UNIX && attributes & 0o170_000 == 0o120_000 {
        Block::Entry(Entry::Link)
    } else {
        Block::Entry(Entry::File {
            size: whole(high_unpacked, unpacked),
            crc: Some(crc),
        })
    };
    Some((block, data))
}

/// RAR5 archives for tests, their files stored as they are.
#[cfg(test)]
pub(super) mod build {
    use super::RAR5;

    fn number(mut v: u64, out: &mut Vec<u8>) {
        while v >= 0x80 {
            out.push((v & 0x7f) as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    /// A block: `fields` after the type and flags, then `data`.
    pub(in super::super) fn block(
        kind: u64,
        flags: u64,
        fields: &[u8],
        extra: &[u8],
        data: &[u8],
    ) -> Vec<u8> {
        let mut body = Vec::new();
        number(kind, &mut body);
        let has_extra = u64::from(!extra.is_empty());
        let has_data = u64::from(kind == 2) << 1;
        number(flags | has_extra | has_data, &mut body);
        if has_extra != 0 {
            number(extra.len() as u64, &mut body);
        }
        if has_data != 0 {
            number(data.len() as u64, &mut body);
        }
        body.extend_from_slice(fields);
        body.extend_from_slice(extra);
        let mut sized = Vec::new();
        number(body.len() as u64, &mut sized);
        sized.extend(body);
        let mut out = crc32fast::hash(&sized).to_le_bytes().to_vec();
        out.extend(sized);
        out.extend_from_slice(data);
        out
    }

    /// A password-protected file's block: `data` is what its content was encrypted to.
    pub(in super::super) fn locked_file(name: &str, data: &[u8]) -> Vec<u8> {
        let mut fields = Vec::new();
        number(0, &mut fields);
        number(data.len() as u64, &mut fields);
        number(0x20, &mut fields);
        number(0, &mut fields);
        number(0, &mut fields);
        number(name.len() as u64, &mut fields);
        fields.extend_from_slice(name.as_bytes());
        // The encryption record: its kind, version (AES-256), no flags, the KDF count, the salt
        // and the initialization vector.
        let mut record = vec![1, 0, 0, 15];
        record.extend([3; 32]);
        let mut extra = vec![record.len() as u8];
        extra.extend(record);
        block(2, 0, &fields, &extra, data)
    }

    /// A file's block, stating `crc` (`None`: it has no CRC-32).
    pub(in super::super) fn file(name: &str, data: &[u8], crc: Option<u32>) -> Vec<u8> {
        let mut fields = Vec::new();
        number(if crc.is_some() { 4 } else { 0 }, &mut fields);
        number(data.len() as u64, &mut fields);
        number(0x20, &mut fields);
        fields.extend(crc.into_iter().flat_map(u32::to_le_bytes));
        // Stored, made on Windows
        number(0, &mut fields);
        number(0, &mut fields);
        number(name.len() as u64, &mut fields);
        fields.extend_from_slice(name.as_bytes());
        block(2, 0, &fields, &[], data)
    }

    /// An archive of `blocks`; `more`: another volume follows.
    pub(in super::super) fn archive(more: bool, blocks: &[Vec<u8>]) -> Vec<u8> {
        let mut out = RAR5.to_vec();
        out.extend(block(1, 0, &[u8::from(more)], &[], &[]));
        out.extend(blocks.iter().flatten());
        out.extend(block(5, 0, &[u8::from(more)], &[], &[]));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sums of a set with these volumes.
    fn of_set(volumes: &[Vec<u8>]) -> Option<Sums> {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = (0..volumes.len())
            .map(|n| dir.path().join(format!("x.part{n}.rar")))
            .collect();
        for (path, bytes) in paths.iter().zip(volumes) {
            std::fs::write(path, bytes).unwrap();
        }
        read(&paths).sums()
    }

    #[test]
    fn an_encrypted_rar_is_told_from_one_it_cant_make_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.rar");
        let of = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            read(&[&path])
        };
        let locked = build::locked_file("b", &[7; 16]);
        let mixed = build::archive(false, &[file("a", b"abc"), locked]);
        assert_eq!(of(&mixed), Stated::Locked);
        // The names too: an encryption header comes first.
        let hidden = build::block(4, 0, &[0, 0, 15], &[], &[]);
        assert_eq!(of(&build::archive(false, &[hidden])), Stated::Locked);
        assert_eq!(of(&mixed[..mixed.len() / 2]), Stated::Unsure);
        assert_eq!(of(b"not a RAR at all"), Stated::Unsure);
    }

    fn sums(bytes: &[u8]) -> Option<Sums> {
        of_set(&[bytes.to_vec()])
    }

    fn file(name: &str, data: &[u8]) -> Vec<u8> {
        build::file(name, data, Some(crc32fast::hash(data)))
    }

    #[test]
    fn reads_the_sums_of_a_rar5() {
        let folder = build::block(2, 0, &[1, 0, 0x10, 0, 0, 1, b'd'], &[], &[]);
        // A redirection record: its size, its kind, a Windows symlink, no flags, no target
        let link = build::block(2, 0, &[0, 0, 0, 0, 0, 1, b'l'], &[4, 5, 2, 0, 0], &[]);
        let got = sums(&build::archive(
            false,
            &[
                file("a.exe", b"MZ one"),
                folder,
                link,
                file("b.txt", &[7; 300]),
            ],
        ))
        .unwrap();
        assert_eq!((got.files, got.links), (2, 1));
        assert!(got.has(6, crc32fast::hash(b"MZ one")));
        assert!(got.has(300, crc32fast::hash(&[7; 300])));
        // As tar.exe leaves it: the right size, the end filled up with zeros.
        assert!(!got.has(6, crc32fast::hash(b"MZ\0\0\0\0")));
    }

    /// Sums that don't cover every file are none at all.
    #[test]
    fn a_rar_it_cant_vouch_for_has_no_sums() {
        let abc = || file("a", b"abc");
        assert!(sums(&build::archive(false, &[abc()])).is_some());
        assert_eq!(
            sums(&build::archive(true, &[abc()])),
            None,
            "the rest of the set is missing"
        );
        assert_eq!(
            sums(&build::archive(
                false,
                &[abc(), build::file("b", b"x", None)]
            )),
            None,
            "a file without a CRC-32"
        );
        let encrypted = build::block(4, 0, &[0], &[], &[]);
        assert_eq!(sums(&build::archive(false, &[encrypted])), None);
        let whole = build::archive(false, &[abc()]);
        assert_eq!(sums(&whole[..whole.len() - 4]), None, "cut short");
        let mut bent = whole;
        bent[30] ^= 1;
        assert_eq!(sums(&bent), None, "a damaged header");
        assert_eq!(sums(b"PK\x03\x04 not a rar"), None);
        assert_eq!(sums(b"Rar!"), None);
    }

    /// A file across the volumes of a set counts once, by what its last part states.
    #[test]
    fn a_set_states_a_split_file_in_its_last_volume() {
        // Goes on in the next volume; its CRC-32 is the part's.
        let part = build::block(2, 0x10, &[4, 9, 0, 1, 2, 3, 4, 0, 0, 1, b's'], &[], b"spl");
        let set = [
            build::archive(true, &[file("a", b"abc"), part]),
            build::archive(false, &[file("s", b"split one")]),
        ];
        let got = of_set(&set).unwrap();
        assert_eq!(got.files, 2);
        assert!(got.has(3, crc32fast::hash(b"abc")));
        assert!(got.has(9, crc32fast::hash(b"split one")));
        assert_eq!(of_set(&set[..1]), None);
    }

    /// A RAR4 block; `fields` are the ones after the header's size.
    fn block4(kind: u8, flags: u16, fields: &[u8], data: &[u8]) -> Vec<u8> {
        let mut body = vec![kind];
        body.extend(flags.to_le_bytes());
        body.extend((7 + fields.len() as u16).to_le_bytes());
        body.extend_from_slice(fields);
        let mut out = (crc32fast::hash(&body) as u16).to_le_bytes().to_vec();
        out.extend(body);
        out.extend_from_slice(data);
        out
    }

    fn file4(flags: u16, host: u8, attributes: u32, data: &[u8]) -> Vec<u8> {
        let mut fields = Vec::new();
        let len = data.len() as u32;
        fields.extend(len.to_le_bytes());
        fields.extend(len.to_le_bytes());
        fields.push(host);
        fields.extend(crc32fast::hash(data).to_le_bytes());
        fields.extend([0, 0, 0, 0, 20, 0x30, 1, 0]);
        fields.extend(attributes.to_le_bytes());
        fields.push(b'n');
        block4(0x74, 0x8000 | flags, &fields, data)
    }

    #[test]
    fn the_main_header_says_whether_it_is_solid() {
        for (flags, want) in [(0, false), (1, false), (4, true), (5, true)] {
            let five = [RAR5.to_vec(), build::block(1, 0, &[flags], &[], &[])].concat();
            assert_eq!(solid(&five), Some(want), "RAR5 {flags}");
        }
        for (flags, want) in [(0, false), (8, true), (9, true)] {
            let four = [RAR4.to_vec(), block4(0x73, flags, &[0; 6], &[])].concat();
            assert_eq!(solid(&four), Some(want), "RAR4 {flags}");
        }
        assert_eq!(solid(b"PK\x03\x04"), None);
        assert_eq!(solid(&RAR5), None);
    }

    #[test]
    fn reads_the_sums_of_a_rar4() {
        let archive = |main: u16, blocks: &[Vec<u8>], end: bool| {
            let mut out = RAR4.to_vec();
            out.extend(block4(0x73, main, &[0; 6], &[]));
            out.extend(blocks.iter().flatten());
            if end {
                out.extend(block4(0x7b, 0, &[], &[]));
            }
            out
        };
        let blocks = [
            file4(0, 2, 0x20, b"hello"),
            file4(0xe0, 2, 0x10, b""),
            file4(0, 3, 0o120_777, b"target"),
        ];
        for end in [true, false] {
            let got = sums(&archive(0, &blocks, end)).unwrap();
            assert_eq!((got.files, got.links), (1, 1));
            assert!(got.has(5, crc32fast::hash(b"hello")));
        }
        // In an old set the files alone say that another volume follows.
        let part = [file4(2, 2, 0x20, b"part")];
        assert_eq!(sums(&archive(1, &part, false)), None);
        let set = [
            archive(1, &part, false),
            archive(1, &[file4(1, 2, 0x20, b"hello")], false),
        ];
        let got = of_set(&set).unwrap();
        assert!(got.files == 1 && got.has(5, crc32fast::hash(b"hello")));
        assert_eq!(sums(&archive(0x80, &blocks, true)), None, "encrypted names");
        let locked = [file4(4, 2, 0x20, b"hello")];
        assert_eq!(sums(&archive(0, &locked, true)), None, "encrypted");
    }
}
