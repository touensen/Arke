// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! PDF pages for the preview pane, rendered by poppler's command line tools when they are
//! installed (`pdfinfo` and `pdftoppm`, in poppler-utils): each in a process of its own, ended
//! past a time limit, so a damaged file can't stall or crash Arke. Without them there are no pages
//! and the pane shows what it shows for a PDF it can't read.
//!
//! And PDFs' thumbnails: the desktop's thumbnailer's (`thumbnailer.rs`, shared with the file
//! manager through the thumbnail cache), else, with none installed for PDFs, the first page
//! rendered here.

use std::path::Path;
use std::process::Command;

use arke_core::thumbs::Thumbnail;

use super::thumbnailer::{self, Outcome, Ran, Scratch, TIMEOUT};
use crate::error::PlatformError;
use crate::types::PdfRender;

/// Largest side rendered, whatever the caller asks for, as on Windows.
const MAX_SIDE: u32 = 4096;

/// Pixel size that fits a `page_w` × `page_h` page (any unit) inside `max`, keeping its aspect
/// ratio. Never 0, never past [`MAX_SIDE`].
fn fit_page(page_w: f32, page_h: f32, max: (u32, u32)) -> (u32, u32) {
    let (mw, mh) = (
        max.0.clamp(1, MAX_SIDE) as f32,
        max.1.clamp(1, MAX_SIDE) as f32,
    );
    let (pw, ph) = (page_w.max(1.), page_h.max(1.));
    let scale = (mw / pw).min(mh / ph);
    let side = |v: f32| ((v * scale).round() as u32).clamp(1, MAX_SIDE);
    (side(pw), side(ph))
}

/// What `pdfinfo` tells of a document and of one of its pages.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Info {
    /// Pages in the document.
    pages: u32,
    /// The page's size in points as it is shown: turned when the page is.
    size: Option<(f32, f32)>,
}

/// `pdfinfo`'s output read: `Pages:`, then `Page size:` and `Page rot:`, or with a page range
/// `Page    3 size:` and `Page    3 rot:` (the first page's only).
fn parse_info(text: &str) -> Info {
    let mut info = Info::default();
    let mut turned = 0_i32;
    let mut sized = false;
    let mut rotated = false;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if key == "Pages" {
            info.pages = value.parse().unwrap_or(0);
        } else if key.starts_with("Page ") && key.ends_with(" size") && !sized {
            sized = true;
            // `595 x 842 pts (A4)`
            let mut words = value.split_whitespace();
            let width = words.next().and_then(|w| w.parse::<f32>().ok());
            let height = words.nth(1).and_then(|h| h.parse::<f32>().ok());
            if let (Some(width), Some(height)) = (width, height) {
                info.size = Some((width, height));
            }
        } else if key.starts_with("Page ") && key.ends_with(" rot") && !rotated {
            rotated = true;
            turned = value.parse().unwrap_or(0);
        }
    }
    if turned.rem_euclid(180) == 90 {
        info.size = info.size.map(|(w, h)| (h, w));
    }
    info
}

/// What `pdfinfo` tells of the document at `path` and of its page `page` (0-based; the first
/// without one). `None` when it can't read it (damaged, protected by a password, a page past
/// the end) or isn't installed.
fn read_info(path: &Path, page: Option<u32>) -> Option<Info> {
    let mut command = Command::new("pdfinfo");
    if let Some(page) = page {
        let n = page.saturating_add(1).to_string();
        command.args(["-f", n.as_str(), "-l", n.as_str()]);
    }
    // Numbers as C writes them, whatever the user's locale.
    command.arg(path).env("LC_ALL", "C");
    match thumbnailer::run(command, TIMEOUT, true) {
        Ran::Exited {
            success: true,
            stdout,
        } => Some(parse_info(&String::from_utf8_lossy(&stdout))),
        _ => None,
    }
}

fn unreadable() -> PlatformError {
    std::io::Error::new(std::io::ErrorKind::InvalidData, "the PDF can't be read").into()
}

/// Whether poppler's tools are installed.
pub fn can_render() -> bool {
    super::apps::find_program("pdftoppm").is_some()
        && super::apps::find_program("pdfinfo").is_some()
}

