// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! WebDAV client (RFC 4918 subset): PROPFIND depth 1 for listing, GET, PUT, MKCOL, MOVE and
//! DELETE. HTTP itself goes through a [`Transport`] (WinHTTP in Arke, so Windows' certificate
//! store and proxy settings apply).
//!
//! Only Basic authentication, and only over HTTPS (or to this computer): Basic sends the password
//! as plain base64.

use std::io::{self, Read, Write};
use std::time::{Duration, SystemTime};

use arke_core::remote::{RemoteUrl, Scheme};
use arke_core::{Entry, EntryKind};
use base64::Engine as _;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

use crate::error::{RemoteError, RemoteResult};

/// Request body.
pub enum Body<'a> {
    /// No body.
    Empty,
    /// Small body in memory (PROPFIND XML).
    Bytes(&'a [u8]),
    /// Streamed upload of exactly `len` bytes.
    Stream {
        /// Source of the bytes.
        reader: &'a mut dyn Read,
        /// Content-Length.
        len: u64,
    },
}

/// One HTTP request.
pub struct Request<'a> {
    /// `PROPFIND`, `GET`, ...
    pub method: &'static str,
    /// Absolute URL, already percent-encoded.
    pub url: String,
    /// Extra headers.
    pub headers: Vec<(&'static str, String)>,
    /// Body.
    pub body: Body<'a>,
    /// Other servers the user allowed this location's requests to be redirected to
    /// ([`crate::redirect::server_of`] form), followed without the sign-in (#381).
    pub elsewhere: Vec<String>,
}

/// Progress callback: bytes moved so far in this request (sent or received); return `false`
/// to cancel.
pub type Progress<'a> = &'a mut dyn FnMut(u64) -> bool;

/// Sends HTTP requests. Implementations block; call from background threads only.
pub trait Transport: Send + Sync + 'static {
    /// Sends `request`, writes the response body to `out` and returns the status code.
    fn send(
        &self,
        request: Request<'_>,
        out: &mut dyn Write,
        progress: Progress<'_>,
    ) -> RemoteResult<u16>;
}

/// Characters left as they are in a path segment (RFC 3986 unreserved).
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Full request URL for a server path (each segment percent-encoded).
pub fn request_url(url: &RemoteUrl, path: &str, dir: bool) -> String {
    let mut out = format!("{}://{}", url.scheme.as_str(), url.host_port());
    for segment in path.split('/').filter(|s| !s.is_empty()) {
        out.push('/');
        out.extend(utf8_percent_encode(segment, SEGMENT));
    }
    if dir || path.trim_matches('/').is_empty() {
        out.push('/');
    }
    out
}

/// Server path of an `href` (absolute URL or absolute path), decoded, without trailing `/`.
pub fn href_path(href: &str) -> String {
    let href = href.trim();
    let path = match href.find("://") {
        Some(at) => href[at + 3..]
            .find('/')
            .map_or("/", |p| &href[at + 3 + p..]),
        None => href,
    };
    let decoded = percent_decode_str(path).decode_utf8_lossy();
    let trimmed = decoded.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// `Sun, 06 Nov 1994 08:49:37 GMT` (RFC 7231 IMF-fixdate). The weekday is not checked, and
/// dates before 1970 count as unknown.
pub fn parse_http_date(text: &str) -> Option<SystemTime> {
    let text = text.trim();
    let rest = text.split_once(',').map_or(text, |(_, r)| r);
    let at = jiff::fmt::rfc2822::DateTimeParser::new()
        .parse_timestamp(rest.trim())
        .ok()?;
    let secs = u64::try_from(at.as_second()).ok()?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
}

/// One `<response>` of a multistatus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DavItem {
    /// Server path, decoded.
    pub path: String,
    /// A collection (folder).
    pub is_dir: bool,
    /// `getcontentlength`.
    pub size: u64,
    /// `getlastmodified`.
    pub modified: Option<SystemTime>,
}

impl DavItem {
    /// As a directory entry named after the last path segment.
    pub fn to_entry(&self) -> Entry {
        let name = self.path.rsplit('/').next().unwrap_or_default();
        if self.is_dir {
            Entry::new(name, EntryKind::Dir, 0, self.modified, 0)
        } else {
            Entry::new(name, EntryKind::File, self.size, self.modified, 0)
        }
    }
}

