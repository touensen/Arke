// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What a folder shows of its contents on its icon in the icons view (#324): which of its files
//! are picked (images, and videos by a frame, #1001), and the two prints laid out over a
//! transparent square that the folder's front flap is drawn over. A folder with no picture to show
//! has the type of a file in it instead, and one with nothing in it is empty (#2185).
//!
//! Picking reads one directory listing and nothing else; the files are only named here. The
//! caller makes (or finds cached) their thumbnails and hands them to [`compose`].

#![expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "pixel coordinates and colors: small values, clamped before they are cast"
)]

use std::io;

use crate::entry::{Entry, EntryKind};
use crate::filetype::{
    can_raw_thumbnail, can_shell_image_thumbnail, can_thumbnail, can_video_thumbnail,
};
use crate::thumbs::Thumbnail;

/// Pictures on a folder icon.
pub const MAX_PICTURES: usize = 2;
/// Candidates returned by [`pick`]: a few more than [`MAX_PICTURES`], so a damaged file doesn't
/// leave the icon with fewer pictures than the folder has.
pub const MAX_CANDIDATES: usize = 4;
/// Entries of a listing looked at. A folder with more is judged by its first ones, so a huge
/// folder costs about what a small one does.
pub const SCAN_LIMIT: usize = 1000;

/// File names (without the extension) that name a folder's own picture: albums and photo
/// collections keep their cover as `folder.jpg` or `cover.jpg`.
const COVER_STEMS: [&str; 2] = ["folder", "cover"];

fn is_cover(entry: &Entry) -> bool {
    let name = &*entry.sort_key;
    name.rfind('.')
        .is_some_and(|dot| COVER_STEMS.contains(&&name[..dot]))
}

/// What a folder's icon can show of what it holds.
#[derive(Debug, Default)]
pub struct Inside {
    /// The pictures and videos, as [`pick`] gives them.
    pub pictures: Vec<Entry>,
    /// The first file that isn't hidden, by name: its type shows when no picture does (#2185).
    pub file: Option<Entry>,
    /// Nothing at all is in it, not even a hidden file.
    pub empty: bool,
}

impl Inside {
    /// Looks at the first [`SCAN_LIMIT`] entries of `listing`.
    pub fn of(listing: impl IntoIterator<Item = io::Result<Entry>>) -> Self {
        let mut empty = true;
        let listing: Vec<Entry> = listing
            .into_iter()
            .take(SCAN_LIMIT)
            .inspect(|_| empty = false)
            .filter_map(Result::ok)
            .collect();
        let file = listing
            .iter()
            .filter(|entry| entry.kind == EntryKind::File && !entry.is_hidden())
            .min_by(|a, b| a.collation().cmp(b.collation()))
            .cloned();
        Self {
            pictures: pick(listing),
            file,
            empty,
        }
    }

    /// The file whose type stands for the folder when none of its pictures could be made: the
    /// first of those, or else the first file.
    #[must_use]
    pub fn typed(&self) -> Option<&Entry> {
        self.pictures.first().or(self.file.as_ref())
    }
}

/// Whose picture a file has, the ones that cost least first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Source {
    /// Arke decodes it: an image, or the one a camera raw file carries.
    Decoded,
    /// An image Arke can't decode, such as HEIC or JPEG XL (#2868): Windows' thumbnail of it.
    SystemImage,
    /// A video (#1001): a frame Windows makes.
    Video,
}

impl Source {
    fn of(entry: &Entry) -> Option<Self> {
        if can_thumbnail(entry) || can_raw_thumbnail(entry) {
            Some(Self::Decoded)
        } else if can_shell_image_thumbnail(entry) {
            Some(Self::SystemImage)
        } else {
            can_video_thumbnail(entry).then_some(Self::Video)
        }
    }
}

/// The files of a folder that show on its icon, best first: at most [`MAX_CANDIDATES`] images or
/// videos (never an online-only cloud file: reading it would download it). A `folder.*` or
/// `cover.*` picture comes first, even a hidden one (media players hide theirs); then the others by
/// what their picture costs ([`Source`]), in File Explorer's name order, skipping hidden ones: a
/// folder of images and videos shows its images.
fn pick(listing: Vec<Entry>) -> Vec<Entry> {
    let mut found: Vec<(bool, Source, Entry)> = listing
        .into_iter()
        .filter_map(|entry| Some((is_cover(&entry), Source::of(&entry)?, entry)))
        .filter(|(cover, _, entry)| *cover || !entry.is_hidden())
        .collect();
    found.sort_by(|(a_cover, a_source, a), (b_cover, b_source, b)| {
        b_cover
            .cmp(a_cover)
            .then_with(|| a_source.cmp(b_source))
            .then_with(|| a.collation().cmp(b.collation()))
    });
    found
        .into_iter()
        .take(MAX_CANDIDATES)
        .map(|(_, _, entry)| entry)
        .collect()
}

