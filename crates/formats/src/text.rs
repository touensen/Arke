// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Encoding detection for text previews: BOM, then UTF-16 (with or without BOM), then
//! UTF-8, then the system legacy code page (Big5 on Traditional Chinese systems).
//!
//! Only the head of the file is read (64 KB), so it may end mid-character; UTF-8 drops the
//! incomplete tail. Binary-looking data returns `None`.

/// Detected encoding, shown in the preview details.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextEncoding {
    /// UTF-8, with or without BOM.
    Utf8,
    /// UTF-16 little-endian.
    Utf16Le,
    /// UTF-16 big-endian.
    Utf16Be,
    /// System ANSI code page (Big5 on Traditional Chinese Windows).
    Legacy,
}

impl TextEncoding {
    /// Short display name ("UTF-8", "UTF-16 LE", "ANSI"...).
    pub const fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
            Self::Legacy => "ANSI",
        }
    }
}

/// Decodes the head of a file. `legacy` decodes the system legacy encoding. `None` for binary data.
pub fn decode_text(
    bytes: &[u8],
    legacy: &dyn Fn(&[u8]) -> String,
) -> Option<(String, TextEncoding)> {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return Some((utf8_prefix(rest), TextEncoding::Utf8));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return Some((utf16_prefix(rest, true), TextEncoding::Utf16Le));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return Some((utf16_prefix(rest, false), TextEncoding::Utf16Be));
    }
    // UTF-16 without BOM: mostly-ASCII text has a 0 in every other byte, always on the same side.
    if let Some(le) = utf16_without_bom(bytes) {
        return Some((
            utf16_prefix(bytes, le),
            if le {
                TextEncoding::Utf16Le
            } else {
                TextEncoding::Utf16Be
            },
        ));
    }
    if bytes.contains(&0) {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Some((text.to_owned(), TextEncoding::Utf8)),
        // Only the tail was cut mid-character: still UTF-8.
        Err(e) if e.error_len().is_none() => Some((utf8_prefix(bytes), TextEncoding::Utf8)),
        // A few stray bytes in an otherwise UTF-8 file (a pasted broken character, two files
        // joined) don't make it a legacy code page: the whole text would come out as mojibake.
        Err(_) if mostly_utf8(bytes) => Some((utf8_prefix(bytes), TextEncoding::Utf8)),
        Err(_) => Some((legacy(bytes), TextEncoding::Legacy)),
    }
}

/// Which way [`decode_text`] reached `encoding` for `bytes`, in words for the log: what told the
/// encoding apart, or that the system's decoder was the fallback.
pub fn decode_route(bytes: &[u8], encoding: TextEncoding) -> &'static str {
    match encoding {
        _ if bom_len(bytes) > 0 => "byte order mark",
        TextEncoding::Utf16Le | TextEncoding::Utf16Be => "UTF-16 guessed from its zero bytes",
        TextEncoding::Legacy => "fallback: system code page decoder",
        TextEncoding::Utf8 => "valid UTF-8",
    }
}

/// Whether `bytes`, which are not entirely valid UTF-8, are UTF-8 with a few broken bytes: they
/// hold multi-byte characters, and at most one invalid sequence in twenty of those. A legacy
/// double-byte text (GBK, Big5, Shift-JIS) is nearly all invalid UTF-8, with at most the odd pair
/// that happens to be valid. A sequence cut at the very end (the file is read only this far) is
/// not counted.
fn mostly_utf8(bytes: &[u8]) -> bool {
    let (mut multi, mut broken) = (0usize, 0usize);
    let mut chunks = bytes.utf8_chunks().peekable();
    while let Some(chunk) = chunks.next() {
        multi += chunk.valid().chars().filter(|c| !c.is_ascii()).count();
        let cut_tail = chunks.peek().is_none() && is_cut_sequence(chunk.invalid());
        broken += usize::from(!chunk.invalid().is_empty() && !cut_tail);
    }
    multi > 0 && broken * 20 <= multi
}

/// Whether `bytes` are the start of a UTF-8 character that the end of the data cut short.
fn is_cut_sequence(bytes: &[u8]) -> bool {
    let wanted = match bytes.first() {
        Some(0xC2..=0xDF) => 2,
        Some(0xE0..=0xEF) => 3,
        Some(0xF0..=0xF4) => 4,
        _ => return false,
    };
    bytes.len() < wanted && bytes[1..].iter().all(|b| (0x80..=0xBF).contains(b))
}

