//! Reading what the preview shows: each kind of file on a background thread (`load`), the PDF
//! pages kept, and the preview's side of it (`PreviewPane::show` starts a read, the
//! `handle_preview*` methods take the results, which are dropped when a newer read started).

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use arke_core::archive::{ArchiveListing, archive_kind};
use arke_core::filetype::{FileKind, file_kind, known_kind, sniffed_kind};
use arke_core::format::format_size;
use arke_core::text::decode_text;
use arke_core::{Entry, Fs};
use gpui::{Context, Pixels, point, px};
use rust_i18n::t;

use super::super::{AppEvent, spawn_thread};
use super::office::{SlidesView, WorkbookView, load_office};
use super::pane::PreviewPane;
use super::text::{Reader, TextDoc, TextHead, TextSource, TextUpdate};
use super::{
    ARCHIVE_ITEMS, FOLDER_ITEMS, GzipInner, IMAGE_SIDE, LOADING_GRACE, MdImage, MdImages,
    PREVIEW_DELAY, PageTurn, PdfPage, PdfView, Preview, PreviewBody, PreviewData, Saved, TEXT_HEAD,
    markdown_lines, saved_since, split_lines, turned,
};
use crate::shell::Shell;

/// Recently rendered PDF pages (keyed by file identity, page and box), least recently used first.
/// One cache for all tabs: kept per tab, 12 pages each, a few tabs on large pages could hold
/// hundreds of MB. A tab's handle onto it (the pages are only touched on the UI thread).
#[derive(Default)]
pub(super) struct PdfCache;

thread_local! {
    static PDF_PAGES: std::cell::RefCell<std::collections::VecDeque<(PdfKey, PdfPage)>> =
        std::cell::RefCell::default();
}

/// Pages kept at most, in all tabs together.
pub(super) const PDF_CACHE: usize = 24;
/// Bytes of pages kept at most (a full-screen page at 200 % is about 30 MB, most are far
/// smaller). The page just rendered stays even when it alone is bigger.
pub(super) const PDF_CACHE_BYTES: usize = 96 << 20;

/// Bytes a page holds (BGRA).
pub(super) const fn page_bytes(page: &PdfPage) -> usize {
    (page.width as usize) * (page.height as usize) * 4
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PdfKey {
    path: PathBuf,
    modified: Option<std::time::SystemTime>,
    size: u64,
    page: u32,
    target: (u32, u32),
}

impl PdfKey {
    fn new(path: &Path, entry: &Entry, page: u32, target: (u32, u32)) -> Self {
        Self {
            path: path.to_path_buf(),
            modified: entry.modified,
            size: entry.size,
            page,
            target,
        }
    }
}

impl PdfCache {
    /// A page rendered for this file and a box close to `key`'s (see [`close_enough`]).
    #[expect(
        clippy::unused_self,
        reason = "a tab's handle: the pages are shared by all tabs"
    )]
    fn get(&mut self, key: &PdfKey) -> Option<PdfPage> {
        PDF_PAGES.with_borrow_mut(|pages| {
            let ix = pages.iter().position(|(k, _)| {
                k.page == key.page
                    && k.size == key.size
                    && k.modified == key.modified
                    && k.path == key.path
                    && close_enough(k.target, key.target)
            })?;
            let hit = pages.remove(ix)?;
            let page = hit.1.clone();
            pages.push_back(hit);
            Some(page)
        })
    }

    #[expect(
        clippy::unused_self,
        reason = "a tab's handle: the pages are shared by all tabs"
    )]
    fn put(&mut self, key: PdfKey, page: PdfPage) {
        PDF_PAGES.with_borrow_mut(|pages| {
            pages.retain(|(k, _)| *k != key);
            pages.push_back((key, page));
            let mut bytes: usize = pages.iter().map(|(_, p)| page_bytes(p)).sum();
            while pages.len() > 1 && (pages.len() > PDF_CACHE || bytes > PDF_CACHE_BYTES) {
                if let Some((_, old)) = pages.pop_front() {
                    bytes -= page_bytes(&old);
                }
            }
        });
    }
}

/// A rendered size close enough to the wanted one that rerendering wouldn't show.
pub(super) fn close_enough(have: (u32, u32), want: (u32, u32)) -> bool {
    let near = |a: u32, b: u32| a.abs_diff(b) * 10 <= b.max(1);
    near(have.0, want.0) && near(have.1, want.1)
}

/// Device pixels for a logical length at the window's scale factor.
pub(super) fn device_px(v: Pixels, scale: f32) -> u32 {
    (f32::from(v) * scale).round().max(1.) as u32
}

/// Whether the page on screen, `image` pixels, still serves a box of `want` device pixels
/// rendered for `have` before: the box is about the same, or the page already fills the new one
/// on a side (a taller frame around a page that is as wide as it can be needs no new render).
pub(super) fn page_serves(have: (u32, u32), image: (u32, u32), want: (u32, u32)) -> bool {
    close_enough(have, want) || super::pdf_pane::fills(image, want)
}

/// Render a PDF page on a background thread.
pub(super) fn load_pdf(
    shell: &dyn Shell,
    path: &Path,
    page: u32,
    target: (u32, u32),
) -> PreviewData {
    match shell.render_pdf(path, page, target) {
        Ok(render) => {
            let (width, height, pages) = (render.image.width, render.image.height, render.pages);
            crate::media::to_render_image(render.image).map_or_else(
                || PreviewData::Unreadable(t!("preview.pdf_unreadable").into_owned()),
                |image| PreviewData::Pdf {
                    page,
                    target,
                    render: PdfPage {
                        image,
                        width,
                        height,
                        pages,
                    },
                },
            )
        }
        Err(e) => {
            log::info!("pdf preview of {} failed: {e}", path.display());
            PreviewData::Unreadable(t!("preview.pdf_unreadable").into_owned())
        }
    }
}

/// Markdown by extension.
pub(super) fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

/// List a folder: folders first, natural name order, at most [`FOLDER_ITEMS`] entries, without
/// what its own listing would hide ([`Entry::concealed`]).
pub(super) fn load_folder(
    fs: &dyn Fs,
    path: &Path,
    show_hidden: bool,
    sort: arke_core::SortSpec,
) -> PreviewData {
    let Ok(iter) = fs.read_dir(path) else {
        return PreviewData::Nothing;
    };
    let mut entries: Vec<Entry> = iter
        .filter_map(Result::ok)
        .filter(|e| !e.concealed(show_hidden))
        .collect();
    sort.sort(&mut entries);
    let total = entries.len();
    entries.truncate(FOLDER_ITEMS);
    PreviewData::Folder { entries, total }
}