/// Whether Windows makes the picture of a file [`pick`] chose, rather than Arke.
pub fn made_by_windows(entry: &Entry) -> bool {
    matches!(Source::of(entry), Some(Source::SystemImage | Source::Video))
}

/// A print's place on the folder icon, in sixteenths of its side: left, top, right, bottom. The
/// folder's front flap (see `folder-lg-front.svg`) starts at 6.3, so the top of a print shows
/// above it; the rest is under the flap. The folder's back spans 1.5 to 14.5 across and starts at
/// 2.3 (its tab), so the prints stay within its sides and rise a little above its top, as papers
/// tucked into a folder do: large enough to make out what they show (#1001).
type Slot = [f32; 4];

/// One picture, centered, with the folder's back showing at its sides.
const ONE: [Slot; 1] = [[3.0, 1.6, 13.0, 10.2]];
/// Two pictures: the first in front and to the right, the second behind and to the left.
const TWO: [Slot; 2] = [[5.1, 2.0, 13.9, 10.6], [2.1, 1.2, 10.9, 9.8]];

/// The white edge of a print and the rounding of its corners, in sixteenths of the icon's side.
const EDGE: f32 = 0.25;
const CORNER: f32 = 0.7;
const PAPER: [f32; 3] = [250., 250., 250.];

/// The folder's pictures as two prints (one if there is one picture) on a transparent square of
/// `side` pixels, to be drawn between a folder icon's back and its front. `None` for no pictures.
/// The first picture is the one in front.
pub fn compose(photos: &[Thumbnail], side: u32) -> Option<Thumbnail> {
    let photos = &photos[..photos.len().min(MAX_PICTURES)];
    if photos.is_empty() || side < 16 {
        return None;
    }
    let slots: &[Slot] = if photos.len() == 1 { &ONE } else { &TWO };
    let side_px = side as usize;
    let mut canvas = vec![0f32; side_px * side_px * 4];
    // The first picture is on top, so the last one is laid down first.
    for (photo, slot) in photos.iter().zip(slots).rev() {
        if let Some(print) = Placed::new(slot, side) {
            print.draw(photo, &mut canvas, side_px);
        }
    }
    let rgba = canvas
        .iter()
        .map(|v| v.round().clamp(0., 255.) as u8)
        .collect();
    Some(Thumbnail {
        width: side,
        height: side,
        rgba,
    })
}

/// The place of a file's type icon in the folder (#2185), as a [`Slot`]: its page as wide as a
/// print, its top as far above the folder's back.
const TYPE: Slot = [2.0, 0.2, 14.0, 12.2];

/// The side in pixels to draw a type icon at for [`compose_type`]; `None` for a folder icon too
/// small to show one.
#[must_use]
pub fn type_side(side: u32) -> Option<u32> {
    let place = Placed::new(&TYPE, side)?;
    (side >= 16).then_some(place.w.cast_unsigned())
}

/// The folder with a file's type icon in it, `icon` being [`type_side`] pixels each way: a square
/// of `side` pixels like [`compose`]'s, the icon as it is. `None` for a damaged one.
#[must_use]
pub fn compose_type(icon: &Thumbnail, side: u32) -> Option<Thumbnail> {
    let place = Placed::new(&TYPE, side)?;
    let (w, h) = (icon.width as usize, icon.height as usize);
    let mut out = compose_empty(side);
    if w == 0 || icon.rgba.len() != w * h * 4 {
        return None;
    }
    let (left, top) = (
        usize::try_from(place.x).ok()?,
        usize::try_from(place.y).ok()?,
    );
    let width = side as usize;
    let fits = w.min(width.checked_sub(left)?) * 4;
    for (row, line) in icon.rgba.chunks_exact(w * 4).enumerate() {
        let at = ((top + row) * width + left) * 4;
        if let Some(below) = out.rgba.get_mut(at..at + fits) {
            below.copy_from_slice(&line[..fits]);
        }
    }
    Some(out)
}

