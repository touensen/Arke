// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What the highlights are shown on: a few soft lights over a plain color, another set for each
//! highlight and theme, with a fine grain over them. The lights are drawn small, once, and
//! stretched over the page (they have no edges to lose); the grain keeps the stretched levels
//! from showing as bands. The list's small pictures are on the same lights, without the grain.

use std::cell::OnceCell;
use std::sync::Arc;

use gpui::{Bounds, Corners, Pixels, RenderImage, Window, point, size};

/// The lights are placed on a page of this size, and stretched with the window.
const PAGE: (f32, f32) = (1200., 720.);
/// The small picture's size.
const SMALL: (u32, u32) = (240, 144);

/// One light: how far it reaches (a flat ellipse), its middle in parts of the page, its color, and
/// where on the way out it is gone.
struct Light {
    reach: (f32, f32),
    at: (f32, f32),
    color: u32,
    end: f32,
}

const fn light(reach: (f32, f32), at: (f32, f32), color: u32, end: f32) -> Light {
    Light {
        reach,
        at,
        color,
        end,
    }
}

/// A highlight's lights, the topmost first, and the color under them.
type Lights = ([Light; 4], u32);

/// For the highlights in turn, in the light theme.
const LIGHT: [Lights; 4] = [
    (
        [
            light((760., 520.), (0.04, 0.), 0xfbe3c6, 1.),
            light((820., 560.), (0.62, 0.), 0xf3c9a8, 0.75),
            light((760., 560.), (1., 1.), 0xb7c9ea, 0.75),
            light((700., 480.), (0.2, 1.12), 0xe7cfe2, 0.75),
        ],
        0xecdcd3,
    ),
    (
        [
            light((760., 520.), (0., 0.), 0xdcead0, 1.),
            light((780., 560.), (1., 0.12), 0xb9d6ea, 0.75),
            light((700., 520.), (0.6, 1.1), 0xf0d9c0, 0.75),
            NONE,
        ],
        0xdfe4dc,
    ),
    (
        [
            light((760., 520.), (0., 0.04), 0xf8dfd2, 1.),
            light((780., 560.), (1., 0.), 0xcfc6ee, 0.75),
            light((700., 520.), (0.5, 1.12), 0xbfe0d8, 0.75),
            NONE,
        ],
        0xe6dfe3,
    ),
    (
        [
            light((760., 520.), (1., 0.), 0xe9c3d9, 0.75),
            light((780., 520.), (0.4, 1.1), 0xc9c2ee, 0.75),
            light((700., 480.), (0., 0.), 0xfbe1c8, 1.),
            NONE,
        ],
        0xe6dce4,
    ),
];

/// The same places in the dark theme's colors.
const DARK: [([u32; 4], u32); 4] = [
    ([0x4b3220, 0x5a3424, 0x24395f, 0x3b2a45], 0x2b2426),
    ([0x2c4325, 0x23406a, 0x4a2d22, 0], 0x25282a),
    ([0x4a2c20, 0x3a2f63, 0x1f4d45, 0], 0x29262b),
    ([0x5a2c46, 0x352d5e, 0x3d2c1f, 0], 0x2a2630),
];

/// No light.
const NONE: Light = light((0., 0.), (0., 0.), 0, 0.);

/// The highlights' backdrops, each drawn the first time it is shown.
#[derive(Default)]
pub(in crate::workspace) struct Backdrops {
    /// By highlight and theme.
    drawn: [[OnceCell<Option<Arc<RenderImage>>>; 2]; 4],
    grain: OnceCell<Option<Arc<RenderImage>>>,
}

impl Backdrops {
    /// Highlight `ix`'s lights in the dark theme or the light one.
    pub(in crate::workspace) fn lights(&self, ix: usize, dark: bool) -> Option<Arc<RenderImage>> {
        let ix = ix % LIGHT.len();
        self.drawn[ix][usize::from(dark)]
            .get_or_init(|| draw(ix, dark))
            .clone()
    }

    pub(super) fn grain(&self) -> Option<Arc<RenderImage>> {
        self.grain
            .get_or_init(|| super::super::grain::specks().map(Arc::new))
            .clone()
    }

