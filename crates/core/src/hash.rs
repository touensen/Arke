// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Hashes whose values are kept on disk, so they must not change between runs, Rust versions or
//! Arke versions (std's hashers promise none of that).

/// Where FNV-1a starts, for hashing in pieces with [`fnv1a_more`].
pub const FNV1A_START: u64 = 0xcbf2_9ce4_8422_2325;

/// 64-bit FNV-1a of `bytes`.
///
/// Names files and finds candidate duplicates: the thumbnail cache's file names, network index
/// file names, the search index's name dedup and its exclusion fingerprint. The values are in
/// users' caches, so the algorithm and its constants must stay.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    fnv1a_more(FNV1A_START, bytes)
}

/// FNV-1a carried on from `hash` over `bytes`: `fnv1a_more(fnv1a(a), b)` is `fnv1a` of `a`
/// followed by `b`.
pub fn fnv1a_more(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The published FNV-1a 64 test vectors: the cache names written before depend on them.
    #[test]
    fn fnv1a_matches_the_reference() {
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a(b"foobar"), 0x8594_4171_f739_67e8);
        assert_eq!(fnv1a_more(fnv1a(b"foo"), b"bar"), fnv1a(b"foobar"));
    }
}