/// An archive listing, or why it can't be read (shown instead of a blank preview).
pub(super) fn archive_preview(
    listing: Result<ArchiveListing, arke_core::archive::ArchiveError>,
) -> PreviewData {
    match listing {
        Ok(listing) => PreviewData::Archive(listing.into_tree_order()),
        Err(e) => PreviewData::Unreadable(e.to_string()),
    }
}

/// Largest SVG source rendered. Real drawings are far smaller; this keeps a huge or hostile file
/// from taking long to parse.
pub(super) const SVG_MAX_SOURCE: u64 = 8 * 1024 * 1024;
/// Width the first, small render of an SVG is made at to learn its proportions.
pub(super) const SVG_PROBE_SIDE: u32 = 512;

/// Most markup tags a previewed SVG may have. Drawings with more take seconds to render and
/// nothing in a preview is worth that.
pub(super) const SVG_MAX_TAGS: usize = 150_000;

/// Whether an SVG is fine to hand to the renderer: not absurdly complex, and with no `<image>` or
/// `<feImage>` pointing anywhere but inside the file (`data:` or `#id`). The renderer would read
/// any other `href` as a local file path, so a downloaded SVG could show another file's picture.
pub(super) fn svg_is_self_contained(bytes: &[u8]) -> bool {
    let mut tags = 0;
    let mut at = 0;
    while let Some(found) = bytes[at..].iter().position(|&b| b == b'<') {
        at += found + 1;
        tags += 1;
        if tags > SVG_MAX_TAGS {
            return false;
        }
        // The tag's name after any namespace prefix (`<svg:image`).
        let name_len = bytes[at..]
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
            .count();
        let name = &bytes[at..at + name_len];
        let local = name
            .iter()
            .rposition(|&b| b == b':')
            .map_or(name, |colon| &name[colon + 1..]);
        if !(local == b"image" || local == b"feImage") {
            continue;
        }
        let rest = &bytes[at..];
        // The tag's attributes, up to the `>` outside quotes.
        let mut quote = None;
        let end = rest
            .iter()
            .position(|&b| match (quote, b) {
                (None, b'"' | b'\'') => {
                    quote = Some(b);
                    false
                }
                (Some(q), _) if q == b => {
                    quote = None;
                    false
                }
                (None, b'>') => true,
                _ => false,
            })
            .unwrap_or(rest.len());
        let tag = &rest[..end];
        let mut from = 0;
        while let Some(h) = find(&tag[from..], b"href") {
            let value = tag[from + h + 4..]
                .iter()
                .skip_while(|b| b.is_ascii_whitespace())
                .skip(1) // `=`
                .skip_while(|b| b.is_ascii_whitespace())
                .skip(1) // the opening quote
                .copied()
                .take(5)
                .collect::<Vec<u8>>();
            if !(value.starts_with(b"#") || value.eq_ignore_ascii_case(b"data:")) {
                return false;
            }
            from += h + 4;
        }
    }
    true
}

pub(super) fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// An SVG rendered to `IMAGE_SIDE` on its long side by GPUI's renderer (resvg). It is parsed once
/// and rendered twice: a small render shows whether it is portrait or landscape, since the
/// renderer fits a width. Fonts come from the system; the file is never run or fetched from.
pub(super) fn load_svg(
    fs: &dyn Fs,
    renderer: &gpui::SvgRenderer,
    path: &Path,
    size: u64,
) -> PreviewData {
    use gpui::{DevicePixels, SvgSize};
    if size == 0 || size > SVG_MAX_SOURCE {
        return PreviewData::Nothing;
    }
    let device = |v: u32| DevicePixels(i32::try_from(v).unwrap_or(i32::MAX));
    let Ok(bytes) = fs.read(path, SVG_MAX_SOURCE) else {
        return PreviewData::Nothing;
    };
    if !svg_is_self_contained(&bytes) {
        return PreviewData::Nothing;
    }
    let Ok(parsed) = renderer.parse_svg(&bytes) else {
        return PreviewData::Nothing;
    };
    let Ok(probe) = renderer.render_parsed(
        &parsed,
        SvgSize::Size(gpui::size(device(SVG_PROBE_SIDE), device(SVG_PROBE_SIDE))),
    ) else {
        return PreviewData::Nothing;
    };
    let probe_size = probe.size(0);
    // Width over height of the picture; at least 1 pixel each way.
    let aspect = u32::try_from(probe_size.width.0).unwrap_or(1).max(1) as f32
        / u32::try_from(probe_size.height.0).unwrap_or(1).max(1) as f32;
    let picture = if aspect >= 1. {
        // Landscape or square: the width is the long side, and the height follows.
        renderer.render_parsed(
            &parsed,
            SvgSize::Size(gpui::size(device(IMAGE_SIDE), device(IMAGE_SIDE))),
        )
    } else {
        let width = (IMAGE_SIDE as f32 * aspect).round().max(1.) as u32;
        renderer.render_parsed(
            &parsed,
            SvgSize::ExactSize(gpui::size(device(width), device(IMAGE_SIDE))),
        )
    };
    let Ok(image) = picture else {
        return PreviewData::Nothing;
    };
    let rendered_size = image.size(0);
    PreviewData::Image {
        width: u32::try_from(rendered_size.width.0).unwrap_or(1),
        height: u32::try_from(rendered_size.height.0).unwrap_or(1),
        image,
        info: None,
    }
}

/// A plain `.gz`: the inner name and size, and the content when it is small text. Reads the
/// header, the last four bytes and at most `TEXT_HEAD` of content, however large the file is.
/// Not on a server (opening would fetch the whole file).
pub(super) fn load_gzip(fs: &dyn Fs, shell: &dyn Shell, path: &Path, entry: &Entry) -> PreviewData {
    if arke_core::remote::is_remote(path) {
        return PreviewData::Nothing;
    }
    let Ok(reader) = fs.open(path) else {
        return PreviewData::Nothing;
    };
    let Ok(info) = arke_core::gzip::inspect(reader, TEXT_HEAD) else {
        return PreviewData::Nothing;
    };
    // `gzip` run on a pipe stores no name: the file's own name without `.gz` is the best guess.
    // A file named just `.gz` has nothing left after the cut: its own name then.
    let name = info.name.unwrap_or_else(|| {
        let stem = entry
            .name
            .get(..entry.name.len().saturating_sub(".gz".len()))
            .unwrap_or_default();
        let name = if stem.is_empty() { &entry.name } else { stem };
        name.to_owned()
    });
    let decode = |bytes: &[u8]| shell.decode_ansi(bytes);
    let text = if info.head.is_empty() {
        None
    } else {
        decode_text(&info.head, &decode).map(|(text, encoding)| {
            let marks = Path::new(&name)
                .extension()
                .and_then(|e| e.to_str())
                .and_then(arke_core::highlight::lang_for)
                .map_or_default(|lang| arke_core::highlight::highlight(&text, lang));
            (split_lines(&text, &marks), encoding)
        })
    };
    PreviewData::Gzip {
        inner: GzipInner {
            name,
            size: info.size,
        },
        text,
    }
}

