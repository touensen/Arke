// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What an HTTPS GET of the system's HTTP stack fails with (Windows: WinHTTP,
//! `windows/http.rs`).

/// Why an HTTPS GET failed. Display is the text shown in Settings > About.
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    /// The URL is not `https://`.
    #[error("only https is supported: {url}")]
    NotHttps {
        /// The rejected URL.
        url: String,
    },
    /// The URL has no usable host or port.
    #[error("not a valid URL: {url}")]
    BadUrl {
        /// The rejected URL.
        url: String,
    },
    /// The system's HTTP stack failed (no network, TLS, proxy, timeout, ...): its text.
    #[error("{0}")]
    System(String),
    /// The server answered with a status other than 200.
    #[error("HTTP {0}")]
    Status(u32),
    /// The body could not be written to the destination.
    #[error("{0}")]
    Write(#[source] std::io::Error),
    /// The body is not UTF-8 text.
    #[error("{0}")]
    NotText(#[from] std::string::FromUtf8Error),
    /// The caller stopped the download.
    #[error("stopped")]
    Stopped,
}

/// A WinHTTP call failed (no network, TLS, proxy, timeout, ...): its text, which the system
/// message table doesn't have for WinHTTP's own codes.
#[cfg(windows)]
impl From<windows::core::Error> for HttpError {
    fn from(error: windows::core::Error) -> Self {
        Self::System(arke_remote::http::error_text(&error))
    }
}
