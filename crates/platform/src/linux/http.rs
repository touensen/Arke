// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! HTTPS GETs for update checks and downloads, and the HTTP agent WebDAV uses ([`super::dav`]).
//! Pure Rust (ureq with rustls); the certificates are the distribution's own store, through
//! `rustls-platform-verifier`, and the proxy is the one the environment names
//! (`HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`) unless the caller gives one. Call from a background
//! thread.

use std::io::{self, Read, Write};
use std::time::Duration;

use arke_remote::RemoteError;

use crate::http::HttpError;

/// Chunk size for reading a body.
const CHUNK: usize = 64 * 1024;

/// How an agent differs between its two users.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Refuse to talk plain `http` (also after a redirect): the update check.
    pub https_only: bool,
    /// Follow redirects (without the `Authorization` header): the update check, whose downloads
    /// redirect to GitHub's file servers. WebDAV follows its own instead ([`super::dav`]), only
    /// within the same server, as on Windows.
    pub follow_redirects: bool,
    /// How long connecting may take.
    pub connect: Duration,
}

/// `proxy` (`host:port`, or a URL) as the URL ureq's proxy parser wants: a bare `host:port` is an
/// HTTP proxy.
#[must_use]
pub fn proxy_url(proxy: &str) -> String {
    let proxy = proxy.trim();
    if proxy.contains("://") {
        proxy.to_owned()
    } else {
        format!("http://{proxy}")
    }
}

/// A client with Arke's settings: the system's certificates, no compression, every status
/// returned as such (not an error), any method, redirects followed or returned as they are
/// ([`Options::follow_redirects`]). Through the HTTP proxy
/// `proxy` (`host:port`) when given, else the environment's. Resolve 10 s, connect
/// `options.connect`, send and wait for the response headers 30 s each.
///
/// # Errors
///
/// The proxy is not a valid address.
pub fn agent(
    user_agent: &str,
    proxy: Option<&str>,
    options: Options,
) -> Result<ureq::Agent, ureq::Error> {
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    // ureq's default when following.
    let redirects = if options.follow_redirects { 10 } else { 0 };
    let mut builder = ureq::Agent::config_builder()
        .tls_config(tls)
        .user_agent(user_agent)
        .http_status_as_error(false)
        .allow_non_standard_methods(true)
        .https_only(options.https_only)
        .max_redirects(redirects)
        .redirect_auth_headers(ureq::config::RedirectAuthHeaders::Never)
        .timeout_resolve(Some(Duration::from_secs(10)))
        .timeout_connect(Some(options.connect))
        .timeout_send_request(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        // A download may take as long as it likes, but not stand still: as WinHTTP's 30 s per
        // receive and per send.
        .timeout_per_read(Some(Duration::from_secs(30)))
        .timeout_per_write(Some(Duration::from_secs(30)));
    if let Some(proxy) = proxy {
        builder = builder.proxy(Some(ureq::Proxy::new(&proxy_url(proxy))?));
    }
    Ok(ureq::Agent::new_with_config(builder.build()))
}

/// Whether `text` (a failure's message) says the server's certificate wasn't accepted. rustls
/// words it "invalid peer certificate: ..."; the platform verifier's own failures come through
/// the same error.
#[must_use]
pub fn is_certificate_text(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("peer certificate") || text.contains("invalid certificate")
}

/// The text of a failed request, for Settings > About and the log.
#[must_use]
pub fn error_text(error: &ureq::Error) -> String {
    match error {
        ureq::Error::Timeout(_) => "the server did not answer in time".to_owned(),
        ureq::Error::HostNotFound => "the host name was not found".to_owned(),
        ureq::Error::Io(io) => io_text(io),
        other => other.to_string(),
    }
}

/// The text of an I/O failure: the failure ureq wrapped in it, when it did.
fn io_text(error: &io::Error) -> String {
    match error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ureq::Error>())
    {
        Some(inner) => error_text(inner),
        None => error.to_string(),
    }
}

/// What a failed WebDAV request means for the user. `host` is the server's name.
#[must_use]
pub fn describe(error: &ureq::Error, host: &str) -> RemoteError {
    match error {
        ureq::Error::HostNotFound => RemoteError::NoSuchHost(host.to_owned()),
        ureq::Error::ConnectionFailed => RemoteError::Unreachable(host.to_owned()),
        ureq::Error::Timeout(_) => RemoteError::Timeout,
        ureq::Error::Io(io) => describe_io(io, host),
        other if is_certificate_text(&other.to_string()) => RemoteError::Certificate,
        other => RemoteError::Server(error_text(other)),
    }
}

