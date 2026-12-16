//! Metadata text search inside `.png` and `.mp4` files (`content:` in the search box, see
//! [`crate::content`]).
//!
//! Only metadata containers are read (`tEXt` / `zTXt` / `iTXt` / `eXIf` chunks for PNG; `moov`
//! metadata atoms for MP4); pixel and media payloads (`IDAT` / `mdat`) are skipped via `Seek`.
//! JSON payloads (such as ComfyUI `prompt` / `workflow` graphs, which may contain non-standard
//! `NaN` tokens and nested JSON strings) are scanned at the string-literal level with `\uXXXX`
//! and surrogate-pair unescaping so prompts match cleanly without JSON syntax noise.

use std::borrow::Cow;
use std::io::{Read, Seek, SeekFrom};

use flate2::read::ZlibDecoder;
use memchr::{memchr, memchr2};

use crate::fs::ReadSeek;

/// Media container whose embedded metadata text can be searched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaMetaKind {
    /// PNG image (`tEXt`, `zTXt`, `iTXt`, `eXIf`).
    Png,
    /// ISO Base Media / MP4 video (`moov` metadata atoms).
    Mp4,
}

/// Returns the metadata container kind for a file name, if supported (`.png` or `.mp4`).
pub fn media_meta_kind(name: &str) -> Option<MediaMetaKind> {
    let (_, ext) = name.rsplit_once('.')?;
    if ext.eq_ignore_ascii_case("png") {
        Some(MediaMetaKind::Png)
    } else if ext.eq_ignore_ascii_case("mp4") {
        Some(MediaMetaKind::Mp4)
    } else {
        None
    }
}

/// Largest individual metadata chunk/atom read into memory.
const MAX_RAW_CHUNK: u64 = 16 * 1024 * 1024;
/// Maximum decompressed bytes read from a compressed PNG text chunk (`zTXt` / `iTXt`).
const MAX_DECOMPRESSED: u64 = 16 * 1024 * 1024;
/// Total metadata bytes read per file.
const MAX_META_BUDGET: u64 = 32 * 1024 * 1024;
/// Maximum deduplicated extracted text cached per file (2 MiB).
pub const MAX_EXTRACTED_TEXT: usize = 2 * 1024 * 1024;
/// Guard against malformed loops in PNG chunk headers.
const MAX_PNG_CHUNKS: usize = 4096;
/// Guard against malformed loops in MP4 box trees.
const MAX_MP4_BOXES: usize = 4096;

/// Searches embedded metadata text in `reader` for a matching line.
///
/// `found` is invoked with each candidate line until it returns `Some`; `stop` is polled
/// periodically to honour cancellation and per-file deadlines.
pub fn search_text<T>(
    mut reader: Box<dyn ReadSeek>,
    kind: MediaMetaKind,
    stop: &mut dyn FnMut() -> bool,
    found: &mut dyn FnMut(&str) -> Option<T>,
) -> Option<T> {
    match kind {
        MediaMetaKind::Png => {
            let mut buffered = std::io::BufReader::with_capacity(16 * 1024, reader);
            search_png(&mut buffered, stop, found)
        }
        MediaMetaKind::Mp4 => search_mp4(&mut *reader, stop, found),
    }
}

/// Extracts all unique metadata lines from `reader` joined by `\n`, capped at
/// [`MAX_EXTRACTED_TEXT`]. Returns `None` if `stop` requested early termination so partial
/// results are never cached; returns `Some("")` for valid containers with no text metadata.
pub fn extract_text(
    reader: Box<dyn ReadSeek>,
    kind: MediaMetaKind,
    stop: &mut dyn FnMut() -> bool,
) -> Option<String> {
    let mut stopped = false;
    let mut check_stop = || {
        if stop() {
            stopped = true;
            true
        } else {
            false
        }
    };
    let mut seen: std::collections::HashSet<(usize, u64)> = std::collections::HashSet::new();
    let mut out = String::new();
    let _ = search_text::<()>(reader, kind, &mut check_stop, &mut |line| {
        let key = (line.len(), crate::hash::fnv1a(line.as_bytes()));
        if !seen.insert(key) {
            return None;
        }
        let sep = usize::from(!out.is_empty());
        if out.len() + sep + line.len() > MAX_EXTRACTED_TEXT {
            return Some(());
        }
        if sep > 0 {
            out.push('\n');
        }
        out.push_str(line);
        None
    });
    if stopped { None } else { Some(out) }
}

