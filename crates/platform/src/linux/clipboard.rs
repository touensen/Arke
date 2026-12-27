// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The file clipboard in the formats Linux file managers read and write, as bytes under MIME
//! types: `x-special/gnome-copied-files` (GNOME Files, Nemo, Caja, Thunar), `text/uri-list` with
//! `application/x-kde-cutselection` (Dolphin), and the paths as plain text. Only the encoding is
//! here; putting the bytes on the system clipboard is the app's (through GPUI).

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::PathBuf;

use super::file_manager::file_uri;
use crate::types::{ClipboardData, ClipboardFiles};

/// `copy` or `cut`, then one file URI per line: what GNOME Files and the file managers made
/// after it (Nemo, Caja, Thunar) write and read.
pub const GNOME_COPIED_FILES: &str = "x-special/gnome-copied-files";
/// URIs, each line ending in CRLF (RFC 2483): what any program dropping or pasting files reads.
pub const URI_LIST: &str = "text/uri-list";
/// `1` when the files of the `text/uri-list` beside it are cut: what Dolphin writes and reads.
pub const KDE_CUT_SELECTION: &str = "application/x-kde-cutselection";
/// UTF-8 text, by its MIME type.
pub const TEXT_UTF8: &str = "text/plain;charset=utf-8";
/// UTF-8 text, by the X11 target name most programs ask for.
pub const UTF8_STRING: &str = "UTF8_STRING";
/// Text in an encoding not stated; programs write UTF-8 under it.
pub const TEXT_PLAIN: &str = "text/plain";
/// A PNG picture.
pub const PNG: &str = "image/png";
/// What a browser offers with a copied link, whose `text/uri-list` holds web addresses, not
/// files.
const MOZ_URL: &str = "text/x-moz-url";

/// The text types read as text, the most specific first.
const TEXT_TYPES: [&str; 3] = [TEXT_UTF8, UTF8_STRING, TEXT_PLAIN];

/// What to offer for `files`, each MIME type with its bytes, in the order a reader should prefer
/// them: GNOME's list with the cut or copy in it, the URI list (and Dolphin's cut marker when
/// cut), and the paths as text, one per line, for pasting into a text field.
pub fn encode_files(files: &ClipboardFiles) -> Vec<(String, Vec<u8>)> {
    let uris: Vec<String> = files.paths.iter().map(|p| file_uri(p)).collect();
    let mut gnome = String::from(if files.cut { "cut" } else { "copy" });
    for uri in &uris {
        gnome.push('\n');
        gnome.push_str(uri);
    }
    let mut uri_list = String::new();
    for uri in &uris {
        uri_list.push_str(uri);
        uri_list.push_str("\r\n");
    }
    let text = files
        .paths
        .iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\n");
    let mut offered = vec![
        (GNOME_COPIED_FILES.to_owned(), gnome.into_bytes()),
        (URI_LIST.to_owned(), uri_list.into_bytes()),
    ];
    if files.cut {
        offered.push((KDE_CUT_SELECTION.to_owned(), b"1".to_vec()));
    }
    offered.extend(encode_text(&text));
    offered
}

/// What to offer for `text`: the same UTF-8 bytes under each text type.
pub fn encode_text(text: &str) -> Vec<(String, Vec<u8>)> {
    TEXT_TYPES
        .iter()
        .map(|t| ((*t).to_owned(), text.as_bytes().to_vec()))
        .collect()
}

/// Whether a clipboard offered in `types` holds files. Looks at the types only.
pub fn offers_files(types: &[String]) -> bool {
    let has = |wanted: &str| types.iter().any(|t| t == wanted);
    has(GNOME_COPIED_FILES) || (has(URI_LIST) && !has(MOZ_URL))
}

/// Whether a clipboard offered in `types` holds a picture or text, which a paste makes a new file
/// of when it holds no files. Looks at the types only.
pub fn offers_data(types: &[String]) -> bool {
    types
        .iter()
        .any(|t| t == PNG || TEXT_TYPES.contains(&t.as_str()))
}

/// Reads the files on a clipboard offered in `types`; `read` gives the bytes of one type (`None`
/// when it can't be read). GNOME's list first, as it says itself whether the files are cut; then
/// the URI list, cut when Dolphin's marker says so. `None` when neither names a local file.
pub fn read_files(
    types: &[String],
    mut read: impl FnMut(&str) -> Option<Vec<u8>>,
) -> Option<ClipboardFiles> {
    let has = |wanted: &str| types.iter().any(|t| t == wanted);
    if has(GNOME_COPIED_FILES)
        && let Some(files) = read(GNOME_COPIED_FILES).and_then(|b| parse_gnome_copied_files(&b))
    {
        return Some(files);
    }
    if !has(URI_LIST) {
        return None;
    }
    let paths = parse_uri_list(&read(URI_LIST)?);
    if paths.is_empty() {
        return None;
    }
    let cut = has(KDE_CUT_SELECTION) && read(KDE_CUT_SELECTION).is_some_and(|b| is_kde_cut(&b));
    Some(ClipboardFiles { paths, cut })
}

