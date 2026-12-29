// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! arke-remote: remote locations (SFTP, WebDAV, FTP, and phones over Windows Portable Devices)
//! behind Arke's [`arke_core::Fs`] trait.
//!
//! A remote folder is a path holding its URL (see [`arke_core::remote`]). [`RoutingFs`] sends
//! those to [`Remotes`], which keeps the connections; file operations (copy in and out,
//! rename, delete) are methods on [`Remotes`]. Everything blocks and must run on background
//! threads; every network step has a timeout.

// Tests may unwrap / panic.
#![cfg_attr(
    test,
    expect(
        clippy::unwrap_used,
        clippy::panic,
        reason = "a failing test should stop right there"
    )
)]

rust_i18n::i18n!("locales", fallback = "en");

pub mod creds;
pub mod dav;
pub mod error;
mod ftp;
#[cfg(windows)]
pub mod http;
pub mod hub;
pub mod known_hosts;
#[cfg(test)]
mod live_tests;
pub mod mtp;
pub mod redirect;
pub mod routing;
#[cfg(not(target_family = "wasm"))]
mod rsa_key;
#[cfg(not(target_family = "wasm"))]
mod sftp;
#[cfg(target_family = "wasm")]
mod sftp_web;
#[cfg(target_family = "wasm")]
use sftp_web as sftp;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
#[cfg(any(test, feature = "test-support"))]
pub mod testing_dav;
#[cfg(any(test, feature = "test-support"))]
pub mod testing_ftp;
#[cfg(any(test, feature = "test-support"))]
pub mod testing_mtp;
#[cfg(windows)]
pub mod wpd;

/// The encodings [`Remotes::set_name_encoding`] takes.
pub use encoding_rs::Encoding;
pub use error::{HostKey, RemoteError, RemoteResult};
pub use hub::{NoProgress, Remotes, RemotesConfig, TransferSink};
pub use routing::RoutingFs;