fn search_png<R: Read + Seek + ?Sized, T>(
    reader: &mut R,
    stop: &mut dyn FnMut() -> bool,
    found: &mut dyn FnMut(&str) -> Option<T>,
) -> Option<T> {
    let mut sig = [0u8; 8];
    if reader.read_exact(&mut sig).is_err() || &sig != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut budget = MAX_META_BUDGET;
    let mut header = [0u8; 8];
    for _ in 0..MAX_PNG_CHUNKS {
        if stop() {
            return None;
        }
        if reader.read_exact(&mut header).is_err() {
            break;
        }
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let chunk_type = [header[4], header[5], header[6], header[7]];
        if &chunk_type == b"IEND" {
            break;
        }
        let len_u64 = u64::from(len);
        if matches!(&chunk_type, b"tEXt" | b"zTXt" | b"iTXt" | b"eXIf")
            && len_u64 <= MAX_RAW_CHUNK
            && len_u64 <= budget
        {
            budget = budget.saturating_sub(len_u64);
            let len_usize = usize::try_from(len).ok()?;
            let mut data = vec![0u8; len_usize];
            if reader.read_exact(&mut data).is_err() {
                return None;
            }
            let hit = match &chunk_type {
                b"tEXt" => {
                    let text_bytes = data
                        .iter()
                        .position(|&b| b == 0)
                        .map_or(data.as_slice(), |sep| &data[sep + 1..]);
                    let text = decode_text_bytes(text_bytes);
                    inspect_text(&text, 0, stop, found)
                }
                b"zTXt" => search_png_ztxt(&data, stop, found),
                b"iTXt" => search_png_itxt(&data, stop, found),
                b"eXIf" => scan_exif_bytes(&data, stop, found),
                _ => None,
            };
            if hit.is_some() {
                return hit;
            }
            if reader.seek(SeekFrom::Current(4)).is_err() {
                break;
            }
        } else {
            let skip = i64::try_from(len_u64.checked_add(4)?).ok()?;
            if reader.seek(SeekFrom::Current(skip)).is_err() {
                break;
            }
        }
    }
    None
}

fn search_png_ztxt<T>(
    data: &[u8],
    stop: &mut dyn FnMut() -> bool,
    found: &mut dyn FnMut(&str) -> Option<T>,
) -> Option<T> {
    let sep = data.iter().position(|&b| b == 0)?;
    if sep + 2 > data.len() || data[sep + 1] != 0 {
        return None;
    }
    let mut out = Vec::new();
    if ZlibDecoder::new(&data[sep + 2..])
        .take(MAX_DECOMPRESSED)
        .read_to_end(&mut out)
        .is_err()
    {
        return None;
    }
    let text = decode_text_bytes(&out);
    inspect_text(&text, 0, stop, found)
}

fn search_png_itxt<T>(
    data: &[u8],
    stop: &mut dyn FnMut() -> bool,
    found: &mut dyn FnMut(&str) -> Option<T>,
) -> Option<T> {
    let sep = data.iter().position(|&b| b == 0)?;
    let &comp_flag = data.get(sep + 1)?;
    let &comp_method = data.get(sep + 2)?;
    let rest = &data[sep + 3..];
    let s1 = rest.iter().position(|&b| b == 0)?;
    let after_lang = rest.get(s1 + 1..)?;
    let s2 = after_lang.iter().position(|&b| b == 0)?;
    let text_bytes = after_lang.get(s2 + 1..)?;
    if comp_flag == 1 && comp_method == 0 {
        let mut out = Vec::new();
        if ZlibDecoder::new(text_bytes)
            .take(MAX_DECOMPRESSED)
            .read_to_end(&mut out)
            .is_err()
        {
            return None;
        }
        let text = String::from_utf8_lossy(&out);
        inspect_text(&text, 0, stop, found)
    } else if comp_flag == 0 {
        let text = String::from_utf8_lossy(text_bytes);
        inspect_text(&text, 0, stop, found)
    } else {
        None
    }
}

