// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! `--thumbnail <file> <out.png> <size>`: a frame a tenth of the way into a video, no larger than
//! `size` on its longer side, written as a PNG, as a desktop thumbnailer would (Arke runs it like
//! one where the desktop has none for videos: `arke_platform`'s `linux/thumbnailer.rs`).

use std::path::Path;
use std::process::ExitCode;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use gstreamer_video::prelude::*;

/// Longest a step (loading, seeking) may take.
const TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(6);

pub(crate) fn run(input: &Path, output: &Path, size: u32) -> ExitCode {
    match thumbnail(input, output, size.clamp(16, 2048)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            crate::say(&err);
            ExitCode::FAILURE
        }
    }
}

fn thumbnail(input: &Path, output: &Path, size: u32) -> Result<(), String> {
    crate::init()?;
    let playbin = gst::ElementFactory::make("playbin")
        .build()
        .map_err(|e| e.to_string())?;
    let longest = i32::try_from(size).unwrap_or(i32::MAX);
    let caps = gst_video::VideoCapsBuilder::new()
        .format(gst_video::VideoFormat::Rgb)
        .width_range(1..=longest)
        .height_range(1..=longest)
        .pixel_aspect_ratio(gst::Fraction::new(1, 1))
        .build();
    let sink = gst_app::AppSink::builder().caps(&caps).sync(false).build();
    playbin.set_property("uri", crate::uri(input)?.as_str());
    playbin.set_property("video-sink", &sink);
    // The picture only: no sound device is opened.
    playbin.set_property_from_str("flags", "video");
    let pipeline = Stop(playbin);
    let playbin = &pipeline.0;
    let loaded = |what: &str| match playbin.state(TIMEOUT).0 {
        Ok(gst::StateChangeSuccess::Async) => Err(format!("GStreamer took too long {what}")),
        Ok(_) => Ok(()),
        Err(_) => Err(format!("GStreamer can't play it ({what})")),
    };
    playbin
        .set_state(gst::State::Paused)
        .map_err(|e| e.to_string())?;
    loaded("loading it")?;
    // A tenth in: past black openings and fades, still the video's own picture.
    if let Some(duration) = playbin.query_duration::<gst::ClockTime>()
        && duration > gst::ClockTime::from_seconds(3)
    {
        let at = duration / 10;
        if playbin
            .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT, at)
            .is_ok()
        {
            loaded("seeking")?;
        }
    }
    let sample = sink
        .try_pull_preroll(TIMEOUT)
        .ok_or("GStreamer gave no picture")?;
    let picture = rgb(&sample).ok_or("GStreamer's picture can't be read")?;
    picture
        .save_with_format(output, image::ImageFormat::Png)
        .map_err(|e| e.to_string())
}

/// A sample's RGB picture, its rows packed.
fn rgb(sample: &gst::Sample) -> Option<image::RgbImage> {
    let info = gst_video::VideoInfo::from_caps(sample.caps()?).ok()?;
    let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(sample.buffer()?, &info).ok()?;
    let stride = usize::try_from(*frame.plane_stride().first()?).ok()?;
    let data = frame.plane_data(0).ok()?;
    pack(data, stride, info.width(), info.height())
}

/// Packs `height` rows of `width` RGB pixels lying `stride` bytes apart.
fn pack(data: &[u8], stride: usize, width: u32, height: u32) -> Option<image::RgbImage> {
    let row = 3 * width as usize;
    if stride < row {
        return None;
    }
    let mut packed = Vec::with_capacity(row * height as usize);
    for line in data.chunks(stride).take(height as usize) {
        packed.extend_from_slice(line.get(..row)?);
    }
    image::RgbImage::from_raw(width, height, packed)
}

/// Stops the pipeline however the thumbnail ends.
struct Stop(gst::Element);

impl Drop for Stop {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Padded rows are packed; too little data or a stride narrower than a row gives nothing.
    #[test]
    fn rows_are_packed() {
        let data = [1, 2, 3, 4, 5, 6, 0, 0, 7, 8, 9, 10, 11, 12, 0, 0];
        let picture = pack(&data, 8, 2, 2).unwrap();
        assert_eq!(picture.as_raw(), &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        assert!(pack(&data[..10], 8, 2, 2).is_none());
        assert!(pack(&data, 4, 2, 2).is_none());
    }
}