/// Renders page `page` (0-based; past the end, the last) of the PDF at `path` (absolute) to fit
/// within `max` device pixels, with `pdftoppm`. [`PlatformError::Unsupported`] when poppler's
/// tools aren't installed. Waits for them, up to `TIMEOUT` (8 s) each: background threads only.
pub fn render_page(path: &Path, page: u32, max: (u32, u32)) -> Result<PdfRender, PlatformError> {
    if !path.is_absolute() || !can_render() {
        return Err(PlatformError::Unsupported);
    }
    // A page past the end makes `pdfinfo` fail: then the whole document is read, with the first
    // page's size.
    let asked = read_info(path, Some(page));
    let of_page = asked.is_some();
    let mut info = asked
        .or_else(|| read_info(path, None))
        .ok_or_else(unreadable)?;
    if info.pages == 0 {
        return Err(unreadable());
    }
    let page = page.min(info.pages - 1);
    if !of_page
        && page > 0
        && let Some(last) = read_info(path, Some(page))
    {
        info.size = last.size;
    }
    let scratch = Scratch::new()?;
    let root = scratch.path().join("page");
    let n = page.saturating_add(1).to_string();
    let mut command = Command::new("pdftoppm");
    // The crop box, the part of the page that is shown, which `pdfinfo` gives the size of.
    command.args([
        "-png",
        "-singlefile",
        "-cropbox",
        "-f",
        n.as_str(),
        "-l",
        n.as_str(),
    ]);
    match info.size {
        Some((width, height)) => {
            let (x, y) = fit_page(width, height, max);
            command
                .arg("-scale-to-x")
                .arg(x.to_string())
                .arg("-scale-to-y")
                .arg(y.to_string());
        }
        // The square the box holds.
        None => {
            command
                .arg("-scale-to")
                .arg(max.0.min(max.1).clamp(1, MAX_SIDE).to_string());
        }
    }
    command.arg(path).arg(&root);
    match thumbnailer::run(command, TIMEOUT, false) {
        Ran::Exited { success: true, .. } => {}
        Ran::NotStarted(err) => return Err(err.into()),
        Ran::Exited { .. } | Ran::TimedOut => return Err(unreadable()),
    }
    let png = std::fs::read(root.with_extension("png"))?;
    let decoded = arke_core::thumbs::load_image(&png, image::ImageFormat::Png)
        .map_err(|e| PlatformError::Io(std::io::Error::other(e)))?
        .into_rgba8();
    Ok(PdfRender {
        pages: info.pages,
        image: Thumbnail {
            width: decoded.width(),
            height: decoded.height(),
            rgba: decoded.into_raw(),
        },
    })
}

/// The thumbnail of the PDF at `path`, fitted within `max_side`: the desktop's thumbnailer's for
/// PDFs (Evince's, Papers'...), from the shared cache or made and kept there; with none
/// installed, its first page rendered by poppler's tools. `None` when neither makes one (an
/// encrypted or damaged file). Background threads only.
pub fn thumbnail(path: &Path, max_side: u32) -> Option<Thumbnail> {
    match thumbnailer::thumbnail(path, max_side) {
        Outcome::Picture(picture) => Some(picture),
        Outcome::Nothing => None,
        Outcome::NoThumbnailer => render_page(path, 0, (max_side, max_side))
            .ok()
            .map(|r| r.image),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_fit_the_box() {
        assert_eq!(fit_page(595., 842., (1000, 500)), (353, 500));
        assert_eq!(fit_page(842., 595., (400, 1000)), (400, 283));
        assert_eq!(fit_page(0., 0., (0, 0)), (1, 1));
        assert_eq!(fit_page(10., 20., (100_000, 100_000)), (2048, MAX_SIDE));
    }

    #[test]
    fn pdfinfo_gives_the_count_and_the_page_size() {
        let one = "Title:           Manual: Page one\nPages:           93\nEncrypted:       no\n\
                   Page size:       595 x 842 pts (A4)\nPage rot:        0\nFile size:  1 bytes\n";
        assert_eq!(
            parse_info(one),
            Info {
                pages: 93,
                size: Some((595., 842.)),
            }
        );
        // With a page range; a page turned a quarter shows the other way round.
        let ranged = "Pages:           12\nPage    3 size:  612 x 792 pts (letter)\n\
                      Page    3 rot:   270\n";
        assert_eq!(
            parse_info(ranged),
            Info {
                pages: 12,
                size: Some((792., 612.)),
            }
        );
        assert_eq!(parse_info("garbage"), Info::default());
    }
}