const DAV: &str = "DAV:";

/// A `DAV:` element named `name`.
fn is(n: &roxmltree::Node<'_, '_>, name: &str) -> bool {
    n.is_element() && n.tag_name().name() == name && n.tag_name().namespace() == Some(DAV)
}

/// First `DAV:` child element named `name`.
fn child<'a, 'i>(n: roxmltree::Node<'a, 'i>, name: &str) -> Option<roxmltree::Node<'a, 'i>> {
    n.children().find(|c| is(c, name))
}

/// Parses a PROPFIND multistatus body. Responses without a successful propstat are skipped.
pub fn parse_multistatus(xml: &str) -> RemoteResult<Vec<DavItem>> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|e| RemoteError::Server(format!("invalid PROPFIND response: {e}")))?;
    let mut items = Vec::new();
    for response in doc.descendants().filter(|n| is(n, "response")) {
        let Some(href) = child(response, "href").and_then(|h| h.text()) else {
            continue;
        };
        let ok = response
            .children()
            .filter(|n| is(n, "propstat"))
            .find(|ps| {
                child(*ps, "status")
                    .and_then(|s| s.text())
                    .is_some_and(|s| s.split_whitespace().nth(1) == Some("200"))
            });
        let Some(prop) = ok.and_then(|ps| child(ps, "prop")) else {
            continue;
        };
        let text = |name: &str| child(prop, name).and_then(|n| n.text()).map(str::trim);
        items.push(DavItem {
            path: href_path(href),
            is_dir: child(prop, "resourcetype").is_some_and(|rt| child(rt, "collection").is_some()),
            size: text("getcontentlength")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            modified: text("getlastmodified").and_then(parse_http_date),
        });
    }
    Ok(items)
}

/// Which of `items` (a depth 1 listing of the folder `own`) is the folder itself.
///
/// The server names it in its own paths, which are `own` unless something in front of it changes
/// the base path: a reverse proxy that serves `/files/dav` for the server's `/dav` answers with
/// hrefs of one or the other. So when none is `own` exactly, the folder is the shallowest one
/// whose path ends like `own` or that `own` ends like (the folder itself is always above what is
/// in it). Left in, it showed up as an item inside itself, named like the folder.
fn folder_itself(own: &str, items: &[DavItem]) -> Vec<usize> {
    let exact: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.path == own)
        .map(|(at, _)| at)
        .collect();
    if !exact.is_empty() || own == "/" {
        return exact;
    }
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.is_dir
                && item.path != "/"
                && (own.ends_with(item.path.as_str()) || item.path.ends_with(own))
        })
        .min_by_key(|(_, item)| item.path.matches('/').count())
        .map_or_else(Vec::new, |(at, _)| vec![at])
}

const PROPFIND_BODY: &[u8] = br#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getcontentlength/><d:getlastmodified/></d:prop></d:propfind>"#;

/// Whether `host` is this computer (a password sent unencrypted is allowed there).
pub(crate) fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// A WebDAV server, as one user.
pub struct DavClient {
    url: RemoteUrl,
    password: Option<String>,
    transport: std::sync::Arc<dyn Transport>,
    /// The user allowed Basic sign-in over plain http for this location.
    allow_insecure: bool,
    /// Other servers the user allowed redirects to ([`Request::elsewhere`]).
    elsewhere: Vec<String>,
}

/// Writes at most `left` bytes and then reports "full" by returning a short write of 0, which
/// the transport treats as "stop reading".
struct Limited<'a> {
    out: &'a mut Vec<u8>,
    left: usize,
}

