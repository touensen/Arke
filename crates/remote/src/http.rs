// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The one WinHTTP layer in Arke: Windows' certificate store and proxy settings apply, and no TLS
//! stack is bundled. Blocking; background threads only.
//!
//! [`Session`], [`Exchange`], [`split_url`] and [`error_text`] are what both users build on:
//! WebDAV's [`WinHttp`] transport here, and the update check and download in the app.

use std::io::Write;

use arke_core::wide;
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NAMED_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders,
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts, WinHttpWriteData,
};
use windows::core::{PCWSTR, w};

use crate::dav::{Body, Progress, Request, Transport};
use crate::error::{RemoteError, RemoteResult};
use crate::redirect::Hop;

/// WinHTTP handle, closed on drop. Not an `Owned`: an `HINTERNET` is a bare pointer with no
/// `Free` impl.
struct Handle(*mut core::ffi::c_void);

impl Handle {
    /// `None` for the null handle a failed call returns.
    fn new(raw: *mut core::ffi::c_void) -> Option<Self> {
        (!raw.is_null()).then_some(Self(raw))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // Ignored: nothing to do if closing fails.
        // SAFETY: returned by WinHttpOpen/Connect/OpenRequest and not yet closed.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

// Taking URLs apart and following redirects is the same on every platform (`redirect.rs`).
pub use crate::redirect::{Url, redirect_target, split_url};

/// The text for a failed WinHTTP call. WinHTTP's own codes (12001–12999: timeout, name not
/// resolved, can't connect, TLS) aren't in the system message table, so `message()` is empty for
/// them; their text is in winhttp.dll, in the Windows display language. The code if neither has it.
#[must_use]
pub fn error_text(error: &windows::core::Error) -> String {
    let system = error.message();
    if !system.trim().is_empty() {
        return system;
    }
    let code = error.code().0.cast_unsigned();
    if code >> 16 == 0x8007 && (12001..13000).contains(&(code & 0xFFFF)) {
        use windows::Win32::System::Diagnostics::Debug::{
            FORMAT_MESSAGE_FROM_HMODULE, FORMAT_MESSAGE_IGNORE_INSERTS, FormatMessageW,
        };
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        // SAFETY: the name is a NUL-terminated literal; winhttp.dll is loaded (the failed call
        // came from it).
        if let Ok(module) = unsafe { GetModuleHandleW(w!("winhttp.dll")) } {
            let mut buf = [0u16; 512];
            // SAFETY: module is winhttp.dll, loaded; the buffer outlives the call and its length
            // is passed.
            let n = unsafe {
                FormatMessageW(
                    FORMAT_MESSAGE_FROM_HMODULE | FORMAT_MESSAGE_IGNORE_INSERTS,
                    Some(module.0.cast_const()),
                    code & 0xFFFF,
                    0,
                    windows::core::PWSTR(buf.as_mut_ptr()),
                    buf.len() as u32,
                    None,
                )
            } as usize;
            let text = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
            if !text.trim().is_empty() {
                return format!("{} ({})", text.trim(), code & 0xFFFF);
            }
        }
    }
    format!("0x{code:08X}")
}

/// WinHTTP error -> what the user should hear.
fn describe(err: &windows::core::Error, host: &str) -> RemoteError {
    // HRESULT_FROM_WIN32: facility 7, code in the low word.
    let hr = err.code().0 as u32;
    let code = if (hr >> 16) & 0x1fff == 7 {
        hr & 0xffff
    } else {
        hr
    };
    match code {
        12007 => RemoteError::NoSuchHost(host.to_owned()),
        12029 => RemoteError::Unreachable(host.to_owned()),
        12002 => RemoteError::Timeout,
        12030 | 12031 | 12017 => RemoteError::Lost,
        12037 | 12038 | 12044 | 12045 | 12057 | 12169 | 12175 => RemoteError::Certificate,
        _ => RemoteError::Server(error_text(err)),
    }
}

/// A WinHTTP session: the proxy setting and the timeouts every request on it gets.
pub struct Session(Handle);

// SAFETY: a WinHTTP session handle may be used from any thread (each request gets its own
// connect and request handles).
unsafe impl Send for Session {}
// SAFETY: as above; the session handle is only read after creation.
unsafe impl Sync for Session {}

impl Session {
    /// Opens a session (no network access yet): through the HTTP proxy `proxy` (`host:port`) when
    /// given, else the way Windows is set up to connect (its proxy settings included). Resolve
    /// 10 s, `connect_ms` to connect, send and receive 30 s each.
    pub fn open(agent: &str, proxy: Option<&str>, connect_ms: i32) -> windows::core::Result<Self> {
        let agent = wide(agent);
        let proxy = proxy.map(wide);
        let raw = match &proxy {
            // SAFETY: the strings are NUL-terminated and outlive the call.
            Some(proxy) => unsafe {
                WinHttpOpen(
                    PCWSTR(agent.as_ptr()),
                    WINHTTP_ACCESS_TYPE_NAMED_PROXY,
                    PCWSTR(proxy.as_ptr()),
                    w!("<local>"),
                    0,
                )
            },
            // SAFETY: the agent string is NUL-terminated and outlives the call.
            None => unsafe {
                WinHttpOpen(
                    PCWSTR(agent.as_ptr()),
                    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    0,
                )
            },
        };
        let session = Handle::new(raw).ok_or_else(windows::core::Error::from_thread)?;
        // Logged, not returned: the session still works, with WinHTTP's default timeouts.
        // SAFETY: session is a valid handle.
        let timeouts = unsafe { WinHttpSetTimeouts(session.0, 10_000, connect_ms, 30_000, 30_000) };
        if let Err(err) = timeouts {
            log::debug!("WinHTTP timeouts not set: {err}");
        }
        Ok(Self(session))
    }

    /// Connects to `url`'s host and opens `method` for its path (nothing is sent yet).
    pub fn exchange(&self, url: &Url<'_>, method: &str) -> windows::core::Result<Exchange> {
        let host = wide(url.host);
        let path = wide(&*url.path);
        let method = wide(method);
        // The handles are owned by Handle and closed in reverse creation order (Exchange drops
        // the request first).
        // SAFETY: the session handle is valid; the host string is NUL-terminated and outlives
        // the call.
        let connect = unsafe { WinHttpConnect(self.0.0, PCWSTR(host.as_ptr()), url.port, 0) };
        let connect = Handle::new(connect).ok_or_else(windows::core::Error::from_thread)?;
        let flags = if url.secure {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        // SAFETY: connect is a valid connection handle; the strings are NUL-terminated and
        // outlive the call.
        let request = unsafe {
            WinHttpOpenRequest(
                connect.0,
                PCWSTR(method.as_ptr()),
                PCWSTR(path.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            )
        };
        let request = Handle::new(request).ok_or_else(windows::core::Error::from_thread)?;
        Ok(Exchange {
            request,
            _connect: connect,
        })
    }
}

/// One request and its response on a connection.
pub struct Exchange {
    /// Declared first so it is closed before its connection.
    request: Handle,
    _connect: Handle,
}

impl Exchange {
    /// Adds a `Name: value` header line.
    pub fn add_header(&self, line: &str) -> windows::core::Result<()> {
        let line: Vec<u16> = line.encode_utf16().collect();
        // SAFETY: valid request handle; the buffer is passed with its length.
        unsafe { WinHttpAddRequestHeaders(self.request.0, &line, WINHTTP_ADDREQ_FLAG_ADD) }
    }

    /// Sends the request without a body.
    pub fn send_empty(&self) -> windows::core::Result<()> {
        // SAFETY: valid request handle; no data is passed.
        unsafe { WinHttpSendRequest(self.request.0, None, None, 0, 0, 0) }
    }

    /// Sends the request with `bytes` as its body.
    pub fn send_bytes(&self, bytes: &[u8]) -> windows::core::Result<()> {
        let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        // SAFETY: valid request handle; the buffer outlives the call (the send is synchronous).
        unsafe {
            WinHttpSendRequest(
                self.request.0,
                None,
                Some(bytes.as_ptr().cast()),
                len,
                len,
                0,
            )
        }
    }

    /// Sends the headers of a request whose `total` body bytes follow through [`Self::write`].
    pub fn send_streamed(&self, total: u32) -> windows::core::Result<()> {
        // SAFETY: valid request handle; no data is passed.
        unsafe { WinHttpSendRequest(self.request.0, None, None, 0, total, 0) }
    }

    /// Sends the next part of a streamed body.
    pub fn write(&self, chunk: &[u8]) -> windows::core::Result<()> {
        let mut written = 0u32;
        // SAFETY: valid request handle; the buffer is valid for the call.
        unsafe {
            WinHttpWriteData(
                self.request.0,
                Some(chunk.as_ptr().cast()),
                u32::try_from(chunk.len()).unwrap_or(u32::MAX),
                &raw mut written,
            )
        }
    }

    /// Leaves redirects to the caller rather than WinHTTP following them itself.
    pub fn no_redirects(&self) -> windows::core::Result<()> {
        let never = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
        // SAFETY: valid request handle; the option's value is the four bytes passed.
        unsafe {
            WinHttpSetOption(
                Some(self.request.0),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&never),
            )
        }
    }

    /// The response's `Location` header, when it has one.
    #[must_use]
    pub fn location(&self) -> Option<String> {
        let mut buf = [0u16; 2048];
        let mut size = u32::try_from(size_of_val(&buf)).unwrap_or(0);
        // SAFETY: valid request handle; `buf` is the `size` bytes of buffer passed.
        unsafe {
            WinHttpQueryHeaders(
                self.request.0,
                WINHTTP_QUERY_LOCATION,
                PCWSTR::null(),
                Some(buf.as_mut_ptr().cast()),
                &raw mut size,
                std::ptr::null_mut(),
            )
        }
        .ok()?;
        Some(String::from_utf16_lossy(
            &buf[..(size as usize / 2).min(buf.len())],
        ))
    }

    /// Waits for the response headers (redirects are followed by WinHTTP itself, unless
    /// [`Self::no_redirects`] said not to).
    pub fn receive(&self) -> windows::core::Result<()> {
        // SAFETY: valid request handle; the request was sent.
        unsafe { WinHttpReceiveResponse(self.request.0, std::ptr::null_mut()) }
    }

    /// A numeric header (`info` already has the number flag).
    fn number(&self, info: u32) -> windows::core::Result<u32> {
        let mut value = 0u32;
        let mut size = u32::try_from(size_of::<u32>()).unwrap_or(4);
        // SAFETY: valid request handle; `value` is the 4 bytes of buffer `size` says.
        unsafe {
            WinHttpQueryHeaders(
                self.request.0,
                info,
                PCWSTR::null(),
                Some((&raw mut value).cast()),
                &raw mut size,
                std::ptr::null_mut(),
            )?;
        }
        Ok(value)
    }

    /// The HTTP status of the response.
    pub fn status(&self) -> windows::core::Result<u32> {
        self.number(WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER)
    }

    /// `Content-Length` of the response, when it has one.
    #[must_use]
    pub fn content_length(&self) -> Option<u64> {
        self.number(WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER)
            .ok()
            .map(u64::from)
    }

    /// Reads the next part of the body into `buf`; 0 at its end.
    pub fn read(&self, buf: &mut [u8]) -> windows::core::Result<usize> {
        let mut read = 0u32;
        // SAFETY: valid request handle; the buffer is valid for the call.
        unsafe {
            WinHttpReadData(
                self.request.0,
                buf.as_mut_ptr().cast(),
                u32::try_from(buf.len()).unwrap_or(u32::MAX),
                &raw mut read,
            )?;
        }
        Ok(read as usize)
    }
}

/// HTTP over WinHTTP for WebDAV, one session for the app's lifetime.
pub struct WinHttp {
    session: Session,
}

/// Chunk size for uploads and downloads.
const CHUNK: usize = 256 * 1024;

/// Redirects one WebDAV request follows at most.
const MAX_REDIRECTS: usize = 5;

impl WinHttp {
    /// Opens the session (no network access yet).
    pub fn new() -> RemoteResult<Self> {
        let session =
            Session::open("Arke", None, 10_000).map_err(|e| RemoteError::Server(error_text(&e)))?;
        Ok(Self { session })
    }
}

impl Transport for WinHttp {
    /// Follows redirects itself ([`crate::redirect::next_hop`]): within the same server for
    /// anything but an upload (its body being sent already), and to another server the user
    /// allowed for the location, without the sign-in. One to a server not allowed is
    /// [`RemoteError::Elsewhere`], for the user to be asked; any other comes back as its status.
    fn send(
        &self,
        request: Request<'_>,
        out: &mut dyn Write,
        progress: Progress<'_>,
    ) -> RemoteResult<u16> {
        let Request {
            method,
            mut url,
            headers,
            mut body,
            elsewhere,
        } = request;
        let mut headers: Vec<&(&'static str, String)> = headers.iter().collect();
        let mut redirects = 0;
        loop {
            let (status, location) = self.once(method, &url, &headers, &mut body, out, progress)?;
            let again = !matches!(body, Body::Stream { .. }) && redirects < MAX_REDIRECTS;
            match crate::redirect::next_hop(status, location.as_deref(), &url, again, &elsewhere) {
                Hop::Follow { url: next, sign_in } => {
                    if !sign_in {
                        log::info!("{method}: redirected to another server allowed ({status})");
                        headers.retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
                    }
                    url = next;
                    redirects += 1;
                }
                Hop::Ask(server) => {
                    log::info!("{method} answered {status}: to another server, not allowed yet");
                    return Err(RemoteError::Elsewhere(server));
                }
                Hop::Stop => {
                    if (300..400).contains(&status) {
                        log::warn!(
                            "{method} answered {status} with Location {location:?}, not followed"
                        );
                    }
                    return Ok(status);
                }
            }
        }
    }
}

impl WinHttp {
    /// One request without following a redirect: its status, and where a redirect points.
    fn once(
        &self,
        method: &'static str,
        url: &str,
        headers: &[&(&'static str, String)],
        body: &mut Body<'_>,
        out: &mut dyn Write,
        progress: Progress<'_>,
    ) -> RemoteResult<(u16, Option<String>)> {
        let url = split_url(url).ok_or_else(|| RemoteError::Server(format!("bad URL {url}")))?;
        let fail = |e: windows::core::Error| describe(&e, url.host);
        let exchange = self.session.exchange(&url, method).map_err(fail)?;
        exchange.no_redirects().map_err(fail)?;
        for (name, value) in headers {
            exchange
                .add_header(&format!("{name}: {value}"))
                .map_err(fail)?;
        }
        match body {
            Body::Empty => exchange.send_empty().map_err(fail)?,
            Body::Bytes(bytes) => exchange.send_bytes(bytes).map_err(fail)?,
            Body::Stream { reader, len } => {
                let total = u32::try_from(*len).map_err(|_too_big| {
                    RemoteError::Server("files over 4 GB can't be uploaded over WebDAV".into())
                })?;
                exchange.send_streamed(total).map_err(fail)?;
                let mut buf = vec![0u8; CHUNK];
                let mut sent = 0u64;
                loop {
                    let n = reader.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    exchange.write(&buf[..n]).map_err(fail)?;
                    sent += n as u64;
                    if !progress(sent) {
                        return Err(RemoteError::Cancelled);
                    }
                }
            }
        }
        exchange.receive().map_err(fail)?;
        let status = u16::try_from(exchange.status().map_err(fail)?).unwrap_or(0);
        if (300..400).contains(&status) {
            return Ok((status, exchange.location()));
        }
        // Error bodies are HTML pages: not worth reading.
        if !(200..300).contains(&status) {
            return Ok((status, None));
        }
        let mut buf = vec![0u8; CHUNK];
        let mut done = 0u64;
        loop {
            let read = exchange.read(&mut buf).map_err(fail)?;
            if read == 0 {
                break;
            }
            out.write_all(&buf[..read])?;
            done += read as u64;
            if !progress(done) {
                return Err(RemoteError::Cancelled);
            }
        }
        Ok((status, None))
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::*;

    /// A redirect is followed to an http(s) URL or a path on the same server, never from https to
    /// http; the sign-in goes along only to the same scheme, host and port.
    #[test]
    fn where_a_redirect_goes() {
        let from = "https://nas.example.com/dav/a/";
        assert_eq!(
            redirect_target(from, "https://NAS.example.com:443/dav/b/"),
            Some(("https://NAS.example.com:443/dav/b/".into(), true))
        );
        assert_eq!(
            redirect_target(from, "/dav/b/"),
            Some(("https://nas.example.com:443/dav/b/".into(), true))
        );
        assert_eq!(
            redirect_target(from, "https://elsewhere.example.com/dav/b/"),
            Some(("https://elsewhere.example.com/dav/b/".into(), false))
        );
        assert_eq!(
            redirect_target(from, "//elsewhere.example.com/b"),
            Some(("https://elsewhere.example.com/b".into(), false))
        );
        assert_eq!(
            redirect_target(from, "https://nas.example.com:8443/dav/"),
            Some(("https://nas.example.com:8443/dav/".into(), false)),
            "another port"
        );
        assert_eq!(redirect_target(from, "http://nas.example.com/dav/"), None);
        assert_eq!(redirect_target(from, "ftp://nas.example.com/"), None);
        assert_eq!(redirect_target(from, "b/"), None);
        // http to https is fine; the sign-in stays behind (another scheme and port).
        assert_eq!(
            redirect_target("http://127.0.0.1:8080/dav/", "https://127.0.0.1/dav/"),
            Some(("https://127.0.0.1/dav/".into(), false))
        );
        assert_eq!(
            redirect_target("http://[::1]:8080/dav/", "/x"),
            Some(("http://[::1]:8080/x".into(), true))
        );
    }

    fn parts(url: &str) -> Option<(bool, &str, u16, Cow<'_, str>)> {
        split_url(url).map(|u| (u.secure, u.host, u.port, u.path))
    }

    #[test]
    fn splits_urls() {
        assert_eq!(
            parts("https://h/a%20b/"),
            Some((true, "h", 443, "/a%20b/".into()))
        );
        assert_eq!(
            parts("http://127.0.0.1:8080"),
            Some((false, "127.0.0.1", 8080, "/".into()))
        );
        assert_eq!(
            parts("https://api.github.com/repos/a/b/releases?per_page=30"),
            Some((
                true,
                "api.github.com",
                443,
                "/repos/a/b/releases?per_page=30".into()
            ))
        );
        // A mirror on its own port (`update_route.rs`), with a URL in its path.
        assert_eq!(
            parts("https://mirror.example.com:8443/https://github.com/x"),
            Some((
                true,
                "mirror.example.com",
                8443,
                "/https://github.com/x".into()
            ))
        );
        assert_eq!(parts("ftp://h/"), None);
        assert_eq!(parts("http://h:notaport/"), None);
    }

    /// An IPv6 address reaches WinHTTP without brackets, with or without a port.
    #[test]
    fn ipv6_hosts_lose_their_brackets() {
        assert_eq!(
            parts("http://[::1]:81/x"),
            Some((false, "::1", 81, "/x".into()))
        );
        assert_eq!(
            parts("https://[::1]:8443/"),
            Some((true, "::1", 8443, "/".into()))
        );
        assert_eq!(
            parts("https://[fe80::1]"),
            Some((true, "fe80::1", 443, "/".into()))
        );
        assert_eq!(parts("https://[::1"), None);
    }

    /// The host ends at the path, the query or the fragment, whichever comes first, and a user
    /// part before it is left out; before, both stayed in the host name.
    #[test]
    fn user_query_and_fragment_stay_out_of_the_host() {
        assert_eq!(
            parts("https://user@host/"),
            Some((true, "host", 443, "/".into()))
        );
        assert_eq!(
            parts("http://user:pa:ss@nas:8080/dav"),
            Some((false, "nas", 8080, "/dav".into()))
        );
        assert_eq!(
            parts("https://u@[::1]:8443/x"),
            Some((true, "::1", 8443, "/x".into()))
        );
        assert_eq!(
            parts("https://host?q=1"),
            Some((true, "host", 443, "/?q=1".into()))
        );
        assert_eq!(
            parts("https://host:8443?q=a/b"),
            Some((true, "host", 8443, "/?q=a/b".into()))
        );
        assert_eq!(
            parts("https://host#top"),
            Some((true, "host", 443, "/".into()))
        );
        assert_eq!(
            parts("https://host/a?q#top"),
            Some((true, "host", 443, "/a?q".into()))
        );
        assert_eq!(parts("https://user@host:x/"), None);
    }

    /// #343: a WinHTTP failure (here "name not resolved") says what went wrong instead of
    /// nothing; the system message table doesn't have WinHTTP's codes.
    #[test]
    fn a_winhttp_error_has_text() {
        let error =
            windows::core::Error::from(windows::core::HRESULT(0x8007_2EE7_u32.cast_signed()));
        // A real failure comes after a WinHTTP call, so winhttp.dll is loaded; same here.
        // Ignored: only called to load winhttp.dll; whether the platform is supported doesn't
        // matter here.
        // SAFETY: takes no arguments.
        let _ = unsafe { windows::Win32::Networking::WinHttp::WinHttpCheckPlatform() };
        let text = error_text(&error);
        assert!(text.contains("12007"), "{text}");
        assert!(text.len() > "(12007)".len(), "{text}");
    }
}
