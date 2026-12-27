// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A zip's central directory as it is stored: one record per entry, with its numbers taken out of
//! the zip64 field where they are there.
//!
//! The `zip` crate reads archives, but hands out neither the bytes of a record nor a way to write
//! one back unchanged. Both are needed where an entry only moves: reading a split zip as one file
//! ([`super::split`]) points every record somewhere else and leaves the rest of it alone. Listing a
//! zip needs the bytes for the exact dates, which the crate only gives once it has also read the
//! entry's local header ([`super::contents`]). Changing one copies the records of what stays
//! ([`super::edit`]).

use super::split::{EOCD_LEN, EOCD_SIG, EOCD64_LEN, EOCD64_SIG, LOCATOR_LEN, LOCATOR_SIG};
use super::{ArchiveError, Unchangeable};
use std::borrow::Cow;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;

/// Start of a central directory entry, and its fixed length.
pub(super) const CDFH_SIG: u32 = 0x0201_4b50;
pub(super) const CDFH_LEN: usize = 46;
/// Start of an entry's local header, which its data follows, and its fixed length.
pub(super) const LOCAL_SIG: u32 = 0x0403_4b50;
pub(super) const LOCAL_LEN: usize = 30;
/// The zip64 extra field's id.
pub(super) const ZIP64_EXTRA_ID: u16 = 1;
/// The id of Info-ZIP's extra field with the name in UTF-8.
const UNICODE_PATH_ID: u16 = 0x7075;
/// General purpose flag 11: the name and the comment are UTF-8.
const UTF8: u16 = 0x0800;
/// What ends the block that signs an Android app, right before the directory.
const APK_SIGNATURE: &[u8] = b"APK Sig Block 42";
/// "Version needed to extract" of an entry with a zip64 field (4.5).
const ZIP64_VERSION: u16 = 45;

pub(super) fn array_at<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}

/// Little-endian reads; 0 past the end, so callers check the length first.
pub(super) fn le16(bytes: &[u8], at: usize) -> u16 {
    array_at(bytes, at).map_or(0, u16::from_le_bytes)
}

pub(super) fn le32(bytes: &[u8], at: usize) -> u32 {
    array_at(bytes, at).map_or(0, u32::from_le_bytes)
}

pub(super) fn le64(bytes: &[u8], at: usize) -> u64 {
    array_at(bytes, at).map_or(0, u64::from_le_bytes)
}

pub(super) fn corrupt(why: &'static str) -> ArchiveError {
    ArchiveError::CorruptZip {
        source: zip::result::ZipError::InvalidArchive(Cow::Borrowed(why)),
    }
}

fn bad_entry() -> ArchiveError {
    corrupt("bad central directory entry")
}

/// Reads fields off the front of a zip64 extra field.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], ArchiveError> {
        let (head, rest) = self
            .0
            .split_at_checked(n)
            .ok_or_else(|| corrupt("zip64 field cut short"))?;
        self.0 = rest;
        Ok(head)
    }
}

/// Splits an extra field block into its zip64 field (the data, without the header) and every
/// other field, as they were.
fn split_extra(extra: &[u8]) -> Result<(Option<&[u8]>, Vec<u8>), ArchiveError> {
    let mut zip64 = None;
    let mut others = Vec::new();
    let mut at = 0;
    while at < extra.len() {
        let size = usize::from(le16(extra, at + 2));
        let field = extra
            .get(at..at + 4 + size)
            .ok_or_else(|| corrupt("extra field cut short"))?;
        if le16(field, 0) == ZIP64_EXTRA_ID && zip64.is_none() {
            zip64 = field.get(4..);
        } else {
            others.extend_from_slice(field);
        }
        at += 4 + size;
    }
    Ok((zip64, others))
}

/// One entry of a central directory.
pub(super) struct Central<'a> {
    /// The fixed part, as it was.
    head: [u8; CDFH_LEN],
    name: Cow<'a, [u8]>,
    extra: Cow<'a, [u8]>,
    comment: Cow<'a, [u8]>,
    size: u64,
    /// Compressed size.
    packed: u64,
    /// Where the local header is on its disk.
    pub(super) offset: u64,
    pub(super) disk: u64,
    /// One of the numbers was in the zip64 field, which is then written anew.
    wide: bool,
}