/// Length of the byte order mark [`decode_text`] skips at the start of `bytes` (0 without one).
pub fn bom_len(bytes: &[u8]) -> usize {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        3
    } else if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        2
    } else {
        0
    }
}

/// Valid UTF-8 prefix (truncated last char dropped); invalid bytes in the middle become U+FFFD.
pub(crate) fn utf8_prefix(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(e) if e.error_len().is_none() => {
            String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned()
        }
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

pub(crate) fn utf16(bytes: &[u8], little_endian: bool) -> String {
    String::from_utf16_lossy(&utf16_units(bytes, little_endian))
}

/// [`utf16`] of data that was cut off at its end: a high surrogate left last is half a character
/// and is dropped (as [`utf8_prefix`] drops a cut character), not shown as U+FFFD.
pub(crate) fn utf16_prefix(bytes: &[u8], little_endian: bool) -> String {
    let mut units = utf16_units(bytes, little_endian);
    if units
        .last()
        .is_some_and(|unit| (0xD800..0xDC00).contains(unit))
    {
        units.pop();
    }
    String::from_utf16_lossy(&units)
}

fn utf16_units(bytes: &[u8], little_endian: bool) -> Vec<u16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| {
            if little_endian {
                u16::from_le_bytes(pair)
            } else {
                u16::from_be_bytes(pair)
            }
        })
        .collect()
}

