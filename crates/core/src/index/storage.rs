// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! How an index keeps its data: columns owned or mapped from the saved file, and the name pool's
//! entries (each distinct name once, with its char mask, length and pinyin spellings).

use std::sync::Arc;

use super::NAME_MAX;
use super::search::{MASK_NON_ASCII, Needle, char_mask};

/// First prefix byte of a name of 127 bytes or more: two bytes of 7 bits each follow with its
/// length. Shorter names take one byte, their length. Every prefix byte is ASCII, so the pool
/// stays valid UTF-8.
const LONG_NAME: u8 = 0x7F;

/// One entry of the name pool ([`pool_entry`]).
pub(super) struct PoolEntry<'a> {
    /// Char mask of the name ([`char_mask`]).
    pub(super) mask: u32,
    pub(super) name: &'a str,
    /// The name's pinyin spellings (#217), none for most names.
    pub(super) spelled: Spelled<'a>,
    /// Where the next entry starts.
    pub(super) next: usize,
}

/// A name's pinyin spellings as its pool entry keeps them ([`push_entry`]): full pinyin and
/// initials of each way of reading its Han characters ([`crate::pinyin`]).
#[derive(Clone, Copy, Default)]
pub(super) struct Spelled<'a> {
    /// Char mask of all the spellings together, so a query whose letters they don't have skips
    /// them with one AND, as names are skipped.
    mask: u32,
    count: u8,
    /// The spellings, each after a length prefix like a name's.
    texts: &'a str,
}

impl<'a> Spelled<'a> {
    pub(super) fn texts(self) -> impl Iterator<Item = &'a str> {
        let mut at = 0;
        (0..self.count).map_while(move |_| {
            let (len, skip) = len_prefix(self.texts.as_bytes(), at)?;
            let text = self.texts.get(at + skip..at + skip + len)?;
            at += skip + len;
            Some(text)
        })
    }

    /// Whether a query needing `needle`'s letters may match a spelling (none: never).
    pub(super) fn may_match(self, needle: Option<Needle>) -> bool {
        self.count > 0 && needle.is_none_or(|n| n.may_match(self.mask))
    }
}

/// Set in the last byte of a pool entry's char mask (above its 32 bits) when the name's pinyin
/// spellings follow it ([`push_entry`]).
const SPELLED: u8 = 0x10;

/// A char mask stored in [`MASK_BYTES`] bytes of 7 bits from `at` (bits above 32 dropped).
fn mask_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(
        bytes
            .get(at..at + MASK_BYTES)?
            .iter()
            .rev()
            .fold(0u32, |mask, &b| (mask << 7) | u32::from(b)),
    )
}

/// `mask` in [`MASK_BYTES`] bytes of 7 bits each (all ASCII).
fn put_mask(out: &mut [u8], mask: u32) {
    for (k, b) in out.iter_mut().take(MASK_BYTES).enumerate() {
        *b = ((mask >> (7 * k)) & 0x7F) as u8;
    }
}

/// The length prefix at `at` ([`LONG_NAME`]): the length, and the prefix's bytes.
fn len_prefix(bytes: &[u8], at: usize) -> Option<(usize, usize)> {
    match *bytes.get(at)? {
        n if n < LONG_NAME => Some((usize::from(n), 1)),
        LONG_NAME => {
            let (low, high) = (*bytes.get(at + 1)?, *bytes.get(at + 2)?);
            if low >= 0x80 || high >= 0x80 {
                return None;
            }
            Some((usize::from(low) | (usize::from(high) << 7), 3))
        }
        _ => None,
    }
}

/// Writes the length prefix of `len` bytes ([`LONG_NAME`]) to `out` (3 bytes of room) and
/// returns its bytes.
fn put_len(out: &mut [u8; 3], len: usize) -> usize {
    if len < usize::from(LONG_NAME) {
        out[0] = len as u8;
        1
    } else {
        *out = [LONG_NAME, (len & 0x7F) as u8, ((len >> 7) & 0x7F) as u8];
        3
    }
}

/// The pool entry starting at byte `at`, a multiple of 4: the name's char mask (all 32 bits) in
/// [`MASK_BYTES`] bytes of 7 bits, its length prefix (see [`LONG_NAME`]), the name, its pinyin
/// spellings when the mask says so ([`SPELLED`]: their count, their char mask, then each after a
/// length prefix), then zeros to the next multiple of 4. Every byte but the names' is ASCII, so
/// the pool stays valid UTF-8. `None` when the entry isn't well formed (only in a corrupt file,
/// which [`validate`] rejects). Mask, prefix and name sit together, so this reads no other
/// memory than the name itself (and its spellings, which only names with Han characters have).
///
/// [`validate`]: super::persist::validate
pub(super) fn pool_entry(pool: &str, at: usize) -> Option<PoolEntry<'_>> {
    let (name, spelled, next) = entry_parts(pool, at)?;
    let mask = mask_at(pool.as_bytes(), at)?;
    Some(PoolEntry {
        mask,
        name,
        spelled,
        next,
    })
}