/// The line the pane and Quick Look show for a `.gz` whose content isn't text.
pub(super) fn gzip_summary(inner: &GzipInner) -> String {
    match inner.size {
        Some(size) => format!("{} ({})", inner.name, format_size(size)),
        None => inner.name.clone(),
    }
}

/// A Markdown file's preview: images show their description, or a localized placeholder (#547).
pub(super) fn markdown_preview(text: &str) -> PreviewData {
    let placeholder = t!("preview.md_image");
    PreviewData::Markdown(arke_core::markdown::parse_with(
        &markdown_lines(text),
        &placeholder,
    ))
}

/// Most pictures read for one Markdown preview (a source used twice is read once).
pub(super) const MD_IMAGES_MAX: usize = 24;
/// Long side a Markdown picture is decoded at: the preview shows it no larger than the pane, and
/// Quick Look's page is narrower than this.
const MD_IMAGE_SIDE: u32 = 1000;

/// The pictures of a Markdown file in `dir`: each source that [`local_image_path`] accepts, read
/// and decoded like an image preview (same size limit and decoder, shrunk to [`MD_IMAGE_SIDE`]).
/// A picture that is missing, too big, damaged, or not really inside `dir` (a link or junction
/// leading out of it) is left out and shows its description. On a server nothing is read.
/// Background thread.
///
/// [`local_image_path`]: arke_core::markdown::local_image_path
pub(super) fn load_markdown_images(
    fs: &dyn Fs,
    dir: &Path,
    sources: &[String],
) -> Vec<(String, MdImage)> {
    if arke_core::remote::is_remote(dir) {
        return Vec::new();
    }
    let inside = std::fs::canonicalize(dir).ok();
    sources
        .iter()
        .take(MD_IMAGES_MAX)
        .filter_map(|src| {
            let path = dir.join(arke_core::markdown::local_image_path(src)?);
            // Resolving links: what a link under the folder points at must be under it too. A
            // path that doesn't resolve isn't on the disk, and reading it fails (or, for the
            // test file system, is what the test wants read).
            if let (Ok(real), Some(inside)) = (std::fs::canonicalize(&path), inside.as_ref())
                && !real.starts_with(inside)
            {
                return None;
            }
            let bytes = fs
                .read(&path, arke_core::filetype::MAX_THUMBNAIL_SOURCE)
                .ok()?;
            let photo = arke_core::thumbs::decode_photo(&bytes, MD_IMAGE_SIDE).ok()?;
            let (width, height) = (photo.image.width, photo.image.height);
            let image = crate::media::to_render_image(photo.image)?;
            Some((
                src.clone(),
                MdImage {
                    image,
                    width,
                    height,
                },
            ))
        })
        .collect()
}

/// A picture that stands for the file (a video's frame, cover art, a design file's thumbnail),
/// shown like an image; its size is the picture's.
pub(super) fn picture_data(picture: arke_core::thumbs::Thumbnail) -> PreviewData {
    let (width, height) = (picture.width, picture.height);
    crate::media::to_render_image(picture).map_or(PreviewData::Nothing, |image| {
        PreviewData::Image {
            image,
            width,
            height,
            info: None,
        }
    })
}

/// A decoded photo with its own size and capture info.
fn photo_data(photo: arke_core::thumbs::Photo) -> PreviewData {
    crate::media::to_render_image(photo.image).map_or(PreviewData::Nothing, |image| {
        PreviewData::Image {
            image,
            width: photo.width,
            height: photo.height,
            info: photo.info,
        }
    })
}

/// Whether an image preview's size is the file's own, to show as its dimensions: not for the
/// picture that stands for a video, an audio file or a design file, nor for a drawing (SVG), which
/// has no pixel size of its own.
pub(super) fn shows_pixel_size(path: &Path, entry: &Entry) -> bool {
    !matches!(known_kind(path, entry), FileKind::Video | FileKind::Audio)
        && entry.extension() != "svg"
        && !arke_core::filetype::is_shell_image_extension(entry.extension())
        && arke_core::filetype::design_file(entry.extension()).is_none()
}

/// Media details already read, per file as listed (path, modified, size): moving back to a video
/// shows them at once. `None` values are files with none.
type MediaDetailsCache = std::collections::HashMap<
    (PathBuf, Option<std::time::SystemTime>, u64),
    Option<arke_core::media_info::MediaDetails>,
>;
static MEDIA_DETAILS: std::sync::LazyLock<parking_lot::Mutex<MediaDetailsCache>> =
    std::sync::LazyLock::new(parking_lot::Mutex::default);
/// Forgotten past this many.
pub(super) const MEDIA_DETAILS_MAX: usize = 512;

/// A video's or audio file's details (#574), from the shell (Windows: the property system, in the
/// thumbnail host), cached like the pictures. `None` for other files, files that aren't here
/// (cloud placeholders, servers) and files the system knows nothing about. Background thread.
pub(super) fn media_details_of(
    shell: &dyn Shell,
    path: &Path,
    entry: &Entry,
) -> Option<arke_core::media_info::MediaDetails> {
    // After [`load`] on the same thread, so a `.ts` recording is known.
    if !matches!(known_kind(path, entry), FileKind::Video | FileKind::Audio)
        || entry.is_cloud_placeholder()
        || entry.size == 0
        || arke_core::remote::is_remote(path)
    {
        return None;
    }
    let key = (path.to_path_buf(), entry.modified, entry.size);
    let cached = MEDIA_DETAILS.lock().get(&key).copied();
    if let Some(known) = cached {
        return known;
    }
    // The host couldn't be asked: nothing is remembered, so the next look asks again.
    let read = shell.media_details(path).ok()?;
    let mut known = MEDIA_DETAILS.lock();
    if known.len() >= MEDIA_DETAILS_MAX {
        known.clear();
    }
    known.insert(key, read);
    drop(known);
    read
}