/// Guesses BOM-less UTF-16: odd (LE) or even (BE) bytes are mostly 0 and the other side almost
/// never is.
fn utf16_without_bom(bytes: &[u8]) -> Option<bool> {
    let pairs = bytes.len() / 2;
    if pairs < 4 {
        return None;
    }
    let (mut zero_even, mut zero_odd) = (0usize, 0usize);
    for pair in bytes.as_chunks::<2>().0 {
        zero_even += usize::from(pair[0] == 0);
        zero_odd += usize::from(pair[1] == 0);
    }
    let mostly = |n: usize| n * 10 >= pairs * 4;
    let rarely = |n: usize| n * 20 <= pairs;
    if mostly(zero_odd) && rarely(zero_even) {
        Some(true)
    } else if mostly(zero_even) && rarely(zero_odd) {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fake "Big5" for tests: maps 0xA4 0xA4 to a single CJK char.
    fn fake_big5(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).replace('\u{FFFD}', "中")
    }

    fn le(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn names_the_route_to_the_encoding() {
        let mut bom = vec![0xFF, 0xFE];
        bom.extend(le("hi"));
        assert_eq!(decode_route(&bom, TextEncoding::Utf16Le), "byte order mark");
        assert_eq!(
            decode_route(&le("plain ascii text"), TextEncoding::Utf16Le),
            "UTF-16 guessed from its zero bytes"
        );
        assert_eq!(
            decode_route(&[b'a', 0xA4, 0xA4], TextEncoding::Legacy),
            "fallback: system code page decoder"
        );
        assert_eq!(decode_route(b"abc", TextEncoding::Utf8), "valid UTF-8");
    }

    /// A head that ends inside an emoji drops it, as UTF-8 drops a cut character (#1573).
    #[test]
    fn a_utf16_head_cut_inside_a_pair_drops_the_half() {
        let mut head = vec![0xFF, 0xFE];
        head.extend(le("a\u{1F600}"));
        head.truncate(6);
        assert_eq!(
            decode_text(&head, &fake_big5),
            Some(("a".to_owned(), TextEncoding::Utf16Le))
        );
        let mut head = vec![0xFE, 0xFF];
        head.extend("a\u{1F600}".encode_utf16().flat_map(u16::to_be_bytes));
        head.truncate(6);
        assert_eq!(
            decode_text(&head, &fake_big5),
            Some(("a".to_owned(), TextEncoding::Utf16Be))
        );
    }

    #[test]
    fn detects_encodings() {
        assert_eq!(
            decode_text("hello 世界".as_bytes(), &fake_big5),
            Some(("hello 世界".to_owned(), TextEncoding::Utf8))
        );
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice(b"hi");
        assert_eq!(
            decode_text(&bom, &fake_big5),
            Some(("hi".to_owned(), TextEncoding::Utf8))
        );
        let mut utf16 = vec![0xFF, 0xFE];
        utf16.extend(le("中文 text"));
        assert_eq!(
            decode_text(&utf16, &fake_big5),
            Some(("中文 text".to_owned(), TextEncoding::Utf16Le))
        );
        assert_eq!(
            decode_text(&le("plain ascii text"), &fake_big5),
            Some(("plain ascii text".to_owned(), TextEncoding::Utf16Le))
        );
        let big5 = [b'a', 0xA4, 0xA4, b'b'];
        assert_eq!(
            decode_text(&big5, &fake_big5).map(|(_, e)| e),
            Some(TextEncoding::Legacy)
        );
        // Binary.
        assert_eq!(decode_text(&[0, 1, 2, 3, 0, 9, 7], &fake_big5), None);
    }

    #[test]
    fn bom_lengths() {
        assert_eq!(bom_len(&[0xEF, 0xBB, 0xBF, b'a']), 3);
        assert_eq!(bom_len(&[0xFF, 0xFE, b'a', 0]), 2);
        assert_eq!(bom_len(&[0xFE, 0xFF, 0, b'a']), 2);
        assert_eq!(bom_len(b"plain"), 0);
    }

    /// The text a Chinese Markdown file holds, repeated to a few kilobytes.
    fn chinese() -> String {
        "# 项目说明\n\n这是一份用 UTF-8 保存的中文文档，没有字节顺序标记。\n".repeat(80)
    }

    #[test]
    fn chinese_utf8_without_bom_is_utf8() {
        let text = chinese();
        assert_eq!(
            decode_text(text.as_bytes(), &fake_big5),
            Some((text, TextEncoding::Utf8))
        );
    }

    #[test]
    fn utf8_cut_anywhere_in_its_last_character_is_still_utf8() {
        let text = chinese();
        // Every way the sample can end inside the last (3-byte) character.
        for cut in 1..3 {
            let bytes = &text.as_bytes()[..text.len() - cut];
            let (decoded, encoding) = decode_text(bytes, &fake_big5).expect("text");
            assert_eq!(encoding, TextEncoding::Utf8, "cut {cut}");
            assert!(!decoded.contains('\u{FFFD}'), "cut {cut}");
            assert!(decoded.starts_with("# 项目说明"), "cut {cut}");
        }
        // The sample ends in the middle of the character after a long text with no ASCII tail.
        let cjk = "中文".repeat(500);
        let bytes = &cjk.as_bytes()[..cjk.len() - 2];
        assert_eq!(
            decode_text(bytes, &fake_big5).map(|(_, e)| e),
            Some(TextEncoding::Utf8)
        );
    }

    #[test]
    fn a_stray_byte_in_utf8_text_does_not_make_it_legacy() {
        let mut bytes = chinese().into_bytes();
        bytes.insert(100, 0xFF);
        let (text, encoding) = decode_text(&bytes, &fake_big5).expect("text");
        assert_eq!(encoding, TextEncoding::Utf8);
        assert!(text.contains("项目说明"));
        // With a stray byte and a cut character at the end.
        bytes.truncate(bytes.len() - 2);
        assert_eq!(
            decode_text(&bytes, &fake_big5).map(|(_, e)| e),
            Some(TextEncoding::Utf8)
        );
    }

    #[test]
    fn gbk_text_is_still_legacy() {
        // "中文测试，这是一份文档。" in GBK, repeated.
        let gbk: &[u8] = &[
            0xD6, 0xD0, 0xCE, 0xC4, 0xB2, 0xE2, 0xCA, 0xD4, 0xA3, 0xAC, 0xD5, 0xE2, 0xCA, 0xC7,
            0xD2, 0xBB, 0xB7, 0xDD, 0xCE, 0xC4, 0xB5, 0xB5, 0xA1, 0xA3,
        ];
        let bytes = gbk.repeat(50);
        assert_eq!(
            decode_text(&bytes, &fake_big5).map(|(_, e)| e),
            Some(TextEncoding::Legacy)
        );
        // Mixed with ASCII, as a Markdown file in GBK is.
        let mut mixed = b"# title\n\n".to_vec();
        mixed.extend_from_slice(&bytes);
        assert_eq!(
            decode_text(&mixed, &fake_big5).map(|(_, e)| e),
            Some(TextEncoding::Legacy)
        );
    }

    #[test]
    fn cut_utf8_tail_is_dropped() {
        let text = "abc世";
        let bytes = &text.as_bytes()[..text.len() - 1];
        assert_eq!(
            decode_text(bytes, &fake_big5),
            Some(("abc".to_owned(), TextEncoding::Utf8))
        );
    }
}
