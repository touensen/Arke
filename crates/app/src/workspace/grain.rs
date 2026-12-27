// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The frame under a translucent material, with a grain that breaks up its banding (#1164).
//!
//! Under Mica and Acrylic the frame (the sidebar, the top bar) is one color at an opacity over
//! the material, so a share of the material's own gradient (a blurred wallpaper) comes through
//! it. On a smooth wallpaper that gradient lands on the screen in steps of one level, each held
//! for dozens of pixels: visible bands. Acrylic's own recipe covers the same steps with a faint
//! noise layer; the frame does the same here. It is drawn from a tile of the frame's color where
//! a quarter of the pixels are a little lighter and a quarter a little darker, by about one
//! level once on screen, so the steps dissolve into a grain too fine to see. The average color
//! is the frame's, and its opacity is the frame's own, so the material shows through as much as
//! before.
//!
//! The tile is made once per frame color (a theme, tint or material change) and drawn at one
//! texel per device pixel, a few sprites for the whole window. An opaque frame (Solid) shows
//! nothing behind it and keeps its plain fill.

use std::cell::RefCell;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Bounds, Corners, Pixels, RenderImage, Rgba, Window, canvas, point, prelude::*,
    px, size,
};

use crate::theme;

/// Side of the tile in device pixels. Large enough that a 4K window takes only a few dozen
/// sprites, small enough to sit in one atlas texture (1 MB).
const TILE: u32 = 512;

thread_local! {
    /// The tile last made, with the frame color it was made for (packed RGBA).
    static TILE_CACHE: RefCell<Option<(u32, Arc<RenderImage>)>> = const { RefCell::new(None) };
}