/// The listing of the archive at `path`, for [`load`].
fn load_archive(
    fs: &dyn Fs,
    shell: &dyn Shell,
    path: &Path,
    entry: &Entry,
    archive: arke_core::archive::ArchiveKind,
) -> PreviewData {
    let decode = |bytes: &[u8]| shell.decode_ansi(bytes);
    let remote = arke_core::remote::is_remote(path);
    if archive.needs_path() || entry.name.ends_with(".001") {
        // RAR and compressed tars are read by Windows' libarchive, which opens the file (and any
        // further volumes) itself rather than through `Fs`, and a split set (`x.7z.001`) is
        // several files, so neither can be read from a server.
        if remote {
            return PreviewData::Nothing;
        }
        return archive_preview(arke_core::archive::list_path(
            archive,
            path,
            ARCHIVE_ITEMS,
            &decode,
        ));
    }
    let Ok(reader) = fs.open(path) else {
        return PreviewData::Nothing;
    };
    let listing = arke_core::archive::list(archive, reader, ARCHIVE_ITEMS, &decode);
    // A zip that spans disks isn't readable from this one file: read it from the disk.
    archive_preview(match listing {
        Err(arke_core::archive::ArchiveError::NotZip { .. }) if !remote => {
            arke_core::archive::list_path(archive, path, ARCHIVE_ITEMS, &decode)
        }
        listing => listing,
    })
}

/// Read and decode on a background thread.
pub(super) fn load(
    fs: &dyn Fs,
    shell: &dyn Shell,
    path: &Path,
    entry: &Entry,
    show_hidden: bool,
    sort: arke_core::SortSpec,
    pdf_target: (u32, u32),
    svg: &gpui::SvgRenderer,
) -> PreviewData {
    // A `.ts` recording is a video (D703), told by its first bytes.
    let kind = sniffed_kind(fs, path, entry);
    let size = entry.size;
    if entry.is_dir_like() {
        return load_folder(fs, path, show_hidden, sort);
    }
    if let Some(office) = arke_core::office::office_kind(&entry.name) {
        return load_office(fs, path, size, office, 0);
    }
    if let Some(archive) = archive_kind(&entry.name) {
        return load_archive(fs, shell, path, entry, archive);
    }
    // A plain gzip file: `.tar.gz` was listed above as an archive.
    if entry.extension() == "gz" {
        return load_gzip(fs, shell, path, entry);
    }
    // A design file: the thumbnail it carries (#365), as in the icons view. Not on a server,
    // where opening the file could fetch all of it.
    if let Some(design) = arke_core::filetype::design_file(entry.extension())
        .filter(|_| arke_core::filetype::can_design_thumbnail(entry))
        .filter(|_| !arke_core::remote::is_remote(path))
    {
        return arke_core::thumbs::design_thumbnail(fs, path, design, IMAGE_SIDE)
            .map_or(PreviewData::Nothing, picture_data);
    }
    // A camera raw file: the preview it carries (#333), as in the icons view, with the raw
    // file's size and capture info. Not on a server, where opening it could fetch all of it.
    if arke_core::filetype::can_raw_thumbnail(entry) && !arke_core::remote::is_remote(path) {
        return arke_core::thumbs::raw_photo(fs, path, IMAGE_SIDE)
            .map_or(PreviewData::Nothing, photo_data);
    }
    match kind {
        FileKind::Image if entry.extension() == "svg" => load_svg(fs, svg, path, size),
        // A picture Arke has no decoder for (HEIC): the picture Windows' provider for it makes
        // (#1392), at the preview's size, in the thumbnail host. It has no pixel size of its own to
        // show ([`shows_pixel_size`]); with no provider there is none and the preview is empty.
        FileKind::Image if arke_core::filetype::can_shell_image_thumbnail(entry) => shell
            .video_thumbnail(path, IMAGE_SIDE)
            .ok()
            .flatten()
            .map_or(PreviewData::Nothing, picture_data),
        FileKind::Image if size <= arke_core::filetype::MAX_THUMBNAIL_SOURCE => {
            let Ok(bytes) = fs.read(path, arke_core::filetype::MAX_THUMBNAIL_SOURCE) else {
                return PreviewData::Nothing;
            };
            arke_core::thumbs::decode_photo(&bytes, IMAGE_SIDE)
                .map_or(PreviewData::Nothing, photo_data)
        }
        FileKind::Pdf => load_pdf(shell, path, 0, pdf_target),
        // A frame, or an audio file's cover art, as in the icons view (made by Windows in the
        // thumbnail host). The picture's size is not the file's, so no dimensions are shown for
        // it ([`shows_pixel_size`]).
        FileKind::Video | FileKind::Audio if size > 0 && !entry.is_cloud_placeholder() => shell
            .video_thumbnail(path, IMAGE_SIDE)
            .ok()
            .flatten()
            .map_or(PreviewData::Nothing, picture_data),
        FileKind::Text | FileKind::Code => {
            let Ok(bytes) = fs.read_head(path, TEXT_HEAD) else {
                return PreviewData::Nothing;
            };
            // Detect the encoding (legacy code pages like Big5 go to the system decoder); skip
            // binary-looking files.
            let decode = |bytes: &[u8]| shell.decode_ansi(bytes);
            let decoded = decode_text(&bytes, &decode);
            note_decoding(
                path,
                &bytes,
                decoded.as_ref().map(|(_, encoding)| *encoding),
            );
            let Some((text, encoding)) = decoded else {
                return PreviewData::Nothing;
            };
            if is_markdown(path) {
                return markdown_preview(&text);
            }
            let lang = path
                .extension()
                .and_then(|e| e.to_str())
                .and_then(arke_core::highlight::lang_for);
            let marks = lang.map_or_default(|lang| arke_core::highlight::highlight(&text, lang));
            // A local file may go on past its head: the rest is read as it is scrolled to. A
            // file on a server or a network share is read only this far, as before: indexing
            // would read all of it over the network.
            let more = bytes.len() as u64 >= TEXT_HEAD
                && !arke_core::remote::is_remote(path)
                && !arke_core::fs::is_network_path(path);
            PreviewData::Text(TextHead {
                lines: split_lines(&text, &marks),
                encoding,
                source: more.then(|| TextSource {
                    path: path.to_path_buf(),
                    first: arke_core::text::bom_len(&bytes) as u64,
                    encoding,
                    lang,
                }),
            })
        }
        _ => PreviewData::Nothing,
    }
}