/// Reads the picture or text on a clipboard offered in `types` (a picture first, as the more
/// specific); `read` gives the bytes of one type. `None` when it holds neither, or only empty
/// text.
pub fn read_data(
    types: &[String],
    mut read: impl FnMut(&str) -> Option<Vec<u8>>,
) -> Option<ClipboardData> {
    let has = |wanted: &str| types.iter().any(|t| t == wanted);
    if has(PNG)
        && let Some(png) = read(PNG).filter(|b| !b.is_empty())
    {
        return Some(ClipboardData::Png(png));
    }
    let text = TEXT_TYPES
        .into_iter()
        .filter(|t| has(t))
        .find_map(&mut read)?;
    let text = String::from_utf8_lossy(&text).into_owned();
    (!text.is_empty()).then_some(ClipboardData::Text(text))
}

/// The files of `x-special/gnome-copied-files`: `copy` or `cut` on the first line, then a file
/// URI per line. `None` when the first line is neither, or no line is a local file.
pub fn parse_gnome_copied_files(bytes: &[u8]) -> Option<ClipboardFiles> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.lines().map(|l| l.trim_end_matches('\r'));
    let cut = match lines.next()? {
        "cut" => true,
        "copy" => false,
        _ => return None,
    };
    let paths: Vec<PathBuf> = lines.filter_map(path_of_file_uri).collect();
    (!paths.is_empty()).then_some(ClipboardFiles { paths, cut })
}

/// The local files of a `text/uri-list`. Lines may end in CRLF or LF; comments (`#`), empty lines
/// and URIs that aren't local files are skipped.
pub fn parse_uri_list(bytes: &[u8]) -> Vec<PathBuf> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Vec::new();
    };
    text.lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(path_of_file_uri)
        .collect()
}

/// Whether `application/x-kde-cutselection` says the files are cut: `1`, maybe with a line end
/// or a NUL after it.
pub fn is_kde_cut(bytes: &[u8]) -> bool {
    bytes.first() == Some(&b'1')
}

/// The local path of a `file://` URI, its percent escapes decoded to bytes (so a name that isn't
/// UTF-8 comes back as it is on disk). Only URIs with an empty host or `localhost`: another
/// host's file isn't here. `None` for anything else, a broken escape or an escaped NUL.
pub fn path_of_file_uri(uri: &str) -> Option<PathBuf> {
    let scheme = uri.get(..7)?;
    if !scheme.eq_ignore_ascii_case("file://") {
        return None;
    }
    let rest = &uri[7..];
    let slash = rest.find('/')?;
    let host = &rest[..slash];
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    let bytes = percent_decode(&rest[slash..])?;
    if bytes.contains(&0) {
        return None;
    }
    Some(PathBuf::from(OsStr::from_bytes(&bytes)))
}