/// The folder with nothing in it: a see-through square of `side` pixels.
#[must_use]
pub fn compose_empty(side: u32) -> Thumbnail {
    Thumbnail {
        width: side,
        height: side,
        rgba: vec![0; side as usize * side as usize * 4],
    }
}

/// A print's rectangle in pixels of the icon.
struct Placed {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    corner: f32,
    edge: f32,
}

impl Placed {
    fn new(slot: &Slot, side: u32) -> Option<Self> {
        let unit = side as f32 / 16.;
        let [left, top, right, bottom] = slot.map(|v| (v * unit).round() as i32);
        let (w, h) = (right - left, bottom - top);
        (w >= 2 && h >= 2).then_some(Self {
            x: left,
            y: top,
            w,
            h,
            corner: (CORNER * unit).max(1.),
            edge: (EDGE * unit).max(1.),
        })
    }

    /// Distance of the pixel's center from the print's outline: negative inside.
    fn distance(&self, px: i32, py: i32) -> f32 {
        let (half_w, half_h) = (self.w as f32 / 2., self.h as f32 / 2.);
        let x = (px as f32 + 0.5 - half_w).abs() - (half_w - self.corner);
        let y = (py as f32 + 0.5 - half_h).abs() - (half_h - self.corner);
        x.max(0.).hypot(y.max(0.)) + x.max(y).min(0.) - self.corner
    }

    fn draw(&self, photo: &Thumbnail, canvas: &mut [f32], side: usize) {
        if photo.width == 0
            || photo.height == 0
            || photo.rgba.len() != photo.width as usize * photo.height as usize * 4
        {
            return;
        }
        // The part of the picture that fills the print without stretching (cover), centered.
        let (src_w, src_h) = (photo.width as f32, photo.height as f32);
        let aspect = self.w as f32 / self.h as f32;
        let (crop_w, crop_h) = if src_w / src_h > aspect {
            (src_h * aspect, src_h)
        } else {
            (src_w, src_w / aspect)
        };
        let (crop_x, crop_y) = ((src_w - crop_w) / 2., (src_h - crop_h) / 2.);
        let (step_x, step_y) = (crop_w / self.w as f32, crop_h / self.h as f32);
        for py in 0..self.h {
            for px in 0..self.w {
                let outline = self.distance(px, py);
                let cover = (0.5 - outline).clamp(0., 1.);
                if cover <= 0. {
                    continue;
                }
                let inner = (0.5 - (outline + self.edge)).clamp(0., 1.);
                let mut paint = PAPER;
                if inner > 0. {
                    let color = average(
                        photo,
                        (crop_x + px as f32 * step_x, crop_y + py as f32 * step_y),
                        (step_x, step_y),
                    );
                    for (p, c) in paint.iter_mut().zip(color) {
                        *p = c.mul_add(inner, *p * (1. - inner));
                    }
                }
                let (cx, cy) = (self.x + px, self.y + py);
                let (Ok(cx), Ok(cy)) = (usize::try_from(cx), usize::try_from(cy)) else {
                    continue;
                };
                if cx >= side || cy >= side {
                    continue;
                }
                let at = (cy * side + cx) * 4;
                over(&mut canvas[at..at + 4], paint, cover);
            }
        }
    }
}

/// `paint` at `alpha` over the pixel `below` (RGBA, straight alpha, 0..=255).
fn over(below: &mut [f32], paint: [f32; 3], alpha: f32) {
    let below_alpha = below[3] / 255.;
    let out = alpha + below_alpha * (1. - alpha);
    if out <= 0. {
        return;
    }
    for (b, p) in below.iter_mut().zip(paint) {
        *b = (p * alpha + *b * below_alpha * (1. - alpha)) / out;
    }
    below[3] = out * 255.;
}

