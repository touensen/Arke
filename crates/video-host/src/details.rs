// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! `--details <file>`: a video's or audio file's details from GStreamer's discoverer, printed as
//! the subset of `ffprobe -print_format json -show_format -show_streams` Arke reads
//! (`arke_platform`'s `linux/ffprobe.rs`), so one parser reads either.

use std::io::Write as _;
use std::path::Path;
use std::process::ExitCode;

use gstreamer as gst;
use gstreamer_pbutils as gst_pbutils;
use serde_json::{Value, json};

/// Longest the discoverer may take with the file (Arke ends the program after 8 s).
const TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(6);

pub(crate) fn run(path: &Path) -> ExitCode {
    match details(path) {
        Ok(json) => {
            let mut out = std::io::stdout().lock();
            match writeln!(out, "{json}").and_then(|()| out.flush()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            }
        }
        Err(err) => {
            crate::say(&err);
            ExitCode::FAILURE
        }
    }
}

/// What the discoverer finds in the file, as `ffprobe`'s JSON.
fn details(path: &Path) -> Result<Value, String> {
    crate::init()?;
    let discoverer = gst_pbutils::Discoverer::new(TIMEOUT).map_err(|e| e.to_string())?;
    let info = discoverer
        .discover_uri(&crate::uri(path)?)
        .map_err(|e| e.to_string())?;
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    let video = info
        .video_streams()
        .iter()
        .map(|v| Stream {
            video: true,
            width: v.width(),
            height: v.height(),
            bitrate: v.bitrate(),
            picture: v.is_image(),
        })
        .collect::<Vec<_>>();
    let audio = info
        .audio_streams()
        .iter()
        .map(|a| Stream {
            video: false,
            width: 0,
            height: 0,
            bitrate: a.bitrate(),
            picture: false,
        })
        .collect::<Vec<_>>();
    let duration = info.duration().map(gst::ClockTime::seconds_f64);
    Ok(probe_json(&video, &audio, duration, size))
}

/// A stream as the JSON says it.
struct Stream {
    video: bool,
    width: u32,
    height: u32,
    /// Bits per second; 0 when unknown.
    bitrate: u32,
    /// A still picture: an audio file's cover.
    picture: bool,
}

/// The JSON `ffprobe` would print for these streams: numbers as it gives them (sizes as numbers,
/// the rest as text), the whole file's bitrate from its size and length.
fn probe_json(video: &[Stream], audio: &[Stream], duration: Option<f64>, size: u64) -> Value {
    let streams: Vec<Value> = video
        .iter()
        .chain(audio)
        .map(|s| {
            let mut stream = json!({
                "codec_type": if s.video { "video" } else { "audio" },
                "disposition": {"attached_pic": u8::from(s.picture)},
            });
            if s.video {
                stream["width"] = json!(s.width);
                stream["height"] = json!(s.height);
            }
            if s.bitrate > 0 {
                stream["bit_rate"] = json!(s.bitrate.to_string());
            }
            stream
        })
        .collect();
    let mut format = json!({});
    if let Some(seconds) = duration.filter(|s| s.is_finite() && *s > 0.) {
        format["duration"] = json!(format!("{seconds:.6}"));
        if size > 0 {
            format["bit_rate"] = json!(((size as f64 * 8. / seconds).round() as u64).to_string());
        }
    }
    json!({"streams": streams, "format": format})
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The JSON has what `ffprobe`'s parser reads, as it reads it: a video's size, the length
    /// and the file's bitrate; an audio file's cover marked as such.
    #[test]
    fn details_read_as_ffprobe_gives_them() {
        let video = [Stream {
            video: true,
            width: 1920,
            height: 1080,
            bitrate: 0,
            picture: false,
        }];
        let audio = [Stream {
            video: false,
            width: 0,
            height: 0,
            bitrate: 128_000,
            picture: false,
        }];
        let json = probe_json(&video, &audio, Some(10.), 5_000_000);
        assert_eq!(json["streams"][0]["codec_type"], "video");
        assert_eq!(json["streams"][0]["width"], 1920);
        assert_eq!(json["streams"][0]["disposition"]["attached_pic"], 0);
        assert!(json["streams"][0].get("bit_rate").is_none());
        assert_eq!(json["streams"][1]["bit_rate"], "128000");
        assert_eq!(json["format"]["duration"], "10.000000");
        assert_eq!(json["format"]["bit_rate"], "4000000");
        let cover = [Stream {
            picture: true,
            ..video[0]
        }];
        let song = probe_json(&cover, &audio, None, 1);
        assert_eq!(song["streams"][0]["disposition"]["attached_pic"], 1);
        assert_eq!(song["format"], json!({}));
    }
}