fn decode_text_bytes(bytes: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Cow::Borrowed(s),
        Err(_) => Cow::Owned(bytes.iter().map(|&b| char::from(b)).collect()),
    }
}

fn scan_exif_bytes<T>(
    data: &[u8],
    stop: &mut dyn FnMut() -> bool,
    found: &mut dyn FnMut(&str) -> Option<T>,
) -> Option<T> {
    let big_endian_tiff = data.starts_with(b"MM") || data.starts_with(b"Exif\0\0MM");
    let marker = b"UNICODE\0";
    let mut search_from = 0;
    while let Some(rel) = find_subslice(&data[search_from..], marker) {
        if stop() {
            return None;
        }
        let start = search_from + rel + marker.len();
        let text = decode_utf16_until_nul(&data[start..], big_endian_tiff);
        if text.chars().count() >= 4
            && let Some(hit) = inspect_text(&text, 0, stop, found)
        {
            return Some(hit);
        }
        search_from = start;
    }

    // Printable UTF-8/ASCII runs of at least 4 characters.
    let mut i = 0;
    while i < data.len() {
        if stop() {
            return None;
        }
        if is_exif_text_byte(data[i]) {
            let start = i;
            while i < data.len() && is_exif_text_byte(data[i]) {
                i += 1;
            }
            if i - start >= 4
                && let Ok(run) = std::str::from_utf8(&data[start..i])
                && run.chars().count() >= 4
                && let Some(hit) = inspect_text(run, 0, stop, found)
            {
                return Some(hit);
            }
        } else {
            i += 1;
        }
    }
    None
}

