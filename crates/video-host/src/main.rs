// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! `arke-video-host`: Arke's video host on Linux, a program of its own next to `arke`.
//!
//! - With no arguments, it plays the videos Arke's Quick Look asks for with GStreamer (#37),
//!   speaking `arke_video`'s protocol on its input and output (`player.rs`). Arke starts it and
//!   ends it (`crates/app/src/video_host.rs`).
//! - `--details <file>` prints a video's details (frame size, length, bitrate) as `ffprobe`'s JSON
//!   would give them, for Arke's preview where `ffprobe` isn't installed (`details.rs`).
//! - `--thumbnail <file> <out.png> <size>` writes a frame of a video as a PNG, as a desktop
//!   thumbnailer would, for Arke's thumbnails where the desktop has no video thumbnailer
//!   (`thumbnail.rs`).
//!
//! It links GStreamer and Arke doesn't, so Arke starts on systems without GStreamer: there this
//! program doesn't (the loader can't find GStreamer's libraries), and Arke goes without.
//! Elsewhere it is a stub that does nothing.
//!
//! It logs on its standard error output: warnings, and with `ARKE_VIDEO_HOST_LOG=debug` (which
//! Arke sets when its own log takes debug lines, and then logs what the host says) what it
//! plays with, such as the video decoder.

#![cfg_attr(
    all(test, target_os = "linux"),
    expect(clippy::unwrap_used, reason = "a failing test should stop right there")
)]

#[cfg(target_os = "linux")]
mod details;
#[cfg(target_os = "linux")]
mod hardware;
#[cfg(target_os = "linux")]
mod player;
#[cfg(target_os = "linux")]
mod thumbnail;

use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(target_os = "linux")]
    return linux();
    #[cfg(not(target_os = "linux"))]
    ExitCode::FAILURE
}

/// How long the host waits with no video open before it exits.
#[cfg(target_os = "linux")]
const IDLE: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(target_os = "linux")]
fn linux() -> ExitCode {
    if log::set_logger(&Stderr).is_ok() {
        let debug = std::env::var_os("ARKE_VIDEO_HOST_LOG").is_some_and(|v| v == "debug");
        log::set_max_level(if debug {
            log::LevelFilter::Debug
        } else {
            log::LevelFilter::Warn
        });
    }
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    let rest: Vec<_> = args.collect();
    match first.as_ref().and_then(|a| a.to_str()) {
        None => {
            arke_video::host::serve::<player::GstPlayer>(IDLE, arke_video::host::stdout());
            ExitCode::SUCCESS
        }
        Some("--details") if rest.len() == 1 => details::run(std::path::Path::new(&rest[0])),
        Some("--thumbnail") if rest.len() == 3 => {
            let size = rest[2].to_str().and_then(|s| s.parse().ok()).unwrap_or(256);
            thumbnail::run(
                std::path::Path::new(&rest[0]),
                std::path::Path::new(&rest[1]),
                size,
            )
        }
        _ => {
            say("usage: arke-video-host [--details <file> | --thumbnail <file> <out.png> <size>]");
            ExitCode::from(2)
        }
    }
}

/// Says something on the standard error output (the command-line uses; Arke discards it).
#[cfg(target_os = "linux")]
fn say(text: &str) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stderr(), "{text}");
}

/// The log: a line per record on the standard error output, which Arke reads (it adds the time).
#[cfg(target_os = "linux")]
struct Stderr;

#[cfg(target_os = "linux")]
impl log::Log for Stderr {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            say(&format!("{} {}", record.level(), record.args()));
        }
    }

    fn flush(&self) {}
}

/// Starts GStreamer, once; the text says why it can't.
#[cfg(target_os = "linux")]
fn init() -> Result<(), String> {
    static INIT: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    INIT.get_or_init(|| gstreamer::init().map_err(|e| format!("GStreamer can't start: {e}")))
        .clone()
}

/// A file's `file://` URI, as GStreamer opens files.
#[cfg(target_os = "linux")]
fn uri(path: &std::path::Path) -> Result<String, String> {
    gstreamer::glib::filename_to_uri(path, None)
        .map(|uri| uri.to_string())
        .map_err(|e| format!("GStreamer can't name the file: {e}"))
}
