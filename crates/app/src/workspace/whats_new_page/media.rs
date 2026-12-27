// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A highlight's picture on What's new: one for the light theme and one for the dark, the card's
//! background or in a small tile. Nothing is decoded before it is on screen, and the pictures
//! leave memory and the GPU when the page closes.

use std::sync::Arc;

use gpui::{
    Bounds, Context, Corners, DevicePixels, Entity, IntoElement, ObjectFit, Pixels, RenderImage,
    Size, Subscription, canvas, point, prelude::*, size,
};

use crate::theme;
use crate::whats_new::Media;

/// One theme's picture.
#[derive(Default)]
struct Picture {
    /// The most pixels its long side was decoded for; 0 before it was on screen.
    side: u32,
    /// `None` until it is decoded, or when it couldn't be.
    image: Option<Arc<RenderImage>>,
}

impl Picture {
    /// Whether it has to be decoded to be drawn `side` pixels long: it wasn't yet, or for a good
    /// deal less.
    const fn falls_short(&self, side: u32) -> bool {
        side > self.side.saturating_add(self.side / 4)
    }
}

/// Where a picture goes in its place.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    /// As large as covers it, what doesn't fit cut off on the left (where a picture leaves room
    /// for the card's text).
    Cover,
    /// In from the left and the top, and cut off at the right and the bottom.
    Tile,
}

impl Place {
    /// How long a [`Self::Tile`]'s picture is, in lengths of its tile.
    const TILE: f32 = 1.22;

    /// The most pixels the long side of a picture in `bounds` takes.
    fn side(self, bounds: Bounds<Pixels>, scale_factor: f32) -> u32 {
        match self {
            Self::Cover => u32::MAX,
            Self::Tile => (f32::from(bounds.size.width) * Self::TILE * scale_factor).ceil() as u32,
        }
    }

    /// Where `image` goes in `bounds`.
    fn of(self, bounds: Bounds<Pixels>, image: Size<DevicePixels>) -> Bounds<Pixels> {
        match self {
            Self::Cover => right_aligned(bounds, ObjectFit::Cover.get_bounds(bounds, image)),
            Self::Tile => {
                let (w, h) = (bounds.size.width, bounds.size.height);
                let width = w * Self::TILE;
                let ratio = image.height.0 as f32 / image.width.0.max(1) as f32;
                Bounds::new(
                    bounds.origin + point(w * 0.075, h * 0.12),
                    size(width, width * ratio),
                )
            }
        }
    }
}

/// One card's pictures.
pub(crate) struct CardMedia {
    media: Media,
    /// The light theme's and the dark theme's.
    pictures: [Picture; 2],
    _release: Subscription,
}

impl CardMedia {
    pub(crate) fn new(media: Media, cx: &mut Context<Self>) -> Self {
        Self {
            media,
            pictures: Default::default(),
            // The page closed: out of memory and out of every window's GPU atlas.
            _release: cx.on_release(|this, cx| {
                for picture in &mut this.pictures {
                    if let Some(image) = picture.image.take() {
                        crate::media::drop_image_later(image, cx);
                    }
                }
            }),
        }
    }