/// The name of the pool entry at `at` and where the next entry starts, without reading the
/// mask ([`pool_entry`]).
pub(super) fn entry_name(pool: &str, at: usize) -> Option<(&str, usize)> {
    entry_parts(pool, at).map(|(name, _, next)| (name, next))
}

/// The name of the pool entry at `at`, its spellings and where the next entry starts.
fn entry_parts(pool: &str, at: usize) -> Option<(&str, Spelled<'_>, usize)> {
    let bytes = pool.as_bytes();
    let has_spellings = *bytes.get(at + MASK_BYTES - 1)? & SPELLED != 0;
    let at = at + MASK_BYTES;
    let (len, skip) = len_prefix(bytes, at)?;
    let start = at + skip;
    let name = pool.get(start..start + len)?;
    let mut end = start + len;
    let mut spelled = Spelled::default();
    if has_spellings {
        let count = *bytes.get(end)?;
        if count >= 0x80 {
            return None;
        }
        let mask = mask_at(bytes, end + 1)?;
        let first = end + 1 + MASK_BYTES;
        let mut at = first;
        for _ in 0..count {
            let (len, skip) = len_prefix(bytes, at)?;
            pool.get(at + skip..at + skip + len)?;
            at += skip + len;
        }
        spelled = Spelled {
            mask,
            count,
            texts: pool.get(first..at)?,
        };
        end = at;
    }
    Some((name, spelled, end.div_ceil(4) * 4))
}

/// The pool entry a node points to (`at`, a multiple of 4; [`pool_entry`]).
pub(super) fn node_entry(pool: &str, at: u32) -> Option<PoolEntry<'_>> {
    if !at.is_multiple_of(4) {
        return None;
    }
    pool_entry(pool, at as usize)
}

/// The name whose pool entry starts at `at`, a multiple of 4 ([`entry_name`]).
pub(super) fn name_entry(pool: &str, at: u32) -> Option<&str> {
    if !at.is_multiple_of(4) {
        return None;
    }
    entry_name(pool, at as usize).map(|(name, _)| name)
}

/// Appends `name`'s pool entry ([`pool_entry`]), with its pinyin spellings when it has Han
/// characters (only names whose mask has non-ASCII are looked at). The caller checked it is at
/// most [`NAME_MAX`] bytes; the pool's length is a multiple of 4 before and after.
pub(super) fn push_entry(names: &mut Names, name: &str) {
    let mask = char_mask(name);
    let spellings: Vec<String> = if mask & MASK_NON_ASCII == 0 {
        Vec::new()
    } else {
        let mut all = crate::pinyin::spellings(name);
        all.retain(|s| s.len() <= NAME_MAX);
        all
    };
    // All below 0x80 (ASCII), so this never fails.
    let push_ascii = |names: &mut Names, bytes: &[u8]| {
        if let Ok(text) = std::str::from_utf8(bytes) {
            names.push_str(text);
        }
    };
    let mut head = [0u8; MASK_BYTES];
    put_mask(&mut head, mask);
    if !spellings.is_empty() {
        head[MASK_BYTES - 1] |= SPELLED;
    }
    let mut prefix = [0u8; 3];
    let used = put_len(&mut prefix, name.len());
    push_ascii(names, &head);
    push_ascii(names, &prefix[..used]);
    names.push_str(name);
    let mut written = MASK_BYTES + used + name.len();
    if !spellings.is_empty() {
        let mut section = [0u8; 1 + MASK_BYTES];
        // At most `pinyin::MAX_SPELLINGS`, far below 0x80.
        section[0] = spellings.len().min(0x7F) as u8;
        put_mask(
            &mut section[1..],
            spellings.iter().fold(0, |m, s| m | char_mask(s)),
        );
        push_ascii(names, &section);
        written += section.len();
        for text in spellings.iter().take(0x7F) {
            let used = put_len(&mut prefix, text.len());
            push_ascii(names, &prefix[..used]);
            names.push_str(text);
            written += used + text.len();
        }
    }
    let pad = (4 - written % 4) % 4;
    push_ascii(names, &[0u8; 3][..pad]);
}

/// Appends `name`'s entry to an index's pool, marking every [`NAME_CHUNK`]-th one in `marks`
/// (`count` entries so far).
pub(super) fn push_name(names: &mut Names, marks: &mut Column<u32>, count: &mut usize, name: &str) {
    if count.is_multiple_of(NAME_CHUNK)
        && let Ok(at) = u32::try_from(names.len())
    {
        marks.push(at);
    }
    *count += 1;
    push_entry(names, name);
}

/// Distinct names per piece of a query's first pass ([`Index::match_names`]).
///
/// [`Index::match_names`]: super::Index::match_names
pub(super) const NAME_CHUNK: usize = 4096;

