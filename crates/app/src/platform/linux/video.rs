// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Quick Look's video frames on Linux: the ring of NV12 pictures a video host
//! (`arke-video-host`) shares, mapped here and read by GPUI's renderer as it presents
//! (`gpui::SharedFrames`).

use std::os::fd::BorrowedFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use arke_video::ring::{Matrix, Reader};

/// A ring of frames a video host writes into and shares with Arke, as `video.rs` holds it on
/// every system (Windows: `gpui::SharedTexture`).
#[derive(Clone, Debug)]
pub(crate) struct SharedTexture {
    /// Names the ring.
    pub(crate) id: u64,
    /// The ring's shared memory, as the descriptor the host handed over (the session closes it).
    pub(crate) handles: Arc<[u64]>,
    /// Which slot holds the frame to draw.
    pub(crate) current: Arc<AtomicUsize>,
    /// The frames' width in pixels.
    pub(crate) width: u32,
    /// The frames' height in pixels.
    pub(crate) height: u32,
    /// What GPUI draws; `None` when the ring couldn't be mapped (or there is none: a sound
    /// file).
    frames: Option<gpui::SharedFrames>,
}

impl SharedTexture {
    /// The ring of `handles` (one descriptor, still open), which `current` says the slot to draw
    /// of. Maps it now, so the descriptor may be closed whenever the session lets it go.
    pub(crate) fn new(
        id: u64,
        handles: Arc<[u64]>,
        current: Arc<AtomicUsize>,
        width: u32,
        height: u32,
    ) -> Self {
        let frames = handles.first().and_then(|&handle| {
            let fd = i32::try_from(handle).ok().filter(|fd| *fd >= 0)?;
            // SAFETY: the session keeps the descriptor the host handed over open until the ring
            // is done with, which is after this; the mapping outlives the descriptor.
            let fd = unsafe { BorrowedFd::borrow_raw(fd) };
            match Reader::open(fd) {
                Ok(reader) => Some(gpui::SharedFrames {
                    id,
                    width,
                    height,
                    source: Arc::new(RingSource {
                        reader,
                        current: Arc::clone(&current),
                    }),
                }),
                Err(err) => {
                    log::info!("video: can't read the host's frames: {err}");
                    None
                }
            }
        });
        Self {
            id,
            handles,
            current,
            width,
            height,
            frames,
        }
    }

    /// What GPUI draws, if the ring could be read.
    pub(crate) fn frames(&self) -> Option<gpui::SharedFrames> {
        self.frames.clone()
    }

    /// The slot holding the frame to draw (the tests ask).
    #[cfg(test)]
    pub(crate) fn current_index(&self) -> usize {
        self.current.load(Ordering::Acquire)
    }
}

impl PartialEq for SharedTexture {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && Arc::ptr_eq(&self.current, &other.current)
            && self.handles == other.handles
            && (self.width, self.height) == (other.width, other.height)
    }
}

impl Eq for SharedTexture {}

/// The renderer's way into a ring: the slot `current` names, read in place while it is held.
struct RingSource {
    reader: Reader,
    current: Arc<AtomicUsize>,
}

impl gpui::FrameSource for RingSource {
    fn read(&self, draw: &mut dyn FnMut(&gpui::Nv12Frame<'_>)) {
        let slot = self.current.load(Ordering::Acquire);
        self.reader.read(slot, |frame| {
            let layout = frame.layout;
            draw(&gpui::Nv12Frame {
                serial: frame.serial,
                width: layout.width,
                height: layout.height,
                y: frame.y,
                y_stride: u32::try_from(layout.y_stride).unwrap_or(u32::MAX),
                cb_cr: frame.cb_cr,
                cb_cr_stride: u32::try_from(layout.cb_cr_stride).unwrap_or(u32::MAX),
                matrix: match frame.color.matrix {
                    Matrix::Bt601 => gpui::YCbCrMatrix::Bt601,
                    Matrix::Bt709 => gpui::YCbCrMatrix::Bt709,
                    Matrix::Bt2020 => gpui::YCbCrMatrix::Bt2020,
                },
                full_range: frame.color.full_range,
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd as _;

    use arke_video::ring::{Color, Writer};

    use super::*;

    /// The renderer reads the frame of the slot the last report named, with its color space;
    /// handles that aren't a ring give nothing to draw.
    #[test]
    fn the_renderer_reads_the_current_slot() {
        let mut writer = Writer::new(32, 18).unwrap();
        let color = Color {
            matrix: Matrix::Bt709,
            full_range: true,
        };
        let first = writer.write(0.5, color, |p| p.y.fill(7)).unwrap();
        let second = writer.write(0.54, color, |p| p.y.fill(9)).unwrap();
        let handle = writer.fd().as_raw_fd() as u64;
        let current = Arc::new(AtomicUsize::new(first));
        let texture = SharedTexture::new(1, Arc::from([handle]), Arc::clone(&current), 32, 18);
        let frames = texture.frames().unwrap();
        assert_eq!((frames.width, frames.height), (32, 18));
        let mut seen = Vec::new();
        let mut read = |f: &gpui::Nv12Frame<'_>| {
            seen.push((f.y[0], f.width, f.y_stride, f.matrix, f.full_range));
        };
        frames.source.read(&mut read);
        current.store(second, Ordering::Release);
        frames.source.read(&mut read);
        assert_eq!(
            seen,
            [
                (7, 32, 64, gpui::YCbCrMatrix::Bt709, true),
                (9, 32, 64, gpui::YCbCrMatrix::Bt709, true)
            ]
        );
        // Not a ring (a test's made-up handles, a pipe): mapped as nothing.
        let none = SharedTexture::new(2, Arc::from([0u64, 1, 2]), current, 32, 18);
        assert!(none.frames().is_none());
    }
}