/// Cases of [`note_decoding`] already logged in this run.
static DECODINGS_LOGGED: arke_core::once::Seen = arke_core::once::Seen::new();

/// The case and the log line for how a text preview was decoded, when it is worth a line: the
/// encoding isn't UTF-8 (which way it was found, or that the system's decoder was the fallback),
/// or no text came out of the file. `None` for UTF-8, the usual case.
fn decoding_note(
    path: &Path,
    bytes: &[u8],
    found: Option<arke_core::text::TextEncoding>,
) -> Option<(String, String)> {
    use arke_core::text::{TextEncoding, decode_route};
    match found {
        Some(TextEncoding::Utf8) => None,
        Some(encoding) => {
            let (label, route) = (encoding.label(), decode_route(bytes, encoding));
            Some((
                format!("{label}: {route}"),
                format!("preview: {} decoded as {label} ({route})", path.display()),
            ))
        }
        None => Some((
            "undecodable".to_owned(),
            format!(
                "preview: {} not decoded as text (it looks binary); no text shown",
                path.display()
            ),
        )),
    }
}

/// Logs how a text or Markdown preview was decoded ([`decoding_note`]), once per run for each
/// case: previews come as fast as the selection moves.
fn note_decoding(path: &Path, bytes: &[u8], found: Option<arke_core::text::TextEncoding>) {
    if let Some((case, line)) = decoding_note(path, bytes, found)
        && DECODINGS_LOGGED.first(&case)
    {
        log::info!("{line}");
    }
}

impl PreviewPane {
    /// Shows `entry` at `path`, which the pane's cursor or selection is on. Called on every frame
    /// the preview is on: it reads the item only when it is another one, or the same name saved
    /// again.
    pub(in crate::explorer) fn show(
        &mut self,
        path: PathBuf,
        entry: Entry,
        cx: &mut Context<Self>,
    ) {
        let pdf_target = self.pdf_target();
        let mut same_item = false;
        if let Some(preview) = self.preview.as_mut().filter(|p| p.path == path) {
            // The same name, saved again (in place, or replaced by a temp file or a rename, which
            // leaves a new file under the name): the list's entry has moved on, and the preview
            // reads the file again. Only the two values compared here, so nothing is polled and
            // nothing is read per frame (#434).
            let change = saved_since(&preview.entry, &entry);
            if change != Saved::Same {
                let created = preview.entry.created;
                preview.entry = entry.clone();
                preview.entry.created = preview.entry.created.or(created);
            }
            if change != Saved::Content {
                self.sync_same_item(pdf_target, change == Saved::Details, cx);
                return;
            }
            same_item = true;
        }
        if !same_item {
            // New item: reset "actual size" to fit.
            self.reset_zoom(cx);
        }
        self.start_preview(path, entry, pdf_target, cx);
    }

    /// The preview already shows this item and its content stands: a PDF may need its page
    /// rendered again for a new space; a change of the details alone redraws.
    pub(super) fn sync_same_item(
        &mut self,
        pdf_target: (u32, u32),
        details: bool,
        cx: &mut Context<Self>,
    ) {
        if details {
            cx.notify();
        }
        // Same PDF, but Quick Look opened or closed or the window was resized: render the page
        // again for the new space (the current one stays up meanwhile).
        if let Some(PreviewBody::Pdf(view)) = self.preview.as_ref().map(|p| &p.body)
            && view.pending.is_none()
            && !page_serves(
                view.target,
                (view.render.width, view.render.height),
                pdf_target,
            )
        {
            let page = view.page;
            self.request_pdf_page(page, cx);
        }
    }