/// The frame as the window's background, under everything, while the material shows through it;
/// `None` when the frame is opaque and the window's own fill is the frame.
pub(super) fn frame_layer() -> Option<AnyElement> {
    if !theme::mica() {
        return None;
    }
    let color = theme::frame();
    Some(
        canvas(
            |_, _, _| (),
            move |bounds, (), window, cx| paint(bounds, color, window, cx),
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element(),
    )
}

/// Covers `bounds` with the tile, from its top left corner; the plain color if the tile can't be
/// drawn.
fn paint(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window, cx: &mut App) {
    let Some(tile) = tile_for(color, cx) else {
        window.paint_quad(gpui::fill(bounds, color));
        return;
    };
    if !cover(bounds, &tile, window) {
        log::debug!("frame grain not drawn; plain frame instead");
        window.paint_quad(gpui::fill(bounds, color));
    }
}

/// Covers `bounds` with `tile`, one texel to a pixel of the screen, from its top left corner;
/// `false` if it can't be drawn.
pub(super) fn cover(bounds: Bounds<Pixels>, tile: &Arc<RenderImage>, window: &mut Window) -> bool {
    let side = px(TILE as f32 / window.scale_factor());
    let mut y = bounds.top();
    while y < bounds.bottom() {
        let mut x = bounds.left();
        while x < bounds.right() {
            let at = Bounds::new(point(x, y), size(side, side));
            let drawn = window
                .paint_image(bounds, at, Corners::default(), Arc::clone(tile), 0, false)
                .is_ok();
            if !drawn {
                return false;
            }
            x += side;
        }
        y += side;
    }
    true
}

/// A tile of clear pixels with specks a few levels lighter and darker, to lay over a picture
/// whose own colors are stretched ([`super::highlights_page`]'s backdrop).
pub(super) fn specks() -> Option<RenderImage> {
    /// A speck's opacity: it moves the color under it by about three levels at most.
    const SPECK: u8 = 5;
    let mut bytes = Vec::with_capacity((TILE * TILE * 4) as usize);
    for y in 0..TILE {
        for x in 0..TILE {
            bytes.extend(match noise(x, y) & 3 {
                0 => [0, 0, 0, SPECK],
                3 => [255, 255, 255, SPECK],
                _ => [0; 4],
            });
        }
    }
    let buffer = image::RgbaImage::from_raw(TILE, TILE, bytes)?;
    Some(RenderImage::new(vec![image::Frame::new(buffer)]))
}

/// The tile for `color`, made now if the last one was for another color (whose texture every
/// window lets go once this frame is drawn).
fn tile_for(color: Rgba, cx: &mut App) -> Option<Arc<RenderImage>> {
    let key = pack(color);
    TILE_CACHE.with_borrow_mut(|cache| {
        if let Some((made_for, tile)) = cache.as_ref()
            && *made_for == key
        {
            return Some(Arc::clone(tile));
        }
        let tile = Arc::new(make_tile(color)?);
        if let Some((_, old)) = cache.replace((key, Arc::clone(&tile))) {
            cx.defer(move |cx| cx.drop_image(old, None));
        }
        Some(tile)
    })
}

/// `color` as four bytes, for telling tiles apart.
fn pack(color: Rgba) -> u32 {
    u32::from_be_bytes([
        channel(color.r),
        channel(color.g),
        channel(color.b),
        channel(color.a),
    ])
}

fn channel(v: f32) -> u8 {
    (v.clamp(0., 1.) * 255.).round() as u8
}

/// A tile of `color` (BGRA, unpremultiplied, as GPUI draws images) with the grain in it.
fn make_tile(color: Rgba) -> Option<RenderImage> {
    let alpha = channel(color.a);
    let step = grain_step(color.a);
    let base = [channel(color.b), channel(color.g), channel(color.r)];
    let mut bytes = Vec::with_capacity((TILE * TILE * 4) as usize);
    for y in 0..TILE {
        for x in 0..TILE {
            let shift = match noise(x, y) & 3 {
                0 => -step,
                3 => step,
                _ => 0,
            };
            for c in base {
                bytes.push((i16::from(c) + shift).clamp(0, 255) as u8);
            }
            bytes.push(alpha);
        }
    }
    let buffer = image::RgbaImage::from_raw(TILE, TILE, bytes)?;
    Some(RenderImage::new(vec![image::Frame::new(buffer)]))
}

/// How many levels a grain pixel is off the frame's color, so that after its opacity it moves the
/// screen by about one level: one level of a layer at 60% is 0.6 of one on the screen.
fn grain_step(opacity: f32) -> i16 {
    (1. / opacity.max(0.2)).round().clamp(1., 3.) as i16
}

/// A hash of the pixel's place (lowbias32): white noise without a pattern the eye could find, the
/// same every time the tile is made.
const fn noise(x: u32, y: u32) -> u32 {
    let mut h = x.wrapping_mul(0x9e37_79b9) ^ y.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 16;
    h = h.wrapping_mul(0x7feb_352d);
    h ^= h >> 15;
    h = h.wrapping_mul(0x846c_a68b);
    h ^= h >> 16;
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The grain keeps the frame's color on average and its opacity everywhere, and moves a
    /// quarter of the pixels each way.
    #[test]
    fn the_grain_averages_to_the_frame() {
        let color = Rgba {
            r: 0.16,
            g: 0.16,
            b: 0.18,
            a: 0.6,
        };
        let tile = make_tile(color).expect("a tile");
        let bytes = tile.as_bytes(0).expect("one frame");
        let base = i64::from(channel(color.g));
        let (mut sum, mut lighter, mut darker) = (0_i64, 0_usize, 0_usize);
        for texel in bytes.as_chunks::<4>().0 {
            assert_eq!(texel[3], channel(color.a), "the frame's opacity everywhere");
            let g = i64::from(texel[1]);
            sum += g - base;
            lighter += usize::from(g > base);
            darker += usize::from(g < base);
        }
        let n = f64::from(TILE * TILE);
        assert!(
            (sum as f64 / n).abs() < 0.05,
            "mean shift {}",
            sum as f64 / n
        );
        for share in [lighter, darker] {
            let share = share as f64 / n;
            assert!((0.23..0.27).contains(&share), "share {share}");
        }
    }

    /// One level on the screen: a step of two at the dark frame's 60%, three at the light one's
    /// 35%, one for a nearly opaque layer.
    #[test]
    fn the_step_is_about_one_level_on_screen() {
        assert_eq!(grain_step(0.6), 2);
        assert_eq!(grain_step(0.35), 3);
        assert_eq!(grain_step(0.9), 1);
    }
}
