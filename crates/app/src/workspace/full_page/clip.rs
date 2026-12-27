// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A step's picture or clip: a WebP, still or animated, with a clear background. A clip is decoded
//! a frame ahead on a thread of its own while it plays, so it never holds more than two frames in
//! memory, and plays over and over until it is paused or let go.

use std::borrow::Cow;
use std::io::Cursor;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, RenderImage, Subscription, Task};
use image::AnimationDecoder as _;
use image::codecs::webp::WebPDecoder;

/// A frame, and how long it stays.
type Shot = (Arc<RenderImage>, Duration);

pub(super) struct Clip {
    bytes: Cow<'static, [u8]>,
    /// The frame on screen; `None` before the first is decoded.
    shown: Option<Arc<RenderImage>>,
    /// Shows the frames as their time comes.
    playing: Option<Task<()>>,
    /// Nothing more to show: a still picture that is on screen.
    done: bool,
    _release: Subscription,
}

impl Clip {
    pub(super) fn new(bytes: Cow<'static, [u8]>, cx: &mut Context<Self>) -> Self {
        Self {
            bytes,
            shown: None,
            playing: None,
            done: false,
            // Out of memory and out of every window's GPU atlas.
            _release: cx.on_release(|this, cx| {
                if let Some(image) = this.shown.take() {
                    crate::media::drop_image_later(image, cx);
                }
            }),
        }
    }

    /// The frame to draw now.
    pub(super) const fn shown(&self) -> Option<&Arc<RenderImage>> {
        self.shown.as_ref()
    }

    /// Plays it from the start, unless it already plays. With animations off, what it comes to:
    /// its first frame until its last one is decoded, which stays.
    pub(super) fn play(&mut self, cx: &mut Context<Self>) {
        if self.done || self.playing.is_some() {
            return;
        }
        let (tx, rx) = flume::bounded(1);
        let bytes = self.bytes.clone();
        let still = !crate::motion::enabled();
        crate::explorer::spawn_thread("highlight-clip", move || {
            if let Err(err) = decode(&bytes, still, &tx) {
                log::debug!("highlight clip not shown: {err}");
            }
        });
        self.playing = Some(cx.spawn(async move |this, cx| {
            let mut due = Instant::now();
            while let Ok((image, stay)) = rx.recv_async().await {
                if this.update(cx, |clip, cx| clip.show(image, cx)).is_err() {
                    return;
                }
                // A frame decoded late doesn't make the next ones hurry.
                due = due.max(Instant::now()) + stay;
                cx.background_executor()
                    .timer(due.saturating_duration_since(Instant::now()))
                    .await;
            }
            let _ = this.update(cx, |clip, _| clip.done = true);
        }));
    }

    /// Stops on the frame shown.
    pub(super) fn pause(&mut self) {
        self.playing = None;
    }

    fn show(&mut self, image: Arc<RenderImage>, cx: &mut Context<Self>) {
        if let Some(before) = self.shown.replace(image) {
            crate::media::drop_image_later(before, cx);
        }
        cx.notify();
    }
}

/// Sends the frames of `bytes` over and over, each when there is room for it, until nobody listens;
/// a picture's only frame once, and with `still` a clip's first and last ones.
fn decode(bytes: &[u8], still: bool, tx: &flume::Sender<Shot>) -> image::ImageResult<()> {
    loop {
        let decoder = WebPDecoder::new(Cursor::new(bytes))?;
        if !decoder.has_animation() {
            let picture = image::DynamicImage::from_decoder(decoder)?;
            let _ = tx.send((drawable(picture.into_rgba8()), Duration::ZERO));
            return Ok(());
        }
        let mut last = None;
        for (n, frame) in decoder.into_frames().enumerate() {
            let frame = frame?;
            if still && n > 0 {
                last = Some(frame);
                continue;
            }
            let stay = if still {
                Duration::ZERO
            } else {
                frame.delay().into()
            };
            if tx.send((drawable(frame.into_buffer()), stay)).is_err() {
                return Ok(());
            }
        }
        if still {
            if let Some(frame) = last {
                let _ = tx.send((drawable(frame.into_buffer()), Duration::ZERO));
            }
            return Ok(());
        }
    }
}

