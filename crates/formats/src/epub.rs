// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The cover picture an EPUB book carries, for thumbnails (#748). An EPUB is a zip: its
//! `META-INF/container.xml` names the package (OPF) file, and the package names the cover image,
//! either by a manifest item with `properties="cover-image"` (EPUB 3) or by
//! `<meta name="cover" content="id">` (EPUB 2).
//!
//! Only the entries needed are read (the zip's directory, two small XML files and the cover), each
//! against a size cap before anything is allocated, so a damaged or hostile book can't make this
//! read far or use much memory.

use std::io::{Read, Seek};

use quick_xml::Reader;
use quick_xml::events::Event;

use crate::design::Embedded;
use crate::office::{attr, resolve};

/// Largest `container.xml` or package file read. Real ones are a few kilobytes to a few hundred
/// (a package lists every chapter and picture of the book).
const MAX_XML: u64 = 4 * 1024 * 1024;
/// Largest cover image read.
pub const MAX_COVER: u64 = 20 * 1024 * 1024;

/// The cover of the EPUB in `r`; `None` when it isn't one, names no cover, or the cover is
/// missing, over [`MAX_COVER`], or not a picture. The bytes are the image file as it is in the
/// book (JPEG, PNG, GIF or WebP), for the thumbnail decoder.
pub fn epub_cover(r: impl Read + Seek) -> Option<Embedded> {
    let mut zip = zip::ZipArchive::new(r).ok()?;
    let container = read_entry(&mut zip, "META-INF/container.xml", MAX_XML)?;
    let package = root_file(&container)?;
    let opf = read_entry(&mut zip, &package, MAX_XML)?;
    let href = cover_href(&opf)?;
    let dir = package.rsplit_once('/').map_or("", |(dir, _)| dir);
    let path = resolve(
        dir,
        &percent_decode(href.split('#').next().unwrap_or_default()),
    );
    let bytes = read_entry(&mut zip, &path, MAX_COVER)?;
    is_picture(&bytes).then_some(Embedded {
        jpeg: bytes,
        bgr: false,
    })
}

/// The whole entry `name`, or `None` if it is missing or bigger than `max`.
fn read_entry<R: Read + Seek>(
    zip: &mut zip::ZipArchive<R>,
    name: &str,
    max: u64,
) -> Option<Vec<u8>> {
    let entry = zip.by_name(name).ok()?;
    if entry.size() > max {
        return None;
    }
    let mut out = Vec::new();
    // The declared size can lie: the read stops one byte past the cap.
    entry.take(max + 1).read_to_end(&mut out).ok()?;
    (out.len() as u64 <= max).then_some(out)
}

/// `full-path` of the first `<rootfile>` in `container.xml`.
fn root_file(xml: &[u8]) -> Option<String> {
    let mut reader = Reader::from_reader(xml.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(xml));
    loop {
        match reader.read_event().ok()? {
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == "rootfile" => {
                let path = attr(&e, "full-path")?;
                return Some(path.trim_start_matches('/').to_owned());
            }
            Event::Eof => return None,
            _ => {}
        }
    }
}

/// The `href` of the cover image in a package file: the manifest item marked `cover-image`, else
/// the one `<meta name="cover">` names. It must be declared an image.
fn cover_href(xml: &[u8]) -> Option<String> {
    let mut reader = Reader::from_reader(xml.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(xml));
    let mut cover_id = None;
    // (id, href, is cover-image) of every image in the manifest.
    let mut images: Vec<(String, String, bool)> = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) => match e.local_name().as_ref() {
                "meta" if attr(&e, "name").as_deref() == Some("cover") => {
                    cover_id = attr(&e, "content");
                }
                "item" => {
                    let (Some(href), true) = (
                        attr(&e, "href"),
                        attr(&e, "media-type").is_some_and(|t| t.starts_with("image/")),
                    ) else {
                        continue;
                    };
                    let marked = attr(&e, "properties")
                        .is_some_and(|p| p.split_ascii_whitespace().any(|p| p == "cover-image"));
                    images.push((attr(&e, "id").unwrap_or_default(), href, marked));
                }
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    let by_property = images.iter().find(|(_, _, marked)| *marked);
    let by_meta = cover_id
        .as_deref()
        .and_then(|id| images.iter().find(|(item, _, _)| item == id));
    by_property.or(by_meta).map(|(_, href, _)| href.clone())
}

