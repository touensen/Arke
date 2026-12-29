// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Image thumbnails, decoded with the `image` crate on a background thread. Windows
//! thumbnail providers are not used since they are third-party shell extensions.
//! Local disks only; the caller decides.

use std::io::Cursor;

use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};

use crate::exif::PhotoInfo;

/// Longest thumbnail side in pixels when nothing asks for a particular size (drag images). The
/// grid asks for [`source_size`] of its current icon size instead.
pub const THUMBNAIL_SIZE: u32 = 192;

/// Sizes thumbnails are decoded at. A few fixed steps rather than the exact pixel size, so
/// switching icon sizes or moving between monitors reuses what is cached, and every step is at
/// least as large as what it is drawn at.
pub const SOURCE_SIZES: [u32; 6] = [96, 128, 192, 256, 384, 512];

/// Decode size for a thumbnail drawn `logical` pixels wide on a display scaled by `scale`: the
/// smallest of [`SOURCE_SIZES`] that covers the physical size, so it stays sharp on high DPI.
pub fn source_size(logical: f32, scale: f32) -> u32 {
    let physical = (logical * scale.max(1.)).ceil();
    SOURCE_SIZES
        .into_iter()
        .find(|&s| f64::from(s) >= f64::from(physical))
        .unwrap_or(SOURCE_SIZES[SOURCE_SIZES.len() - 1])
}

/// Decode allocation cap, to reject tiny files that expand into huge images (malicious or corrupt).
const MAX_DECODE_ALLOC: u64 = 512 * 1024 * 1024;

/// Why an image could not be decoded. Display is the `image` crate's message.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// Reading the header to detect the format failed.
    #[error("{source}")]
    Sniff {
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },
    /// Unknown format, or the decoder could not be set up (bad header, size over the limit).
    #[error("{source}")]
    Format {
        /// Underlying error.
        #[source]
        source: image::ImageError,
    },
    /// The pixel data could not be decoded (truncated or corrupt).
    #[error("{source}")]
    Pixels {
        /// Underlying error.
        #[source]
        source: image::ImageError,
    },
    /// The decoded image would take more memory than [`MAX_DECODE_ALLOC`] allows.
    #[error("the image decodes to {bytes} bytes, over the decode limit")]
    TooLarge {
        /// Size of the decoded pixels.
        bytes: u64,
    },
}

/// Decoded, downscaled image ready for display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thumbnail {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// RGBA8, straight alpha, rows top to bottom.
    pub rgba: Vec<u8>,
}

impl Thumbnail {
    /// Whether the pixel buffer is as long as the size says.
    fn is_whole(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.rgba.len() as u64 == u64::from(self.width) * u64::from(self.height) * 4
    }

    /// The box (x, y, width, height) around the visible pixels, if any.
    #[must_use]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "inside a picture whose sides are u32"
    )]
    pub fn content_box(&self) -> Option<(u32, u32, u32, u32)> {
        if !self.is_whole() {
            return None;
        }
        let width = self.width as usize;
        let mut bounds: Option<(usize, usize, usize, usize)> = None;
        for (i, p) in self.rgba.as_chunks::<4>().0.iter().enumerate() {
            if p[3] == 0 {
                continue;
            }
            let (x, y) = (i % width, i / width);
            bounds = Some(match bounds {
                None => (x, y, x, y),
                Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
            });
        }
        let (x0, y0, x1, y1) = bounds?;
        Some((
            x0 as u32,
            y0 as u32,
            (x1 - x0 + 1) as u32,
            (y1 - y0 + 1) as u32,
        ))
    }

    /// Whether an icon's picture covers most of its bitmap. One that exists only at small sizes
    /// comes placed in a corner or the middle of a bigger bitmap, and is not to be drawn as if it
    /// were that big.
    #[must_use]
    pub fn fills_canvas(&self) -> bool {
        const PERCENT: u64 = 60;
        self.content_box().is_some_and(|(_, _, w, h)| {
            u64::from(w.max(h)) * 100 >= u64::from(self.width.max(self.height)) * PERCENT
        })
    }

    /// Draws `overlay` (RGBA, straight alpha) over the bottom-left square of this picture, `side`
    /// pixels wide (at most the whole picture), stretched or shrunk to it: each pixel takes the
    /// average of the overlay pixels it covers, weighted by their alpha, so the edges of a 256 px
    /// overlay stay smooth at 64 px. For the shortcut arrow on a link's icon
    /// ([`link_overlay_side`]). Does nothing when either picture is empty or its buffer is the
    /// wrong length.
    pub fn draw_overlay(&mut self, overlay: &Self, side: u32) {
        if !self.is_whole() || !overlay.is_whole() {
            return;
        }
        let width = self.width as usize;
        let side = side.max(1) as usize;
        let (w, h) = (width.min(side), (self.height as usize).min(side));
        let top = self.height as usize - h;
        let (ow, oh) = (overlay.width as usize, overlay.height as usize);
        for y in 0..h {
            let (y0, y1) = (y * oh / h, ((y + 1) * oh / h).max(y * oh / h + 1).min(oh));
            for x in 0..w {
                let (x0, x1) = (x * ow / w, ((x + 1) * ow / w).max(x * ow / w + 1).min(ow));
                // Sums of alpha and of colour times alpha over the covered overlay pixels.
                let (mut alpha, mut red, mut green, mut blue) = (0u64, 0u64, 0u64, 0u64);
                for oy in y0..y1 {
                    for p in overlay.rgba[(oy * ow + x0) * 4..(oy * ow + x1) * 4]
                        .as_chunks::<4>()
                        .0
                    {
                        let a = u64::from(p[3]);
                        alpha += a;
                        red += u64::from(p[0]) * a;
                        green += u64::from(p[1]) * a;
                        blue += u64::from(p[2]) * a;
                    }
                }
                let count = ((y1 - y0) * (x1 - x0)) as u64;
                let top_a = alpha / count;
                if top_a == 0 {
                    continue;
                }
                // The overlay's colour times its alpha, 0 to 255 * 255.
                let ink = [red, green, blue].map(|c| c / count);
                let at = ((top + y) * width + x) * 4;
                let px = &mut self.rgba[at..at + 4];
                let base_a = u64::from(px[3]);
                let keep = 255 - top_a;
                let out_a = top_a + base_a * keep / 255;
                for (c, over) in px[..3].iter_mut().zip(ink) {
                    let under = u64::from(*c) * base_a;
                    let weighted = over + under * keep / 255;
                    *c = u8::try_from((weighted / out_a).min(255)).unwrap_or(255);
                }
                px[3] = u8::try_from(out_a.min(255)).unwrap_or(255);
            }
        }
    }
}

/// How wide Windows' shortcut overlay is drawn on an icon drawn `icon` wide, both in pixels at
/// 100% (#851). The arrow takes up the overlay's bottom-left two fifths. As File Explorer has it:
/// a small icon's overlay is the icon's size, a medium icon's (48) is 32, and from large icons
/// (96) up it stays 48, so the arrow doesn't grow with the picture.
pub fn link_overlay_side(icon: f32) -> f32 {
    icon.min(24. + (icon - 24.) / 3.).min(48.)
}

/// Photo for the preview: downscaled image, original size (after EXIF rotation), capture info.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Photo {
    /// Downscaled, upright image for display.
    pub image: Thumbnail,
    /// Original width in pixels, after EXIF rotation.
    pub width: u32,
    /// Original height in pixels, after EXIF rotation.
    pub height: u32,
    /// Capture info from EXIF; `None` if there is none.
    pub info: Option<PhotoInfo>,
}

/// Thumbnail from file content (format sniffed from content, not extension). Phone photos are
/// rotated upright per EXIF.
pub fn decode_thumbnail(bytes: &[u8], max_side: u32) -> Result<Thumbnail, DecodeError> {
    decode_photo(bytes, max_side).map(|p| p.image)
}

/// Decodes a whole picture of a known format that Arke or Windows made. For the user's own files
/// use [`decode_photo`], which limits memory.
///
/// The other crates call this rather than the `image` crate: each crate that decodes a picture
/// gets its own copy of every decoder in the exe, and the linker can't tell they are the same.
/// `clippy.toml` holds them to it.
#[inline(never)]
#[expect(clippy::disallowed_methods, reason = "the one copy the others share")]
pub fn load_image(bytes: &[u8], format: ImageFormat) -> image::ImageResult<DynamicImage> {
    image::load_from_memory_with_format(bytes, format)
}

/// [`load_image`] for a picture whose format is read from its first bytes.
pub fn load_any_image(bytes: &[u8]) -> image::ImageResult<DynamicImage> {
    load_image(bytes, image::guess_format(bytes)?)
}

/// `image` as the bytes of a PNG file. Not `write_to`, which builds the encoder of every format
/// into the exe, once more for each crate that calls it.
pub fn to_png(image: &image::RgbaImage) -> image::ImageResult<Vec<u8>> {
    let mut png = Vec::new();
    image.write_with_encoder(image::codecs::png::PngEncoder::new(&mut png))?;
    Ok(png)
}