impl<'a> Central<'a> {
    /// The entry at `at` in the directory `cd`, and where the next one begins.
    pub(super) fn at(cd: &'a [u8], at: usize) -> Result<(Self, usize), ArchiveError> {
        let head: [u8; CDFH_LEN] = array_at(cd, at)
            .filter(|head: &[u8; CDFH_LEN]| le32(head, 0) == CDFH_SIG)
            .ok_or_else(bad_entry)?;
        let name_at = at + CDFH_LEN;
        let extra_at = name_at + usize::from(le16(&head, 28));
        let comment_at = extra_at + usize::from(le16(&head, 30));
        let next = comment_at + usize::from(le16(&head, 32));
        let field = |from: usize, to: usize| cd.get(from..to).ok_or_else(bad_entry);
        let extra = field(extra_at, comment_at)?;

        let (packed, size) = (le32(&head, 20), le32(&head, 24));
        let (disk, offset) = (le16(&head, 34), le32(&head, 42));
        let wide = packed == u32::MAX || size == u32::MAX || offset == u32::MAX || disk == u16::MAX;
        let mut entry = Self {
            head,
            name: Cow::Borrowed(field(name_at, extra_at)?),
            extra: Cow::Borrowed(extra),
            comment: Cow::Borrowed(field(comment_at, next)?),
            size: u64::from(size),
            packed: u64::from(packed),
            offset: u64::from(offset),
            disk: u64::from(disk),
            wide,
        };
        if wide {
            // Only the numbers that don't fit are in there, in this order.
            let mut fields = Fields(split_extra(extra)?.0.ok_or_else(bad_entry)?);
            if size == u32::MAX {
                entry.size = le64(fields.take(8)?, 0);
            }
            if packed == u32::MAX {
                entry.packed = le64(fields.take(8)?, 0);
            }
            if offset == u32::MAX {
                entry.offset = le64(fields.take(8)?, 0);
            }
            if disk == u16::MAX {
                entry.disk = u64::from(le32(fields.take(4)?, 0));
            }
        }
        Ok((entry, next))
    }