/// [`describe`] for an I/O failure.
#[must_use]
pub fn describe_io(error: &io::Error, host: &str) -> RemoteError {
    use io::ErrorKind::{
        BrokenPipe, ConnectionAborted, ConnectionRefused, ConnectionReset, HostUnreachable,
        NetworkUnreachable, TimedOut, UnexpectedEof,
    };
    if let Some(inner) = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ureq::Error>())
    {
        return describe(inner, host);
    }
    match error.kind() {
        ConnectionRefused | HostUnreachable | NetworkUnreachable => {
            RemoteError::Unreachable(host.to_owned())
        }
        TimedOut => RemoteError::Timeout,
        ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof => RemoteError::Lost,
        _ if is_certificate_text(&error.to_string()) => RemoteError::Certificate,
        _ => RemoteError::Server(error.to_string()),
    }
}

/// The host name of an `http(s)` URL (no user part, port or brackets), for messages.
#[must_use]
pub fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if let Some(v6) = authority.strip_prefix('[') {
        return v6.split_once(']').map_or(v6, |(host, _)| host);
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => authority,
    }
}

/// `url` has to be an `https://` URL with a host and, if it names one, a valid port.
fn check_https(url: &str) -> Result<(), HttpError> {
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(if url.starts_with("http://") {
            HttpError::NotHttps {
                url: url.to_owned(),
            }
        } else {
            HttpError::BadUrl {
                url: url.to_owned(),
            }
        });
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        match v6.split_once(']') {
            Some((host, tail)) => match tail.strip_prefix(':') {
                Some(port) => (host, Some(port)),
                None if tail.is_empty() => (host, None),
                None => ("", None),
            },
            None => ("", None),
        }
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    let port_ok = port.is_none_or(|port| port.parse::<u16>().is_ok());
    if host.is_empty() || !port_ok {
        return Err(HttpError::BadUrl {
            url: url.to_owned(),
        });
    }
    Ok(())
}

/// A `Name: value` header line taken apart.
fn split_header(line: &str) -> Option<(&str, &str)> {
    let (name, value) = line.split_once(':')?;
    let name = name.trim();
    (!name.is_empty()).then_some((name, value.trim()))
}

/// Where a response goes: told the status and length first, then given the body chunk by chunk.
trait Body {
    /// The status and `Content-Length` are in; an error stops before the body is read.
    fn start(&mut self, status: u32, length: Option<u64>) -> Result<(), HttpError>;
    /// The next part of the body.
    fn write(&mut self, chunk: &[u8]) -> Result<(), HttpError>;
}

/// GETs `url` into `body`, through the HTTP proxy `proxy` (`host:port`) when given, else the
/// one the environment names. `agent` is the User-Agent.
fn fetch(
    agent: &str,
    url: &str,
    headers: &[&str],
    body: &mut dyn Body,
    proxy: Option<&str>,
) -> Result<(), HttpError> {
    check_https(url)?;
    let client = self::agent(
        agent,
        proxy,
        Options {
            https_only: true,
            follow_redirects: true,
            connect: Duration::from_secs(15),
        },
    )
    .map_err(|e| HttpError::System(error_text(&e)))?;
    let mut request = ureq::http::Request::builder().method("GET").uri(url);
    for line in headers {
        let (name, value) = split_header(line)
            .ok_or_else(|| HttpError::System(format!("not a header line: {line}")))?;
        request = request.header(name, value);
    }
    let request = request
        .body(())
        .map_err(|e| HttpError::System(e.to_string()))?;
    let mut response = client
        .run(request)
        .map_err(|e| HttpError::System(error_text(&e)))?;
    body.start(
        u32::from(response.status().as_u16()),
        response.body().content_length(),
    )?;
    let mut reader = response.body_mut().as_reader();
    let mut buf = vec![0u8; CHUNK];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(read) => body.write(&buf[..read])?,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(HttpError::System(io_text(&err))),
        }
    }
    Ok(())
}