/// A cursor file (`.cur`) has the layout of an icon file (`.ico`); only the type field in the
/// header differs (2 against 1), and the `image` crate's ICO decoder wants 1. A cursor gets a copy
/// with the type changed; anything else is borrowed as it is, so other formats pay nothing.
fn cur_as_ico(bytes: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if bytes.len() > 6 && bytes[..4] == [0, 0, 2, 0] {
        let mut ico = bytes.to_vec();
        ico[2] = 1;
        std::borrow::Cow::Owned(ico)
    } else {
        std::borrow::Cow::Borrowed(bytes)
    }
}

/// Like [`decode_thumbnail`], plus original size and capture info for the preview pane.
///
/// Memory stays low however big the image: a JPEG is decoded straight at a reduced size where
/// that still covers `max_side`, and the image is shrunk before it is turned upright, so no
/// second full-size copy is made. What must be decoded at full size and is big takes turns with
/// other such decodes (thumbnail threads run side by side).
pub fn decode_photo(bytes: &[u8], max_side: u32) -> Result<Photo, DecodeError> {
    decode_photo_with(bytes, max_side, None)
}

/// [`decode_photo`], turned by `fallback` (an EXIF orientation, 1 to 8) when the picture doesn't
/// say how itself: a camera's raw file says how its preview is to be turned (#333).
pub fn decode_photo_with(
    bytes: &[u8],
    max_side: u32,
    fallback: Option<u16>,
) -> Result<Photo, DecodeError> {
    decode_sized(bytes, &|_, _| max_side, fallback)
}

/// A picture that is to cover `area` (width and height in pixels), cut off where it is longer:
/// upright, the first frame of an animation, and no larger than that takes. Never enlarged.
pub fn decode_cover(bytes: &[u8], area: (u32, u32)) -> Result<Thumbnail, DecodeError> {
    decode_sized(bytes, &|w, h| cover_side((w, h), area), None).map(|photo| photo.image)
}

/// The longest side of a picture of `size` made just large enough to cover `area`.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "at most the picture's own side"
)]
fn cover_side(size: (u32, u32), area: (u32, u32)) -> u32 {
    let share = |of: u32, side: u32| f64::from(of) / f64::from(side.max(1));
    let scale = share(area.0, size.0).max(share(area.1, size.1)).min(1.);
    (f64::from(size.0.max(size.1)) * scale).ceil().max(1.) as u32
}

/// [`decode_photo_with`], its longest side at most what `side` makes of the upright picture's width
/// and height.
fn decode_sized(
    bytes: &[u8],
    side: &dyn Fn(u32, u32) -> u32,
    fallback: Option<u16>,
) -> Result<Photo, DecodeError> {
    let patched = cur_as_ico(bytes);
    let bytes: &[u8] = &patched;
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|source| DecodeError::Sniff { source })?;
    let format = reader.format();
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    let mut decoder = reader
        .into_decoder()
        .map_err(|source| DecodeError::Format { source })?;
    let orientation = decoder
        .orientation()
        .ok()
        .filter(|o| *o != Orientation::NoTransforms)
        .or_else(|| {
            fallback
                .and_then(|v| u8::try_from(v).ok())
                .and_then(Orientation::from_exif)
        });
    let info = decoder
        .exif_metadata()
        .ok()
        .flatten()
        .and_then(|raw| crate::exif::parse(&raw));
    let (raw_width, raw_height) = decoder.dimensions();
    let (width, height) = if orientation.is_some_and(turns_sideways) {
        (raw_height, raw_width)
    } else {
        (raw_width, raw_height)
    };
    let max_side = side(width, height);
    let scaled = (format == Some(ImageFormat::Jpeg)
        && (raw_width > max_side || raw_height > max_side))
        .then(|| jpeg_scaled(bytes, raw_width, raw_height, max_side))
        .flatten();
    let mut small = if let Some(image) = scaled {
        fit(image, max_side)
    } else {
        let bytes = decoder.total_bytes();
        if bytes > MAX_DECODE_ALLOC {
            return Err(DecodeError::TooLarge { bytes });
        }
        let big = bytes > BIG_DECODE;
        let _turn = big.then(|| BIG_DECODES.lock());
        #[cfg(test)]
        let _probe = big.then(probe::enter);
        let image =
            DynamicImage::from_decoder(decoder).map_err(|source| DecodeError::Pixels { source })?;
        // Shrunk before the turn ends, so only one full-size image is held at a time.
        fit(image, max_side)
    };
    if let Some(orientation) = orientation {
        small.apply_orientation(orientation);
    }
    let rgba = small.to_rgba8();
    Ok(Photo {
        image: Thumbnail {
            width: rgba.width(),
            height: rgba.height(),
            rgba: rgba.into_raw(),
        },
        width,
        height,
        info,
    })
}

/// How much of a picture file [`picture_thumbnail`] reads first: a JPEG's EXIF block, which holds
/// its preview, is one segment of at most 64 KB at the file's start, and the frame header giving
/// the photo's size most often follows within this.
pub const PICTURE_HEAD: u64 = 128 * 1024;

/// JPEG segments walked through looking for the EXIF block.
const MAX_SEGMENTS: usize = 32;

/// A picture file's thumbnail within `max_side`, reading as little of the file as it can: its
/// first [`PICTURE_HEAD`] bytes, which are all of a small file, and in a bigger JPEG hold the
/// preview its EXIF block carries ([`exif_preview`]); the whole file only when that preview is no
/// use. Both reads are made in one hold of `turn` when there is one, so reads of a spinning disk
/// take turns without another file's read coming between a file's two (a seek away and back);
/// decoding happens after it. With `keep` (a file on the network) the rest after the head is read
/// in growing pieces, and stops with [`std::io::ErrorKind::Interrupted`] once `keep` says the
/// thumbnail is no longer wanted ([`crate::fs::read_rest`]): a big photo on a slow network isn't
/// read to the end after its row scrolled away. Without it (a local disk) the whole file is read
/// in one go, as fast as the disk gives it. `Err` when the file can't be read, `Ok(Err)` when it
/// doesn't decode. Background thread.
pub fn picture_thumbnail(
    fs: &dyn crate::Fs,
    path: &std::path::Path,
    max_side: u32,
    turn: Option<&parking_lot::Mutex<()>>,
    keep: Option<&dyn Fn() -> bool>,
) -> std::io::Result<Result<Thumbnail, DecodeError>> {
    let max = crate::filetype::MAX_THUMBNAIL_SOURCE;
    let read_whole = |head: Vec<u8>| match keep {
        Some(keep) => crate::fs::read_rest(fs, path, head, max, keep),
        None => fs.read(path, max),
    };
    // Shorter than asked for: the head is the whole file.
    let is_whole = |head: &[u8]| (head.len() as u64) < PICTURE_HEAD;
    let (head, whole) = {
        let _turn = turn.map(parking_lot::Mutex::lock);
        let head = fs.read_head(path, PICTURE_HEAD)?;
        if is_whole(&head) || preview_of(&head, max_side).is_some() {
            (head, None)
        } else {
            // Over the network the head goes on as the file's start, not read again.
            (Vec::new(), Some(read_whole(head)?))
        }
    };
    let bytes = match whole {
        Some(bytes) => bytes,
        // A small file is decoded itself, its preview being no quicker to read.
        None if is_whole(&head) => head,
        None => {
            if let Some(thumb) = exif_preview(&head, max_side) {
                return Ok(Ok(thumb));
            }
            // The preview didn't decode after all: the photo itself.
            let _turn = turn.map(parking_lot::Mutex::lock);
            read_whole(head)?
        }
    };
    Ok(decode_thumbnail(&bytes, max_side))
}