/// The mean color of the part of `photo` that starts at `from` and is `size` wide and high, on
/// white (a see-through picture is printed on paper).
fn average(photo: &Thumbnail, from: (f32, f32), size: (f32, f32)) -> [f32; 3] {
    let (width, height) = (photo.width as usize, photo.height as usize);
    let clamp = |v: f32, max: usize| (v.max(0.) as usize).min(max - 1);
    let (x0, y0) = (clamp(from.0, width), clamp(from.1, height));
    let x1 = clamp((from.0 + size.0).ceil() - 1., width).max(x0);
    let y1 = clamp((from.1 + size.1).ceil() - 1., height).max(y0);
    let mut sum = [0f32; 3];
    let mut count = 0f32;
    for y in y0..=y1 {
        for x in x0..=x1 {
            let at = (y * width + x) * 4;
            let alpha = f32::from(photo.rgba[at + 3]) / 255.;
            for (s, &v) in sum.iter_mut().zip(&photo.rgba[at..at + 3]) {
                *s += f32::from(v).mul_add(alpha, 255. * (1. - alpha));
            }
            count += 1.;
        }
    }
    sum.map(|s| s / count)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pictures of a listing.
    fn pick(listing: impl IntoIterator<Item = io::Result<Entry>>) -> Vec<Entry> {
        Inside::of(listing).pictures
    }

    /// What stands for a folder without a picture is the first file one sees in it, whatever its
    /// type; folders in it don't, and it is empty only with nothing in it at all.
    #[test]
    fn any_file_stands_for_a_folder_without_pictures() {
        let typed = |listing: Vec<io::Result<Entry>>| {
            let inside = Inside::of(listing);
            let name = inside.typed().map(|file| file.name.to_string());
            (name, inside.empty)
        };
        let folder = || Ok(Entry::new("a folder", EntryKind::Dir, 0, None, 0x10));
        assert_eq!(
            typed(vec![
                folder(),
                file("run.exe", 10, 0),
                file("data.qqq", 0, 0),
                file("abc.ini", 10, 0x2),
            ]),
            (Some("data.qqq".to_owned()), false)
        );
        // A video whose frame can't be made still says what it is.
        assert_eq!(
            typed(vec![file("a.txt", 10, 0), file("trip.mp4", 10, 0)]),
            (Some("trip.mp4".to_owned()), false)
        );
        assert_eq!(typed(vec![folder()]), (None, false));
        assert_eq!(typed(vec![file("desktop.ini", 10, 0x6)]), (None, false));
        assert_eq!(typed(Vec::new()), (None, true));
    }

    #[test]
    fn a_type_icon_goes_in_as_it_is() {
        let side = type_side(96).expect("room for one");
        let icon = compose_type(&solid(side, side, [10, 20, 30]), 96).expect("drawn");
        assert_eq!((icon.width, icon.height), (96, 96));
        assert_eq!(alpha_at(&icon, 48, 30), 255);
        assert_eq!(alpha_at(&icon, 4, 30), 0);
        assert_eq!(alpha_at(&icon, 92, 30), 0);
        let at = ((30 * 96 + 48) * 4) as usize;
        assert_eq!(icon.rgba[at..at + 3], [10, 20, 30]);
        assert_eq!(type_side(8), None);
        assert!(compose_empty(96).rgba.iter().all(|&v| v == 0));
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "an entry as a directory listing yields it, to feed `pick` as the listing does"
    )]
    fn file(name: &str, size: u64, attributes: u32) -> io::Result<Entry> {
        Ok(Entry::new(name, EntryKind::File, size, None, attributes))
    }

    fn names(picked: &[Entry]) -> Vec<&str> {
        picked.iter().map(|e| &*e.name).collect()
    }

    fn solid(width: u32, height: u32, rgb: [u8; 3]) -> Thumbnail {
        let rgba = (0..width * height)
            .flat_map(|_| [rgb[0], rgb[1], rgb[2], 255])
            .collect();
        Thumbnail {
            width,
            height,
            rgba,
        }
    }

    fn alpha_at(icon: &Thumbnail, x: u32, y: u32) -> u8 {
        icon.rgba[((y * icon.width + x) * 4 + 3) as usize]
    }

    /// Images come in name order, then videos (#1001); nothing else is picked.
    #[test]
    fn images_come_in_name_order_then_videos() {
        let picked = pick([
            file("notes.txt", 10, 0),
            file("b.jpg", 10, 0),
            file("A.png", 10, 0),
            file("clip.mp4", 10, 0),
            file("c.webp", 10, 0),
        ]);
        assert_eq!(names(&picked), ["A.png", "b.jpg", "c.webp", "clip.mp4"]);
        assert!(made_by_windows(&picked[3]) && !made_by_windows(&picked[0]));
        let picked = pick([
            file("trip.mkv", 10, 0),
            file("empty.mp4", 0, 0),
            file("Beach.MOV", 10, 0),
            file("hidden.mp4", 10, 0x2),
            file("online.mp4", 10, 0x40_0000),
        ]);
        assert_eq!(names(&picked), ["Beach.MOV", "trip.mkv"]);
    }

    /// #2868: images Arke can't decode show too, after the ones it can and before videos.
    #[test]
    fn images_windows_decodes_are_picked() {
        let picked = pick([
            file("a.mp4", 10, 0),
            file("b.jxl", 10, 0),
            file("a.heic", 10, 0),
            file("z.cr2", 10, 0),
        ]);
        assert_eq!(names(&picked), ["z.cr2", "a.heic", "b.jxl", "a.mp4"]);
        let windows: Vec<bool> = picked.iter().map(made_by_windows).collect();
        assert_eq!(windows, [false, true, true, true]);
        assert!(pick([file("online.jxl", 10, 0x40_0000)]).is_empty());
    }

    #[test]
    fn a_cover_comes_first_even_when_hidden() {
        let picked = pick([
            file("a.jpg", 10, 0),
            file("b.jpg", 10, 0),
            file("Folder.jpg", 10, 0x6),
        ]);
        assert_eq!(names(&picked), ["Folder.jpg", "a.jpg", "b.jpg"]);
        let picked = pick([file("a.jpg", 10, 0), file("cover.png", 10, 0)]);
        assert_eq!(names(&picked)[0], "cover.png");
    }

    #[test]
    fn hidden_pictures_and_unreadable_ones_are_left_out() {
        let picked = pick([
            file("hidden.jpg", 10, 0x2),
            // An online-only cloud file: reading it would download it.
            file("online.jpg", 10, 0x40_0000),
            file("empty.jpg", 0, 0),
            Err(io::Error::from(io::ErrorKind::PermissionDenied)),
            file("shown.jpg", 10, 0),
        ]);
        assert_eq!(names(&picked), ["shown.jpg"]);
    }

    #[test]
    fn a_few_spare_candidates_are_kept_and_a_huge_folder_is_cut_short() {
        let many = (0..10).map(|i| file(&format!("p{i}.jpg"), 10, 0));
        assert_eq!(pick(many).len(), MAX_CANDIDATES);
        // Past the scan limit nothing is looked at: the picture there never shows.
        let late = (0..SCAN_LIMIT)
            .map(|i| file(&format!("f{i}.txt"), 10, 0))
            .chain([file("late.jpg", 10, 0)]);
        assert!(pick(late).is_empty());
        assert!(pick([]).is_empty());
    }

    #[test]
    fn prints_are_drawn_on_a_see_through_square() {
        let blue = solid(30, 40, [0, 0, 200]);
        let red = solid(40, 30, [200, 0, 0]);
        let icon = compose(&[blue, red], 96).expect("two pictures");
        assert_eq!((icon.width, icon.height), (96, 96));
        assert_eq!(icon.rgba.len(), 96 * 96 * 4);
        assert_eq!(alpha_at(&icon, 0, 0), 0, "the corner is empty");
        assert_eq!(alpha_at(&icon, 95, 95), 0);
        // Inside the first picture (in front, right): its color, opaque.
        let at = ((30 * 96 + 70) * 4) as usize;
        assert_eq!(icon.rgba[at + 3], 255);
        assert!(
            icon.rgba[at + 2] > 150,
            "the front print is the first picture"
        );
        // Inside the second picture, left of the first: the other color.
        let at = ((30 * 96 + 22) * 4) as usize;
        assert!(
            icon.rgba[at] > 150,
            "the print behind is the second picture"
        );
    }

    #[test]
    fn one_picture_is_centered_and_none_gives_nothing() {
        assert!(compose(&[], 96).is_none());
        assert!(
            compose(&[solid(8, 8, [0; 3])], 8).is_none(),
            "too small to draw"
        );
        let icon = compose(&[solid(64, 64, [10, 120, 10])], 96).expect("one picture");
        assert_eq!(alpha_at(&icon, 48, 30), 255);
        assert_eq!(alpha_at(&icon, 4, 30), 0);
        assert_eq!(alpha_at(&icon, 92, 30), 0);
    }

    #[test]
    fn a_broken_picture_is_skipped() {
        let broken = Thumbnail {
            width: 4,
            height: 4,
            rgba: vec![0; 3],
        };
        let icon = compose(&[broken, solid(16, 16, [1, 2, 3])], 96).expect("the other one");
        assert!(icon.rgba.as_chunks::<4>().0.iter().any(|p| p[3] == 255));
    }
}