    /// Shows `entry` as loading and reads it in the background. A result of an earlier read (an
    /// older generation) is dropped when it arrives.
    #[expect(clippy::too_many_lines, reason = "each kind of preview, in order")]
    pub(super) fn start_preview(
        &mut self,
        path: PathBuf,
        entry: Entry,
        pdf_target: (u32, u32),
        cx: &mut Context<Self>,
    ) {
        let generation = self.previewer.next_generation();
        let show_hidden = self.props.show_hidden;
        let sort = self.props.sort;
        let target = entry.clone();
        if file_kind(&entry) == FileKind::Pdf
            && !entry.is_cloud_placeholder()
            && let Some(render) = self
                .previewer
                .pdf_cache
                .get(&PdfKey::new(&path, &entry, 0, pdf_target))
        {
            self.set_preview(
                Some(Preview {
                    path,
                    entry,
                    body: PreviewBody::Pdf(PdfView {
                        page: 0,
                        render,
                        target: pdf_target,
                        pending: None,
                        pane: super::pdf_pane::PanePages::default(),
                    }),
                }),
                cx,
            );
            return;
        }
        if entry.is_cloud_placeholder() {
            // OneDrive online-only: downloading on cursor hover would be alarming, so only on open.
            self.set_preview(
                Some(Preview {
                    path,
                    entry,
                    body: PreviewBody::Cloud,
                }),
                cx,
            );
            return;
        }
        self.set_preview(
            Some(Preview {
                path: path.clone(),
                entry,
                body: PreviewBody::Loading(std::time::Instant::now()),
            }),
            cx,
        );
        // If reading takes long, redraw when the grace period ends to show the skeleton.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOADING_GRACE).await;
            let _ = this.update(cx, |this, cx| {
                if this.previewer.generation == generation
                    && matches!(
                        this.preview.as_ref().map(|p| &p.body),
                        Some(PreviewBody::Loading(_))
                    )
                {
                    cx.notify();
                }
            });
        })
        .detach();
        let fs = Arc::clone(&self.services.fs);
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        let svg = cx.svg_renderer();
        self.previewer.task = Some(cx.spawn(async move |this, cx| {
            if !PREVIEW_DELAY.is_zero() {
                cx.background_executor().timer(PREVIEW_DELAY).await;
            }
            let still = this
                .read_with(cx, |this, _| this.previewer.generation == generation)
                .unwrap_or(false);
            if !still {
                return;
            }
            spawn_thread("preview", move || {
                // Search hits come without a creation time; a local stat is cheap, a server
                // round trip isn't worth it for one row.
                if target.created.is_none()
                    && !arke_core::remote::is_remote(&path)
                    && let Some(created) = fs.stat(&path).ok().and_then(|e| e.created)
                {
                    let _ = tx.send(AppEvent::PreviewCreated {
                        generation,
                        created,
                    });
                }
                let data = load(
                    fs.as_ref(),
                    shell.as_ref(),
                    &path,
                    &target,
                    show_hidden,
                    sort,
                    pdf_target,
                    &svg,
                );
                // The pictures a Markdown file shows from its folder (#554) come after its text,
                // which shows first.
                let pictures = match &data {
                    PreviewData::Markdown(doc) => doc.local_images(),
                    _ => Vec::new(),
                };
                let _ = tx.send(AppEvent::Preview { generation, data });
                if !pictures.is_empty()
                    && let Some(dir) = path.parent()
                {
                    let images = load_markdown_images(fs.as_ref(), dir, &pictures);
                    if !images.is_empty() {
                        let _ = tx.send(AppEvent::PreviewImages { generation, images });
                    }
                }
                // A video's or audio file's details after its picture, which shows first.
                if let Some(details) = media_details_of(shell.as_ref(), &path, &target) {
                    let _ = tx.send(AppEvent::PreviewMedia {
                        generation,
                        details,
                    });
                }
            });
        }));
    }

    /// Lets go of the picture kept while the next item loaded (`Previewer::leaving`), from the
    /// GPU atlas too.
    fn release_leaving(&mut self, cx: &mut Context<Self>) {
        if let Some(Preview {
            body: PreviewBody::Image { image, .. },
            ..
        }) = self.previewer.leaving.take()
        {
            crate::media::drop_image_later(image, cx);
        }
    }

    /// Replace the preview and drop the old image from the GPU atlas so memory doesn't grow while
    /// browsing images.
    pub(super) fn set_preview(&mut self, preview: Option<Preview>, cx: &mut Context<Self>) {
        self.reset_text_selection();
        // A folder's size being worked out belongs to the item that goes.
        self.previewer.stop_folder_total();
        // A picture going while the next item loads stays for Quick Look to draw meanwhile
        // (#1184), also through several items stepped past quickly; anything else shown lets it go.
        let loading = preview
            .as_ref()
            .is_some_and(|p| matches!(p.body, PreviewBody::Loading(_)));
        let picture_shown = matches!(
            self.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Image { .. })
        );
        if !loading || picture_shown {
            self.release_leaving(cx);
        }
        if loading && picture_shown {
            self.previewer.leaving = self.preview.take();
        }
        match self.preview.take() {
            Some(Preview {
                body: PreviewBody::Image { image, .. },
                ..
            }) => crate::media::drop_image_later(image, cx),
            // The cache keeps the pixels; only the GPU copy goes.
            Some(Preview {
                body: PreviewBody::Pdf(view),
                ..
            }) => {
                view.pane.release(cx);
                crate::media::drop_image_later(view.render.image, cx);
            }
            Some(Preview {
                body: PreviewBody::Slides(view),
                ..
            }) => view.drop_thumb(cx),
            Some(Preview {
                body: PreviewBody::Markdown(_, images),
                ..
            }) => {
                for picture in images.values() {
                    crate::media::drop_image_later(Arc::clone(&picture.image), cx);
                }
            }
            _ => {}
        }
        // Different item: scroll back to the top.
        if self.preview.as_ref().map(|p| &p.path) != preview.as_ref().map(|p| &p.path) {
            self.previewer.scroll.set_offset(point(px(0.), px(0.)));
            self.previewer.look_scroll.set_offset(point(px(0.), px(0.)));
        }
        self.preview = preview;
    }

    pub(in crate::explorer) fn handle_preview(
        &mut self,
        generation: u64,
        data: PreviewData,
        cx: &mut Context<Self>,
    ) {
        if generation != self.previewer.generation {
            match data {
                PreviewData::Image { image, .. }
                | PreviewData::Slides {
                    thumb: Some(image), ..
                } => crate::media::drop_image_later(image, cx),
                _ => {}
            }
            return;
        }
        if self.handle_pdf_page(&data, cx) {
            return;
        }
        let Some(data) = self.handle_sheet(data, cx) else {
            return;
        };
        // Other text on screen: what was selected of the old is gone.
        self.reset_text_selection();
        // What was loading is in: the picture kept on the stage meanwhile goes.
        self.release_leaving(cx);
        let folder = matches!(data, PreviewData::Folder { .. });
        if let Some(preview) = self.preview.as_mut() {
            preview.body = match data {
                PreviewData::Image {
                    image,
                    width,
                    height,
                    info,
                } => PreviewBody::Image {
                    image,
                    width,
                    height,
                    info,
                },
                PreviewData::Text(head) => PreviewBody::Text {
                    encoding: head.encoding,
                    doc: Rc::new(TextDoc::new(
                        generation,
                        head,
                        Some(Reader {
                            fs: Arc::clone(&self.services.fs),
                            shell: Arc::clone(&self.services.shell),
                            tx: self.events_tx.clone(),
                        }),
                    )),
                    inner: None,
                },
                PreviewData::Gzip { inner, text } => match text {
                    Some((lines, encoding)) => PreviewBody::Text {
                        doc: Rc::new(TextDoc::new(
                            generation,
                            TextHead {
                                lines,
                                encoding,
                                source: None,
                            },
                            None,
                        )),
                        encoding,
                        inner: Some(inner),
                    },
                    None => PreviewBody::Gzip(inner),
                },
                PreviewData::Pdf {
                    page,
                    target,
                    render,
                } => {
                    self.previewer.pdf_cache.put(
                        PdfKey::new(&preview.path, &preview.entry, page, target),
                        render.clone(),
                    );
                    PreviewBody::Pdf(PdfView {
                        page,
                        render,
                        target,
                        pending: None,
                        pane: super::pdf_pane::PanePages::default(),
                    })
                }
                PreviewData::Markdown(doc) => {
                    PreviewBody::Markdown(Arc::new(doc), MdImages::default())
                }
                PreviewData::Archive(listing) => PreviewBody::Archive(Arc::new(listing)),
                PreviewData::Folder { entries, total } => PreviewBody::Folder {
                    entries: Arc::new(entries),
                    total,
                },
                PreviewData::Document(doc) => PreviewBody::Document(Arc::new(doc)),
                PreviewData::Workbook(book) => PreviewBody::Workbook(WorkbookView::new(book)),
                PreviewData::Slides { deck, thumb } => {
                    PreviewBody::Slides(SlidesView::new(deck, thumb))
                }
                PreviewData::Unreadable(reason) => PreviewBody::Unreadable(reason.into()),
                PreviewData::Nothing => PreviewBody::Nothing,
            };
            cx.notify();
        }
        // The folder's contents are in: its total size, which takes longer, is worked out now.
        if folder {
            self.start_folder_total(cx);
        }
    }

    /// The pictures of the Markdown file on screen, decoded after its text (#554).
    pub(in crate::explorer) fn handle_preview_images(
        &mut self,
        generation: u64,
        images: Vec<(String, MdImage)>,
        cx: &mut Context<Self>,
    ) {
        if generation == self.previewer.generation
            && let Some(Preview {
                body: PreviewBody::Markdown(_, shown),
                ..
            }) = self.preview.as_mut()
        {
            *shown = Arc::new(images.into_iter().collect());
            // The pictures cut the text into other pieces: a selection made before would
            // point into the wrong ones.
            self.reset_text_selection();
            cx.notify();
            return;
        }
        for (_, picture) in images {
            crate::media::drop_image_later(picture.image, cx);
        }
    }

    /// More of the text on screen, read by its document's reader thread.
    pub(in crate::explorer) fn handle_preview_text(
        &mut self,
        generation: u64,
        update: TextUpdate,
        cx: &mut Context<Self>,
    ) {
        if let Some(Preview {
            body: PreviewBody::Text { doc, .. },
            ..
        }) = &self.preview
            && doc.generation == generation
        {
            doc.apply(update);
            cx.notify();
        }
    }

    /// Tests: show `entry` as loading since `since`, and drop any load in flight.
    #[cfg(test)]
    pub(crate) fn show_loading_for_test(
        &mut self,
        path: PathBuf,
        entry: Entry,
        since: std::time::Instant,
        cx: &mut Context<Self>,
    ) {
        self.previewer.drop_read();
        self.preview = Some(Preview {
            path,
            entry,
            body: PreviewBody::Loading(since),
        });
        cx.notify();
    }

    /// A video's or audio file's details arrived for the preview (#574).
    pub(in crate::explorer) fn handle_preview_media(
        &mut self,
        generation: u64,
        details: arke_core::media_info::MediaDetails,
        cx: &mut Context<Self>,
    ) {
        if generation != self.previewer.generation {
            return;
        }
        self.previewer.media = Some((generation, details));
        cx.notify();
    }

    /// The details of the video or audio file previewed, once read.
    pub(super) fn media_shown(&self) -> Option<&arke_core::media_info::MediaDetails> {
        self.previewer
            .media
            .as_ref()
            .filter(|(generation, _)| *generation == self.previewer.generation)
            .map(|(_, details)| details)
    }

    pub(in crate::explorer) fn handle_preview_created(
        &mut self,
        generation: u64,
        created: std::time::SystemTime,
        cx: &mut Context<Self>,
    ) {
        if generation != self.previewer.generation {
            return;
        }
        if let Some(preview) = self.preview.as_mut() {
            preview.entry.created = Some(created);
            cx.notify();
        }
    }

    /// Box (device pixels) a PDF page is rendered for: Quick Look's page area, or the pane's
    /// page frame.
    pub(super) fn pdf_target(&self) -> (u32, u32) {
        let scale = self.props.screen.1;
        let area = if self.props.look_open {
            self.look_pdf_box(scale)
        } else {
            let w = self.pane_frame_w();
            gpui::size(w, self.pdf_frame_cap_h(w))
        };
        (device_px(area.width, scale), device_px(area.height, scale))
    }

    /// Shows page `page` of the PDF on screen: from the cache, or rendered in the background
    /// while the current page stays up.
    pub(super) fn request_pdf_page(&mut self, page: u32, cx: &mut Context<Self>) {
        let target = self.pdf_target();
        let generation = self.previewer.generation;
        let Some(preview) = self.preview.as_mut() else {
            return;
        };
        let PreviewBody::Pdf(view) = &mut preview.body else {
            return;
        };
        if let Some(render) =
            self.previewer
                .pdf_cache
                .get(&PdfKey::new(&preview.path, &preview.entry, page, target))
        {
            let old = std::mem::replace(&mut view.render, render);
            view.page = page;
            view.target = target;
            view.pending = None;
            crate::media::drop_image_later(old.image, cx);
            cx.notify();
            return;
        }
        view.pending = Some((page, target));
        let path = preview.path.clone();
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("pdf-page", move || {
            let data = load_pdf(shell.as_ref(), &path, page, target);
            let _ = tx.send(AppEvent::Preview { generation, data });
        });
        cx.notify();
    }

    /// A page rendered for the PDF already on screen (page turn or new size). Returns whether
    /// `data` was that.
    pub(super) fn handle_pdf_page(&mut self, data: &PreviewData, cx: &mut Context<Self>) -> bool {
        let Some(preview) = self.preview.as_mut() else {
            return false;
        };
        let PreviewBody::Pdf(view) = &mut preview.body else {
            return false;
        };
        match data {
            PreviewData::Pdf {
                page,
                target,
                render,
            } => {
                self.previewer.pdf_cache.put(
                    PdfKey::new(&preview.path, &preview.entry, *page, *target),
                    render.clone(),
                );
                if view.pending == Some((*page, *target)) {
                    let old = std::mem::replace(&mut view.render, render.clone());
                    view.page = *page;
                    view.target = *target;
                    view.pending = None;
                    crate::media::drop_image_later(old.image, cx);
                    cx.notify();
                }
            }
            // A page that failed to render: stay on the current one.
            _ => view.pending = None,
        }
        true
    }

    /// Quick Look on a PDF with several pages (or a presentation with several slides): turn
    /// pages. Returns whether the key was used (otherwise it moves through the list as usual).
    pub(in crate::explorer) fn turn_pdf_page(
        &mut self,
        turn: PageTurn,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.props.look_open {
            return false;
        }
        if let Some(used) = self.turn_slide(turn, cx) {
            return used;
        }
        let Some(PreviewBody::Pdf(view)) = self.preview.as_ref().map(|p| &p.body) else {
            return false;
        };
        if view.render.pages < 2 {
            return false;
        }
        let from = view.pending.map_or(view.page, |(page, _)| page);
        if let Some(page) = turned(from, view.render.pages, turn) {
            self.request_pdf_page(page, cx);
        }
        true
    }
}

