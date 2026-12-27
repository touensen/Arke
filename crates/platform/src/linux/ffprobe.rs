// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A video's or audio file's details (frame size, length, bitrate) for the preview's details,
//! from FFmpeg's `ffprobe` when it is installed, else from GStreamer's discoverer in Arke's own
//! `arke-video-host` (which prints them as `ffprobe` does): in a process of its own, ended past a
//! time limit, as media parsers stall and crash on damaged files. Without either nothing is
//! known, and the details show none.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use arke_core::media_info::MediaDetails;
use serde_json::Value;

use super::thumbnailer::{self, Ran, TIMEOUT};

/// The details of the video or audio file at `path` (absolute); `None` when `ffprobe` isn't
/// installed, can't read the file, or finds nothing. Waits for it, up to `TIMEOUT` (8 s): background
/// threads only.
pub fn media_details(path: &Path) -> Option<MediaDetails> {
    if !path.is_absolute() {
        return None;
    }
    let mut command = Command::new("ffprobe");
    command.args([
        "-v",
        "quiet",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
    ]);
    // As a file, whatever its name: `ffprobe` would take `a:b.mp4`'s `a:` for a protocol.
    let mut input = OsString::from("file:");
    input.push(path);
    command.arg(input);
    match thumbnailer::run(command, TIMEOUT, true) {
        Ran::Exited {
            success: true,
            stdout,
        } => parse(&stdout),
        Ran::NotStarted(_) => {
            let mut command = Command::new(video_host()?);
            command.arg("--details").arg(path);
            match thumbnailer::run(command, TIMEOUT, true) {
                Ran::Exited {
                    success: true,
                    stdout,
                } => parse(&stdout),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Arke's video host, `arke-video-host` next to the running program, when it is installed
/// there. It runs only where GStreamer is installed (it links it). Looked for once.
pub fn video_host() -> Option<&'static Path> {
    static HOST: OnceLock<Option<PathBuf>> = OnceLock::new();
    HOST.get_or_init(|| {
        let host = std::env::current_exe()
            .ok()?
            .with_file_name("arke-video-host");
        host.is_file().then_some(host)
    })
    .as_deref()
}

/// The details in `ffprobe`'s JSON (`-show_format -show_streams`): the first video stream's
/// frame size (not a song's cover art, which is a video stream too), the length, and the bitrate
/// as Windows gives it: a video's total, an audio file's audio stream's.
fn parse(json: &[u8]) -> Option<MediaDetails> {
    let probe: Value = serde_json::from_slice(json).ok()?;
    let streams = probe["streams"].as_array().map_or(&[][..], Vec::as_slice);
    let is = |stream: &Value, kind: &str| stream["codec_type"].as_str() == Some(kind);
    let video = streams
        .iter()
        .find(|&s| is(s, "video") && s["disposition"]["attached_pic"].as_u64() != Some(1));
    let audio = streams.iter().find(|&s| is(s, "audio"));
    // Numbers come as text (`"bit_rate": "121936"`), sizes as numbers.
    let number = |v: &Value| {
        v.as_u64()
            .or_else(|| v.as_str()?.parse().ok())
            .map_or(0, |n: u64| u32::try_from(n).unwrap_or(u32::MAX))
    };
    let seconds = |v: &Value| {
        v.as_str()?
            .parse::<f64>()
            .ok()
            .filter(|s| s.is_finite() && *s > 0.)
    };
    let format = &probe["format"];
    let (width, height) = video.map_or((0, 0), |v| (number(&v["width"]), number(&v["height"])));
    let duration = seconds(&format["duration"])
        .or_else(|| video.or(audio).and_then(|s| seconds(&s["duration"])))
        .unwrap_or(0.);
    let bitrate = match (video, audio) {
        (None, Some(audio)) => match number(&audio["bit_rate"]) {
            0 => number(&format["bit_rate"]),
            known => known,
        },
        _ => number(&format["bit_rate"]),
    };
    let frame_rate = video.map_or(0, |v| frames_per_1000_s(&v["avg_frame_rate"]));
    let details = MediaDetails::from_raw(
        width,
        height,
        (duration * 10_000_000.).round() as u64,
        bitrate,
        frame_rate,
    );
    // The size one sees, not the stored one.
    let details = details.turned(video.map_or(0, rotation));
    (!details.is_empty()).then_some(details)
}

/// How far a video stream is turned when shown, in degrees: the display matrix `ffprobe` lists as
/// side data (`"rotation": -90`, counter-clockwise), or the `rotate` tag older files and
/// versions have (`"rotate": "90"`). Only whether it is a quarter turn matters here, so the sign
/// is not.
fn rotation(video: &Value) -> i64 {
    let matrix = video["side_data_list"]
        .as_array()
        .and_then(|list| list.iter().find_map(|data| data["rotation"].as_f64()));
    let degrees = matrix.or_else(|| video["tags"]["rotate"].as_str()?.trim().parse().ok());
    // `as`: a rotation is a few hundred degrees at most; NaN and huge values become 0 or a bound
    // that is no quarter turn either way.
    degrees.map_or(0, |d| d.round() as i64)
}

/// A frame rate as `ffprobe` writes it (`"30000/1001"`, `"25/1"`), in frames per 1000 seconds as
/// Windows gives it; 0 when unknown (`"0/0"`, missing).
fn frames_per_1000_s(rate: &Value) -> u32 {
    let Some((num, den)) = rate.as_str().and_then(|r| r.split_once('/')) else {
        return 0;
    };
    match (num.trim().parse::<u64>(), den.trim().parse::<u64>()) {
        (Ok(num), Ok(den)) if den > 0 => {
            u32::try_from((num * 1000 + den / 2) / den).unwrap_or(u32::MAX)
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn videos_give_their_frame_length_and_total_bitrate() {
        let json = br#"{"streams": [
            {"index": 0, "codec_type": "video", "width": 1920, "height": 1080,
             "avg_frame_rate": "30000/1001",
             "duration": "12.5", "bit_rate": "4000000", "disposition": {"attached_pic": 0}},
            {"index": 1, "codec_type": "audio", "bit_rate": "128000",
             "disposition": {"attached_pic": 0}}],
            "format": {"duration": "12.512000", "bit_rate": "4135000"}}"#;
        let details = parse(json).unwrap();
        assert_eq!(details.resolution(), Some((1920, 1080)));
        assert_eq!(details.duration_ms, Some(12_512));
        assert_eq!(details.bitrate, Some(4_135_000));
        assert_eq!(details.frame_rate, Some(29_970));
    }

    #[test]
    fn frame_rates_read_as_windows_gives_them() {
        let rate = |r: &str| frames_per_1000_s(&Value::from(r));
        assert_eq!(rate("25/1"), 25_000);
        assert_eq!(rate("24000/1001"), 23_976);
        assert_eq!(rate("0/0"), 0);
        assert_eq!(rate("N/A"), 0);
        assert_eq!(frames_per_1000_s(&Value::Null), 0);
    }

    #[test]
    fn songs_give_their_audio_bitrate_and_no_cover_size() {
        let json = br#"{"streams": [
            {"codec_type": "audio", "bit_rate": "320000", "duration": "187.0"},
            {"codec_type": "video", "width": 600, "height": 600,
             "disposition": {"attached_pic": 1}}],
            "format": {"bit_rate": "325000"}}"#;
        let details = parse(json).unwrap();
        assert_eq!(details.resolution(), None);
        assert_eq!(details.duration_ms, Some(187_000));
        assert_eq!(details.bitrate, Some(320_000));
    }

    /// A video filmed upright is stored sideways with a rotation: it is as big as it looks once
    /// turned, whether the rotation comes as a display matrix (newer `ffprobe`) or a `rotate` tag.
    #[test]
    fn upright_videos_give_the_size_one_sees() {
        let stream = |extra: &str| {
            format!(
                r#"{{"streams": [{{"codec_type": "video", "width": 1920, "height": 1080,
                {extra} "disposition": {{"attached_pic": 0}}}}], "format": {{"duration": "5.0"}}}}"#
            )
        };
        let size = |json: String| parse(json.as_bytes()).unwrap().resolution();
        let matrix = |degrees: i32| {
            stream(&format!(
                r#""side_data_list": [{{"side_data_type": "Display Matrix", "rotation": {degrees}}}],"#
            ))
        };
        assert_eq!(size(matrix(-90)), Some((1080, 1920)));
        assert_eq!(size(matrix(90)), Some((1080, 1920)));
        assert_eq!(size(matrix(180)), Some((1920, 1080)));
        assert_eq!(size(matrix(0)), Some((1920, 1080)));
        assert_eq!(
            size(stream(r#""tags": {"rotate": "270"},"#)),
            Some((1080, 1920))
        );
        assert_eq!(size(stream("")), Some((1920, 1080)));
    }

    #[test]
    fn nothing_known_is_none() {
        assert_eq!(parse(b"{}"), None);
        assert_eq!(parse(br#"{"format": {"duration": "N/A"}}"#), None);
        assert_eq!(parse(b"not json"), None);
    }
}
