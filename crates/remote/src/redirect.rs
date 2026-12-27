// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Where a WebDAV request goes when the server redirects it, for every platform's transport.
//!
//! A redirect within the same server (scheme, host and port) is followed with the request as it
//! was, sign-in included. One to another server is followed only to a server the user allowed
//! for the location (#381, #1404), and without the sign-in: the password is for the location's
//! server alone. Any other is the transport's to stop at, and the user is asked
//! ([`crate::RemoteError::Elsewhere`]). From https to http is never followed.

use std::borrow::Cow;

/// A URL taken apart for WinHTTP.
#[derive(Debug, PartialEq, Eq)]
pub struct Url<'a> {
    /// `https` rather than `http`.
    pub secure: bool,
    /// Host name or address. An IPv6 address has no brackets, which is how WinHTTP wants it
    /// (it puts them into the `Host` header itself).
    pub host: &'a str,
    /// Port, the scheme's default when the URL has none.
    pub port: u16,
    /// Path and query, `/` when empty. Owned only when the URL has a query but no path
    /// (`https://h?q` asks for `/?q`).
    pub path: Cow<'a, str>,
}

/// `http(s)://[user@]host[:port][/path][?query][#fragment]` taken apart; `None` for any other
/// scheme or a bad port. The user part and the fragment are left out: neither is sent (WinHTTP
/// takes credentials apart, and a fragment stays with the client).
#[must_use]
pub fn split_url(url: &str) -> Option<Url<'_>> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else {
        (false, url.strip_prefix("http://")?)
    };
    let rest = rest.split_once('#').map_or(rest, |(before, _)| before);
    // The authority ends where the path or, with no path, the query starts: a `/` or `?` there is
    // never part of the host.
    let (authority, tail) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    let path = match tail.as_bytes().first() {
        None => Cow::Borrowed("/"),
        Some(b'/') => Cow::Borrowed(tail),
        Some(_) => Cow::Owned(format!("/{tail}")),
    };
    // The host comes after the last `@` (`user:pass@host`; an `@` in the user part is `%40`).
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let default = if secure { 443 } else { 80 };
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (host, tail) = v6.split_once(']')?;
        (host, tail.strip_prefix(':'))
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    let port = port.map_or(Some(default), |p| p.parse().ok())?;
    Some(Url {
        secure,
        host,
        port,
        path,
    })
}

/// Where a redirect from `from` to `location` (a URL, or a path on the same server) goes, and
/// whether the request's sign-in goes along: only to the same scheme, host and port. `None` when
/// it isn't followed: from https to http, or to anything else.
#[must_use]
pub fn redirect_target(from: &str, location: &str) -> Option<(String, bool)> {
    let origin = split_url(from)?;
    let scheme = if origin.secure { "https" } else { "http" };
    let location = location.trim();
    let target = if location.starts_with("https://") || location.starts_with("http://") {
        location.to_owned()
    } else if let Some(rest) = location.strip_prefix("//") {
        format!("{scheme}://{rest}")
    } else if location.starts_with('/') {
        let host = if origin.host.contains(':') {
            format!("[{}]", origin.host)
        } else {
            origin.host.to_owned()
        };
        format!("{scheme}://{host}:{}{location}", origin.port)
    } else {
        return None;
    };
    let next = split_url(&target)?;
    if origin.secure && !next.secure {
        return None;
    }
    let same = next.secure == origin.secure
        && next.host.eq_ignore_ascii_case(origin.host)
        && next.port == origin.port;
    Some((target, same))
}

