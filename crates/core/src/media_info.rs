// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What the system knows about a video or audio file (#574): its picture size, length, bitrate
//! and frame rate, as File Explorer's Details show them. Read by the platform (Windows: the
//! property system, in the thumbnail host process) and shown in the preview's details.

use serde::{Deserialize, Serialize};

/// A video's or audio file's details; each one `None` when the system doesn't know it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MediaDetails {
    /// Picture width in pixels (videos).
    pub width: Option<u32>,
    /// Picture height in pixels (videos).
    pub height: Option<u32>,
    /// Length in milliseconds.
    pub duration_ms: Option<u64>,
    /// Bits per second: a video's total bitrate, an audio file's encoding bitrate.
    pub bitrate: Option<u32>,
    /// A video's frames per 1000 seconds (29.97 fps is 29,970), as Windows'
    /// `System.Video.FrameRate` has it.
    pub frame_rate: Option<u32>,
}

impl MediaDetails {
    /// Details from the raw values the system gives: sizes and rates of 0 mean "unknown", a
    /// length comes in 100-nanosecond units (Windows' `System.Media.Duration`) and a frame rate
    /// in frames per 1000 seconds (`System.Video.FrameRate`).
    pub fn from_raw(
        width: u32,
        height: u32,
        duration_100ns: u64,
        bitrate: u32,
        frame_rate: u32,
    ) -> Self {
        let known = |v: u32| (v > 0).then_some(v);
        Self {
            width: known(width).filter(|_| height > 0),
            height: known(height).filter(|_| width > 0),
            duration_ms: (duration_100ns > 0).then_some(duration_100ns / 10_000),
            bitrate: known(bitrate),
            frame_rate: known(frame_rate),
        }
    }

    /// The details of a video stored turned by `degrees` (clockwise or not, any multiple of 90)
    /// and shown upright: a quarter turn swaps the picture's width and height, so a phone's
    /// 1920 × 1080 clip filmed upright is the 1080 × 1920 one sees.
    #[must_use]
    pub const fn turned(mut self, degrees: i64) -> Self {
        if degrees.rem_euclid(180) == 90 {
            std::mem::swap(&mut self.width, &mut self.height);
        }
        self
    }

    /// Nothing is known.
    pub const fn is_empty(&self) -> bool {
        self.width.is_none()
            && self.height.is_none()
            && self.duration_ms.is_none()
            && self.bitrate.is_none()
            && self.frame_rate.is_none()
    }

    /// Width and height, when both are known.
    pub const fn resolution(&self) -> Option<(u32, u32)> {
        match (self.width, self.height) {
            (Some(w), Some(h)) => Some((w, h)),
            _ => None,
        }
    }
}

/// A length as a media player shows it: `0:05`, `3:07`, `1:02:03` (seconds rounded down, so a
/// 59.9 s clip doesn't read as a minute).
pub fn format_duration(ms: u64) -> String {
    let seconds = ms / 1000;
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// A bitrate in whole kilobits per second, cut rather than rounded as File Explorer does
/// (`128 kbps`, `4,500 kbps`).
pub fn format_bitrate(bits_per_second: u32) -> String {
    let kbps = bits_per_second / 1000;
    format!("{} kbps", crate::format::format_count(kbps as usize))
}

/// A frame rate given in frames per 1000 seconds, to two decimals without the zeros that say
/// nothing: `29.97 fps`, `23.98 fps`, `12.5 fps`, `60 fps`.
pub fn format_frame_rate(per_1000_seconds: u32) -> String {
    let hundredths = (u64::from(per_1000_seconds) + 5) / 10;
    let (whole, part) = (hundredths / 100, hundredths % 100);
    let number = if part == 0 {
        whole.to_string()
    } else if part % 10 == 0 {
        format!("{whole}.{}", part / 10)
    } else {
        format!("{whole}.{part:02}")
    };
    format!("{number} fps")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_values_of_zero_are_unknown() {
        let video = MediaDetails::from_raw(1920, 1080, 1_234_567_890, 4_500_000, 29_970);
        assert_eq!(video.resolution(), Some((1920, 1080)));
        assert_eq!(video.duration_ms, Some(123_456));
        assert_eq!(video.bitrate, Some(4_500_000));
        assert_eq!(video.frame_rate, Some(29_970));
        let song = MediaDetails::from_raw(0, 0, 1_870_000_000, 320_000, 0);
        assert_eq!(song.resolution(), None);
        assert_eq!(song.duration_ms, Some(187_000));
        assert_eq!(song.frame_rate, None);
        assert!(MediaDetails::from_raw(0, 0, 0, 0, 0).is_empty());
        // A frame rate alone is something known.
        assert!(!MediaDetails::from_raw(0, 0, 0, 0, 25_000).is_empty());
        // Half a size isn't a size.
        assert_eq!(MediaDetails::from_raw(1920, 0, 0, 0, 0).width, None);
    }

    #[test]
    fn a_quarter_turn_swaps_the_size() {
        let clip = MediaDetails::from_raw(1920, 1080, 0, 0, 0);
        for degrees in [90, 270, -90, -270, 450] {
            assert_eq!(clip.turned(degrees).resolution(), Some((1080, 1920)));
        }
        for degrees in [0, 180, -180, 360] {
            assert_eq!(clip.turned(degrees).resolution(), Some((1920, 1080)));
        }
        assert_eq!(MediaDetails::default().turned(90), MediaDetails::default());
    }

    #[test]
    fn frame_rates_drop_the_zeros_that_say_nothing() {
        assert_eq!(format_frame_rate(29_970), "29.97 fps");
        assert_eq!(format_frame_rate(60_000), "60 fps");
        assert_eq!(format_frame_rate(25_000), "25 fps");
        assert_eq!(format_frame_rate(59_940), "59.94 fps");
        assert_eq!(format_frame_rate(12_500), "12.5 fps");
        // 24000/1001 fps, as files store it, rounds to two decimals.
        assert_eq!(format_frame_rate(23_976), "23.98 fps");
        assert_eq!(format_frame_rate(29_997), "30 fps");
        assert_eq!(format_frame_rate(240_000), "240 fps");
    }

    #[test]
    fn durations_read_like_a_player() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(5_400), "0:05");
        assert_eq!(format_duration(59_999), "0:59");
        assert_eq!(format_duration(187_000), "3:07");
        assert_eq!(format_duration(3_723_000), "1:02:03");
        assert_eq!(format_duration(36_000_000), "10:00:00");
    }

    #[test]
    fn bitrates_are_whole_kilobits() {
        assert_eq!(format_bitrate(128_000), "128 kbps");
        assert_eq!(format_bitrate(320_499), "320 kbps");
        assert_eq!(format_bitrate(4_500_000), "4,500 kbps");
        assert_eq!(format_bitrate(1_411_200), "1,411 kbps");
    }
}