impl Write for Limited<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = buf.len().min(self.left);
        self.out.extend_from_slice(&buf[..n]);
        self.left -= n;
        if self.left == 0 {
            // Enough: stop the transfer.
            return Err(io::Error::new(io::ErrorKind::WriteZero, "limit reached"));
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl DavClient {
    /// Client for the server of `url`, signing in as `url.user` with `password`.
    /// `allow_insecure`: the user explicitly allowed sending the password over plain http to
    /// this location (otherwise only this computer is allowed).
    pub fn new(
        url: &RemoteUrl,
        password: Option<String>,
        transport: std::sync::Arc<dyn Transport>,
        allow_insecure: bool,
    ) -> Self {
        Self {
            url: url.with_path("/"),
            password,
            transport,
            allow_insecure,
            elsewhere: Vec::new(),
        }
    }

    /// Follows redirects to these other servers too, without the sign-in: the ones the user
    /// allowed for this location ([`crate::redirect::server_of`] form, #381).
    #[must_use]
    pub fn following(mut self, servers: Vec<String>) -> Self {
        self.elsewhere = servers;
        self
    }

    fn headers(&self) -> RemoteResult<Vec<(&'static str, String)>> {
        let Some(user) = &self.url.user else {
            return Ok(Vec::new());
        };
        if self.url.scheme == Scheme::Dav && !self.allow_insecure && !is_loopback(&self.url.host) {
            return Err(RemoteError::Insecure);
        }
        let pair = format!("{user}:{}", self.password.as_deref().unwrap_or_default());
        Ok(vec![(
            "Authorization",
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(pair)
            ),
        )])
    }

    /// Maps a status code to an error (`Ok` for 2xx). "Already exists" is what only a request that
    /// makes something new answers it with: `MKCOL` on a name that is taken gets 405, and `MOVE`
    /// without `Overwrite` gets 412. Any other request answered 405 was refused as a kind of
    /// request, as a proxy in front of the server does when it lets only some methods through;
    /// that is not a name in use.
    fn status(&self, method: &str, status: u16) -> RemoteResult<()> {
        match status {
            200..=299 => Ok(()),
            401 if self.url.user.is_some() => Err(RemoteError::LoginFailed),
            401 => Err(RemoteError::NeedsLogin),
            403 => Err(RemoteError::Denied),
            404 | 410 => Err(RemoteError::NotFound),
            405 if method == "MKCOL" => Err(RemoteError::Exists),
            412 if method == "MOVE" => Err(RemoteError::Exists),
            507 => Err(RemoteError::Server("insufficient storage".into())),
            other => Err(RemoteError::Server(format!("HTTP {other}"))),
        }
    }

    fn send(
        &self,
        method: &'static str,
        path: &str,
        dir: bool,
        mut headers: Vec<(&'static str, String)>,
        body: Body<'_>,
        out: &mut dyn Write,
        progress: Progress<'_>,
    ) -> RemoteResult<u16> {
        let url = request_url(&self.url, path, dir);
        headers.extend(self.headers()?);
        self.transport.send(
            Request {
                method,
                url,
                headers,
                body,
                elsewhere: self.elsewhere.clone(),
            },
            out,
            progress,
        )
    }

    fn propfind(&self, path: &str, depth: &str) -> RemoteResult<Vec<DavItem>> {
        let mut body = Vec::new();
        let status = self.send(
            "PROPFIND",
            path,
            depth == "1",
            vec![
                ("Depth", depth.to_owned()),
                ("Content-Type", "application/xml; charset=utf-8".to_owned()),
            ],
            Body::Bytes(PROPFIND_BODY),
            &mut body,
            &mut |_| true,
        )?;
        self.status("PROPFIND", status)?;
        parse_multistatus(&String::from_utf8_lossy(&body))
    }

    /// Lists a folder (PROPFIND depth 1), without the folder itself.
    pub fn list(&self, path: &str) -> RemoteResult<Vec<Entry>> {
        let items = self.propfind(path, "1")?;
        let itself = folder_itself(&href_path(path), &items);
        Ok(items
            .iter()
            .enumerate()
            .filter(|(at, _)| !itself.contains(at))
            .map(|(_, item)| item.to_entry())
            .collect())
    }

    /// One item (PROPFIND depth 0).
    pub fn stat(&self, path: &str) -> RemoteResult<Entry> {
        self.propfind(path, "0")?
            .first()
            .map(DavItem::to_entry)
            .ok_or(RemoteError::NotFound)
    }

    /// Up to `len` bytes from the start (a Range request; servers that ignore it are cut off).
    pub fn read_head(&self, path: &str, len: u64) -> RemoteResult<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut sink = Limited {
            out: &mut bytes,
            left: usize::try_from(len).unwrap_or(usize::MAX).max(1),
        };
        let range = format!("bytes=0-{}", len.saturating_sub(1));
        let status = self.send(
            "GET",
            path,
            false,
            vec![("Range", range)],
            Body::Empty,
            &mut sink,
            &mut |_| true,
        );
        match status {
            Ok(status) => self.status("GET", status)?,
            // The limit stopped the transfer: that's the head we wanted.
            Err(RemoteError::Local(e)) if e.kind() == io::ErrorKind::WriteZero => {}
            Err(e) => return Err(e),
        }
        bytes.truncate(usize::try_from(len).unwrap_or(usize::MAX));
        Ok(bytes)
    }

    /// Downloads into `out`.
    pub fn download(
        &self,
        path: &str,
        out: &mut dyn Write,
        progress: Progress<'_>,
    ) -> RemoteResult<()> {
        let status = self.send("GET", path, false, Vec::new(), Body::Empty, out, progress)?;
        self.status("GET", status)
    }

    /// Uploads `len` bytes from `reader`, replacing an existing file.
    pub fn upload(
        &self,
        path: &str,
        reader: &mut dyn Read,
        len: u64,
        progress: Progress<'_>,
    ) -> RemoteResult<()> {
        let status = self.send(
            "PUT",
            path,
            false,
            vec![("Content-Type", "application/octet-stream".to_owned())],
            Body::Stream { reader, len },
            &mut io::sink(),
            progress,
        )?;
        self.status("PUT", status)
    }

    /// Creates a folder.
    pub fn mkdir(&self, path: &str) -> RemoteResult<()> {
        let status = self.send(
            "MKCOL",
            path,
            true,
            Vec::new(),
            Body::Empty,
            &mut io::sink(),
            &mut |_| true,
        )?;
        self.status("MKCOL", status)
    }

    /// Moves or renames; never overwrites.
    pub fn rename(&self, from: &str, to: &str, is_dir: bool) -> RemoteResult<()> {
        let destination = request_url(&self.url, to, is_dir);
        let status = self.send(
            "MOVE",
            from,
            is_dir,
            vec![("Destination", destination), ("Overwrite", "F".to_owned())],
            Body::Empty,
            &mut io::sink(),
            &mut |_| true,
        )?;
        self.status("MOVE", status)
    }

    /// Deletes a file, or a folder with everything in it.
    pub fn delete(&self, path: &str, is_dir: bool) -> RemoteResult<()> {
        let status = self.send(
            "DELETE",
            path,
            is_dir,
            Vec::new(),
            Body::Empty,
            &mut io::sink(),
            &mut |_| true,
        )?;
        self.status("DELETE", status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::fmt::Write as _;
    use std::sync::Arc;

    const NEXTCLOUD: &str = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:s="http://sabredav.org/ns">
 <d:response>
  <d:href>/remote.php/dav/files/bob/</d:href>
  <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype>
   <d:getlastmodified>Tue, 10 Nov 2026 08:00:00 GMT</d:getlastmodified></d:prop>
   <d:status>HTTP/1.1 200 OK</d:status></d:propstat>
 </d:response>
 <d:response>
  <d:href>/remote.php/dav/files/bob/My%20Photos/</d:href>
  <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop>
   <d:status>HTTP/1.1 200 OK</d:status></d:propstat>
  <d:propstat><d:prop><d:getcontentlength/></d:prop>
   <d:status>HTTP/1.1 404 Not Found</d:status></d:propstat>
 </d:response>
 <d:response>
  <d:href>https://cloud.example.com/remote.php/dav/files/bob/%E5%A0%B1%E5%91%8A.txt</d:href>
  <d:propstat><d:prop><d:resourcetype/><d:getcontentlength>1234</d:getcontentlength>
   <d:getlastmodified>Sun, 06 Nov 1994 08:49:37 GMT</d:getlastmodified></d:prop>
   <d:status>HTTP/1.1 200 OK</d:status></d:propstat>
 </d:response>
 <d:response>
  <d:href>/remote.php/dav/files/bob/gone.txt</d:href>
  <d:status>HTTP/1.1 404 Not Found</d:status>
 </d:response>
</d:multistatus>"#;

    #[test]
    fn parses_multistatus_with_prefixes_and_partial_propstats() {
        let items = parse_multistatus(NEXTCLOUD).unwrap();
        assert_eq!(items.len(), 3, "the 404 response is skipped");
        assert_eq!(items[0].path, "/remote.php/dav/files/bob");
        assert!(items[0].is_dir);
        assert_eq!(items[1].path, "/remote.php/dav/files/bob/My Photos");
        assert!(items[1].is_dir);
        let file = &items[2];
        assert_eq!(file.path, "/remote.php/dav/files/bob/報告.txt");
        assert!(!file.is_dir);
        assert_eq!(file.size, 1234);
        assert_eq!(
            file.modified,
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(784_111_777))
        );
        let entry = file.to_entry();
        assert_eq!(&*entry.name, "報告.txt");
        assert_eq!(entry.kind, EntryKind::File);
    }

    #[test]
    fn parses_default_namespace_documents() {
        let xml = r#"<multistatus xmlns="DAV:"><response><href>/a/b.bin</href>
<propstat><prop><getcontentlength>7</getcontentlength></prop><status>HTTP/1.1 200 OK</status></propstat>
</response></multistatus>"#;
        let items = parse_multistatus(xml).unwrap();
        assert_eq!(items[0].path, "/a/b.bin");
        assert_eq!(items[0].size, 7);
        assert!(parse_multistatus("<not xml").is_err());
    }

    #[test]
    fn http_dates() {
        assert_eq!(
            parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"),
            Some(SystemTime::UNIX_EPOCH)
        );
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(784_111_777))
        );
        // The weekday is not checked; a single-digit day is fine.
        assert_eq!(
            parse_http_date("Mon, 6 Nov 1994 08:49:37 GMT"),
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(784_111_777))
        );
        assert_eq!(
            parse_http_date("Sat, 29 Feb 2025 12:00:00 GMT"),
            None,
            "an impossible date is unknown, never a wrong one"
        );
        assert_eq!(parse_http_date("Wed, 31 Dec 1969 23:59:59 GMT"), None);
        assert_eq!(parse_http_date("yesterday"), None);
        assert_eq!(parse_http_date("Sun, 06 Foo 1994 08:49:37 GMT"), None);
    }

    #[test]
    fn maps_paths_to_urls_and_back() {
        let url = RemoteUrl::from_path(std::path::Path::new("https://h:8443/dav")).unwrap();
        assert_eq!(
            request_url(&url, "/dav/a b/報告#1.txt", false),
            "https://h:8443/dav/a%20b/%E5%A0%B1%E5%91%8A%231.txt"
        );
        assert_eq!(
            request_url(&url, "/dav/dir", true),
            "https://h:8443/dav/dir/"
        );
        assert_eq!(request_url(&url, "/", false), "https://h:8443/");
        assert_eq!(href_path("/dav/a%20b/"), "/dav/a b");
        assert_eq!(href_path("https://h:8443/dav/x"), "/dav/x");
        assert_eq!(href_path("https://h:8443"), "/");
        // Round trip
        let path = "/dav/100% sure/[x]";
        assert_eq!(href_path(&request_url(&url, path, false)), path);
    }

    /// Method, URL and headers of a request.
    type Seen = (String, String, Vec<(&'static str, String)>);

    /// Records requests and answers from a script.
    struct Script {
        seen: Mutex<Vec<Seen>>,
        reply: Mutex<Vec<(u16, Vec<u8>)>>,
    }

    impl Transport for Script {
        fn send(
            &self,
            request: Request<'_>,
            out: &mut dyn Write,
            _: Progress<'_>,
        ) -> RemoteResult<u16> {
            self.seen.lock().push((
                request.method.to_owned(),
                request.url.clone(),
                request.headers,
            ));
            let (status, body) = self.reply.lock().remove(0);
            out.write_all(&body)?;
            Ok(status)
        }
    }

    fn script(replies: Vec<(u16, &[u8])>) -> Arc<Script> {
        Arc::new(Script {
            seen: Mutex::default(),
            reply: Mutex::new(replies.into_iter().map(|(s, b)| (s, b.to_vec())).collect()),
        })
    }

    #[test]
    fn lists_without_the_folder_itself_and_maps_statuses() {
        let t = script(vec![(207, NEXTCLOUD.as_bytes()), (401, b""), (404, b"")]);
        let url =
            RemoteUrl::from_path(std::path::Path::new("https://bob@cloud.example.com/")).unwrap();
        let dav = DavClient::new(
            &url,
            Some("pw".into()),
            Arc::clone(&t) as Arc<dyn Transport>,
            false,
        );
        let entries = dav.list("/remote.php/dav/files/bob/").unwrap();
        let names: Vec<_> = entries.iter().map(|e| e.name.to_string()).collect();
        assert_eq!(names, ["My Photos", "報告.txt"]);
        let seen = t.seen.lock()[0].clone();
        assert_eq!(seen.0, "PROPFIND");
        assert_eq!(
            seen.1,
            "https://cloud.example.com/remote.php/dav/files/bob/"
        );
        assert!(seen.2.contains(&("Depth", "1".to_owned())));
        assert!(
            seen.2
                .iter()
                .any(|(k, v)| *k == "Authorization" && v == "Basic Ym9iOnB3")
        );
        assert!(matches!(dav.list("/x"), Err(RemoteError::LoginFailed)));
        assert!(matches!(dav.stat("/x"), Err(RemoteError::NotFound)));
    }

    #[test]
    fn refuses_basic_auth_over_plain_http_except_locally() {
        let t = script(vec![(201, b"")]);
        let remote = RemoteUrl::from_path(std::path::Path::new("http://u@nas/")).unwrap();
        assert!(matches!(
            DavClient::new(&remote, None, Arc::clone(&t) as Arc<dyn Transport>, false).mkdir("/a"),
            Err(RemoteError::Insecure)
        ));
        let local = RemoteUrl::from_path(std::path::Path::new("http://u@127.0.0.1:8080/")).unwrap();
        assert!(DavClient::new(&local, None, t, false).mkdir("/a").is_ok());
        let anonymous = RemoteUrl::from_path(std::path::Path::new("http://nas/")).unwrap();
        let t = script(vec![(401, b"")]);
        assert!(matches!(
            DavClient::new(&anonymous, None, t, false).mkdir("/a"),
            Err(RemoteError::NeedsLogin)
        ));
    }

    #[test]
    fn an_allowed_location_sends_basic_auth_over_plain_http() {
        let t = script(vec![(201, b"")]);
        let nas = RemoteUrl::from_path(std::path::Path::new("http://u@10.0.0.5/")).unwrap();
        let dav = DavClient::new(
            &nas,
            Some("pw".into()),
            Arc::clone(&t) as Arc<dyn Transport>,
            true,
        );
        assert!(dav.mkdir("/a").is_ok());
        let seen = t.seen.lock()[0].clone();
        assert!(
            seen.2
                .iter()
                .any(|(k, v)| *k == "Authorization" && v.starts_with("Basic "))
        );
        // Not allowed: nothing is sent at all.
        let t = script(vec![(201, b"")]);
        let refused = DavClient::new(
            &nas,
            Some("pw".into()),
            Arc::clone(&t) as Arc<dyn Transport>,
            false,
        );
        assert!(matches!(refused.mkdir("/a"), Err(RemoteError::Insecure)));
        assert!(t.seen.lock().is_empty());
    }

    #[test]
    fn move_sends_an_encoded_destination_without_overwrite() {
        let t = script(vec![(201, b""), (412, b"")]);
        let url = RemoteUrl::from_path(std::path::Path::new("https://h/")).unwrap();
        let dav = DavClient::new(&url, None, Arc::clone(&t) as Arc<dyn Transport>, false);
        dav.rename("/a/old name.txt", "/a/new name.txt", false)
            .unwrap();
        let seen = t.seen.lock()[0].clone();
        assert_eq!(seen.0, "MOVE");
        assert_eq!(seen.1, "https://h/a/old%20name.txt");
        assert!(
            seen.2
                .contains(&("Destination", "https://h/a/new%20name.txt".to_owned()))
        );
        assert!(seen.2.contains(&("Overwrite", "F".to_owned())));
        assert!(matches!(
            dav.rename("/a/x", "/a/y", false),
            Err(RemoteError::Exists)
        ));
    }

    /// A multistatus whose responses are for the given hrefs, all folders.
    fn folders(hrefs: &[&str]) -> String {
        let responses = hrefs.iter().fold(String::new(), |mut out, href| {
            let _ = write!(
                out,
                "<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:resourcetype>\
                 <d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status>\
                 </d:propstat></d:response>"
            );
            out
        });
        format!(r#"<d:multistatus xmlns:d="DAV:">{responses}</d:multistatus>"#)
    }

    fn names_in(path: &str, xml: &str) -> Vec<String> {
        let t = script(vec![(207, xml.as_bytes())]);
        let url = RemoteUrl::from_path(std::path::Path::new("http://u@h/")).unwrap();
        let dav = DavClient::new(&url, None, t as Arc<dyn Transport>, true);
        let entries = dav.list(path).unwrap();
        entries.iter().map(|e| e.name.to_string()).collect()
    }

    /// Behind a reverse proxy the server names the folder by its own base path (`/dav`), not the
    /// one the proxy was asked for (`/files/dav`), or the other way round: the folder is still not
    /// an item of itself.
    #[test]
    fn a_listing_leaves_out_the_folder_under_another_base_path() {
        let same = folders(&["/files/dav/", "/files/dav/a/", "/files/dav/b/"]);
        assert_eq!(names_in("/files/dav", &same), ["a", "b"]);
        let stripped = folders(&["/dav/", "/dav/a/", "/dav/b/"]);
        assert_eq!(names_in("/files/dav", &stripped), ["a", "b"]);
        let prefixed = folders(&["/x/files/dav/", "/x/files/dav/a/"]);
        assert_eq!(names_in("/files/dav", &prefixed), ["a"]);
        // A folder with an item of its own name inside keeps that item, in either spelling.
        let twin = folders(&["/dav/a/", "/dav/a/a/"]);
        assert_eq!(names_in("/dav/a", &twin), ["a"]);
        let twin = folders(&["/x/a/", "/x/a/a/"]);
        assert_eq!(names_in("/a", &twin), ["a"]);
    }

    /// 405 on a listing is a server that doesn't take the request, not a name in use; on `MKCOL`
    /// it is the name in use.
    #[test]
    fn only_requests_that_create_something_answer_405_with_exists() {
        let t = script(vec![(405, b""), (405, b""), (405, b"")]);
        let url = RemoteUrl::from_path(std::path::Path::new("http://nas/")).unwrap();
        let dav = DavClient::new(&url, None, t as Arc<dyn Transport>, false);
        assert!(matches!(dav.stat("/dav"), Err(RemoteError::Server(_))));
        assert!(matches!(dav.list("/dav"), Err(RemoteError::Server(_))));
        assert!(matches!(dav.mkdir("/dav/a"), Err(RemoteError::Exists)));
    }

    /// How long the answer for a folder of 10,000 files takes to read. Run in release.
    #[test]
    #[ignore = "benchmark; run manually"]
    #[expect(clippy::print_stdout, reason = "the result")]
    fn list_speed() {
        let (head, rest) = NEXTCLOUD.split_at(NEXTCLOUD.find(" <d:response>").unwrap());
        let (items, tail) = rest.split_at(rest.find("</d:multistatus>").unwrap());
        let xml = format!("{head}{}{tail}", items.repeat(10_000));
        let count = parse_multistatus(&xml).unwrap().len();
        let mut took: Vec<_> = (0..31)
            .map(|_| {
                let started = std::time::Instant::now();
                assert_eq!(parse_multistatus(&xml).unwrap().len(), count);
                started.elapsed()
            })
            .collect();
        took.sort();
        println!("{count} items: median {:?}, best {:?}", took[15], took[0]);
    }
}