/// The thumbnail within `max_side` made from the preview a JPEG's EXIF block carries (about 160 px
/// from phones and cameras), from the file's first bytes `head`. Nothing is lost by it: it is used
/// only when it is at least `max_side` on its long side, no bigger than the photo, and has the
/// photo's shape to the pixel; or, where a camera put a 16:9 photo's preview in a 4:3 frame with
/// black bars, when the picture between the bars is (bars of any other colour: not used). It is
/// turned upright as the photo is. `None` when `head` isn't the start of a JPEG or
/// holds no such preview: the photo itself is decoded then.
pub fn exif_preview(head: &[u8], max_side: u32) -> Option<Thumbnail> {
    let found = preview_of(head, max_side)?;
    let Some(content) = found.letterboxed else {
        return decode_photo_with(found.jpeg, max_side, found.orientation)
            .ok()
            .map(|photo| photo.image);
    };
    // Decoded at its own size, unturned: the bars are cut off first.
    let whole = decode_photo_with(found.jpeg, u32::MAX, None).ok()?.image;
    let cropped = unbarred(&whole, content)?;
    let image = image::RgbaImage::from_raw(cropped.width, cropped.height, cropped.rgba)?;
    let mut small = fit(DynamicImage::ImageRgba8(image), max_side);
    if let Some(orientation) = found
        .orientation
        .and_then(|v| u8::try_from(v).ok())
        .and_then(Orientation::from_exif)
    {
        small.apply_orientation(orientation);
    }
    let rgba = small.to_rgba8();
    Some(Thumbnail {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}

/// [`exif_preview`] at the preview's own size (less its bars, when it has any), neither shrunk nor
/// enlarged: what can stand in, drawn bigger, for a thumbnail bigger than the preview while the
/// photo is read whole. `None` when `head` holds no preview [`exif_preview`] would use.
pub fn exif_preview_unscaled(head: &[u8]) -> Option<Thumbnail> {
    let found = preview_of(head, 1)?;
    let side = if let Some((_, _, width, height)) = found.letterboxed {
        width.max(height)
    } else {
        let frame = frame_of(found.jpeg)?;
        frame.width.max(frame.height)
    };
    exif_preview(head, side)
}

/// An EXIF preview [`exif_preview`] can make the thumbnail from.
struct Preview<'a> {
    /// The preview's JPEG.
    jpeg: &'a [u8],
    /// The photo's EXIF orientation.
    orientation: Option<u16>,
    /// Where the picture is in a preview of another shape than the photo's, with bars around it
    /// (`x`, `y`, width, height, in the preview's pixels before turning): a camera that makes
    /// every preview 4:3 puts a 16:9 photo's between black bars. `None`: the whole preview.
    letterboxed: Option<(u32, u32, u32, u32)>,
}

/// The preview [`exif_preview`] decodes. Only parses: whether a letterboxed one's bars are black
/// is seen once it is decoded.
fn preview_of(head: &[u8], max_side: u32) -> Option<Preview<'_>> {
    if !head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return None;
    }
    let exif = jpeg_exif(head)?;
    let jpeg = crate::exif::preview_jpeg(exif)?;
    let preview = frame_of(jpeg)?;
    if !preview.viewable() || preview.width.max(preview.height) < max_side {
        return None;
    }
    let summary = crate::exif::summary(exif);
    // The photo's frame header where the head reaches it, else the pixel size EXIF gives.
    let photo = frame_of(head)
        .map(|frame| (frame.width, frame.height))
        .or_else(|| summary.and_then(|s| s.size))?;
    let size = (preview.width, preview.height);
    let letterboxed = if same_shape(size, photo) {
        None
    } else {
        let content = letterbox(size, photo)?;
        // Cut down, it must still cover the size asked for.
        if content.2.max(content.3) < max_side {
            return None;
        }
        Some(content)
    };
    Some(Preview {
        jpeg,
        orientation: summary.and_then(|s| s.orientation),
        letterboxed,
    })
}

/// Bars narrower than this on either side are rounding, not a letterbox ([`same_shape`]).
const MIN_BAR: u32 = 2;

/// Where a `photo` sized picture is in a `preview` of another shape when it is fitted into it and
/// centered, as cameras do: (`x`, `y`, width, height). `None` when the bars it leaves would be
/// thinner than [`MIN_BAR`], or the photo is smaller than the preview.
fn letterbox(preview: (u32, u32), photo: (u32, u32)) -> Option<(u32, u32, u32, u32)> {
    let (w, h) = (u64::from(preview.0), u64::from(preview.1));
    let (photo_w, photo_h) = (u64::from(photo.0), u64::from(photo.1));
    if photo_w.max(photo_h) < w.max(h) || photo_w == 0 || photo_h == 0 {
        return None;
    }
    let (content_w, content_h) = if photo_w * h > photo_h * w {
        // Wider than the preview: bars above and below.
        (w, (w * photo_h + photo_w / 2) / photo_w)
    } else {
        (((h * photo_w + photo_h / 2) / photo_h), h)
    };
    let (bar_x, bar_y) = ((w - content_w) / 2, (h - content_h) / 2);
    if bar_x.max(bar_y) < u64::from(MIN_BAR) || content_w == 0 || content_h == 0 {
        return None;
    }
    let small = |v: u64| u32::try_from(v).ok();
    Some((
        small(bar_x)?,
        small(bar_y)?,
        small(content_w)?,
        small(content_h)?,
    ))
}

/// The part `content` (`x`, `y`, width, height) of a letterboxed preview, when what is around it
/// is black bars; `None` when it isn't (a camera that cut the photo to the preview's shape
/// instead), so the photo itself is decoded.
fn unbarred(preview: &Thumbnail, content: (u32, u32, u32, u32)) -> Option<Thumbnail> {
    let (x, y, w, h) = content;
    if !preview.is_whole() || x + w > preview.width || y + h > preview.height {
        return None;
    }
    let pixel = |px: u32, py: u32| {
        let at = ((py as usize) * (preview.width as usize) + px as usize) * 4;
        preview.rgba.get(at..at + 3)
    };
    // The bars, less the row or column next to the picture, which JPEG blurs into them.
    let inside = |px: u32, py: u32| px + 1 >= x && px <= x + w && py + 1 >= y && py <= y + h;
    let (mut bar, mut dark) = (0u32, 0u32);
    for py in 0..preview.height {
        for px in 0..preview.width {
            if inside(px, py) {
                continue;
            }
            bar += 1;
            if pixel(px, py)?.iter().all(|&c| c <= BAR_DARK) {
                dark += 1;
            }
        }
    }
    // Nearly all of them: JPEG noise lifts a few.
    if bar == 0 || u64::from(dark) * 100 < u64::from(bar) * 98 {
        return None;
    }
    let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for py in y..y + h {
        let start = ((py as usize) * (preview.width as usize) + x as usize) * 4;
        rgba.extend_from_slice(preview.rgba.get(start..start + (w as usize) * 4)?);
    }
    Some(Thumbnail {
        width: w,
        height: h,
        rgba,
    })
}

/// The brightest a letterbox bar's pixel is, in each channel.
const BAR_DARK: u8 = 40;

/// The frame header of the JPEG `bytes` start with, when they reach it and it has a size.
fn frame_of(bytes: &[u8]) -> Option<crate::photo_header::JpegInfo> {
    let info = crate::photo_header::jpeg_info(&mut Cursor::new(bytes), 0, bytes.len() as u64)?;
    (info.width > 0 && info.height > 0).then_some(info)
}

/// The EXIF block (from its `Exif\0\0` on) among the segments before a JPEG's frame header, when
/// `head` holds all of it.
fn jpeg_exif(head: &[u8]) -> Option<&[u8]> {
    let mut at = 2usize;
    for _ in 0..MAX_SEGMENTS {
        let &[0xFF, marker] = head.get(at..at + 2)? else {
            return None;
        };
        match marker {
            // Fill bytes before a marker.
            0xFF => {
                at += 1;
                continue;
            }
            // Markers without a length.
            0x01 | 0xD0..=0xD7 => {
                at += 2;
                continue;
            }
            // The image data or its end, or a frame header: past where EXIF goes.
            0xD9 | 0xDA | 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return None,
            _ => {}
        }
        let len = usize::from(u16::from_be_bytes([*head.get(at + 2)?, *head.get(at + 3)?]));
        if len < 2 {
            return None;
        }
        if marker == 0xE1 {
            let body = head.get(at + 4..at + 2 + len)?;
            if body.starts_with(b"Exif\0\0") {
                return Some(body);
            }
        }
        at += 2 + len;
    }
    None
}

/// Whether a picture `preview` pixels in size shows all of one `photo` pixels in size, shrunk:
/// the same shape to within a pixel of the preview's (its sides are rounded when it is made), and
/// no bigger.
fn same_shape(preview: (u32, u32), photo: (u32, u32)) -> bool {
    let (w, h) = (u64::from(preview.0), u64::from(preview.1));
    let (photo_w, photo_h) = (u64::from(photo.0), u64::from(photo.1));
    let long = photo_w.max(photo_h);
    w > 0 && h > 0 && w.max(h) <= long && (w * photo_h).abs_diff(h * photo_w) <= long
}

/// How much of the start of an Illustrator file is searched for its XMP thumbnail: Illustrator
/// writes the metadata among the first objects, and most files are smaller than this anyway.
pub const DESIGN_HEAD: u64 = 8 * 1024 * 1024;

/// The thumbnail a design file carries (#365; an EPUB's cover, #748), fitted within `max_side`: Photoshop's from its
/// image resources (a few small reads at the start, whatever the file's size), Illustrator's from
/// the XMP in the first [`DESIGN_HEAD`] bytes. `None` when it carries none or it doesn't decode.
/// Background thread.
pub fn design_thumbnail(
    fs: &dyn crate::Fs,
    path: &std::path::Path,
    design: crate::filetype::DesignFile,
    max_side: u32,
) -> Option<Thumbnail> {
    let embedded = match design {
        crate::filetype::DesignFile::Photoshop => {
            let mut reader = fs.open(path).ok()?;
            crate::design::psd_thumbnail(&mut reader)?
        }
        crate::filetype::DesignFile::Epub => crate::epub::epub_cover(fs.open(path).ok()?)?,
        crate::filetype::DesignFile::Illustrator => {
            crate::design::xmp_thumbnail(&fs.read_head(path, DESIGN_HEAD).ok()?)?
        }
    };
    embedded_thumbnail(&embedded, max_side)
}

