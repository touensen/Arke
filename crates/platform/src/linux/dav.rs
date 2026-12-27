// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! HTTP for WebDAV places on Linux: [`arke_remote::dav::Transport`] over ureq (the part of Arke
//! that WinHTTP is on Windows, `arke-remote`'s `http.rs`). The distribution's certificate store and
//! the environment's proxy apply; a certificate the system doesn't trust is
//! [`RemoteError::Certificate`], which the app turns into its "allow this server" question, and
//! plain `http` is sent when the layer above allows it for that place. Blocking; background
//! threads only.

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::time::Duration;

use arke_remote::dav::{Body, Progress, Request, Transport};
use arke_remote::redirect::Hop;
use arke_remote::{RemoteError, RemoteResult};
use ureq::SendBody;

use super::http::{Options, agent, describe, describe_io, error_text, host_of};

/// The size of the pieces a download is read in.
const CHUNK: usize = 256 * 1024;

/// Redirects one request follows at most, as on Windows.
const MAX_REDIRECTS: usize = 5;

/// Where a redirect from `from` to `location` (a URL, `//host/path` or a path on the server)
/// goes, when it is followed: only within the same scheme, host and port, with the request as it
/// was, login and all (Windows' `arke_remote::http::redirect_target`). `None` for another server,
/// another scheme (https to http included) or a relative path.
fn same_server_redirect(from: &str, location: &str) -> Option<String> {
    use ureq::http::Uri;
    let origin: Uri = from.parse().ok()?;
    let scheme = origin.scheme_str()?;
    let authority = origin.authority()?;
    let location = location.trim();
    let target = if location.starts_with("https://") || location.starts_with("http://") {
        location.to_owned()
    } else if let Some(rest) = location.strip_prefix("//") {
        format!("{scheme}://{rest}")
    } else if location.starts_with('/') {
        format!("{scheme}://{authority}{location}")
    } else {
        return None;
    };
    let next: Uri = target.parse().ok()?;
    let port = |uri: &Uri| {
        uri.port_u16().or_else(|| match uri.scheme_str() {
            Some("https") => Some(443),
            Some("http") => Some(80),
            _ => None,
        })
    };
    let same = next.scheme_str() == Some(scheme)
        && next
            .host()
            .zip(origin.host())
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        && port(&next).is_some()
        && port(&next) == port(&origin);
    same.then_some(target)
}

/// HTTP for WebDAV, one client (and its connections) for the app's lifetime.
pub struct UreqTransport {
    /// Shared by every request.
    agent: ureq::Agent,
}

impl UreqTransport {
    /// Makes the client (no network access yet).
    ///
    /// # Errors
    ///
    /// The client can't be set up: the system's certificates can't be loaded.
    pub fn new() -> RemoteResult<Self> {
        let agent = agent(
            "Arke",
            None,
            Options {
                https_only: false,
                follow_redirects: false,
                connect: Duration::from_secs(10),
            },
        )
        .map_err(|e| RemoteError::Server(error_text(&e)))?;
        Ok(Self { agent })
    }

    /// Sends `builder` with `body` and returns the response.
    fn run(
        &self,
        builder: ureq::http::request::Builder,
        body: SendBody<'_>,
    ) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        let request = builder.body(body)?;
        self.agent.run(request)
    }
}

/// An upload's source: counts what goes out for the progress callback, which can stop it, and
/// remembers why it stopped, as ureq only reports "I/O error" for what a reader fails with.
struct Upload<'a> {
    /// The caller's bytes.
    reader: &'a mut dyn Read,
    /// Bytes still to send (the `Content-Length` promised them, no more).
    left: u64,
    /// Bytes sent so far.
    sent: u64,
    /// The caller's progress callback; `false` stops.
    progress: &'a mut dyn FnMut(u64) -> bool,
    /// Why reading stopped: the user's cancel, or the source's own failure.
    stopped: Option<RemoteError>,
}

impl Read for Upload<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Ok(0);
        }
        let want = usize::try_from(self.left).map_or(buf.len(), |left| left.min(buf.len()));
        let read = match self.reader.read(&mut buf[..want]) {
            Ok(0) => {
                // The source ended before the length it promised: sending on would corrupt
                // the file on the server.
                self.stopped = Some(RemoteError::Lost);
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            Ok(read) => read,
            Err(err) => {
                self.stopped = Some(RemoteError::Local(io::Error::new(
                    err.kind(),
                    err.to_string(),
                )));
                return Err(err);
            }
        };
        self.left -= read as u64;
        self.sent += read as u64;
        if (self.progress)(self.sent) {
            Ok(read)
        } else {
            self.stopped = Some(RemoteError::Cancelled);
            Err(io::Error::other("cancelled"))
        }
    }
}

