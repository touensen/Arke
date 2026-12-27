// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! arke-video: what Arke and the process that plays its videos share (#37).
//!
//! Videos playing in Quick Look are decoded in a process of their own, never in Arke's: a decoder
//! that crashes or hangs costs only its video. On Windows that process is `arke.exe --video-host`
//! (Media Foundation); on Linux it is `arke-video-host` (GStreamer), a program of its own so that
//! Arke itself never links GStreamer and starts where it isn't installed. The app's
//! `video_host.rs` starts, keeps and ends them.
//!
//! - [`protocol`]: the messages, one JSON object per line.
//! - [`host`]: the host's loop, which plays what Arke asks with a [`host::Player`].
//! - [`ring`] and [`wire`] (Linux): the frames come through memory the host shares with Arke, a
//!   ring of NV12 pictures in a sealed memfd, whose descriptor travels with the `opened` or
//!   `resized` report over the host's socket.
//!
//! This crate is small on purpose: the Linux host links it and GStreamer, and nothing of Arke's
//! user interface. The system calls the shared memory needs live here rather than in
//! arke-platform for that reason.

// Tests may unwrap.
#![cfg_attr(
    test,
    expect(clippy::unwrap_used, reason = "a failing test should stop right there")
)]

pub mod host;
pub mod protocol;
#[cfg(target_os = "linux")]
pub mod ring;
#[cfg(target_os = "linux")]
pub mod wire;