/// `text` with its `%XX` escapes decoded; `None` when a `%` isn't followed by two hex digits.
fn percent_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            let hex = std::str::from_utf8(hex).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn types(list: &[&str]) -> Vec<String> {
        list.iter().map(|t| (*t).to_owned()).collect()
    }

    fn offered<'a>(data: &'a [(String, Vec<u8>)], mime_type: &str) -> Option<&'a [u8]> {
        data.iter()
            .find(|(t, _)| t == mime_type)
            .map(|(_, b)| b.as_slice())
    }

    #[test]
    fn copied_files_are_offered_in_each_file_managers_format() {
        let files = ClipboardFiles {
            paths: vec![PathBuf::from("/home/a/b c.txt"), PathBuf::from("/tmp/報告")],
            cut: false,
        };
        let data = encode_files(&files);
        assert_eq!(
            offered(&data, GNOME_COPIED_FILES),
            Some(&b"copy\nfile:///home/a/b%20c.txt\nfile:///tmp/%E5%A0%B1%E5%91%8A"[..])
        );
        assert_eq!(
            offered(&data, URI_LIST),
            Some(&b"file:///home/a/b%20c.txt\r\nfile:///tmp/%E5%A0%B1%E5%91%8A\r\n"[..])
        );
        // Dolphin's marker only goes with a cut.
        assert_eq!(offered(&data, KDE_CUT_SELECTION), None);
        let text = "/home/a/b c.txt\n/tmp/報告".as_bytes();
        assert_eq!(offered(&data, TEXT_UTF8), Some(text));
        assert_eq!(offered(&data, UTF8_STRING), Some(text));
        // GNOME's list comes first: readers take the first type they know.
        assert_eq!(data[0].0, GNOME_COPIED_FILES);
    }

    #[test]
    fn cut_files_say_so_to_gnome_and_dolphin() {
        let files = ClipboardFiles {
            paths: vec![PathBuf::from("/a")],
            cut: true,
        };
        let data = encode_files(&files);
        assert_eq!(
            offered(&data, GNOME_COPIED_FILES),
            Some(&b"cut\nfile:///a"[..])
        );
        assert_eq!(offered(&data, KDE_CUT_SELECTION), Some(&b"1"[..]));
    }

    #[test]
    fn what_is_offered_reads_back_the_same() {
        for cut in [false, true] {
            let files = ClipboardFiles {
                paths: vec![
                    PathBuf::from("/x/#1%/a b"),
                    PathBuf::from(OsStr::from_bytes(b"/p/\xff")),
                ],
                cut,
            };
            let data = encode_files(&files);
            let names: Vec<String> = data.iter().map(|(t, _)| t.clone()).collect();
            let read = |t: &str| offered(&data, t).map(<[u8]>::to_vec);
            assert_eq!(read_files(&names, read), Some(files.clone()));
            // Dolphin's way alone: the URI list and the cut marker.
            let kde: Vec<String> = names
                .iter()
                .filter(|t| *t != GNOME_COPIED_FILES)
                .cloned()
                .collect();
            assert_eq!(read_files(&kde, read), Some(files));
        }
    }

    #[test]
    fn gnome_lists_are_read_with_or_without_a_line_end() {
        let files = parse_gnome_copied_files(b"cut\r\nfile:///a/b\r\nfile:///c\n").unwrap();
        assert!(files.cut);
        assert_eq!(files.paths, [PathBuf::from("/a/b"), PathBuf::from("/c")]);
        assert_eq!(parse_gnome_copied_files(b"move\nfile:///a"), None);
        assert_eq!(
            parse_gnome_copied_files(b"copy\nhttps://example.com/a"),
            None
        );
        assert_eq!(parse_gnome_copied_files(b"copy"), None);
    }

    #[test]
    fn uri_lists_keep_only_local_files() {
        let list = b"# a comment\r\nfile:///a\r\n\r\nhttps://example.com/x\r\nfile://localhost/b\nfile://server/c\r\n";
        assert_eq!(
            parse_uri_list(list),
            [PathBuf::from("/a"), PathBuf::from("/b")]
        );
    }

    #[test]
    fn file_uris_decode_to_the_bytes_on_disk() {
        assert_eq!(
            path_of_file_uri("file:///tmp/a%20b/%231%25/%E6%96%87"),
            Some(PathBuf::from("/tmp/a b/#1%/文"))
        );
        assert_eq!(
            path_of_file_uri("FILE://LOCALHOST/x"),
            Some(PathBuf::from("/x"))
        );
        let odd = path_of_file_uri("file:///p/%ff").unwrap();
        assert_eq!(odd.as_os_str().as_bytes(), b"/p/\xff");
        // Every path file_uri writes comes back.
        let path = Path::new("/x/(1)+y@z/~.;=");
        assert_eq!(path_of_file_uri(&file_uri(path)).as_deref(), Some(path));
    }

    #[test]
    fn other_uris_are_not_files() {
        assert_eq!(path_of_file_uri("file://server/share/a"), None);
        assert_eq!(path_of_file_uri("file:/a"), None);
        assert_eq!(path_of_file_uri("https://example.com/a"), None);
        assert_eq!(path_of_file_uri("file:///a%2"), None);
        assert_eq!(path_of_file_uri("file:///a%zz"), None);
        assert_eq!(path_of_file_uri("file:///a%00b"), None);
        assert_eq!(path_of_file_uri("file://"), None);
    }

    #[test]
    fn files_are_told_from_the_types_alone() {
        assert!(offers_files(&types(&[GNOME_COPIED_FILES, TEXT_UTF8])));
        assert!(offers_files(&types(&[URI_LIST, KDE_CUT_SELECTION])));
        assert!(!offers_files(&types(&[TEXT_UTF8, UTF8_STRING])));
        // A browser's copied link.
        assert!(!offers_files(&types(&[MOZ_URL, URI_LIST, TEXT_UTF8])));
        assert!(offers_data(&types(&[PNG])));
        assert!(offers_data(&types(&[UTF8_STRING])));
        assert!(!offers_data(&types(&["x-special/gnome-copied-files"])));
    }

    #[test]
    fn a_picture_is_read_before_text() {
        let both = types(&[TEXT_UTF8, PNG]);
        let read = |t: &str| {
            Some(if t == PNG {
                b"png".to_vec()
            } else {
                b"hi".to_vec()
            })
        };
        assert_eq!(
            read_data(&both, read),
            Some(ClipboardData::Png(b"png".to_vec()))
        );
        let text = types(&[TEXT_PLAIN, UTF8_STRING]);
        let read = |t: &str| (t == UTF8_STRING).then(|| b"hi".to_vec());
        assert_eq!(
            read_data(&text, read),
            Some(ClipboardData::Text("hi".to_owned()))
        );
        assert_eq!(read_data(&types(&[TEXT_UTF8]), |_| Some(Vec::new())), None);
    }

    #[test]
    fn dolphins_cut_marker() {
        assert!(is_kde_cut(b"1"));
        assert!(is_kde_cut(b"1\n"));
        assert!(!is_kde_cut(b"0"));
        assert!(!is_kde_cut(b""));
    }
}