impl Transport for UreqTransport {
    /// Follows redirects within the same server itself ([`same_server_redirect`]), and to
    /// another server the user allowed for the location without the sign-in; one to a server
    /// not allowed is [`RemoteError::Elsewhere`], for the user to be asked (#381). An upload's
    /// isn't followed, its body being sent already. As WinHTTP's transport does on Windows.
    fn send(
        &self,
        request: Request<'_>,
        out: &mut dyn Write,
        progress: Progress<'_>,
    ) -> RemoteResult<u16> {
        let Request {
            method,
            mut url,
            mut headers,
            mut body,
            elsewhere,
        } = request;
        let mut redirects = 0;
        loop {
            let (status, location) =
                self.once(method, &url, &headers, &mut body, out, &mut *progress)?;
            let again = !matches!(body, Body::Stream { .. }) && redirects < MAX_REDIRECTS;
            let same = location
                .as_deref()
                .filter(|_| again && (300..400).contains(&status))
                .and_then(|location| same_server_redirect(&url, location));
            if let Some(next) = same {
                url = next;
                redirects += 1;
                continue;
            }
            match arke_remote::redirect::next_hop(
                status,
                location.as_deref(),
                &url,
                again,
                &elsewhere,
            ) {
                Hop::Follow {
                    url: next,
                    sign_in: false,
                } => {
                    headers.retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
                    url = next;
                    redirects += 1;
                }
                Hop::Ask(server) => return Err(RemoteError::Elsewhere(server)),
                // Within the same server it was taken above, as this platform reads URLs.
                Hop::Follow { .. } | Hop::Stop => return Ok(status),
            }
        }
    }
}