/// A camera raw file's own preview (#333) as a photo for the preview pane and Quick Look: the
/// picture it carries ([`crate::raw`]), fitted within `max_side` and turned as the raw file says,
/// with the raw file's size and capture info where it gives them. Reads only the file's start
/// and the preview itself. `None` when it carries none this can show. Background thread.
pub fn raw_photo(fs: &dyn crate::Fs, path: &std::path::Path, max_side: u32) -> Option<Photo> {
    let mut file = fs.open(path).ok()?;
    let preview = crate::raw::embedded_preview(&mut *file)?;
    let mut photo = decode_photo_with(&preview.picture, max_side, preview.orientation).ok()?;
    let sideways = matches!(preview.orientation, Some(5..=8));
    if let Some((w, h)) = preview.size {
        (photo.width, photo.height) = if sideways { (h, w) } else { (w, h) };
    }
    if preview.info.is_some() {
        photo.info = preview.info;
    }
    Some(photo)
}

/// A camera raw file's thumbnail: [`raw_photo`]'s picture. Background thread.
pub fn raw_thumbnail(
    fs: &dyn crate::Fs,
    path: &std::path::Path,
    max_side: u32,
) -> Option<Thumbnail> {
    raw_photo(fs, path, max_side).map(|photo| photo.image)
}

/// An embedded JPEG decoded and fitted within `max_side`, red and blue put back where they were
/// swapped.
fn embedded_thumbnail(embedded: &crate::design::Embedded, max_side: u32) -> Option<Thumbnail> {
    let mut thumb = decode_thumbnail(&embedded.jpeg, max_side).ok()?;
    if embedded.bgr {
        for p in thumb.rgba.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
        }
    }
    Some(thumb)
}

/// `image` shrunk to fit in `max_side` × `max_side`; never enlarged.
fn fit(image: DynamicImage, max_side: u32) -> DynamicImage {
    // thumbnail() uses a faster downscaler than resize(), better for many thumbnails.
    if image.width() > max_side || image.height() > max_side {
        image.thumbnail(max_side, max_side)
    } else {
        image
    }
}

/// An orientation that swaps width and height.
const fn turns_sideways(orientation: Orientation) -> bool {
    matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

/// A `width`×`height` JPEG decoded at 1/2, 1/4 or 1/8 of its size (scaled in the DCT, so the
/// full-size pixels never exist), the smallest of those that still covers the thumbnail fitting
/// `max_side`. `None` when no reduction covers it, or that decoder can't (CMYK, 12-bit, or a
/// file it rejects); the full-size decoder does it then.
fn jpeg_scaled(bytes: &[u8], width: u32, height: u32, max_side: u32) -> Option<DynamicImage> {
    let fit = f64::from(max_side) / f64::from(width.max(height));
    let want = |side: u32| ((f64::from(side) * fit).ceil() as u16).max(1);
    let mut decoder = jpeg_decoder::Decoder::new(bytes);
    decoder.set_max_decoding_buffer_size(MAX_DECODE_ALLOC as usize);
    decoder.read_info().ok()?;
    let (w, h) = decoder.scale(want(width), want(height)).ok()?;
    // Not reduced at all: the usual decoder is faster for that.
    if u32::from(w) >= width {
        return None;
    }
    let pixels = decoder.decode().ok()?;
    let (w, h) = (u32::from(w), u32::from(h));
    match decoder.info()?.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => {
            image::RgbImage::from_raw(w, h, pixels).map(DynamicImage::ImageRgb8)
        }
        jpeg_decoder::PixelFormat::L8 => {
            image::GrayImage::from_raw(w, h, pixels).map(DynamicImage::ImageLuma8)
        }
        _ => None,
    }
}

/// Full-size decodes at least this large (decoded bytes, about 8 megapixels of RGB) take turns.
const BIG_DECODE: u64 = 24 * 1024 * 1024;

/// Held by a big full-size decode, until its image is shrunk.
static BIG_DECODES: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// Counts full-size decodes of big images running at once (tests check they take turns).
#[cfg(test)]
mod probe {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NOW: AtomicUsize = AtomicUsize::new(0);
    pub(super) static MOST: AtomicUsize = AtomicUsize::new(0);

    pub(super) struct Running;

    pub(super) fn enter() -> Running {
        let now = NOW.fetch_add(1, Ordering::SeqCst) + 1;
        MOST.fetch_max(now, Ordering::SeqCst);
        Running
    }

    impl Drop for Running {
        fn drop(&mut self) {
            NOW.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgba, RgbaImage};

    /// Tests that decode big images take turns, so the allocation peak measured is one test's.
    static BIG: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

    fn solid(side: u32, rgba: [u8; 4]) -> Thumbnail {
        Thumbnail {
            width: side,
            height: side,
            rgba: rgba.repeat((side * side) as usize),
        }
    }

    #[test]
    fn a_picture_that_covers_an_area_is_no_larger_than_that() {
        // Wider and taller than the area, the same shape, one side already short, all smaller.
        for (size, area, longest) in [
            ((6000, 3000), (1920, 1080), 2160),
            ((3000, 6000), (1920, 1080), 3840),
            ((3840, 2160), (1920, 1080), 1920),
            ((10_000, 900), (1920, 1080), 10_000),
            ((40, 20), (1920, 1080), 40),
        ] {
            assert_eq!(cover_side(size, area), longest, "{size:?} over {area:?}");
        }
        let mut png = Cursor::new(Vec::new());
        RgbaImage::from_pixel(400, 100, Rgba([9, 9, 9, 255]))
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let picture = decode_cover(&png.into_inner(), (60, 50)).unwrap();
        assert_eq!((picture.width, picture.height), (200, 50));
    }

    #[test]
    fn an_overlay_covers_only_its_own_corner_at_any_size() {
        // An 8 px overlay, opaque blue in its bottom-left quarter, over a 4 px red icon.
        let mut arrow = solid(8, [0; 4]);
        for y in 4..8usize {
            for x in 0..4usize {
                let at = (y * 8 + x) * 4;
                arrow.rgba[at..at + 4].copy_from_slice(&[0, 0, 255, 255]);
            }
        }
        let mut icon = solid(4, [255, 0, 0, 255]);
        // In the bottom-left half: the arrow is that half's bottom-left quarter, one pixel.
        let mut small = icon.clone();
        small.draw_overlay(&arrow, 2);
        let drawn = |t: &Thumbnail| -> Vec<usize> {
            let pixels = t.rgba.as_chunks::<4>().0.iter().enumerate();
            pixels.filter(|(_, p)| p[2] > 0).map(|(i, _)| i).collect()
        };
        assert_eq!(drawn(&small), [12]);
        icon.draw_overlay(&arrow, 4);
        let pixel = |x: usize, y: usize| icon.rgba[(y * 4 + x) * 4..(y * 4 + x) * 4 + 4].to_vec();
        for (x, y) in [(0, 2), (1, 2), (0, 3), (1, 3)] {
            assert_eq!(pixel(x, y), [0, 0, 255, 255], "arrow at {x},{y}");
        }
        for (x, y) in [(0, 0), (3, 0), (2, 2), (3, 3), (1, 1)] {
            assert_eq!(pixel(x, y), [255, 0, 0, 255], "icon at {x},{y}");
        }
    }

    #[test]
    fn a_half_clear_overlay_blends_and_a_clear_one_changes_nothing() {
        let mut icon = solid(2, [200, 200, 200, 255]);
        icon.draw_overlay(&solid(2, [0, 0, 0, 0]), 2);
        assert_eq!(icon, solid(2, [200, 200, 200, 255]));
        icon.draw_overlay(&solid(2, [0, 0, 0, 128]), 2);
        let [r, g, b, a] = [icon.rgba[0], icon.rgba[1], icon.rgba[2], icon.rgba[3]];
        assert_eq!((r, g, b, a), (r, r, r, 255));
        assert!((98..=102).contains(&r), "about half as dark: {r}");
    }

    #[test]
    fn an_overlay_over_a_clear_icon_keeps_its_colour() {
        let mut icon = solid(2, [0; 4]);
        icon.draw_overlay(&solid(2, [10, 20, 30, 128]), 9);
        assert_eq!(&icon.rgba[..4], &[10, 20, 30, 128]);
    }

    #[test]
    fn the_shortcut_overlay_stops_growing_with_the_icon() {
        let sides = [16., 24., 48., 96., 256.].map(link_overlay_side);
        assert_eq!(sides, [16., 24., 32., 48., 48.]);
    }

    #[test]
    fn a_broken_overlay_is_ignored() {
        let mut icon = solid(2, [1, 2, 3, 255]);
        let broken = Thumbnail {
            width: 4,
            height: 4,
            rgba: vec![9; 8],
        };
        icon.draw_overlay(&broken, 2);
        assert_eq!(icon, solid(2, [1, 2, 3, 255]));
    }