/// `from` with a `/` added to its path, when `location` is that same address with the slash and
/// nothing else changed but how the server spells itself: a server answers a folder asked for
/// without the slash this way, and one behind a reverse proxy names itself with the scheme and port
/// it sees (`http://host/folder/` for a request that came over https). The answer is `from`'s own
/// server, so the request goes back where it already went and the sign-in stays with it; the
/// scheme and port of `location` are not taken. A different host, or any other change of the path,
/// is not this and goes through [`redirect_target`].
fn slash_added(from: &str, location: &str) -> Option<String> {
    let origin = split_url(from)?;
    let location = location.trim();
    let target_path = if location.starts_with("https://") || location.starts_with("http://") {
        let next = split_url(location)?;
        if !next.host.eq_ignore_ascii_case(origin.host) {
            return None;
        }
        next.path
    } else if location.starts_with('/') && !location.starts_with("//") {
        Cow::Borrowed(location.split_once('#').map_or(location, |(path, _)| path))
    } else {
        return None;
    };
    let (own_path, own_query) = match origin.path.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (&*origin.path, None),
    };
    let (new_path, new_query) = match target_path.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (&*target_path, None),
    };
    if own_path.ends_with('/') || new_query != own_query || new_path != format!("{own_path}/") {
        return None;
    }
    let from = from.split_once('#').map_or(from, |(url, _)| url);
    Some(match from.split_once('?') {
        Some((url, query)) => format!("{url}/?{query}"),
        None => format!("{from}/"),
    })
}

/// The server of an http(s) URL as the user's allowances name it: `https://host:port`, the host
/// in lowercase and the port always written, no user and no path.
#[must_use]
pub fn server_of(url: &str) -> Option<String> {
    let url = split_url(url)?;
    let scheme = if url.secure { "https" } else { "http" };
    let host = url.host.to_ascii_lowercase();
    Some(if host.contains(':') {
        format!("{scheme}://[{host}]:{}", url.port)
    } else {
        format!("{scheme}://{host}:{}", url.port)
    })
}

/// The server's name as a person reads it: the host, with the port when it isn't the scheme's
/// default (`cdn.example.net`, `files.example.net:8443`).
#[must_use]
pub fn shown_server(server: &str) -> String {
    match split_url(server) {
        Some(url) => {
            let default = if url.secure { 443 } else { 80 };
            if url.port == default {
                url.host.to_owned()
            } else {
                format!("{}:{}", url.host, url.port)
            }
        }
        None => server.to_owned(),
    }
}

/// What a transport does with a response.
#[derive(Debug, PartialEq, Eq)]
pub enum Hop {
    /// Send the request again.
    Follow {
        /// Where to.
        url: String,
        /// With the location's sign-in: on the same server only.
        sign_in: bool,
    },
    /// A redirect to another server the user hasn't allowed for the location
    /// ([`server_of`] form): stop and ask.
    Ask(String),
    /// Not a redirect to follow: the response stands.
    Stop,
}