const fn is_exif_text_byte(b: u8) -> bool {
    (b >= 0x20 && b != 0x7F) || matches!(b, b'\n' | b'\r' | b'\t')
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn decode_utf16_until_nul(bytes: &[u8], big_endian: bool) -> String {
    let mut units = Vec::new();
    for pair in bytes.chunks_exact(2) {
        let u = if big_endian {
            u16::from_be_bytes([pair[0], pair[1]])
        } else {
            u16::from_le_bytes([pair[0], pair[1]])
        };
        if u == 0 {
            break;
        }
        units.push(u);
    }
    char::decode_utf16(units)
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

fn search_mp4<R: Read + Seek + ?Sized, T>(
    reader: &mut R,
    stop: &mut dyn FnMut() -> bool,
    found: &mut dyn FnMut(&str) -> Option<T>,
) -> Option<T> {
    let file_len = reader.seek(SeekFrom::End(0)).ok()?;
    let mut budget = MAX_META_BUDGET;
    let mut pos = 0u64;
    for _ in 0..MAX_MP4_BOXES {
        if pos >= file_len || stop() {
            break;
        }
        let Some((fourcc, payload_start, box_end)) = read_box_header(reader, pos, file_len) else {
            break;
        };
        if pos == 0
            && !matches!(
                &fourcc,
                b"ftyp" | b"styp" | b"moov" | b"mdat" | b"free" | b"skip" | b"wide" | b"pnot" | b"uuid"
            )
        {
            return None;
        }
        if &fourcc == b"moov"
            && let Some(hit) = search_mp4_moov(
                reader,
                payload_start,
                box_end,
                &mut budget,
                stop,
                found,
            )
        {
            return Some(hit);
        }
        pos = box_end;
    }
    None
}

fn read_box_header<R: Read + Seek + ?Sized>(
    reader: &mut R,
    pos: u64,
    limit: u64,
) -> Option<([u8; 4], u64, u64)> {
    if pos.checked_add(8)? > limit {
        return None;
    }
    reader.seek(SeekFrom::Start(pos)).ok()?;
    let mut buf = [0u8; 8];
    reader.read_exact(&mut buf).ok()?;
    let size32 = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let fourcc = [buf[4], buf[5], buf[6], buf[7]];
    match size32 {
        1 => {
            let payload_start = pos.checked_add(16)?;
            if payload_start > limit {
                return None;
            }
            let mut ext = [0u8; 8];
            reader.read_exact(&mut ext).ok()?;
            let size64 = u64::from_be_bytes(ext);
            let box_end = pos.checked_add(size64)?;
            (box_end >= payload_start && box_end <= limit).then_some((fourcc, payload_start, box_end))
        }
        0 => {
            let payload_start = pos.checked_add(8)?;
            Some((fourcc, payload_start, limit))
        }
        s => {
            let size = u64::from(s);
            if size < 8 {
                return None;
            }
            let payload_start = pos.checked_add(8)?;
            let box_end = pos.checked_add(size)?;
            (box_end <= limit).then_some((fourcc, payload_start, box_end))
        }
    }
}

fn read_box_payload<R: Read + Seek + ?Sized>(
    reader: &mut R,
    payload_start: u64,
    box_end: u64,
    budget: &mut u64,
) -> Option<Vec<u8>> {
    let size = box_end.checked_sub(payload_start)?;
    if size > MAX_RAW_CHUNK || size > *budget {
        return None;
    }
    let len = usize::try_from(size).ok()?;
    *budget = budget.saturating_sub(size);
    reader.seek(SeekFrom::Start(payload_start)).ok()?;
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn search_mp4_moov<R: Read + Seek + ?Sized, T>(
    reader: &mut R,
    start: u64,
    end: u64,
    budget: &mut u64,
    stop: &mut dyn FnMut() -> bool,
    found: &mut dyn FnMut(&str) -> Option<T>,
) -> Option<T> {
    let mut pos = start;
    for _ in 0..MAX_MP4_BOXES {
        if pos >= end || stop() {
            break;
        }
        let Some((fourcc, payload_start, box_end)) = read_box_header(reader, pos, end) else {
            break;
        };
        if &fourcc == b"udta" {
            if let Some(hit) =
                search_mp4_udta(reader, payload_start, box_end, budget, stop, found)
            {
                return Some(hit);
            }
        } else if &fourcc == b"meta"
            && let Some(buf) = read_box_payload(reader, payload_start, box_end, budget)
            && let Some(hit) = scan_mp4_meta_slice(&buf, stop, found)
        {
            return Some(hit);
        }
        pos = box_end;
    }
    None
}

fn search_mp4_udta<R: Read + Seek + ?Sized, T>(
    reader: &mut R,
    start: u64,
    end: u64,
    budget: &mut u64,
    stop: &mut dyn FnMut() -> bool,
    found: &mut dyn FnMut(&str) -> Option<T>,
) -> Option<T> {
    let mut pos = start;
    for _ in 0..MAX_MP4_BOXES {
        if pos >= end || stop() {
            break;
        }
        let Some((fourcc, payload_start, box_end)) = read_box_header(reader, pos, end) else {
            break;
        };
        if &fourcc == b"meta" {
            if let Some(buf) = read_box_payload(reader, payload_start, box_end, budget)
                && let Some(hit) = scan_mp4_meta_slice(&buf, stop, found)
            {
                return Some(hit);
            }
        } else if (fourcc[0] == 0xA9
            || matches!(&fourcc, b"desc" | b"ldes" | b"cprt" | b"keyw"))
            && let Some(buf) = read_box_payload(reader, payload_start, box_end, budget)
        {
            let slice = if buf.len() >= 4
                && usize::from(u16::from_be_bytes([buf[0], buf[1]])) + 4 == buf.len()
            {
                &buf[4..]
            } else {
                buf.as_slice()
            };
            let text = String::from_utf8_lossy(slice);
            if let Some(hit) = inspect_text(&text, 0, stop, found) {
                return Some(hit);
            }
        }
        pos = box_end;
    }
    None
}

fn slice_box(data: &[u8], pos: usize) -> Option<([u8; 4], &[u8], usize)> {
    let head = data.get(pos..pos.checked_add(8)?)?;
    let size32 = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
    let fourcc = [head[4], head[5], head[6], head[7]];
    let (payload_start, end) = match size32 {
        1 => {
            let ext = data.get(pos.checked_add(8)?..pos.checked_add(16)?)?;
            let size64 = usize::try_from(u64::from_be_bytes(ext.try_into().ok()?)).ok()?;
            let payload_start = pos.checked_add(16)?;
            let end = pos.checked_add(size64)?;
            (payload_start, end)
        }
        0 => (pos.checked_add(8)?, data.len()),
        s => {
            let size = usize::try_from(s).ok()?;
            if size < 8 {
                return None;
            }
            (pos.checked_add(8)?, pos.checked_add(size)?)
        }
    };
    if end > data.len() || payload_start > end || end <= pos {
        return None;
    }
    Some((fourcc, &data[payload_start..end], end))
}

fn scan_mp4_meta_slice<T>(
    meta_payload: &[u8],
    stop: &mut dyn FnMut() -> bool,
    found: &mut dyn FnMut(&str) -> Option<T>,
) -> Option<T> {
    let start = if meta_payload.len() >= 12 && meta_payload[..4] == [0, 0, 0, 0] {
        4
    } else {
        0
    };
    let mut pos = start;
    for _ in 0..MAX_MP4_BOXES {
        if pos >= meta_payload.len() || stop() {
            break;
        }
        let Some((fourcc, ilst_payload, next)) = slice_box(meta_payload, pos) else {
            break;
        };
        if &fourcc == b"ilst"
            && let Some(hit) = scan_mp4_ilst(ilst_payload, stop, found)
        {
            return Some(hit);
        }
        pos = next;
    }
    None
}

fn scan_mp4_ilst<T>(
    ilst_payload: &[u8],
    stop: &mut dyn FnMut() -> bool,
    found: &mut dyn FnMut(&str) -> Option<T>,
) -> Option<T> {
    let mut pos = 0;
    for _ in 0..MAX_MP4_BOXES {
        if pos >= ilst_payload.len() || stop() {
            break;
        }
        let Some((_, item_payload, next_item)) = slice_box(ilst_payload, pos) else {
            break;
        };
        let mut sub = 0;
        for _ in 0..MAX_MP4_BOXES {
            if sub >= item_payload.len() || stop() {
                break;
            }
            let Some((sub_fourcc, data_payload, next_sub)) = slice_box(item_payload, sub) else {
                break;
            };
            if &sub_fourcc == b"data" && data_payload.len() >= 8 {
                let data_type = u32::from_be_bytes([
                    data_payload[0],
                    data_payload[1],
                    data_payload[2],
                    data_payload[3],
                ]);
                let value = &data_payload[8..];
                if data_type == 1 || (data_type == 0 && std::str::from_utf8(value).is_ok()) {
                    let text = String::from_utf8_lossy(value);
                    if let Some(hit) = inspect_text(&text, 0, stop, found) {
                        return Some(hit);
                    }
                } else if data_type == 2 {
                    let text = decode_utf16_slice(value, true);
                    if let Some(hit) = inspect_text(&text, 0, stop, found) {
                        return Some(hit);
                    }
                } else if data_type == 3 {
                    let text = decode_utf16_slice(value, false);
                    if let Some(hit) = inspect_text(&text, 0, stop, found) {
                        return Some(hit);
                    }
                }
            }
            sub = next_sub;
        }
        pos = next_item;
    }
    None
}

fn decode_utf16_slice(bytes: &[u8], big_endian: bool) -> String {
    let units = bytes.chunks_exact(2).map(|pair| {
        if big_endian {
            u16::from_be_bytes([pair[0], pair[1]])
        } else {
            u16::from_le_bytes([pair[0], pair[1]])
        }
    });
    char::decode_utf16(units)
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

fn inspect_text<T>(
    raw: &str,
    depth: usize,
    stop: &mut dyn FnMut() -> bool,
    found: &mut dyn FnMut(&str) -> Option<T>,
) -> Option<T> {
    let trimmed = raw.trim_start();
    if depth < 3 && (trimmed.starts_with('{') || trimmed.starts_with('[')) {
        let bytes = trimmed.as_bytes();
        let mut i = 0usize;
        let mut count = 0usize;
        let mut scratch = String::new();
        while let Some(rel_q) = memchr(b'"', &bytes[i..]) {
            let start = i + rel_q + 1;
            let val: &str = match memchr2(b'"', b'\\', &bytes[start..]) {
                Some(rel_end) if bytes[start + rel_end] == b'"' => {
                    let end = start + rel_end;
                    i = end + 1;
                    &trimmed[start..end]
                }
                Some(rel_esc) => {
                    scratch.clear();
                    scratch.push_str(&trimmed[start..start + rel_esc]);
                    i = unescape_json_rest(trimmed, start + rel_esc, &mut scratch);
                    scratch.as_str()
                }
                None => break,
            };
            count += 1;
            if (count & 255) == 0 && stop() {
                return None;
            }
            let st = val.trim_start();
            if depth + 1 < 3 && (st.starts_with('{') || st.starts_with('[')) && st.contains('"') {
                let nested = val.to_owned();
                if let Some(hit) = inspect_text(&nested, depth + 1, stop, found) {
                    return Some(hit);
                }
            } else if let Some(hit) = match_lines(val, found) {
                return Some(hit);
            }
        }
        None
    } else {
        match_lines(raw, found)
    }
}

fn match_lines<T>(text: &str, found: &mut dyn FnMut(&str) -> Option<T>) -> Option<T> {
    for line in text.lines() {
        let line = line.trim();
        if !line.is_empty()
            && let Some(hit) = found(line)
        {
            return Some(hit);
        }
    }
    None
}

/// Unescapes the remainder of a JSON string starting at a `\` byte, returning the index after
/// the closing `"` (or `trimmed.len()` if unterminated).
fn unescape_json_rest(trimmed: &str, mut p: usize, out: &mut String) -> usize {
    let bytes = trimmed.as_bytes();
    while p < bytes.len() {
        match bytes[p] {
            b'"' => return p + 1,
            b'\\' => {
                p += 1;
                let Some(&esc) = bytes.get(p) else {
                    break;
                };
                p += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        if let Some(hi) = bytes.get(p..p + 4).and_then(parse_hex4) {
                            p += 4;
                            if (0xD800..=0xDBFF).contains(&hi)
                                && bytes.get(p..p + 2) == Some(b"\\u")
                                && let Some(lo) = bytes.get(p + 2..p + 6).and_then(parse_hex4)
                                && (0xDC00..=0xDFFF).contains(&lo)
                            {
                                let cp = 0x10000
                                    + ((u32::from(hi - 0xD800) << 10) | u32::from(lo - 0xDC00));
                                out.push(
                                    char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER),
                                );
                                p += 6;
                            } else {
                                out.push(
                                    char::from_u32(u32::from(hi))
                                        .unwrap_or(char::REPLACEMENT_CHARACTER),
                                );
                            }
                        } else {
                            out.push('u');
                        }
                    }
                    other => out.push(char::from(other)),
                }
            }
            _ => match memchr2(b'"', b'\\', &bytes[p..]) {
                Some(rel) => {
                    out.push_str(&trimmed[p..p + rel]);
                    p += rel;
                }
                None => {
                    out.push_str(&trimmed[p..]);
                    return bytes.len();
                }
            },
        }
    }
    bytes.len()
}

fn parse_hex4(bytes: &[u8]) -> Option<u16> {
    let s = std::str::from_utf8(bytes).ok()?;
    u16::from_str_radix(s, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::{Cursor, Write};

    fn png_chunk(chunk_type: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(chunk_type);
        out.extend_from_slice(data);
        out.extend_from_slice(&[0u8; 4]);
        out
    }

    fn zlib_compress(bytes: &[u8]) -> Vec<u8> {
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(bytes).unwrap();
        enc.finish().unwrap()
    }

    fn mp4_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&((payload.len() + 8) as u32).to_be_bytes());
        out.extend_from_slice(fourcc);
        out.extend_from_slice(payload);
        out
    }

    fn run_search(bytes: Vec<u8>, kind: MediaMetaKind, needle: &str) -> Option<String> {
        let needle_lower = needle.to_lowercase();
        search_text(
            Box::new(Cursor::new(bytes)),
            kind,
            &mut || false,
            &mut |line| {
                line.to_lowercase()
                    .contains(&needle_lower)
                    .then(|| line.to_owned())
            },
        )
    }

    #[test]
    fn recognizes_only_png_and_mp4() {
        assert_eq!(media_meta_kind("shot.png"), Some(MediaMetaKind::Png));
        assert_eq!(media_meta_kind("SHOT.PNG"), Some(MediaMetaKind::Png));
        assert_eq!(media_meta_kind("clip.mp4"), Some(MediaMetaKind::Mp4));
        assert_eq!(media_meta_kind("clip.MP4"), Some(MediaMetaKind::Mp4));
        assert_eq!(media_meta_kind("photo.jpg"), None);
        assert_eq!(media_meta_kind("photo.webp"), None);
        assert_eq!(media_meta_kind("notes.txt"), None);
    }

    #[test]
    fn png_scans_text_ztxt_itxt_and_after_idat() {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend(png_chunk(b"IHDR", &[0u8; 13]));

        // tEXt with ComfyUI-style JSON containing NaN and \uXXXX Japanese escapes.
        let comfy = br#"{"8":{"inputs":{"text":"masterpiece, slime girl"},"is_changed":[NaN],"_meta":{"title":"VAE\u30c7\u30b3\u30fc\u30c9"}}}"#;
        let mut text_payload = b"prompt\0".to_vec();
        text_payload.extend_from_slice(comfy);
        png.extend(png_chunk(b"tEXt", &text_payload));

        // zTXt chunk
        let mut ztxt = b"parameters\0\0".to_vec();
        ztxt.extend(zlib_compress(b"ztxt_alpha\nSteps: 20, Sampler: Euler"));
        png.extend(png_chunk(b"zTXt", &ztxt));

        // IDAT payload that must be skipped without blocking trailing iTXt.
        png.extend(png_chunk(b"IDAT", &[0xAA; 128]));

        // Uncompressed iTXt after IDAT
        let mut itxt_plain = b"Comment\0\0\0ja\0\0".to_vec();
        itxt_plain.extend_from_slice("trailing_plain_note".as_bytes());
        png.extend(png_chunk(b"iTXt", &itxt_plain));

        // Compressed iTXt after IDAT with UTF-16 surrogate pair escape
        let mut itxt_comp = b"workflow\0\x01\0\0\0".to_vec();
        itxt_comp.extend(zlib_compress(
            br#"{"nodes":[{"widgets_values":["emoji \uD83D\uDE00 compressed_tag"]}]}"#,
        ));
        png.extend(png_chunk(b"iTXt", &itxt_comp));

        // eXIf chunk with UNICODE\0 UTF-16LE user comment
        let mut exif = b"II*\0\x08\0\0\0UNICODE\0".to_vec();
        for unit in "exif_utf16_prompt".encode_utf16() {
            exif.extend_from_slice(&unit.to_le_bytes());
        }
        exif.extend_from_slice(&[0, 0]);
        png.extend(png_chunk(b"eXIf", &exif));
        png.extend(png_chunk(b"IEND", &[]));

        assert_eq!(
            run_search(png.clone(), MediaMetaKind::Png, "slime girl").as_deref(),
            Some("masterpiece, slime girl")
        );
        assert_eq!(
            run_search(png.clone(), MediaMetaKind::Png, "デコード").as_deref(),
            Some("VAEデコード")
        );
        assert_eq!(
            run_search(png.clone(), MediaMetaKind::Png, "ztxt_alpha").as_deref(),
            Some("ztxt_alpha")
        );
        assert_eq!(
            run_search(png.clone(), MediaMetaKind::Png, "trailing_plain_note").as_deref(),
            Some("trailing_plain_note")
        );
        assert_eq!(
            run_search(png.clone(), MediaMetaKind::Png, "compressed_tag").as_deref(),
            Some("emoji 😀 compressed_tag")
        );
        assert_eq!(
            run_search(png.clone(), MediaMetaKind::Png, "exif_utf16_prompt").as_deref(),
            Some("exif_utf16_prompt")
        );
        // JSON syntax tokens like "inputs" or "is_changed" are keys; still check non-existent value:
        assert_eq!(run_search(png, MediaMetaKind::Png, "not_present"), None);
    }

    #[test]
    fn mp4_scans_trailing_moov_ilst_and_nested_plan_json() {
        let ftyp = mp4_box(b"ftyp", b"isom\0\0\x02\0isomiso2");
        let mdat = mp4_box(b"mdat", &[0x55; 256]);

        // Double-escaped plan_json with NaN sibling inside ComfyUI prompt JSON.
        let inner_plan =
            r#"{"shots":[{"id":"scene_03","prompt":"slime girl in gothic bar\nsecond line"}]}"#;
        let outer_json = serde_json::json!({
            "1700": {
                "inputs": {
                    "plan_json": inner_plan
                }
            }
        })
        .to_string()
        .replace("}}", r#"},"is_changed":[NaN]}"#);

        let mut data_payload = vec![0, 0, 0, 1, 0, 0, 0, 0];
        data_payload.extend_from_slice(outer_json.as_bytes());
        let data_box = mp4_box(b"data", &data_payload);
        let item1 = mp4_box(&[0, 0, 0, 1], &data_box);

        let mut cmt_data = vec![0, 0, 0, 1, 0, 0, 0, 0];
        cmt_data.extend_from_slice(b"legacy comment line");
        let item_cmt = mp4_box(b"\xa9cmt", &mp4_box(b"data", &cmt_data));

        let mut ilst_body = Vec::new();
        ilst_body.extend(item1);
        ilst_body.extend(item_cmt);
        let ilst = mp4_box(b"ilst", &ilst_body);
        let hdlr = mp4_box(b"hdlr", b"\0\0\0\0\0\0\0\0mdta\0\0\0\0");

        let mut meta_body = vec![0, 0, 0, 0]; // FullBox header
        meta_body.extend(hdlr);
        meta_body.extend(ilst);
        let meta = mp4_box(b"meta", &meta_body);
        let udta = mp4_box(b"udta", &meta);
        let moov = mp4_box(b"moov", &udta);

        let mut mp4 = Vec::new();
        mp4.extend(ftyp);
        mp4.extend(mdat);
        mp4.extend(moov);

        assert_eq!(
            run_search(mp4.clone(), MediaMetaKind::Mp4, "slime girl").as_deref(),
            Some("slime girl in gothic bar")
        );
        assert_eq!(
            run_search(mp4.clone(), MediaMetaKind::Mp4, "second line").as_deref(),
            Some("second line")
        );
        assert_eq!(
            run_search(mp4.clone(), MediaMetaKind::Mp4, "legacy comment").as_deref(),
            Some("legacy comment line")
        );
        assert_eq!(run_search(mp4, MediaMetaKind::Mp4, "missing_term"), None);
    }

    #[test]
    fn extract_text_deduplicates_handles_empty_and_honors_stop() {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend(png_chunk(b"IHDR", &[0u8; 13]));
        let mut t1 = b"prompt\0".to_vec();
        t1.extend_from_slice(br#"{"1":{"inputs":{"text":"shared prompt\nunique one"}}}"#);
        png.extend(png_chunk(b"tEXt", &t1));
        let mut t2 = b"workflow\0".to_vec();
        t2.extend_from_slice(br#"{"nodes":[{"widgets_values":["shared prompt\nunique two"]}]}"#);
        png.extend(png_chunk(b"tEXt", &t2));
        png.extend(png_chunk(b"IDAT", &[0xAA; 32]));
        png.extend(png_chunk(b"IEND", &[]));

        let extracted = extract_text(
            Box::new(Cursor::new(png.clone())),
            MediaMetaKind::Png,
            &mut || false,
        )
        .unwrap();
        assert_eq!(extracted.matches("shared prompt").count(), 1);
        assert!(extracted.contains("unique one"));
        assert!(extracted.contains("unique two"));

        let mut empty_png = b"\x89PNG\r\n\x1a\n".to_vec();
        empty_png.extend(png_chunk(b"IHDR", &[0u8; 13]));
        empty_png.extend(png_chunk(b"IDAT", &[0x55; 16]));
        empty_png.extend(png_chunk(b"IEND", &[]));
        assert_eq!(
            extract_text(
                Box::new(Cursor::new(empty_png)),
                MediaMetaKind::Png,
                &mut || false
            )
            .as_deref(),
            Some("")
        );

        assert_eq!(
            extract_text(Box::new(Cursor::new(png)), MediaMetaKind::Png, &mut || true),
            None
        );
    }
}