#[cfg(test)]
mod pdf_tests {
    use super::*;

    #[test]
    fn sizes_within_ten_percent_are_close_enough() {
        assert!(close_enough((1000, 800), (1000, 800)));
        assert!(close_enough((950, 800), (1000, 820)));
        assert!(!close_enough((500, 400), (1000, 800)));
        assert!(!close_enough((1000, 800), (1000, 1000)));
    }

    #[test]
    fn logical_lengths_become_device_pixels() {
        let px = gpui::px;
        assert_eq!(device_px(px(392.), 1.), 392);
        assert_eq!(device_px(px(392.), 1.5), 588);
        assert_eq!(device_px(px(100.), 1.25), 125);
        assert_eq!(device_px(Pixels::ZERO, 2.), 1, "never an empty box");
    }

    /// #1397: with the details folded away the frame is as tall as the window, and the page must
    /// be rendered for that, not for the automatic height.
    #[test]
    fn the_page_box_follows_the_frame_the_layout_gives() {
        use super::super::pane::frame_cap_h;
        let px = gpui::px;
        let (auto, screen) = (px(570.), px(1000.));
        assert_eq!(frame_cap_h(auto, screen, false, None), auto);
        assert_eq!(frame_cap_h(auto, screen, false, Some(px(700.))), px(700.));
        assert_eq!(frame_cap_h(auto, screen, true, None), screen);
        // The details folded away win over an older dragged height.
        assert_eq!(frame_cap_h(auto, screen, true, Some(px(700.))), screen);
    }