    /// Appends the entry to the directory `out`, its local header now at `offset` of a zip on one
    /// disk. The rest stays as it was; the offset goes into a zip64 field when it doesn't fit 32
    /// bits.
    pub(super) fn write(&self, offset: u64, out: &mut Vec<u8>) -> Result<(), ArchiveError> {
        let far = offset >= u64::from(u32::MAX);
        let mut head = self.head;
        let extra: Cow<'_, [u8]> = if far || self.wide {
            let others = split_extra(&self.extra)?.1;
            let mut zip64 = Vec::new();
            // The sizes stay where they are now.
            if le32(&head, 24) == u32::MAX {
                zip64.extend_from_slice(&self.size.to_le_bytes());
            }
            if le32(&head, 20) == u32::MAX {
                zip64.extend_from_slice(&self.packed.to_le_bytes());
            }
            if far {
                zip64.extend_from_slice(&offset.to_le_bytes());
                let version = le16(&head, 6).max(ZIP64_VERSION);
                head[6..8].copy_from_slice(&version.to_le_bytes());
            }
            let mut rebuilt = Vec::with_capacity(others.len() + 4 + zip64.len());
            if !zip64.is_empty() {
                rebuilt.extend_from_slice(&ZIP64_EXTRA_ID.to_le_bytes());
                let len = u16::try_from(zip64.len()).ok().ok_or_else(bad_entry)?;
                rebuilt.extend_from_slice(&len.to_le_bytes());
                rebuilt.extend_from_slice(&zip64);
            }
            rebuilt.extend_from_slice(&others);
            Cow::Owned(rebuilt)
        } else {
            Cow::Borrowed(&self.extra)
        };
        for (at, field) in [(28, &self.name), (30, &extra), (32, &self.comment)] {
            let len = u16::try_from(field.len()).ok().ok_or_else(bad_entry)?;
            head[at..at + 2].copy_from_slice(&len.to_le_bytes());
        }
        head[34..36].copy_from_slice(&0u16.to_le_bytes());
        let offset = u32::try_from(offset).unwrap_or(u32::MAX);
        head[42..46].copy_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&head);
        out.extend_from_slice(&self.name);
        out.extend_from_slice(&extra);
        out.extend_from_slice(&self.comment);
        Ok(())
    }

    /// The name as stored.
    pub(super) fn name(&self) -> &[u8] {
        &self.name
    }

    /// How much data it has in the zip.
    pub(super) const fn packed(&self) -> u64 {
        self.packed
    }

    /// General purpose flags.
    fn flags(&self) -> u16 {
        le16(&self.head, 8)
    }

    /// Gives the entry another name. One outside ASCII is stored as UTF-8, under a flag that goes
    /// for its comment as well: a comment in a legacy code page becomes UTF-8 with it.
    pub(super) fn rename(&mut self, name: &str, decode_legacy: &dyn Fn(&[u8]) -> String) {
        let flags = flags_for(self.flags(), name);
        if flags != self.flags() && std::str::from_utf8(&self.comment).is_err() {
            self.comment = Cow::Owned(decode_legacy(&self.comment).into_bytes());
        }
        self.head[8..10].copy_from_slice(&flags.to_le_bytes());
        self.name = Cow::Owned(name.as_bytes().to_vec());
        // It would bring the old name back.
        self.extra = Cow::Owned(without_field(&self.extra, UNICODE_PATH_ID));
    }
}

/// `extra` without the fields `id`. What isn't a field (writers pad with less than one) stays.
fn without_field(extra: &[u8], id: u16) -> Vec<u8> {
    let mut out = Vec::with_capacity(extra.len());
    let mut rest = extra;
    while rest.len() >= 4 {
        let len = 4 + usize::from(le16(rest, 2));
        let Some((field, after)) = rest.split_at_checked(len) else {
            break;
        };
        if le16(field, 0) != id {
            out.extend_from_slice(field);
        }
        rest = after;
    }
    out.extend_from_slice(rest);
    out
}

/// The flags of an entry that is to be called `name`: a name outside ASCII is UTF-8, and says so.
fn flags_for(flags: u16, name: &str) -> u16 {
    let utf8 = if name.is_ascii() { 0 } else { UTF8 };
    flags | utf8
}

/// An entry's local header, `head` and its `extra` fields, for the same entry under another name.
pub(super) fn rename_local(
    mut head: [u8; LOCAL_LEN],
    extra: &[u8],
    name: &str,
) -> Result<Vec<u8>, ArchiveError> {
    let extra = without_field(extra, UNICODE_PATH_ID);
    let flags = flags_for(le16(&head, 6), name);
    head[6..8].copy_from_slice(&flags.to_le_bytes());
    for (at, len) in [(26, name.len()), (28, extra.len())] {
        let len = u16::try_from(len).ok().ok_or_else(bad_entry)?;
        head[at..at + 2].copy_from_slice(&len.to_le_bytes());
    }
    Ok([&head[..], name.as_bytes(), &extra[..]].concat())
}

/// The end of a zip, from its central directory on, as stored.
pub(super) struct Tail {
    /// Where in the file it begins.
    start: u64,
    bytes: Vec<u8>,
    /// What is right before it.
    before: Vec<u8>,
}