/// `%20` and the like in an `href` turned back into the bytes they stand for.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| char::from(b).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            )
        {
            out.push(u8::try_from(hi * 16 + lo).unwrap_or(b'?'));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether `bytes` start like a JPEG, PNG, GIF or WebP file.
fn is_picture(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        || bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(b"GIF8")
        || (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    const COVER: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 0xFF, 0xD9];

    fn book(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in entries {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    const CONTAINER: &[u8] = br#"<?xml version="1.0"?>
<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container" version="1.0">
 <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;

    fn cover_of(file: &[u8]) -> Option<Vec<u8>> {
        epub_cover(Cursor::new(file)).map(|e| e.jpeg)
    }

    #[test]
    fn epub2_cover_comes_from_the_cover_meta() {
        let opf = br#"<package><metadata><meta name="cover" content="cover-img"/></metadata>
<manifest><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
<item id="cover-img" href="images/my%20cover.jpg" media-type="image/jpeg"/></manifest></package>"#;
        let file = book(&[
            ("META-INF/container.xml", CONTAINER),
            ("OEBPS/content.opf", opf),
            ("OEBPS/images/my cover.jpg", COVER),
        ]);
        assert_eq!(cover_of(&file).as_deref(), Some(COVER));
    }

    #[test]
    fn epub3_cover_comes_from_the_cover_image_property() {
        let opf = br#"<package><manifest>
<item id="a" href="../art/a.jpg" media-type="image/jpeg"/>
<item id="c" href="../art/c.jpg" media-type="image/jpeg" properties="svg cover-image"/>
</manifest></package>"#;
        let file = book(&[
            ("META-INF/container.xml", CONTAINER),
            ("OEBPS/content.opf", opf),
            ("art/a.jpg", b"not the cover"),
            ("art/c.jpg", COVER),
        ]);
        assert_eq!(cover_of(&file).as_deref(), Some(COVER));
    }

    #[test]
    fn books_without_a_usable_cover_have_none() {
        // No cover named.
        let opf = br#"<package><manifest><item id="a" href="a.jpg" media-type="image/jpeg"/></manifest></package>"#;
        let file = book(&[
            ("META-INF/container.xml", CONTAINER),
            ("OEBPS/content.opf", opf),
            ("OEBPS/a.jpg", COVER),
        ]);
        assert_eq!(cover_of(&file), None);
        // Named but missing, or not a picture.
        let opf = br#"<package><metadata><meta name="cover" content="c"/></metadata>
<manifest><item id="c" href="c.jpg" media-type="image/jpeg"/></manifest></package>"#;
        let missing = book(&[
            ("META-INF/container.xml", CONTAINER),
            ("OEBPS/content.opf", opf),
        ]);
        assert_eq!(cover_of(&missing), None);
        let text = book(&[
            ("META-INF/container.xml", CONTAINER),
            ("OEBPS/content.opf", opf),
            ("OEBPS/c.jpg", b"<html>"),
        ]);
        assert_eq!(cover_of(&text), None);
        // Not a zip at all.
        assert_eq!(cover_of(b"plain text"), None);
    }

    #[test]
    fn a_cover_over_the_cap_is_not_read() {
        let opf = br#"<package><metadata><meta name="cover" content="c"/></metadata>
<manifest><item id="c" href="c.jpg" media-type="image/jpeg"/></manifest></package>"#;
        let mut big = COVER.to_vec();
        big.resize(usize::try_from(MAX_COVER).unwrap() + 1, 0);
        let file = book(&[
            ("META-INF/container.xml", CONTAINER),
            ("OEBPS/content.opf", opf),
            ("OEBPS/c.jpg", &big),
        ]);
        assert_eq!(cover_of(&file), None);
    }
}
