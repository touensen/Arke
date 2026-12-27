// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Icons in full color on screen: the pictures of file types ([`crate::file_art`]) and of places
//! ([`arke_ui::place_art`]), drawn once for each look and size and kept.
//!
//! They are drawn at exactly the pixels they take on the display (GPUI's own SVG images are drawn
//! bigger and shrunk), so the small form's edges stay on whole pixels at 100%. Drawing one takes
//! a fraction of a millisecond and a screen of files needs only a few, so it is done when first
//! shown, as GPUI does for every other icon.

use std::collections::HashMap;
use std::sync::Arc;

use arke_core::Entry;
use arke_core::file_look::Look;
use arke_core::thumbs::Thumbnail;
use arke_ui::place_art;
use gpui::{
    AnyElement, App, Global, Pixels, RenderImage, SvgRenderer, SvgSize, Window, img, prelude::*,
    size,
};

use crate::assets::Icon;
use crate::theme;

/// Icons drawn up to this size (at 100% interface scale) take the small form.
const SMALL_UP_TO: f32 = 24.;
/// Drawn icons kept; past it (sizing the icons view with the slider makes many) they are drawn
/// again as needed.
const KEPT: usize = 256;

/// What an icon shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Picture {
    /// A type of file, in its small or its large form.
    File { look: Look, small: bool },
    /// A place, in the dark theme's colors or the light one's.
    Place { icon: Icon, dark: bool },
}

impl Picture {
    fn svg(self) -> Option<String> {
        match self {
            Self::File { look, small } => Some(crate::file_art::svg(&look, small)),
            Self::Place { icon, .. } => place_art::svg(icon, place_art::colors(icon)?),
        }
    }
}

/// A picture and the side in pixels it was drawn at.
type Key = (Picture, i32);

#[derive(Default)]
struct Drawn(HashMap<Key, Arc<RenderImage>>);

impl Global for Drawn {}

/// The icon of `look`, `side` wide.
pub(crate) fn icon(look: Look, side: Pixels) -> AnyElement {
    let small = side <= theme::scaled_px(SMALL_UP_TO);
    picture(Picture::File { look, small }, side)
}

/// The large icon of `entry`'s type as `side` pixels each way, for a picture put together in the
/// background.
pub(crate) fn drawn_type(entry: &Entry, side: u32, renderer: &SvgRenderer) -> Option<Thumbnail> {
    let look = Look::of(arke_core::filetype::file_kind(entry), entry.extension());
    let picture = Picture::File { look, small: false };
    let image = render(picture, i32::try_from(side).ok()?, renderer)?;
    let mut rgba = image.as_bytes(0)?.to_vec();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Thumbnail {
        width: side,
        height: side,
        rgba,
    })
}

/// The icon of a place, `side` wide; `None` for an icon that isn't one, a line in the text color.
pub(crate) fn place(icon: Icon, side: Pixels) -> Option<AnyElement> {
    place_art::colors(icon)?;
    let dark = theme::is_dark();
    Some(picture(Picture::Place { icon, dark }, side))
}

fn picture(picture: Picture, side: Pixels) -> AnyElement {
    let shown = img(move |window: &mut Window, cx: &mut App| {
        let px = (f32::from(side) * window.scale_factor()).round().max(1.) as i32;
        drawn((picture, px), window, cx).map(Ok)
    });
    let shown = shown.size(side).flex_none();
    match picture {
        Picture::File { .. } => shown.into_any_element(),
        Picture::Place { icon, .. } => shown
            .debug_selector(move || format!("place-icon {icon:?}"))
            .into_any_element(),
    }
}

/// `picture` drawn `px` pixels each way.
fn render(picture: Picture, px: i32, renderer: &SvgRenderer) -> Option<Arc<RenderImage>> {
    let side = gpui::DevicePixels(px);
    renderer
        .parse_svg(picture.svg()?.as_bytes())
        .and_then(|svg| renderer.render_parsed(&svg, SvgSize::ExactSize(size(side, side))))
        .inspect_err(|err| log::warn!("icon {picture:?}: {err}"))
        .ok()
}

fn drawn(key: Key, window: &mut Window, cx: &mut App) -> Option<Arc<RenderImage>> {
    if let Some(image) = cx.default_global::<Drawn>().0.get(&key) {
        return Some(Arc::clone(image));
    }
    let (picture, px) = key;
    let image = render(picture, px, &cx.svg_renderer())?;
    let kept = &mut cx.default_global::<Drawn>().0;
    let old = if kept.len() >= KEPT {
        std::mem::take(kept)
    } else {
        HashMap::new()
    };
    kept.insert(key, Arc::clone(&image));
    for (_, image) in old {
        // Also out of GPU memory; what is on screen is drawn again.
        cx.drop_image(image, Some(window));
    }
    Some(image)
}