impl Tail {
    /// Reads from the central directory, which begins at `start`, to the end.
    pub(super) fn read(reader: &mut (impl Read + Seek), start: u64) -> io::Result<Self> {
        let before_len = start.min(APK_SIGNATURE.len() as u64);
        reader.seek(SeekFrom::Start(start - before_len))?;
        let mut before = Vec::new();
        reader.by_ref().take(before_len).read_to_end(&mut before)?;
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes)?;
        Ok(Self {
            start,
            bytes,
            before,
        })
    }

    pub(super) const fn start(&self) -> u64 {
        self.start
    }

    pub(super) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Where the record of every entry is in [`Self::bytes`], also of one that a later one of the
    /// same name replaces (the `zip` crate leaves those out).
    pub(super) fn records(&self) -> Vec<usize> {
        let mut records = Vec::new();
        let mut at = 0;
        while let Ok((_, next)) = Central::at(&self.bytes, at) {
            records.push(at);
            at = next;
        }
        records
    }

    /// Where the place `at` of the file is in [`Self::bytes`].
    pub(super) fn offset_of(&self, at: u64) -> Option<usize> {
        usize::try_from(at.checked_sub(self.start)?).ok()
    }

    /// The extra fields of the entry whose record is at `at` in the file; empty when there is none.
    pub(super) fn extra(&self, at: u64) -> &[u8] {
        let extra = || {
            let at = self.offset_of(at)?;
            let head: [u8; CDFH_LEN] = array_at(&self.bytes, at)?;
            let from = at + CDFH_LEN + usize::from(le16(&head, 28));
            self.bytes.get(from..from + usize::from(le16(&head, 30)))
        };
        extra().unwrap_or_default()
    }
}

/// An entry of a zip that is to be changed.
#[derive(Debug)]
pub(super) struct Record {
    /// Where its record is in the directory.
    pub(super) at: usize,
    /// What is its own in the file: from its local header to the next entry's, or to the directory.
    /// That is also whatever its writer put behind the data.
    pub(super) range: Range<u64>,
}

/// A zip's directory, when everything in the file is accounted for by it, so that the entries can
/// be moved as they are.
#[derive(Debug)]
pub(super) struct Directory {
    /// In the directory's order.
    pub(super) records: Vec<Record>,
    /// Where the zip's comment is in the [`Tail`].
    pub(super) comment: Range<usize>,
}

impl Directory {
    /// `offset`: how far the directory's offsets are off, because something was put before the zip.
    pub(super) fn parse(tail: &Tail, offset: u64) -> Result<Self, Unchangeable> {
        /// A signature over the directory, which follows it.
        const SIGNATURE_SIG: u32 = 0x0505_4b50;
        /// General purpose flag 13: the directory was encrypted, and the local headers hide it.
        const MASKED: u16 = 0x2000;
        /// Some writers begin a zip with the marker of a split one, 4 bytes nobody misses.
        const MARKER: u64 = 4;

        let mut records = Vec::new();
        let mut at = 0;
        while let Ok((entry, next)) = Central::at(&tail.bytes, at) {
            if signs(&entry.name) {
                return Err(Unchangeable::Signed);
            }
            if entry.disk != 0 || entry.flags() & MASKED != 0 {
                return Err(Unchangeable::Unknown);
            }
            records.push(Record {
                at,
                range: entry.offset..entry.offset,
            });
            at = next;
        }
        if le32(&tail.bytes, at) == SIGNATURE_SIG || tail.before == APK_SIGNATURE {
            return Err(Unchangeable::Signed);
        }
        let comment = comment_after(&tail.bytes, at).ok_or(Unchangeable::Unknown)?;
        let mut by_place: Vec<usize> = (0..records.len()).collect();
        by_place.sort_unstable_by_key(|i| records[*i].range.start);
        let mut end = tail.start;
        for i in by_place.into_iter().rev() {
            let range = &mut records[i].range;
            // Entries that share their data, or that aren't where they should be.
            if range.start >= end {
                return Err(Unchangeable::Unknown);
            }
            range.end = end;
            end = range.start;
        }
        // A program that unpacks the zip it carries, mostly.
        if offset != 0 || end > MARKER {
            return Err(Unchangeable::Program);
        }
        Ok(Self { records, comment })
    }
}