/// GETs `url` into `out`, calling `progress(read, total)` after each chunk. Any status
/// other than 200 is an error.
/// Through the HTTP proxy `proxy` (`host:port`) when given; `agent` is the User-Agent.
fn get_via(
    agent: &str,
    url: &str,
    headers: &[&str],
    out: &mut dyn Write,
    progress: &mut dyn FnMut(u64, Option<u64>),
    proxy: Option<&str>,
) -> Result<(), HttpError> {
    struct Plain<'a> {
        out: &'a mut dyn Write,
        progress: &'a mut dyn FnMut(u64, Option<u64>),
        done: u64,
        total: Option<u64>,
    }
    impl Body for Plain<'_> {
        fn start(&mut self, status: u32, length: Option<u64>) -> Result<(), HttpError> {
            if status != 200 {
                return Err(HttpError::Status(status));
            }
            self.total = length;
            Ok(())
        }
        fn write(&mut self, chunk: &[u8]) -> Result<(), HttpError> {
            self.out.write_all(chunk).map_err(HttpError::Write)?;
            self.done += chunk.len() as u64;
            (self.progress)(self.done, self.total);
            Ok(())
        }
    }
    fetch(
        agent,
        url,
        headers,
        &mut Plain {
            out,
            progress,
            done: 0,
            total: None,
        },
        proxy,
    )
}

/// GETs `url` into `file`, continuing after what the file already holds (a download stopped
/// earlier): asks for the rest and appends it when the server sends only that (206), starts the
/// file over when it sends everything (200). `progress(done, total)` counts the whole file and
/// returns `false` to stop ([`HttpError::Stopped`]).
/// Through the HTTP proxy `proxy` (`host:port`) when given; `agent` is the User-Agent.
///
/// # Errors
///
/// The request failed, the server answered with an error status, or the file can't be written.
pub fn get_resumed_via(
    agent: &str,
    url: &str,
    file: &mut std::fs::File,
    progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
    proxy: Option<&str>,
) -> Result<(), HttpError> {
    struct Resumed<'a> {
        file: &'a mut std::fs::File,
        progress: &'a mut dyn FnMut(u64, Option<u64>) -> bool,
        done: u64,
        total: Option<u64>,
        /// The server had nothing more to send (416): its error text isn't part of the file.
        complete: bool,
    }
    impl Body for Resumed<'_> {
        fn start(&mut self, status: u32, length: Option<u64>) -> Result<(), HttpError> {
            use std::io::{Seek, SeekFrom};
            match status {
                206 => {
                    self.total = length.map(|rest| rest + self.done);
                    self.file.seek(SeekFrom::End(0)).map_err(HttpError::Write)?;
                }
                200 => {
                    self.done = 0;
                    self.total = length;
                    self.file.set_len(0).map_err(HttpError::Write)?;
                    self.file
                        .seek(SeekFrom::Start(0))
                        .map_err(HttpError::Write)?;
                }
                // Nothing after what the file holds: it was complete already (the check of it
                // didn't run last time). The checksum tells whether it is right.
                416 if self.done > 0 => {
                    self.total = Some(self.done);
                    self.complete = true;
                }
                status => return Err(HttpError::Status(status)),
            }
            Ok(())
        }
        fn write(&mut self, chunk: &[u8]) -> Result<(), HttpError> {
            if self.complete {
                return Ok(());
            }
            self.file.write_all(chunk).map_err(HttpError::Write)?;
            self.done += chunk.len() as u64;
            if (self.progress)(self.done, self.total) {
                Ok(())
            } else {
                Err(HttpError::Stopped)
            }
        }
    }
    let have = file.metadata().map_err(HttpError::Write)?.len();
    let range = format!("Range: bytes={have}-");
    let headers: &[&str] = if have > 0 { &[&range] } else { &[] };
    fetch(
        agent,
        url,
        headers,
        &mut Resumed {
            file,
            progress,
            done: have,
            total: None,
            complete: false,
        },
        proxy,
    )
}

/// GETs `url` and returns the body as text; `agent` is the User-Agent.
///
/// # Errors
///
/// The request failed, the server answered with a status other than 200, or the body isn't text.
pub fn get_text(agent: &str, url: &str, headers: &[&str]) -> Result<String, HttpError> {
    get_text_via(agent, url, headers, None)
}