/// The next hop of a response `status` with `location`, sent to `from`: within the same server
/// for a request that can be sent again (`replayable`: not an upload whose body went out), to
/// another server only when it is one of `allowed` ([`server_of`] form), without the sign-in.
#[must_use]
pub fn next_hop(
    status: u16,
    location: Option<&str>,
    from: &str,
    replayable: bool,
    allowed: &[String],
) -> Hop {
    if !replayable || !matches!(status, 301 | 302 | 303 | 307 | 308) {
        return Hop::Stop;
    }
    if matches!(status, 301 | 308)
        && let Some(url) = location.and_then(|l| slash_added(from, l))
    {
        return Hop::Follow { url, sign_in: true };
    }
    let Some((url, same)) = location.and_then(|l| redirect_target(from, l)) else {
        return Hop::Stop;
    };
    if same {
        return Hop::Follow { url, sign_in: true };
    }
    match server_of(&url) {
        Some(server) if allowed.contains(&server) => Hop::Follow {
            url,
            sign_in: false,
        },
        Some(server) => Hop::Ask(server),
        None => Hop::Stop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Within the server a redirect is followed with the sign-in; to another server only once
    /// the user allowed it, and then without; never once the body went out, never to http.
    #[test]
    fn redirects_leave_the_server_only_where_allowed() {
        let from = "https://nas.example.com/dav/a.json";
        let cdn = "https://cdn.example.net/f?sig=1";
        let none: &[String] = &[];
        assert_eq!(
            next_hop(302, Some("/dav/b.json"), from, true, none),
            Hop::Follow {
                url: "https://nas.example.com:443/dav/b.json".into(),
                sign_in: true
            }
        );
        assert_eq!(
            next_hop(302, Some(cdn), from, true, none),
            Hop::Ask("https://cdn.example.net:443".into())
        );
        let allowed = ["https://cdn.example.net:443".to_owned()];
        assert_eq!(
            next_hop(307, Some(cdn), from, true, &allowed),
            Hop::Follow {
                url: cdn.into(),
                sign_in: false
            }
        );
        assert_eq!(
            next_hop(
                302,
                Some("https://other.example.net/f"),
                from,
                true,
                &allowed
            ),
            Hop::Ask("https://other.example.net:443".into()),
            "each server on its own"
        );
        assert_eq!(next_hop(302, Some(cdn), from, false, &allowed), Hop::Stop);
        assert_eq!(next_hop(200, Some(cdn), from, true, &allowed), Hop::Stop);
        assert_eq!(next_hop(302, None, from, true, &allowed), Hop::Stop);
        assert_eq!(
            next_hop(302, Some("http://cdn.example.net/f"), from, true, none),
            Hop::Stop,
            "never down to http"
        );
    }

    /// A folder asked for without its slash is answered with the slash (#2094), also by a server
    /// behind a proxy that names itself over http: the request goes back to its own server, signed
    /// in, whatever the method. Any other change of address is not that.
    #[test]
    fn a_redirect_that_only_adds_a_slash_stays_on_the_server() {
        let from = "https://nas.example.com/dav/folder";
        let none: &[String] = &[];
        let slashed = Hop::Follow {
            url: "https://nas.example.com/dav/folder/".into(),
            sign_in: true,
        };
        for location in [
            "http://nas.example.com/dav/folder/",
            "https://NAS.example.com:443/dav/folder/",
            "/dav/folder/",
        ] {
            for status in [301, 308] {
                assert_eq!(
                    next_hop(status, Some(location), from, true, none),
                    slashed,
                    "{status} {location}"
                );
            }
        }
        assert_eq!(
            next_hop(
                301,
                Some("http://nas.example.com/dav/folder/?a=1"),
                "https://nas.example.com/dav/folder?a=1",
                true,
                none
            ),
            Hop::Follow {
                url: "https://nas.example.com/dav/folder/?a=1".into(),
                sign_in: true
            }
        );
        // Another host is a redirect to another server, not a slash.
        assert_eq!(
            next_hop(
                301,
                Some("http://evil.example.net/dav/folder/"),
                from,
                true,
                none
            ),
            Hop::Stop,
            "http is never followed from https"
        );
        assert_eq!(
            next_hop(
                301,
                Some("https://evil.example.net/dav/folder/"),
                from,
                true,
                none
            ),
            Hop::Ask("https://evil.example.net:443".into())
        );
        // Another path, or a slash that was there already, is not this.
        assert_eq!(
            next_hop(
                301,
                Some("http://nas.example.com/dav/other/"),
                from,
                true,
                none
            ),
            Hop::Stop
        );
        assert_eq!(
            next_hop(
                301,
                Some("http://nas.example.com/dav/folder/"),
                "https://nas.example.com/dav/folder/",
                true,
                none
            ),
            Hop::Stop
        );
        // Only a permanent redirect, and only a request that can be sent again.
        assert_eq!(
            next_hop(
                302,
                Some("http://nas.example.com/dav/folder/"),
                from,
                true,
                none
            ),
            Hop::Stop
        );
        assert_eq!(
            next_hop(301, Some("/dav/folder/"), from, false, none),
            Hop::Stop
        );
    }

    /// A server is named the same however the URL spells it, and read without its default port.
    #[test]
    fn servers_are_named_one_way() {
        assert_eq!(
            server_of("https://CDN.example.net/f?x").as_deref(),
            Some("https://cdn.example.net:443")
        );
        assert_eq!(
            server_of("http://u@[::1]:8080/a").as_deref(),
            Some("http://[::1]:8080")
        );
        assert_eq!(server_of("ftp://x"), None);
        assert_eq!(
            shown_server("https://cdn.example.net:443"),
            "cdn.example.net"
        );
        assert_eq!(
            shown_server("https://files.example.net:8443"),
            "files.example.net:8443"
        );
    }
}