/// The zip's comment, when the end records at `at` are all there is after the directory.
fn comment_after(bytes: &[u8], mut at: usize) -> Option<Range<usize>> {
    if le32(bytes, at) == EOCD64_SIG {
        // Longer than it has to be, it says how the directory is encrypted.
        let rest = le64(bytes, at + 4);
        if rest != EOCD64_LEN as u64 - 12 || le32(bytes, at + EOCD64_LEN) != LOCATOR_SIG {
            return None;
        }
        at += EOCD64_LEN + LOCATOR_LEN;
    }
    let from = at + EOCD_LEN;
    let to = from + usize::from(le16(bytes, at + 20));
    (le32(bytes, at) == EOCD_SIG && to == bytes.len()).then_some(from..to)
}

/// Whether an entry of this name signs the others: in a Java archive, a Windows or Office package,
/// an OpenDocument file or a NuGet package.
fn signs(name: &[u8]) -> bool {
    const FILES: [&[u8]; 5] = [
        b"AppxSignature.p7x",
        b".signature.p7s",
        b"_xmlsignatures/origin.sigs",
        b"META-INF/documentsignatures.xml",
        b"META-INF/signatures.xml",
    ];
    const ENDINGS: [&[u8]; 4] = [b".SF", b".RSA", b".DSA", b".EC"];
    let is = |a: &[u8], b: &[u8]| a.eq_ignore_ascii_case(b);
    let in_meta = name
        .split_at_checked(9)
        .filter(|(folder, _)| is(folder, b"META-INF/"));
    let key = in_meta.is_some_and(|(_, file)| {
        !file.contains(&b'/')
            && ENDINGS.iter().any(|ending| {
                let cut = file.len().saturating_sub(ending.len());
                cut > 0 && is(&file[cut..], ending)
            })
    });
    key || FILES.iter().any(|file| is(name, file))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(id: u16, data: &[u8]) -> Vec<u8> {
        let mut out = id.to_le_bytes().to_vec();
        out.extend_from_slice(&u16::try_from(data.len()).unwrap().to_le_bytes());
        out.extend_from_slice(data);
        out
    }

    /// The field with the old name in UTF-8 goes; the others stay, and so does padding too short
    /// to be one.
    #[test]
    fn a_new_name_takes_the_old_unicode_one_away() {
        let other = field(0x5455, &[1, 2, 3, 4, 5]);
        let old = field(UNICODE_PATH_ID, b"\x01\0\0\0\0old name");
        let extra = [&old[..], &other[..], &[0, 0]].concat();
        let kept = [&other[..], &[0, 0]].concat();

        let local = rename_local([0; LOCAL_LEN], &extra, "新.txt").unwrap();
        assert_eq!(le16(&local, 6), UTF8);
        assert_eq!((le16(&local, 26), le16(&local, 28)), (7, 11));
        assert_eq!(&local[LOCAL_LEN..], ["新.txt".as_bytes(), &kept].concat());
        // ASCII needs no flag.
        let local = rename_local([0; LOCAL_LEN], &extra, "new.txt").unwrap();
        assert_eq!(le16(&local, 6), 0);
    }

    #[test]
    fn only_an_end_that_is_understood_is_one() {
        let small = super::super::split::end_records(1, 100, 1000);
        let wide = super::super::split::end_records(1, 100, u64::from(u32::MAX) + 1);
        for mut end in [small, wide] {
            let len = end.len();
            assert_eq!(comment_after(&end, 0), Some(len..len));
            end[len - 2] = 3;
            assert_eq!(comment_after(&end, 0), None, "the comment is cut short");
            end.extend_from_slice(b"abc");
            assert_eq!(comment_after(&end, 0), Some(len..len + 3));
            end.push(0);
            assert_eq!(comment_after(&end, 0), None, "something follows");
        }
    }

    #[test]
    fn signatures_are_told_by_their_names() {
        for name in ["META-INF/CERT.RSA", "meta-inf/x.sf", "AppxSignature.p7x"] {
            assert!(signs(name.as_bytes()), "{name}");
        }
        for name in ["META-INF/MANIFEST.MF", "META-INF/a/b.RSA", "x.RSA"] {
            assert!(!signs(name.as_bytes()), "{name}");
        }
    }
}