impl UreqTransport {
    /// One request without following a redirect: its status, and where a redirect points.
    fn once(
        &self,
        method: &'static str,
        url: &str,
        headers: &[(&'static str, String)],
        body: &mut Body<'_>,
        out: &mut dyn Write,
        progress: Progress<'_>,
    ) -> RemoteResult<(u16, Option<String>)> {
        let host = host_of(url).to_owned();
        let mut builder = ureq::http::Request::builder().method(method).uri(url);
        for (name, value) in headers {
            builder = builder.header(*name, value.as_str());
        }
        // Each arm sends the whole request. What stopped an upload is known only there.
        let (sent, stopped) = match body {
            Body::Empty => (self.run(builder, SendBody::none()), None),
            Body::Bytes(bytes) => {
                let mut rest: &[u8] = bytes;
                builder = builder.header("Content-Length", bytes.len());
                (self.run(builder, SendBody::from_reader(&mut rest)), None)
            }
            Body::Stream { reader, len } => {
                builder = builder.header("Content-Length", *len);
                let mut upload = Upload {
                    reader: &mut **reader,
                    left: *len,
                    sent: 0,
                    progress: &mut *progress,
                    stopped: None,
                };
                let sent = self.run(builder, SendBody::from_reader(&mut upload));
                (sent, upload.stopped.take())
            }
        };
        let mut response = match sent {
            Ok(response) => response,
            Err(err) => return Err(stopped.unwrap_or_else(|| describe(&err, &host))),
        };
        let status = response.status().as_u16();
        if (300..400).contains(&status) {
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            return Ok((status, location));
        }
        // Error bodies are HTML pages: not worth reading.
        if !(200..300).contains(&status) {
            return Ok((status, None));
        }
        let mut reader = response.body_mut().as_reader();
        let mut buf = vec![0u8; CHUNK];
        let mut done = 0u64;
        loop {
            let read = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(read) => read,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(describe_io(&err, &host)),
            };
            out.write_all(&buf[..read])?;
            done += read as u64;
            if !progress(done) {
                return Err(RemoteError::Cancelled);
            }
        }
        Ok((status, None))
    }
}

/// The HTTP transport WebDAV uses: ureq with the system's certificates. `None` when it can't be
/// had (logged).
#[must_use]
pub fn webdav_transport() -> Option<Arc<dyn Transport>> {
    match UreqTransport::new() {
        Ok(http) => Some(Arc::new(http)),
        Err(err) => {
            log::error!("HTTP unavailable, WebDAV disabled: {err}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead as _, BufReader};

    /// A redirect is followed to a URL, `//host` or a path on the same scheme, host and port
    /// only, as on Windows.
    #[test]
    fn redirects_are_followed_within_the_same_server_only() {
        let from = "https://nas.example.com/dav/a/";
        let follows = |location: &str| same_server_redirect(from, location);
        assert_eq!(
            follows("https://NAS.example.com:443/dav/b/").as_deref(),
            Some("https://NAS.example.com:443/dav/b/")
        );
        assert_eq!(
            follows("/dav/b/").as_deref(),
            Some("https://nas.example.com/dav/b/")
        );
        assert_eq!(
            follows("//nas.example.com/b").as_deref(),
            Some("https://nas.example.com/b")
        );
        assert_eq!(follows("https://elsewhere.example.com/dav/b/"), None);
        assert_eq!(follows("//elsewhere.example.com/b"), None);
        assert_eq!(
            follows("https://nas.example.com:8443/dav/"),
            None,
            "another port"
        );
        assert_eq!(follows("http://nas.example.com/dav/"), None, "to http");
        assert_eq!(follows("ftp://nas.example.com/"), None);
        assert_eq!(follows("b/"), None);
        assert_eq!(
            same_server_redirect("http://127.0.0.1:8080/dav/", "https://127.0.0.1:8080/dav/"),
            None,
            "another scheme"
        );
        assert_eq!(
            same_server_redirect("http://[::1]:8080/a", "/b").as_deref(),
            Some("http://[::1]:8080/b")
        );
    }

    /// A server on this machine answering each request with what `answer` says for its method and
    /// path, the connection closed after each; the requests are recorded as `METHOD path
    /// authorization`.
    fn serve(answer: fn(&str, &str) -> String) -> (String, Arc<parking_lot::Mutex<Vec<String>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let mut parts = first.split_whitespace();
                let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                let (mut auth, mut len) = (String::new(), 0usize);
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let line = line.trim_end();
                    if line.is_empty() {
                        break;
                    }
                    let (name, value) = line.split_once(':').unwrap_or((line, ""));
                    if name.eq_ignore_ascii_case("authorization") {
                        auth = value.trim().to_owned();
                    } else if name.eq_ignore_ascii_case("content-length") {
                        len = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0; len];
                let _ = reader.read_exact(&mut body);
                log.lock().push(format!("{method} {path} {auth}"));
                let reply = answer(method, path);
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        (base, seen)
    }

    fn redirect(status: u16, location: &str) -> String {
        format!(
            "HTTP/1.1 {status} Moved\r\nLocation: {location}\r\nContent-Length: 0\r\n\
             Connection: close\r\n\r\n"
        )
    }

    /// Against a real server: a redirect on the same server is followed with the login; one to
    /// another server is the user's to allow (#381), and an upload's comes back as its status;
    /// a loop stops after [`MAX_REDIRECTS`].
    #[test]
    fn a_webdav_request_follows_redirects_on_its_own_server() {
        let (base, seen) = serve(|_, path| match path {
            "/a" => redirect(301, "/b"),
            "/away" => redirect(302, "http://127.0.0.1:9/x"),
            "/up" => redirect(307, "/b"),
            "/loop" => redirect(302, "/loop"),
            _ => "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".into(),
        });
        let http = UreqTransport::new().unwrap();
        let ask = |method: &'static str, path: &str, body: Body<'_>, out: &mut Vec<u8>| {
            http.send(
                Request {
                    method,
                    url: format!("{base}{path}"),
                    headers: vec![("Authorization", "Basic dTpw".into())],
                    body,
                    elsewhere: Vec::new(),
                },
                out,
                &mut |_| true,
            )
        };
        let send = |method: &'static str, path: &str, body: Body<'_>, out: &mut Vec<u8>| {
            ask(method, path, body, out).unwrap()
        };

        let mut out = Vec::new();
        assert_eq!(send("PROPFIND", "/a", Body::Bytes(b"<x/>"), &mut out), 200);
        assert_eq!(out, b"ok");
        assert_eq!(
            *seen.lock(),
            ["PROPFIND /a Basic dTpw", "PROPFIND /b Basic dTpw"],
            "the same request again, login and all"
        );

        seen.lock().clear();
        assert!(matches!(
            ask("GET", "/away", Body::Empty, &mut Vec::new()),
            Err(RemoteError::Elsewhere(server)) if server == "http://127.0.0.1:9"
        ));
        assert_eq!(*seen.lock(), ["GET /away Basic dTpw"]);

        seen.lock().clear();
        let mut data: &[u8] = b"data";
        let upload = Body::Stream {
            reader: &mut data,
            len: 4,
        };
        assert_eq!(send("PUT", "/up", upload, &mut Vec::new()), 307);
        assert_eq!(*seen.lock(), ["PUT /up Basic dTpw"]);

        seen.lock().clear();
        assert_eq!(send("GET", "/loop", Body::Empty, &mut Vec::new()), 302);
        assert_eq!(seen.lock().len(), MAX_REDIRECTS + 1);
    }
}