    /// Drawn on screen in the dark theme or the light one, up to `side` pixels long: decodes that
    /// picture for it, once, and again when it is drawn a good deal larger.
    fn on_screen(&mut self, dark: bool, side: u32, cx: &mut Context<Self>) {
        let at = usize::from(dark);
        if !self.pictures[at].falls_short(side) {
            return;
        }
        self.pictures[at].side = side;
        let bytes = self.media.of(dark);
        let decoded = cx.background_spawn(async move { decode(&bytes, side) });
        cx.spawn(async move |this, cx| {
            let image = decoded.await;
            let _ = this.update(cx, |this, cx| {
                let picture = &mut this.pictures[at];
                // Another size was asked for meanwhile.
                if picture.side != side {
                    return;
                }
                if let Some(before) = std::mem::replace(&mut picture.image, image) {
                    crate::media::drop_image_later(before, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// `media`'s picture for the theme showing, in its parent as `place` says; `corners` are the
/// parent's.
pub(crate) fn picture(
    media: &Entity<CardMedia>,
    place: Place,
    corners: Corners<Pixels>,
    cx: &gpui::App,
) -> impl IntoElement {
    let dark = theme::is_dark();
    let image = media.read(cx).pictures[usize::from(dark)].image.clone();
    let media = media.downgrade();
    canvas(
        move |bounds, window, cx| {
            let side = place.side(bounds, window.scale_factor());
            let short = media
                .read_with(cx, |media, _| {
                    media.pictures[usize::from(dark)].falls_short(side)
                })
                .unwrap_or(false);
            if short && window.content_mask().bounds.intersects(&bounds) {
                cx.defer(move |cx| {
                    let _ = media.update(cx, |media, cx| media.on_screen(dark, side, cx));
                });
            }
        },
        move |bounds, (), window, _| {
            let Some(image) = image else {
                return;
            };
            let place = place.of(bounds, image.size(0));
            if let Err(err) = window.paint_image(bounds, place, corners, image, 0, false) {
                log::debug!("What's new picture not drawn: {err}");
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

/// `fit` (a picture covering `bounds`) moved so both end at the same right edge.
fn right_aligned(bounds: Bounds<Pixels>, mut fit: Bounds<Pixels>) -> Bounds<Pixels> {
    fit.origin.x = bounds.right() - fit.size.width;
    fit
}

/// A WebP, no longer than `side` (a clip's first frame), in the BGRA order GPUI draws.
fn decode(bytes: &[u8], side: u32) -> Option<Arc<RenderImage>> {
    let small = arke_core::thumbs::decode_thumbnail(bytes, side).ok()?;
    let mut pixels = image::RgbaImage::from_raw(small.width, small.height, small.rgba)?;
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])))
}

#[cfg(test)]
mod tests {
    use gpui::px;

    use super::*;

    #[test]
    fn pictures_decode_in_the_order_gpui_draws() {
        let image = image::RgbaImage::from_pixel(16, 9, image::Rgba([10, 20, 30, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        image.write_to(&mut out, image::ImageFormat::WebP).unwrap();
        let bytes = out.into_inner();
        let decoded = decode(&bytes, u32::MAX).unwrap();
        // Red and blue change places.
        assert_eq!(&decoded.as_bytes(0).unwrap()[..4], &[30, 20, 10, 255]);
        assert!(decode(b"not a picture", u32::MAX).is_none());
        // No longer than it is drawn.
        let small = decode(&bytes, 8).unwrap();
        assert_eq!(small.size(0).width, DevicePixels(8));
    }

    /// A tile's picture starts inside it and goes on past its right and bottom edges, whatever
    /// the tile's size.
    #[test]
    fn a_tile_cuts_its_picture_off_at_the_right_and_the_bottom() {
        let image = size(DevicePixels(1224), DevicePixels(912));
        for width in [150., 229., 400.] {
            let tile = Bounds::new(point(px(20.), px(30.)), size(px(width), px(width / 1.8)));
            let place = Place::Tile.of(tile, image);
            assert!(place.left() > tile.left() && place.top() > tile.top());
            assert!(place.right() > tile.right() && place.bottom() > tile.bottom());
            let ratio = f32::from(place.size.width) / f32::from(place.size.height);
            assert!((ratio - 1224. / 912.).abs() < 0.001, "{ratio}");
        }
    }

    /// It is decoded again only when it is drawn a good deal larger.
    #[test]
    fn a_picture_is_decoded_for_the_size_it_is_drawn_at() {
        let mut picture = Picture::default();
        assert!(picture.falls_short(1));
        picture.side = 400;
        assert!(!picture.falls_short(300) && !picture.falls_short(500));
        assert!(picture.falls_short(501));
        picture.side = u32::MAX;
        assert!(!picture.falls_short(u32::MAX));
    }

    #[test]
    fn what_doesnt_fit_is_cut_off_on_the_left() {
        let card = Bounds::new(point(px(10.), px(0.)), size(px(100.), px(100.)));
        let cover = Bounds::new(point(px(-40.), px(0.)), size(px(200.), px(100.)));
        let fit = right_aligned(card, cover);
        assert_eq!(fit.right(), card.right());
        assert_eq!(fit.size, cover.size);
    }
}
