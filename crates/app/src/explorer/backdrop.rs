// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The background image under the file list.
//!
//! It is held no larger than it takes to cover the screen it shows on, and of an animated picture
//! only the first frame, which is all that is drawn. GPUI's own loader keeps the picture at its
//! full size and every frame of it: a Full HD GIF of two minutes' worth of frames took a gigabyte,
//! and as much again in each window's GPU memory.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{App, Global, IntoElement, RenderImage, Styled as _, Window, div, prelude::*};

use crate::theme;

/// The picture to load: a file, and the pixels it has to cover.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Source {
    path: PathBuf,
    area: (u32, u32),
}

/// Reads and decodes a [`Source`] in the background, once for all windows.
struct Loader;

impl gpui::Asset for Loader {
    type Source = Source;
    type Output = Option<Arc<RenderImage>>;

    fn load(source: Source, cx: &mut App) -> impl Future<Output = Self::Output> + Send + 'static {
        let svg = cx.svg_renderer();
        async move {
            let bytes = match std::fs::read(&source.path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    log::warn!("the background image can't be read: {error}");
                    return None;
                }
            };
            match arke_core::thumbs::decode_cover(&bytes, source.area) {
                Ok(picture) => crate::media::to_render_image(picture),
                // A path typed in Settings may name an SVG.
                Err(error) => svg
                    .render_single_frame(&bytes, 1.0)
                    .inspect_err(|_| log::warn!("the background image can't be shown: {error}"))
                    .ok(),
            }
        }
    }
}

/// The background image held in memory: drawn since the app started or since it was last dropped.
/// Asking GPUI for this one starts no decode nobody wants.
struct BackdropHeld(Source);

impl Global for BackdropHeld {}

/// Background image covering the list paper, drawn underneath. `None` if unset.
pub(super) fn layer(window: &mut Window, cx: &mut App) -> Option<impl IntoElement + use<>> {
    let Some((path, opacity)) = theme::backdrop() else {
        release(cx);
        return None;
    };
    let image = image(path, window, cx);
    Some(
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .rounded(theme::r_paper())
            .overflow_hidden()
            .opacity(opacity)
            .children(image.map(|image| {
                gpui::img(image)
                    .size_full()
                    .object_fit(gpui::ObjectFit::Cover)
            })),
    )
}

/// The picture at `path`, once it is decoded, large enough for `window`.
fn image(path: PathBuf, window: &mut Window, cx: &mut App) -> Option<Arc<RenderImage>> {
    let held = cx.try_global::<BackdropHeld>().map(|held| held.0.clone());
    let held = held.filter(|held| held.path == path);
    let shown = pixels(window.viewport_size(), window);
    let source = match held {
        Some(held) if held.area.0 >= shown.0 && held.area.1 >= shown.1 => held,
        held => {
            // The whole screen at once: the window can grow to that. Never smaller than before,
            // so that windows on two screens don't take turns.
            let screen = window
                .display(cx)
                .map_or((0, 0), |screen| pixels(screen.bounds().size, window));
            let area = [shown, held.as_ref().map_or((0, 0), |held| held.area)]
                .into_iter()
                .fold(screen, |a, b| (a.0.max(b.0), a.1.max(b.1)));
            if held.is_some() {
                // Larger than the one the windows on another screen drew, which goes.
                cx.refresh_windows();
            }
            release(cx);
            let source = Source { path, area };
            cx.set_global(BackdropHeld(source.clone()));
            crate::droppable::register(cx, "background image", |cx, _| {
                // Open windows keep it: dropping it under them would show an empty paper until it
                // was decoded again, and a minimized one is restored to it. The next window
                // decodes it again.
                if cx.windows().is_empty() {
                    release(cx);
                }
            });
            source
        }
    };
    window.use_asset::<Loader>(&source, cx).flatten()
}

/// `size` in the pixels of `window`'s screen.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a screen's size is small and not negative"
)]
fn pixels(size: gpui::Size<gpui::Pixels>, window: &Window) -> (u32, u32) {
    let scale = window.scale_factor();
    let whole = |length: gpui::Pixels| (f32::from(length) * scale).round() as u32;
    (whole(size.width), whole(size.height))
}

/// Gives back the background image's pixels and its copies in the windows' GPU memory.
fn release(cx: &mut App) {
    if !cx.has_global::<BackdropHeld>() {
        return;
    }
    let BackdropHeld(source) = cx.remove_global::<BackdropHeld>();
    // Already asked for (it was held), so this starts nothing.
    if let Some(Some(image)) = cx.fetch_asset::<Loader>(&source) {
        crate::media::drop_image_later(image, cx);
    }
    cx.remove_asset::<Loader>(&source);
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    struct Paper;

    impl Render for Paper {
        fn render(
            &mut self,
            window: &mut Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            div().size_full().children(layer(window, cx))
        }
    }

    /// The pixels held for the background image, if there is one.
    fn held(cx: &mut App) -> Option<(i32, i32)> {
        let source = cx.try_global::<BackdropHeld>()?.0.clone();
        let image = cx.fetch_asset::<Loader>(&source)??;
        let size = image.size(0);
        assert_eq!(image.frame_count(), 1);
        Some((size.width.0, size.height.0))
    }

    /// A picture is held at the size that covers the screen, one of an animation's frames, and
    /// only the one that is set.
    #[gpui::test]
    fn only_what_the_screen_takes_is_held(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big.png");
        let gif = dir.path().join("moving.gif");
        image::RgbaImage::from_pixel(6000, 3000, image::Rgba([1, 2, 3, 255]))
            .save(&big)
            .unwrap();
        let mut frames = image::codecs::gif::GifEncoder::new(std::fs::File::create(&gif).unwrap());
        frames
            .encode_frames((0..3).map(|n| {
                image::Frame::new(image::RgbaImage::from_pixel(
                    40,
                    20,
                    image::Rgba([n * 80, 0, 0, 255]),
                ))
            }))
            .unwrap();
        drop(frames);

        let (_, cx) = cx.add_window_view(|_, _| Paper);
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        };
        draw(cx);
        assert!(!cx.update(|_, cx| cx.has_global::<BackdropHeld>()));
        theme::set_backdrop(Some((big, 0.5)));
        draw(cx);
        cx.update(|window, cx| {
            let screen = window.display(cx).unwrap().bounds().size;
            let first = cx.global::<BackdropHeld>().0.clone();
            assert_eq!(first.area, pixels(screen, window));
        });
        cx.run_until_parked();
        let before = cx.update(|_, cx| {
            let (w, h) = cx.global::<BackdropHeld>().0.area;
            let (width, height) = held(cx).expect("decoded");
            assert!(width < 6000, "shrunk");
            let covers = |side: i32, of: u32| side >= of.cast_signed();
            assert!(covers(width, w) && covers(height, h), "still covers");
            cx.global::<BackdropHeld>().0.clone()
        });

        theme::set_backdrop(Some((gif, 0.5)));
        draw(cx);
        cx.run_until_parked();
        let before = cx.update(|_, cx| {
            assert!(!cx.has_asset::<Loader>(&before), "the one before is gone");
            assert_eq!(held(cx), Some((40, 20)), "never enlarged, one frame");
            cx.global::<BackdropHeld>().0.clone()
        });

        theme::set_backdrop(None);
        draw(cx);
        cx.update(|_, cx| {
            assert!(!cx.has_asset::<Loader>(&before));
            assert!(!cx.has_global::<BackdropHeld>());
        });
    }
}