/// [`get_text`] through the HTTP proxy `proxy` (`host:port`) when given.
///
/// # Errors
///
/// As [`get_text`].
pub fn get_text_via(
    agent: &str,
    url: &str,
    headers: &[&str],
    proxy: Option<&str>,
) -> Result<String, HttpError> {
    let mut body = Vec::new();
    get_via(agent, url, headers, &mut body, &mut |_, _| {}, proxy)?;
    Ok(String::from_utf8(body)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bare `host:port` is an HTTP proxy; a URL stays as it is.
    #[test]
    fn a_proxy_without_a_scheme_is_http() {
        assert_eq!(proxy_url("proxy.lan:3128"), "http://proxy.lan:3128");
        assert_eq!(proxy_url(" 10.0.0.1:8080 "), "http://10.0.0.1:8080");
        assert_eq!(
            proxy_url("socks5://127.0.0.1:1080"),
            "socks5://127.0.0.1:1080"
        );
    }

    /// Only `https://` URLs are fetched, and the ones that can't be taken apart are refused.
    #[test]
    fn only_https_urls_are_fetched() {
        assert!(check_https("https://api.github.com/repos/a/b/releases?per_page=30").is_ok());
        assert!(check_https("https://[::1]:8443/x").is_ok());
        assert!(check_https("https://user@host?q=1").is_ok());
        assert!(matches!(
            check_https("http://example.com/x"),
            Err(HttpError::NotHttps { .. })
        ));
        assert!(matches!(
            check_https("ftp://example.com/x"),
            Err(HttpError::BadUrl { .. })
        ));
        assert!(matches!(
            check_https("https://example.com:port/x"),
            Err(HttpError::BadUrl { .. })
        ));
        assert!(matches!(
            check_https("https:///x"),
            Err(HttpError::BadUrl { .. })
        ));
        assert!(matches!(
            check_https("https://[::1"),
            Err(HttpError::BadUrl { .. })
        ));
    }

    /// The host is what is left after the user part, the port and the brackets.
    #[test]
    fn the_host_is_taken_out_of_the_url() {
        assert_eq!(host_of("https://nas.lan/dav/"), "nas.lan");
        assert_eq!(host_of("http://u:p@nas:8080/dav"), "nas");
        assert_eq!(host_of("https://[::1]:8443/x"), "::1");
        assert_eq!(host_of("https://host?q=a/b"), "host");
    }

    /// Header lines are split at the first colon.
    #[test]
    fn header_lines_are_split() {
        assert_eq!(
            split_header("Accept: application/vnd.github+json"),
            Some(("Accept", "application/vnd.github+json"))
        );
        assert_eq!(
            split_header("Range: bytes=10-"),
            Some(("Range", "bytes=10-"))
        );
        assert_eq!(split_header("no colon"), None);
        assert_eq!(split_header(": value"), None);
    }

    /// rustls' words for a rejected certificate are recognised, others are not.
    #[test]
    fn certificate_failures_are_recognised() {
        assert!(is_certificate_text(
            "rustls: invalid peer certificate: UnknownIssuer"
        ));
        assert!(!is_certificate_text("io: connection refused"));
    }

    /// Network failures map to the same user-facing errors as on Windows.
    #[test]
    fn failures_map_to_remote_errors() {
        assert!(matches!(
            describe(&ureq::Error::HostNotFound, "h"),
            RemoteError::NoSuchHost(host) if host == "h"
        ));
        assert!(matches!(
            describe_io(&io::ErrorKind::ConnectionRefused.into(), "h"),
            RemoteError::Unreachable(_)
        ));
        assert!(matches!(
            describe_io(&io::ErrorKind::ConnectionReset.into(), "h"),
            RemoteError::Lost
        ));
        assert!(matches!(
            describe_io(&io::ErrorKind::TimedOut.into(), "h"),
            RemoteError::Timeout
        ));
        assert!(matches!(
            describe_io(
                &io::Error::other("invalid peer certificate: UnknownIssuer"),
                "h"
            ),
            RemoteError::Certificate
        ));
    }
}

/// Live GitHub request. Needs network, so ignored by default:
/// `cargo test -p arke-platform -- --ignored reaches_github`.
#[cfg(test)]
mod network_tests {
    #[test]
    #[ignore = "needs network"]
    fn reaches_github() {
        let text = super::get_text(
            "Arke/test",
            "https://api.github.com/repos/rust-lang/rust/releases?per_page=2",
            &["Accept: application/vnd.github+json"],
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(text.trim_start().starts_with('['), "{text}");
    }
}
