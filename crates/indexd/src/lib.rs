// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke's optional background service `arke-indexd`, plus the parts Arke itself uses (protocol,
//! client).
//!
//! The service also lives here, entered through [`cli::run`]: release builds run it as
//! `arke --indexd <command>`, and development can use the standalone `arke-indexd`.
//!
//! - Windows: reads the NTFS USN journal and MFT; a demand-started system service, reached over
//!   a named pipe.
//! - Linux: follows whole file systems with fanotify and keeps its own journal of what changed
//!   ([`linux`]); a systemd service that runs from boot, reached over a Unix socket.

#![cfg_attr(
    test,
    expect(
        clippy::unwrap_used,
        clippy::panic,
        reason = "a failing test should stop right there"
    )
)]
#![cfg_attr(
    all(test, windows),
    expect(clippy::expect_used, reason = "a failing test should stop right there")
)]

pub mod proto;

#[cfg(windows)]
mod changes;
#[cfg(windows)]
pub mod cli;
#[cfg(windows)]
pub mod client;
#[cfg(windows)]
mod install;
#[cfg(windows)]
mod logger;
#[cfg(windows)]
mod mft;
#[cfg(windows)]
mod power;
#[cfg(windows)]
mod removal;
#[cfg(windows)]
pub mod sec;
#[cfg(windows)]
mod server;
#[cfg(windows)]
mod service;
#[cfg(windows)]
mod usn;

#[cfg(windows)]
pub use usn::journal_size;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub use linux::{cli, client};