    #[test]
    fn a_stretched_page_is_rendered_again_but_a_taller_frame_alone_is_not() {
        // A page rendered for a short frame, then the frame grows: it would be stretched.
        assert!(!page_serves((588, 570), (404, 570), (588, 832)));
        // As wide as the box already: only the height grew, nothing to gain.
        assert!(page_serves((588, 570), (588, 832), (588, 1000)));
        // A new scale factor: the same logical box is 1.5 times the pixels.
        assert!(!page_serves((392, 555), (392, 555), (588, 832)));
        // The box the page was rendered for is still the box.
        assert!(page_serves((588, 832), (588, 832), (590, 830)));
    }

    #[test]
    fn cache_keeps_the_most_recent_pages() {
        let mut cache = PdfCache;
        let entry = Entry::new("a.pdf", arke_core::EntryKind::File, 10, None, 0);
        let image = crate::media::to_render_image(arke_core::thumbs::Thumbnail {
            width: 1,
            height: 1,
            rgba: vec![255; 4],
        })
        .unwrap();
        let page = PdfPage {
            image,
            width: 1,
            height: 1,
            pages: 40,
        };
        let key = |n| PdfKey::new(Path::new(r"C:.pdf"), &entry, n, (100, 100));
        for n in 0..30 {
            cache.put(key(n), page.clone());
        }
        assert!(cache.get(&key(0)).is_none(), "oldest pages are dropped");
        assert!(cache.get(&key(19)).is_some());
        // A different size or an edited file is a different page.
        let mut other = key(19);
        other.target = (200, 200);
        assert!(cache.get(&other).is_none());
        other.target = (98, 101);
        assert!(cache.get(&other).is_some(), "a nearly equal box is fine");
        other = key(19);
        other.size = 11;
        assert!(cache.get(&other).is_none());
    }

    /// All tabs share one cache with a byte limit: big pages push older ones out well before the
    /// page count does, and the page just rendered always stays.
    #[test]
    fn cache_holds_at_most_its_bytes() {
        let page = |side: u32| PdfPage {
            image: crate::media::to_render_image(arke_core::thumbs::Thumbnail {
                width: 1,
                height: 1,
                rgba: vec![255; 4],
            })
            .unwrap(),
            width: side,
            height: side,
            pages: 40,
        };
        let entry = Entry::new("big.pdf", arke_core::EntryKind::File, 10, None, 0);
        let key = |n| PdfKey::new(Path::new(r"C:big.pdf"), &entry, n, (100, 100));
        // About 30 MB each: three fit in 96 MB, a fourth pushes the oldest out.
        let (mut one, mut two) = (PdfCache, PdfCache);
        for n in 0..4 {
            one.put(key(n), page(2800));
        }
        assert!(two.get(&key(0)).is_none(), "the oldest went, for every tab");
        assert!(two.get(&key(3)).is_some(), "shared by the tabs");
        // One page bigger than the whole budget is still kept.
        one.put(key(9), page(6000));
        assert!(two.get(&key(9)).is_some());
        assert!(two.get(&key(3)).is_none());
    }
}

#[cfg(test)]
mod svg_guard_tests {
    use super::svg_is_self_contained as ok;

    #[test]
    fn external_images_are_refused() {
        assert!(ok(
            b"<svg><rect/><image href=\"data:image/png;base64,AAAA\"/></svg>"
        ));
        assert!(ok(
            b"<svg><image xlink:href='#other'/><a href=\"https://x\"/></svg>"
        ));
        assert!(!ok(b"<svg><image href=\"C:\\Users\\a\\b.png\"/></svg>"));
        assert!(!ok(b"<svg><image xlink:href = 'photo.png'/></svg>"));
        assert!(!ok(b"<svg><feImage href=\"..\\x.png\"/></svg>"));
        assert!(!ok(b"<svg><image id=\">\" href=\"x.png\"/></svg>"));
        assert!(!ok(b"<svg><image href=\"&h;\"/></svg>"));
        // A namespace prefix is the same tag.
        assert!(!ok(
            b"<svg xmlns:s=\"http://www.w3.org/2000/svg\"><s:image href=\"x.png\"/></svg>"
        ));
        assert!(!ok(b"<svg><svg:feImage href=\"x.png\"/></svg>"));
        assert!(ok(b"<svg><imageset/><s:images href=\"x\"/></svg>"));
    }

    #[test]
    fn only_odd_decodings_are_noted() {
        use arke_core::text::TextEncoding;
        let path = std::path::Path::new(r"C:\a\b.txt");
        assert!(super::decoding_note(path, b"abc", Some(TextEncoding::Utf8)).is_none());
        let (case, line) =
            super::decoding_note(path, &[b'a', 0xA4, 0xA4], Some(TextEncoding::Legacy)).unwrap();
        assert_eq!(case, "ANSI: fallback: system code page decoder");
        assert!(line.contains("decoded as ANSI"));
        assert!(line.contains(r"C:\a\b.txt"));
        let (case, _) = super::decoding_note(path, &[0, 1, 2], None).unwrap();
        assert_eq!(case, "undecodable");
    }

    #[test]
    fn absurdly_many_tags_are_refused() {
        let many = "<g/>".repeat(super::SVG_MAX_TAGS + 1);
        assert!(!ok(format!("<svg>{many}</svg>").as_bytes()));
        assert!(ok(b"<svg><g/></svg>"));
    }
}