    /// A `w`×`h` JPEG of a gradient, with an EXIF orientation when given.
    fn jpeg_bytes(w: u32, h: u32, orientation: Option<u16>) -> Vec<u8> {
        use image::codecs::jpeg::JpegEncoder;
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8])
        });
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, 80)
            .encode_image(&img)
            .unwrap();
        let Some(orientation) = orientation else {
            return jpeg;
        };
        // APP1 with a little-endian TIFF holding only IFD0's orientation.
        let mut tiff = b"II*\0\x08\0\0\0".to_vec();
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x0112u16.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&orientation.to_le_bytes());
        tiff.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend(tiff);
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
        out.extend_from_slice(&u16::try_from(app1.len() + 2).unwrap().to_be_bytes());
        out.extend(app1);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    /// A portrait phone photo (landscape pixels, EXIF says turn it): the thumbnail comes out
    /// upright, and decoding it never holds anything near the full-size image.
    #[test]
    fn a_large_portrait_photo_is_shrunk_before_it_is_turned() {
        let _turn = BIG.lock();
        let bytes = jpeg_bytes(4000, 3000, Some(6));
        let full = 4000 * 3000 * 3;
        let (photo, peak) = crate::alloc_peak::during(|| decode_photo(&bytes, 512).unwrap());
        assert_eq!((photo.width, photo.height), (3000, 4000), "upright size");
        assert_eq!((photo.image.width, photo.image.height), (384, 512));
        // Half the full image: a full-size decode holds all of it at least, while the counter,
        // which counts the whole process, also takes in what the test harness's other threads
        // allocate meanwhile (8 to 12 MB measured on CI's runners against a quarter, 8.5 MB).
        assert!(
            peak < full / 2,
            "peak {} MB while decoding a {} MB image",
            peak >> 20,
            full >> 20
        );
    }

    /// A big JPEG is decoded at a quarter of its size here, the smallest reduction that still
    /// covers a 512 px thumbnail.
    #[test]
    fn large_jpegs_decode_at_a_reduced_size() {
        let _turn = BIG.lock();
        let bytes = jpeg_bytes(4000, 3000, Some(6));
        let image = jpeg_scaled(&bytes, 4000, 3000, 512).expect("a reduced decode");
        assert_eq!((image.width(), image.height()), (1000, 750));
    }

    /// The pixels turn too: the top-left of the upright thumbnail is the original's bottom-left.
    #[test]
    fn a_shrunk_photo_is_turned_the_right_way() {
        let mut img = image::RgbImage::from_pixel(1200, 800, image::Rgb([0, 0, 255]));
        for y in 600..800 {
            for x in 0..300 {
                img.put_pixel(x, y, image::Rgb([255, 0, 0]));
            }
        }
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
            .encode_image(&img)
            .unwrap();
        let mut tagged = jpeg_bytes(8, 8, Some(6));
        // Same EXIF header, this image's data.
        let header = 4 + usize::from(u16::from_be_bytes([tagged[4], tagged[5]]));
        tagged.truncate(header);
        tagged.extend_from_slice(&jpeg[2..]);
        let t = decode_thumbnail(&tagged, 120).unwrap();
        assert_eq!((t.width, t.height), (80, 120));
        let px = &t.rgba[..4];
        assert!(px[0] > 200 && px[2] < 60, "top-left is red: {px:?}");
    }

    /// Big images that must be decoded at full size take turns instead of all being held at once.
    #[test]
    fn large_images_decode_one_at_a_time() {
        let _turn = BIG.lock();
        let bytes = png_bytes(3000, 2500);
        let start = std::sync::Barrier::new(3);
        std::thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| {
                    start.wait();
                    decode_thumbnail(&bytes, 256).unwrap();
                });
            }
        });
        assert_eq!(probe::MOST.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// A PNG that is nothing but a header claiming `w`×`h` RGBA pixels.
    fn png_claiming(w: u32, h: u32) -> Vec<u8> {
        fn crc(data: &[u8]) -> u32 {
            let mut crc = !0u32;
            for &byte in data {
                crc ^= u32::from(byte);
                for _ in 0..8 {
                    crc = if crc & 1 == 1 {
                        (crc >> 1) ^ 0xEDB8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            !crc
        }
        let mut ihdr = b"IHDR".to_vec();
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(&ihdr);
        out.extend_from_slice(&crc(&ihdr).to_be_bytes());
        // The decoder reads the header up to the first image data, so there must be some.
        for chunk in [&b"IDAT"[..], &b"IEND"[..]] {
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(chunk);
            out.extend_from_slice(&crc(chunk).to_be_bytes());
        }
        out
    }

    /// An image too big to decode is refused before its pixels take any memory.
    #[test]
    fn an_image_claiming_huge_dimensions_is_refused() {
        assert!(decode_thumbnail(&png_claiming(40_000, 40_000), 256).is_err());
    }

    pub(crate) fn png_bytes(w: u32, h: u32) -> Vec<u8> {
        let img = RgbaImage::from_fn(w, h, |x, _| Rgba([(x % 256) as u8, 10, 200, 255]));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    /// An icon or cursor file holding one PNG (`kind` 1 is an icon, 2 a cursor, whose hotspot
    /// takes the two fields an icon uses for planes and bits).
    fn single_png_icon(kind: u8, side: u8) -> Vec<u8> {
        let png = png_bytes(u32::from(side), u32::from(side));
        let mut out = vec![0, 0, kind, 0, 1, 0, side, side, 0, 0, 0, 0, 0, 0];
        out.extend_from_slice(&u32::try_from(png.len()).unwrap().to_le_bytes());
        out.extend_from_slice(&22u32.to_le_bytes());
        out.extend(png);
        out
    }

    /// A cursor file differs from an icon file only in its type field, and gets a thumbnail too.
    #[test]
    fn cursor_files_decode_like_icons() {
        let ico = decode_thumbnail(&single_png_icon(1, 32), THUMBNAIL_SIZE).unwrap();
        assert_eq!((ico.width, ico.height), (32, 32));
        let cur = decode_thumbnail(&single_png_icon(2, 32), THUMBNAIL_SIZE).unwrap();
        assert_eq!(cur, ico);
    }

    #[test]
    fn only_cursor_headers_are_rewritten() {
        let png = png_bytes(4, 4);
        assert!(matches!(cur_as_ico(&png), std::borrow::Cow::Borrowed(_)));
        let cur = single_png_icon(2, 8);
        let fixed = cur_as_ico(&cur);
        assert_eq!(fixed[2], 1);
        assert_eq!(fixed[3..], cur[3..]);
        assert!(matches!(
            cur_as_ico(&[0, 0, 2]),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    #[test]
    fn shrinks_keeping_aspect_ratio() {
        let t = decode_thumbnail(&png_bytes(800, 400), THUMBNAIL_SIZE).unwrap();
        assert_eq!((t.width, t.height), (192, 96));
        assert_eq!(t.rgba.len(), 192 * 96 * 4);
    }

    #[test]
    fn photo_keeps_the_original_size() {
        let p = decode_photo(&png_bytes(800, 400), THUMBNAIL_SIZE).unwrap();
        assert_eq!((p.width, p.height), (800, 400));
        assert_eq!((p.image.width, p.image.height), (192, 96));
        assert_eq!(p.info, None);
    }

    /// Portrait phone photo: pixels are landscape and EXIF says rotate 90 degrees.
    #[test]
    fn jpeg_is_turned_upright_and_exif_is_read() {
        use image::codecs::jpeg::JpegEncoder;
        let img = RgbaImage::from_pixel(40, 20, Rgba([200, 30, 30, 255]));
        let mut jpeg = Vec::new();
        JpegEncoder::new(&mut jpeg)
            .encode_image(&DynamicImage::ImageRgba8(img).to_rgb8())
            .unwrap();
        // Insert APP1 (Exif) after SOI: orientation 6 = rotate 90 clockwise, plus camera info.
        let mut exif = crate::exif::fixtures::sample();
        let tiff = exif.split_off(6);
        let mut tiff = with_orientation(&tiff, 6);
        let mut app1 = b"Exif\0\0".to_vec();
        app1.append(&mut tiff);
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
        out.extend_from_slice(&u16::try_from(app1.len() + 2).unwrap().to_be_bytes());
        out.extend(app1);
        out.extend_from_slice(&jpeg[2..]);
        let p = decode_photo(&out, 1000).unwrap();
        assert_eq!((p.width, p.height), (20, 40), "portrait after rotation");
        assert_eq!(
            p.info.and_then(|i| i.camera).as_deref(),
            Some("Canon EOS R6")
        );
    }

    /// Adds an orientation field to IFD0 of the sample EXIF (big-endian).
    fn with_orientation(tiff: &[u8], orientation: u16) -> Vec<u8> {
        // The sample IFD0 is at offset 8 with 3 entries; making it 4 inserts 12 bytes, shifting
        // every later offset by 12.
        let mut out = tiff[..8].to_vec();
        out.extend_from_slice(&4u16.to_be_bytes());
        let shift = 12u32;
        for i in 0..3 {
            let entry = &tiff[10 + i * 12..22 + i * 12];
            let mut e = entry.to_vec();
            let kind = u16::from_be_bytes([e[2], e[3]]);
            let count = u32::from_be_bytes([e[4], e[5], e[6], e[7]]);
            let inline = kind == 2 && count <= 4;
            if !inline {
                let v = u32::from_be_bytes([e[8], e[9], e[10], e[11]]) + shift;
                e[8..12].copy_from_slice(&v.to_be_bytes());
            }
            out.extend(e);
        }
        out.extend_from_slice(&0x0112u16.to_be_bytes());
        out.extend_from_slice(&3u16.to_be_bytes());
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(&orientation.to_be_bytes());
        out.extend_from_slice(&[0, 0]);
        // IFD0's next-IFD pointer and the data after it; offsets inside the Exif IFD shift too.
        out.extend_from_slice(&tiff[46..50]);
        let exif_at = 50usize;
        let count = u16::from_be_bytes([tiff[exif_at], tiff[exif_at + 1]]);
        out.extend_from_slice(&tiff[exif_at..exif_at + 2]);
        for i in 0..usize::from(count) {
            let start = exif_at + 2 + i * 12;
            let mut e = tiff[start..start + 12].to_vec();
            let kind = u16::from_be_bytes([e[2], e[3]]);
            let count = u32::from_be_bytes([e[4], e[5], e[6], e[7]]);
            let size = match kind {
                2 => count,
                3 => count * 2,
                _ => count * 8,
            };
            if size > 4 {
                let v = u32::from_be_bytes([e[8], e[9], e[10], e[11]]) + shift;
                e[8..12].copy_from_slice(&v.to_be_bytes());
            }
            out.extend(e);
        }
        out.extend_from_slice(&tiff[exif_at + 2 + usize::from(count) * 12..]);
        out
    }

    /// A camera raw file (#333) shows the JPEG it carries, turned as the raw file says (its
    /// preview is stored the way the sensor was), with the raw picture's size.
    #[test]
    fn a_raw_file_shows_its_own_preview_turned_upright() {
        let fs = crate::fake::FakeFs::new();
        let jpeg = jpeg_bytes(300, 200, None);
        // A lossless "sensor" JPEG beside it, which must not be taken.
        let mut sensor = jpeg_bytes(64, 64, None);
        let sof = sensor.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        sensor[sof + 1] = 0xC3;
        let raw = crate::raw::fixtures::tiff_raw(6, &[], &jpeg, &sensor);
        fs.set_content(r"C:\shots\a.nef", raw);
        let photo = raw_photo(fs.as_ref(), std::path::Path::new(r"C:\shots\a.nef"), 120).unwrap();
        assert_eq!(
            (photo.image.width, photo.image.height),
            (80, 120),
            "upright"
        );
        assert_eq!((photo.width, photo.height), (200, 300));
        assert!(
            raw_thumbnail(fs.as_ref(), std::path::Path::new(r"C:\shots\none.nef"), 96).is_none()
        );
    }

    /// #2980: a converted DNG whose only preview is a small uncompressed copy shows that one, in
    /// its colours and upright.
    #[test]
    fn a_dng_without_a_jpeg_shows_its_small_uncompressed_copy() {
        let fs = crate::fake::FakeFs::new();
        // Red on the left, blue on the right.
        let row = [[250, 10, 20], [10, 20, 250]].concat();
        let raw = crate::raw::fixtures::converted_dng(6, (2, 3), &row.repeat(3), 3, None);
        let path = std::path::Path::new(r"C:\shots\a.dng");
        fs.set_content(path, raw);
        let photo = raw_photo(fs.as_ref(), path, 120).unwrap();
        assert_eq!((photo.image.width, photo.image.height), (3, 2), "upright");
        let pixels = photo.image.rgba.as_chunks::<4>().0;
        assert_eq!(pixels[0], [250, 10, 20, 255], "what was left is on top");
        assert_eq!(pixels[5], [10, 20, 250, 255]);
    }

    /// A design file's embedded JPEG decodes like any thumbnail; Photoshop 4's has red and blue
    /// the other way round, and is put right.
    #[test]
    fn embedded_pictures_decode_and_bgr_ones_are_put_right() {
        let red = image::RgbImage::from_pixel(160, 90, image::Rgb([230, 20, 20]));
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
            .encode_image(&red)
            .unwrap();
        let rgb = crate::design::Embedded {
            jpeg: jpeg.clone(),
            bgr: false,
        };
        let t = embedded_thumbnail(&rgb, 96).unwrap();
        assert_eq!((t.width, t.height), (96, 54));
        assert!(t.rgba[0] > 200 && t.rgba[2] < 60, "red: {:?}", &t.rgba[..4]);
        let bgr = crate::design::Embedded { jpeg, bgr: true };
        let t = embedded_thumbnail(&bgr, 256).unwrap();
        assert_eq!((t.width, t.height), (160, 90), "never enlarged");
        assert!(
            t.rgba[2] > 200 && t.rgba[0] < 60,
            "swapped: {:?}",
            &t.rgba[..4]
        );
        let broken = crate::design::Embedded {
            jpeg: vec![0xFF, 0xD8, 0xFF],
            bgr: false,
        };
        assert!(embedded_thumbnail(&broken, 96).is_none());
    }

    #[test]
    fn source_size_covers_the_physical_size() {
        assert_eq!(source_size(48., 1.), 96, "never below the smallest step");
        assert_eq!(source_size(88., 1.), 96);
        assert_eq!(source_size(88., 1.5), 192);
        assert_eq!(source_size(88., 2.), 192);
        assert_eq!(source_size(192., 1.), 192);
        assert_eq!(source_size(192., 1.25), 256);
        assert_eq!(source_size(192., 2.), 384);
        assert_eq!(source_size(256., 3.), 512, "capped at the largest step");
        // A scale below 1 still decodes at least the logical size.
        assert_eq!(source_size(120., 0.5), 128);
    }

    #[test]
    fn small_images_are_not_enlarged() {
        let t = decode_thumbnail(&png_bytes(16, 8), THUMBNAIL_SIZE).unwrap();
        assert_eq!((t.width, t.height), (16, 8));
    }

    #[test]
    fn garbage_is_an_error() {
        assert!(matches!(
            decode_thumbnail(b"not an image", THUMBNAIL_SIZE),
            Err(DecodeError::Format { .. })
        ));
        // Garbage after the PNG header.
        let mut bytes = png_bytes(4, 4);
        bytes.truncate(40);
        assert!(decode_thumbnail(&bytes, THUMBNAIL_SIZE).is_err());
    }

    /// A `w`×`h` JPEG of one colour.
    fn solid_jpeg(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb(rgb));
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
            .encode_image(&img)
            .unwrap();
        jpeg
    }

    /// A `w`×`h` JPEG, red on its left half and green on its right.
    fn halves_jpeg(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, _| {
            if x < w / 2 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 255, 0])
            }
        });
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
            .encode_image(&img)
            .unwrap();
        jpeg
    }

    /// `photo` with an EXIF block (in either byte order) carrying `preview` as its IFD1
    /// thumbnail, with an orientation and EXIF's pixel size when given.
    fn with_exif_preview(
        photo: &[u8],
        preview: &[u8],
        orientation: Option<u16>,
        pixels: Option<(u32, u32)>,
        little: bool,
    ) -> Vec<u8> {
        let u16b = |v: u16| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let u32b = |v: u32| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let field = |out: &mut Vec<u8>, tag: u16, kind: u16, value: u32| {
            out.extend_from_slice(&u16b(tag));
            out.extend_from_slice(&u16b(kind));
            out.extend_from_slice(&u32b(1));
            if kind == 3 {
                // A SHORT sits in the first two bytes of the value field.
                out.extend_from_slice(&u16b(u16::try_from(value).unwrap()));
                out.extend_from_slice(&[0, 0]);
            } else {
                out.extend_from_slice(&u32b(value));
            }
        };
        let ifd0_fields = u32::from(orientation.is_some()) + u32::from(pixels.is_some());
        let exif_at = 8 + 2 + 12 * ifd0_fields + 4;
        let ifd1_at = exif_at + if pixels.is_some() { 2 + 2 * 12 + 4 } else { 0 };
        let data_at = ifd1_at + 2 + 3 * 12 + 4;
        let mut tiff = Vec::new();
        tiff.extend_from_slice(if little { b"II*\0" } else { b"MM\0*" });
        tiff.extend_from_slice(&u32b(8));
        tiff.extend_from_slice(&u16b(u16::try_from(ifd0_fields).unwrap()));
        if let Some(orientation) = orientation {
            field(&mut tiff, 0x0112, 3, u32::from(orientation));
        }
        if pixels.is_some() {
            field(&mut tiff, 0x8769, 4, exif_at);
        }
        tiff.extend_from_slice(&u32b(ifd1_at));
        if let Some((w, h)) = pixels {
            tiff.extend_from_slice(&u16b(2));
            field(&mut tiff, 0xA002, 4, w);
            field(&mut tiff, 0xA003, 4, h);
            tiff.extend_from_slice(&u32b(0));
        }
        tiff.extend_from_slice(&u16b(3));
        field(&mut tiff, 0x0103, 3, 6);
        field(&mut tiff, 0x0201, 4, data_at);
        field(&mut tiff, 0x0202, 4, u32::try_from(preview.len()).unwrap());
        tiff.extend_from_slice(&u32b(0));
        assert_eq!(tiff.len(), data_at as usize);
        tiff.extend_from_slice(preview);
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend(tiff);
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
        out.extend_from_slice(&u16::try_from(app1.len() + 2).unwrap().to_be_bytes());
        out.extend(app1);
        out.extend_from_slice(&photo[2..]);
        out
    }

    /// Where the EXIF block of a file [`with_exif_preview`] made ends.
    fn exif_end(file: &[u8]) -> usize {
        4 + usize::from(u16::from_be_bytes([file[4], file[5]]))
    }

    /// Is the first pixel mostly `channel` (0 red, 1 green, 2 blue)?
    fn first_pixel_is(t: &Thumbnail, channel: usize) -> bool {
        (0..3).all(|c| (t.rgba[c] > 180) == (c == channel))
    }

    /// The preview stands in for the photo at the sizes it covers, in either byte order: red
    /// here where the photo is blue. Above them the photo itself is decoded.
    #[test]
    fn a_big_enough_exif_preview_stands_in_for_the_photo() {
        let photo = solid_jpeg(400, 300, [0, 0, 255]);
        let preview = solid_jpeg(160, 120, [255, 0, 0]);
        for little in [true, false] {
            let file = with_exif_preview(&photo, &preview, None, None, little);
            for side in [96, 128, 160] {
                let t = exif_preview(&file, side).expect("the preview");
                assert_eq!((t.width, t.height), (side, side * 3 / 4));
                assert!(first_pixel_is(&t, 0), "red: {:?}", &t.rgba[..4]);
                // The same size as the photo's own thumbnail, so the cache means the same.
                let own = decode_thumbnail(&file, side).unwrap();
                assert_eq!((own.width, own.height), (t.width, t.height));
            }
            assert_eq!(exif_preview(&file, 192), None, "bigger than the preview");
            let t = decode_thumbnail(&file, 192).unwrap();
            assert!(first_pixel_is(&t, 2), "blue: {:?}", &t.rgba[..4]);
        }
    }

    /// A preview of another shape (without black bars: [`a_letterboxed_preview_is_cut_out_of_its_bars`]),
    /// or bigger than the photo, is never used; one a pixel off is rounding.
    #[test]
    fn a_preview_of_another_shape_is_not_used() {
        let preview = solid_jpeg(160, 120, [255, 0, 0]);
        let photo =
            |w, h| with_exif_preview(&solid_jpeg(w, h, [0, 0, 255]), &preview, None, None, true);
        // A 16:9 photo with a 4:3 preview, black bars above and below.
        assert_eq!(exif_preview(&photo(320, 180), 96), None);
        assert_eq!(
            exif_preview(&photo(300, 400), 96),
            None,
            "turned the other way"
        );
        assert_eq!(
            exif_preview(&photo(120, 90), 96),
            None,
            "smaller than the preview"
        );
        assert!(exif_preview(&photo(401, 300), 96).is_some(), "a pixel off");
        assert_eq!(
            exif_preview(&photo(410, 300), 96),
            None,
            "more than a pixel off"
        );
    }

    /// A 4:3 preview of a 16:9 photo, its picture red between black bars above and below, as a
    /// camera that makes every preview 4:3 writes it: the bars are cut off. Turned, the photo is
    /// upright as its own thumbnail is.
    #[test]
    fn a_letterboxed_preview_is_cut_out_of_its_bars() {
        let mut boxed = image::RgbImage::new(160, 120);
        for y in 15..105 {
            for x in 0..160 {
                boxed.put_pixel(x, y, image::Rgb([255, 0, 0]));
            }
        }
        let mut preview = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut preview, 95)
            .encode_image(&boxed)
            .unwrap();
        let photo = solid_jpeg(640, 360, [0, 0, 255]);
        let file = with_exif_preview(&photo, &preview, None, None, true);
        for side in [96, 128, 160] {
            let t = exif_preview(&file, side).expect("the picture between the bars");
            let own = decode_thumbnail(&file, side).unwrap();
            assert_eq!((t.width, t.height), (own.width, own.height));
            // Red to its edges: no bar is left.
            for at in [0, t.rgba.len() - 4] {
                assert!(
                    t.rgba[at] > 180 && t.rgba[at + 2] < 80,
                    "{:?}",
                    &t.rgba[at..at + 4]
                );
            }
        }
        assert_eq!(exif_preview(&file, 192), None, "bigger than the picture");
        let turned = with_exif_preview(&photo, &preview, Some(6), None, false);
        let t = exif_preview(&turned, 128).expect("turned");
        assert_eq!((t.width, t.height), (72, 128));
        // Bars of another colour aren't bars: a camera cut the photo to the preview's shape.
        let grey = with_exif_preview(
            &photo,
            &solid_jpeg(160, 120, [128, 128, 128]),
            None,
            None,
            true,
        );
        assert_eq!(exif_preview(&grey, 96), None);
    }

    /// At its own size the preview is neither shrunk nor enlarged; it is still turned upright and
    /// cut out of its black bars, and there is none where [`exif_preview`] would use none.
    #[test]
    fn the_preview_at_its_own_size_is_as_big_as_it_is() {
        let photo = solid_jpeg(400, 300, [0, 0, 255]);
        let preview = solid_jpeg(160, 120, [255, 0, 0]);
        let file = with_exif_preview(&photo, &preview, None, None, true);
        let t = exif_preview_unscaled(&file).expect("the preview");
        assert_eq!((t.width, t.height), (160, 120));
        assert!(first_pixel_is(&t, 0), "red: {:?}", &t.rgba[..4]);
        let turned = with_exif_preview(&photo, &preview, Some(6), None, false);
        let t = exif_preview_unscaled(&turned).expect("turned");
        assert_eq!((t.width, t.height), (120, 160), "upright");

        let mut boxed = image::RgbImage::new(160, 120);
        for y in 15..105 {
            for x in 0..160 {
                boxed.put_pixel(x, y, image::Rgb([255, 0, 0]));
            }
        }
        let mut boxed_jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut boxed_jpeg, 95)
            .encode_image(&boxed)
            .unwrap();
        let wide = with_exif_preview(
            &solid_jpeg(640, 360, [0, 0, 255]),
            &boxed_jpeg,
            None,
            None,
            true,
        );
        let t = exif_preview_unscaled(&wide).expect("the picture between the bars");
        assert_eq!((t.width, t.height), (160, 90));

        assert_eq!(exif_preview_unscaled(&photo), None, "no EXIF block");
        let off = with_exif_preview(
            &solid_jpeg(410, 300, [0, 0, 255]),
            &preview,
            None,
            None,
            true,
        );
        assert_eq!(exif_preview_unscaled(&off), None, "another shape");
        assert_eq!(exif_preview_unscaled(&png_bytes(400, 300)), None);
        assert_eq!(exif_preview_unscaled(b""), None);
    }

    #[test]
    fn letterboxes_are_where_cameras_put_them() {
        assert_eq!(letterbox((160, 120), (6960, 3904)), Some((0, 15, 160, 90)));
        assert_eq!(letterbox((160, 120), (1620, 1080)), Some((0, 6, 160, 107)));
        assert_eq!(letterbox((120, 160), (3904, 6960)), Some((15, 0, 90, 160)));
        assert_eq!(letterbox((160, 120), (3000, 3000)), Some((20, 0, 120, 120)));
        // A pixel of rounding is no letterbox, nor a photo smaller than its preview.
        assert_eq!(letterbox((160, 120), (4010, 3000)), None);
        assert_eq!(letterbox((160, 120), (100, 50)), None);
        assert_eq!(letterbox((160, 120), (0, 50)), None);
    }

    /// The preview is turned as the photo is: the same picture as the photo's own thumbnail.
    #[test]
    fn the_preview_is_turned_as_the_photo_is() {
        let file = with_exif_preview(
            &halves_jpeg(400, 300),
            &halves_jpeg(160, 120),
            Some(6),
            None,
            false,
        );
        let from_preview = exif_preview(&file, 128).expect("the preview");
        let own = decode_thumbnail(&file, 128).unwrap();
        for t in [&from_preview, &own] {
            assert_eq!((t.width, t.height), (96, 128), "upright");
            // Turned clockwise, the red left half is the top.
            assert!(first_pixel_is(t, 0), "top-left red: {:?}", &t.rgba[..4]);
            let bottom_left = (127 * 96) * 4;
            assert!(
                t.rgba[bottom_left + 1] > 180 && t.rgba[bottom_left] < 80,
                "bottom green"
            );
        }
    }

    /// Without the photo's frame header in the head, EXIF's pixel size tells its shape; without
    /// that either, the preview isn't used. A frame header in the head wins over EXIF.
    #[test]
    fn without_the_frame_header_the_exif_size_is_the_photos() {
        let photo = solid_jpeg(400, 300, [0, 0, 255]);
        let preview = solid_jpeg(160, 120, [255, 0, 0]);
        let sized = with_exif_preview(&photo, &preview, None, Some((4000, 3000)), true);
        assert!(exif_preview(&sized[..exif_end(&sized)], 128).is_some());
        let unsized_ = with_exif_preview(&photo, &preview, None, None, true);
        assert_eq!(exif_preview(&unsized_[..exif_end(&unsized_)], 128), None);
        let wide = with_exif_preview(&photo, &preview, None, Some((4000, 2250)), false);
        assert_eq!(exif_preview(&wide[..exif_end(&wide)], 128), None);
        assert!(
            exif_preview(&wide, 128).is_some(),
            "the frame header says 4:3"
        );
    }

    /// An EXIF block cut short or damaged anywhere gives no preview or some preview, never a
    /// panic; other formats give none.
    #[test]
    fn a_damaged_or_cut_exif_block_falls_back_without_panicking() {
        let photo = solid_jpeg(400, 300, [0, 0, 255]);
        let preview = solid_jpeg(160, 120, [255, 0, 0]);
        let file = with_exif_preview(&photo, &preview, Some(6), Some((400, 300)), false);
        let end = exif_end(&file);
        for cut in 0..end {
            assert_eq!(exif_preview(&file[..cut], 96), None, "cut at {cut}");
        }
        for at in 6..end - preview.len() {
            for flip in [0xFF, 0x80, 0x01] {
                let mut bad = file.clone();
                bad[at] ^= flip;
                let _ = exif_preview(&bad, 96);
            }
        }
        // The preview's own data damaged: it doesn't decode, so none.
        let mut bad = file;
        let preview_at = end - preview.len();
        bad[preview_at + 2..end].fill(0);
        assert_eq!(exif_preview(&bad, 96), None);
        assert_eq!(exif_preview(&png_bytes(400, 300), 96), None);
        assert_eq!(exif_preview(b"", 96), None);
    }

    /// An `Fs` counting the reads of whole files, and the files opened to be read in pieces.
    struct CountingFs {
        inner: std::sync::Arc<crate::fake::FakeFs>,
        whole: std::sync::atomic::AtomicUsize,
        opened: std::sync::atomic::AtomicUsize,
    }

    impl crate::Fs for CountingFs {
        fn read_dir(&self, path: &std::path::Path) -> std::io::Result<crate::fs::DirIter> {
            self.inner.read_dir(path)
        }
        fn stat(&self, path: &std::path::Path) -> std::io::Result<crate::Entry> {
            self.inner.stat(path)
        }
        fn watch(
            &self,
            path: &std::path::Path,
            on_event: crate::fs::WatchCallback,
        ) -> std::io::Result<Box<dyn Send>> {
            self.inner.watch(path, on_event)
        }
        fn read(&self, path: &std::path::Path, max_len: u64) -> std::io::Result<Vec<u8>> {
            self.whole.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.read(path, max_len)
        }
        fn read_head(&self, path: &std::path::Path, len: u64) -> std::io::Result<Vec<u8>> {
            self.inner.read_head(path, len)
        }
        fn open(&self, path: &std::path::Path) -> std::io::Result<Box<dyn crate::fs::ReadSeek>> {
            self.opened
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.open(path)
        }
    }

    /// A big photo whose preview covers the size is read only as far as its head; for a bigger
    /// size the whole file is read too, and a small file only once. The turn is given back.
    #[test]
    fn only_the_head_of_a_photo_with_a_preview_is_read() {
        use std::path::Path;
        use std::sync::atomic::Ordering;
        let preview = solid_jpeg(160, 120, [255, 0, 0]);
        let tagged = with_exif_preview(
            &solid_jpeg(400, 300, [0, 0, 255]),
            &preview,
            None,
            Some((400, 300)),
            true,
        );
        // Comments after the EXIF block push the photo's frame header past the head.
        let end = exif_end(&tagged);
        let mut padding = Vec::new();
        for _ in 0..3 {
            padding.extend_from_slice(&[0xFF, 0xFE]);
            padding.extend_from_slice(&60_002u16.to_be_bytes());
            padding.extend(std::iter::repeat_n(b' ', 60_000));
        }
        let file = [&tagged[..end], &padding[..], &tagged[end..]].concat();
        assert!(file.len() as u64 > PICTURE_HEAD);
        let inner = crate::fake::FakeFs::new();
        inner.set_content(r"C:\shots\big.jpg", file);
        inner.set_content(r"C:\shots\small.png", png_bytes(40, 30));
        let fs = CountingFs {
            inner,
            whole: std::sync::atomic::AtomicUsize::new(0),
            opened: std::sync::atomic::AtomicUsize::new(0),
        };
        let turn = parking_lot::Mutex::new(());
        let big = Path::new(r"C:\shots\big.jpg");

        let t = picture_thumbnail(&fs, big, 128, Some(&turn), None)
            .unwrap()
            .unwrap();
        assert_eq!((t.width, t.height), (128, 96));
        assert!(first_pixel_is(&t, 0), "the preview");
        assert_eq!(fs.whole.load(Ordering::SeqCst), 0, "the head alone");

        // A local file: one read of the whole file after the head, as ever, nothing in pieces.
        let t = picture_thumbnail(&fs, big, 192, Some(&turn), None)
            .unwrap()
            .unwrap();
        assert_eq!((t.width, t.height), (192, 144));
        assert!(first_pixel_is(&t, 2), "the photo");
        assert_eq!(fs.whole.load(Ordering::SeqCst), 1);
        assert_eq!(fs.opened.load(Ordering::SeqCst), 0, "not read in pieces");

        let small = Path::new(r"C:\shots\small.png");
        let t = picture_thumbnail(&fs, small, 96, None, None)
            .unwrap()
            .unwrap();
        assert_eq!((t.width, t.height), (40, 30));
        assert_eq!(
            fs.whole.load(Ordering::SeqCst),
            1,
            "a small file is all in its head"
        );

        assert!(
            picture_thumbnail(&fs, Path::new(r"C:\shots\gone.jpg"), 96, Some(&turn), None).is_err()
        );
        assert!(turn.try_lock().is_some(), "the turn is given back");

        // A file on the network: the rest after the head is read in pieces (`fs::read_rest`),
        // the same photo comes of it, and no whole read is made.
        let keep = || true;
        let t = picture_thumbnail(&fs, big, 192, Some(&turn), Some(&keep))
            .unwrap()
            .unwrap();
        assert_eq!((t.width, t.height), (192, 144));
        assert!(first_pixel_is(&t, 2), "the photo");
        assert_eq!(fs.whole.load(Ordering::SeqCst), 1, "no whole read");
        assert_eq!(fs.opened.load(Ordering::SeqCst), 1, "read in pieces");

        // One no longer wanted by the time its head is read: the read of the rest stops, and
        // says so: it isn't a file that can't be read.
        let gone = || false;
        let err = picture_thumbnail(&fs, big, 192, Some(&turn), Some(&gone)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
        assert!(turn.try_lock().is_some(), "the turn is given back");
    }

    /// Peak memory while three threads (as many as the thumbnail loader runs) make 256 px grid
    /// thumbnails of the JPEGs in `ARKE_PHOTOS` (default `%TEMP%\arke-test-d1-photos`). Run with
    /// `cargo nextest run -p arke-core --run-ignored only --no-capture -E 'test(thumbnail_peak_memory)'`.
    #[cfg(windows)]
    #[test]
    #[ignore = "benchmark: decodes a folder of photos of your own"]
    #[expect(
        clippy::print_stderr,
        reason = "a benchmark run by hand prints its numbers"
    )]
    fn thumbnail_peak_memory() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = std::env::var_os("ARKE_PHOTOS").map_or_else(
            || std::env::temp_dir().join("arke-test-d1-photos"),
            std::path::PathBuf::from,
        );
        let files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("jpg")))
            .collect();
        assert!(!files.is_empty(), "no photos in {}", dir.display());
        let (_, private_before) = process_memory();
        let next = AtomicUsize::new(0);
        let started = std::time::Instant::now();
        std::thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| {
                    while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let bytes = std::fs::read(path).unwrap();
                        decode_thumbnail(&bytes, 256).unwrap();
                    }
                });
            }
        });
        let took = started.elapsed();
        let (peak_private, _) = process_memory();
        eprintln!(
            "{} photos, 3 threads, 256 px: {took:?}; peak private {} MB (private {} MB before)",
            files.len(),
            peak_private >> 20,
            private_before >> 20
        );
    }

    /// Peak private bytes and private bytes of this process.
    #[cfg(windows)]
    fn process_memory() -> (u64, u64) {
        use windows::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;
        let cb = u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS>()).unwrap();
        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb,
            ..Default::default()
        };
        // SAFETY: GetCurrentProcess returns a pseudo handle that needs no closing.
        let process = unsafe { GetCurrentProcess() };
        // SAFETY: `process` is this process's pseudo handle; `counters` has the size given.
        unsafe { GetProcessMemoryInfo(process, &raw mut counters, cb) }.unwrap();
        (
            counters.PeakPagefileUsage as u64,
            counters.PagefileUsage as u64,
        )
    }
}