/// `pixels` in the BGRA order GPUI draws.
fn drawable(mut pixels: image::RgbaImage) -> Arc<RenderImage> {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(pixels)]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An animated WebP: a red frame, then a blue block over its right half, 40 ms each.
    pub(super) fn two_frames() -> Vec<u8> {
        let still = |color: [u8; 4], width: u32| {
            let image = image::RgbaImage::from_pixel(width, 8, image::Rgba(color));
            let mut out = Cursor::new(Vec::new());
            image.write_to(&mut out, image::ImageFormat::WebP).unwrap();
            // Without the RIFF header: the picture's own chunk.
            let file = out.into_inner();
            let at = file.windows(4).position(|w| w == b"VP8L").unwrap();
            file[at..].to_vec()
        };
        let u24 = |n: u32| n.to_le_bytes()[..3].to_vec();
        let chunk = |kind: &[u8; 4], data: Vec<u8>| {
            let mut out = kind.to_vec();
            out.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
            out.extend(&data);
            if data.len() % 2 == 1 {
                out.push(0);
            }
            out
        };
        let frame = |x: u32, width: u32, color: [u8; 4]| {
            let mut data = [u24(x / 2), u24(0), u24(width - 1), u24(7), u24(40)].concat();
            // In place of what is under it, not blended (which can be a level off).
            data.push(2);
            data.extend(still(color, width));
            chunk(b"ANMF", data)
        };
        let mut head = vec![0x12, 0, 0, 0];
        head.extend([u24(15), u24(7)].concat());
        let mut body = b"WEBP".to_vec();
        body.extend(chunk(b"VP8X", head));
        body.extend(chunk(b"ANIM", vec![0; 6]));
        body.extend(frame(0, 16, [255, 0, 0, 255]));
        body.extend(frame(8, 8, [0, 0, 255, 255]));
        chunk(b"RIFF", body)
    }

    /// The colors of a frame's left and right halves, BGRA.
    fn halves(shot: &Shot) -> [[u8; 4]; 2] {
        let bytes = shot.0.as_bytes(0).unwrap();
        [0, 15].map(|x| bytes[x * 4..x * 4 + 4].try_into().unwrap())
    }

    const RED: [u8; 4] = [0, 0, 255, 255];
    const BLUE: [u8; 4] = [255, 0, 0, 255];

    #[test]
    fn a_clip_goes_round_and_ends_with_its_listener() {
        let bytes = two_frames();
        let (tx, rx) = flume::bounded(1);
        let thread = std::thread::spawn(move || decode(&bytes, false, &tx).unwrap());
        let shots: Vec<Shot> = rx.iter().take(3).collect();
        assert_eq!(halves(&shots[0]), [RED, RED]);
        assert_eq!(halves(&shots[1]), [RED, BLUE], "drawn over the first");
        assert_eq!(halves(&shots[2]), [RED, RED], "from the start again");
        assert_eq!(shots[0].1, Duration::from_millis(40));
        drop(rx);
        thread.join().unwrap();
    }

    #[test]
    fn without_animations_it_comes_to_its_last_frame() {
        let (tx, rx) = flume::unbounded();
        decode(&two_frames(), true, &tx).unwrap();
        drop(tx);
        let shots: Vec<_> = rx.iter().map(|shot| halves(&shot)).collect();
        assert_eq!(shots, [[RED, RED], [RED, BLUE]]);
    }

    #[test]
    fn a_picture_is_one_frame() {
        let image = image::RgbaImage::from_pixel(16, 9, image::Rgba([10, 20, 30, 128]));
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, image::ImageFormat::WebP).unwrap();
        let (tx, rx) = flume::unbounded();
        decode(&out.into_inner(), false, &tx).unwrap();
        drop(tx);
        let shots: Vec<_> = rx.iter().map(|shot| halves(&shot)[0]).collect();
        assert_eq!(shots, [[30, 20, 10, 128]]);
        assert!(decode(b"not a picture", false, &flume::unbounded().0).is_err());
    }
}