/// Bytes of a pool entry's char mask: 7 bits each (ASCII, so the pool stays valid UTF-8), enough
/// for all 32 bits of [`char_mask`].
pub(super) const MASK_BYTES: usize = 5;
const _: () = assert!(MASK_BYTES * 7 >= u32::BITS as usize);

/// How much a full column (or name pool) of `capacity` grows to fit `needed` more: half again,
/// not the standard doubling. A build of millions of items would otherwise end up to twice the
/// size it needs (a third more on average), on top of the old allocation while it's copied.
fn grow_by(capacity: usize, needed: usize) -> usize {
    (capacity / 2).max(needed).max(4096)
}

/// One index column: on the heap when built, mapped from the file when loaded ([`Index::open`]).
///
/// [`Index::open`]: super::Index::open
pub(super) enum Column<T: Copy + 'static> {
    Owned(Vec<T>),
    /// A span of the saved file. `offset` is a multiple of 8 and the mapping starts on a page
    /// boundary, so it is aligned.
    Mapped {
        map: Arc<memmap2::Mmap>,
        offset: usize,
        len: usize,
    },
}

impl<T: Copy> Default for Column<T> {
    fn default() -> Self {
        Self::Owned(Vec::new())
    }
}

impl<T: Copy> std::fmt::Debug for Column<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Column({})", self.len())
    }
}

impl<T: Copy> std::ops::Deref for Column<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        match self {
            Self::Owned(v) => v,
            Self::Mapped { map, offset, len } => {
                // SAFETY: Layout::parse checked that offset is within the file.
                let start = unsafe { map.as_ptr().add(*offset) };
                // SAFETY: Layout::parse checked that offset + len * size_of::<T>() is within the
                // file and offset is 8-aligned. T is only u32, u64 or Node (repr(C) integers),
                // valid for any bytes. The mapping lives as long as the Arc.
                unsafe { std::slice::from_raw_parts(start.cast::<T>(), *len) }
            }
        }
    }
}

impl<T: Copy> Column<T> {
    pub(super) fn owned(&mut self) -> &mut Vec<T> {
        if let Self::Mapped { .. } = self {
            *self = Self::Owned(self.to_vec());
        }
        match self {
            Self::Owned(v) => v,
            Self::Mapped { .. } => unreachable!("replaced above"),
        }
    }

    pub(super) fn push(&mut self, value: T) {
        let v = self.owned();
        if v.len() == v.capacity() {
            v.reserve_exact(grow_by(v.capacity(), 1));
        }
        v.push(value);
    }

    pub(super) fn shrink_to_fit(&mut self) {
        if let Self::Owned(v) = self {
            v.shrink_to_fit();
        }
    }

    /// Elements allocated on the heap (mapped data not counted).
    pub(super) const fn heap_capacity(&self) -> usize {
        match self {
            Self::Owned(v) => v.capacity(),
            Self::Mapped { .. } => 0,
        }
    }
}

/// The name pool: each distinct name once, after its length ([`push_entry`]); owned or mapped,
/// like [`Column`].
pub(super) enum Names {
    Owned(String),
    Mapped {
        map: Arc<memmap2::Mmap>,
        offset: usize,
        len: usize,
    },
}

impl Default for Names {
    fn default() -> Self {
        Self::Owned(String::new())
    }
}

impl std::fmt::Debug for Names {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Names({} bytes)", self.len())
    }
}

impl std::ops::Deref for Names {
    type Target = str;
    fn deref(&self) -> &str {
        match self {
            Self::Owned(s) => s,
            // SAFETY: Index::open checked this span is within the file and valid UTF-8; the mapping
            // lives as long as the Arc.
            Self::Mapped { map, offset, len } => unsafe {
                std::str::from_utf8_unchecked(&map[*offset..*offset + *len])
            },
        }
    }
}

impl Names {
    pub(super) fn push_str(&mut self, s: &str) {
        if let Self::Mapped { .. } = self {
            *self = Self::Owned(self.to_string());
        }
        if let Self::Owned(owned) = self {
            if owned.capacity() - owned.len() < s.len() {
                owned.reserve_exact(grow_by(owned.capacity(), s.len()));
            }
            owned.push_str(s);
        }
    }

    pub(super) fn reserve_exact(&mut self, additional: usize) {
        if let Self::Owned(owned) = self {
            owned.reserve_exact(additional);
        }
    }

    pub(super) fn shrink_to_fit(&mut self) {
        if let Self::Owned(s) = self {
            s.shrink_to_fit();
        }
    }

    /// Shrinks to `len` bytes (build time only; `len` is always on a name boundary).
    pub(super) fn truncate(&mut self, len: usize) {
        if let Self::Owned(s) = self {
            s.truncate(len);
        }
    }

    pub(super) const fn heap_capacity(&self) -> usize {
        match self {
            Self::Owned(s) => s.capacity(),
            Self::Mapped { .. } => 0,
        }
    }
}