    /// Every picture drawn, to be let go with the page.
    pub(in crate::workspace) fn take(&mut self) -> Vec<Arc<RenderImage>> {
        self.drawn
            .iter_mut()
            .flatten()
            .chain(std::iter::once(&mut self.grain))
            .filter_map(|cell| cell.take().flatten())
            .collect()
    }
}

/// Draws highlight `ix`'s `lights` over `bounds`, whose corners are `round`; the color under them
/// if they couldn't be drawn.
pub(in crate::workspace) fn paint(
    bounds: Bounds<Pixels>,
    round: Corners<Pixels>,
    (ix, dark): (usize, bool),
    lights: Option<Arc<RenderImage>>,
    window: &mut Window,
) {
    let Some(lights) = lights else {
        let ix = ix % LIGHT.len();
        let plain = gpui::rgb(if dark { DARK[ix].1 } else { LIGHT[ix].1 });
        window.paint_quad(gpui::fill(bounds, plain).corner_radii(round));
        return;
    };
    // Half a texel past each edge, where a stretched picture would mix with what is beside it.
    let over = point(
        bounds.size.width / SMALL.0 as f32,
        bounds.size.height / SMALL.1 as f32,
    );
    let place = Bounds::new(
        bounds.origin - over,
        size(
            bounds.size.width + over.x * 2.,
            bounds.size.height + over.y * 2.,
        ),
    );
    if let Err(err) = window.paint_image(bounds, place, round, lights, 0, false) {
        log::debug!("the highlights' backdrop not drawn: {err}");
    }
}

fn channels(color: u32) -> [f32; 3] {
    [16, 8, 0].map(|shift| ((color >> shift) & 0xff) as f32)
}

/// The small picture of highlight `ix`'s lights.
fn draw(ix: usize, dark: bool) -> Option<Arc<RenderImage>> {
    let (lights, base) = &LIGHT[ix];
    let (colors, base) = if dark {
        DARK[ix]
    } else {
        ([0, 1, 2, 3].map(|n| lights[n].color), *base)
    };
    let mut bytes = Vec::with_capacity((SMALL.0 * SMALL.1 * 4) as usize);
    for y in 0..SMALL.1 {
        for x in 0..SMALL.0 {
            let at = (
                (x as f32 + 0.5) / SMALL.0 as f32 * PAGE.0,
                (y as f32 + 0.5) / SMALL.1 as f32 * PAGE.1,
            );
            let mut pixel = channels(base);
            for (light, color) in lights.iter().zip(colors).rev() {
                let share = light.share(at);
                for (channel, own) in pixel.iter_mut().zip(channels(color)) {
                    *channel += (own - *channel) * share;
                }
            }
            let [r, g, b] = pixel.map(|c| c.round().clamp(0., 255.) as u8);
            bytes.extend([b, g, r, 255]);
        }
    }
    let buffer = image::RgbaImage::from_raw(SMALL.0, SMALL.1, bytes)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

impl Light {
    /// How much of its color `at` has: all of it in its middle, none where it ends.
    fn share(&self, at: (f32, f32)) -> f32 {
        if self.end <= 0. {
            return 0.;
        }
        let x = self.at.0.mul_add(-PAGE.0, at.0) / self.reach.0;
        let y = self.at.1.mul_add(-PAGE.1, at.1) / self.reach.1;
        (1. - x.hypot(y) / self.end).clamp(0., 1.)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every highlight has its own lights in each theme: the corners take their light's color, and
    /// the dark theme's are dark enough for light text everywhere (and the other way round).
    #[test]
    fn each_highlight_has_its_own_lights() {
        for ix in 0..LIGHT.len() {
            for dark in [false, true] {
                let image = draw(ix, dark).expect("a picture");
                let bytes = image.as_bytes(0).expect("one frame");
                for texel in bytes.as_chunks::<4>().0 {
                    let [b, g, r, a] = texel.map(f32::from);
                    assert_eq!(a, 255.);
                    let light = 0.2126f32.mul_add(r, 0.7152f32.mul_add(g, 0.0722 * b));
                    if dark {
                        assert!(light < 80., "highlight {ix}, dark: {light}");
                    } else {
                        assert!(light > 180., "highlight {ix}, light: {light}");
                    }
                }
            }
        }
        let corner = |ix| draw(ix, false).unwrap().as_bytes(0).unwrap()[..3].to_vec();
        assert_ne!(corner(0), corner(1));
    }
}
