// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Network locations (SMB): is the server reachable, and what kind of error was it.
//!
//! The hard part is slow and disconnected servers, not I/O. When a server is asleep or the
//! VPN drops, listing only fails after the SMB timeout (often 20-60s). So while listing a
//! network folder we also try TCP 445 on the server: if it is unreachable we say so right
//! away. If it connects, or we can't tell (slow name resolution), we wait for the listing.
//!
//! Only connects when a network folder is opened; nothing touches the network at startup.

use std::io;
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::Duration;

use rust_i18n::t;

use crate::entry::{Entry, EntryKind};

/// Whether the server is reachable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// Reachable.
    Up,
    /// Name does not resolve.
    NoSuchHost,
    /// Name resolves but connecting fails.
    Down,
    /// Can't tell (name resolution too slow etc.): wait for the listing as usual.
    Unknown,
}

/// Servers the probe found down while Windows listed them all the same: a firewall or a proxy
/// that refuses Arke's own connections but not Windows' SMB client (#1161). They aren't probed
/// again until Arke restarts; their listings decide, as for any other folder.
static MISJUDGED: parking_lot::Mutex<Vec<String>> = parking_lot::Mutex::new(Vec::new());

/// Notes that the probe found `server` down while Windows reached it (see [`probe_trusted`]).
pub fn probe_misjudged(server: &str) {
    let mut misjudged = MISJUDGED.lock();
    if !misjudged.iter().any(|s| s.eq_ignore_ascii_case(server)) {
        log::info!("{server} answered though the probe found it down: not probing it again");
        misjudged.push(server.to_owned());
    }
}

/// Whether the probe's word on `server` counts: not once it found the server down while Windows
/// reached it.
pub fn probe_trusted(server: &str) -> bool {
    !MISJUDGED
        .lock()
        .iter()
        .any(|s| s.eq_ignore_ascii_case(server))
}

/// Probes network locations. Implemented in the app, since mapped drives need Windows to
/// tell which share they point to.
pub trait NetProbe: Send + Sync + 'static {
    /// UNC path (`\\server\share\...`) of a network location; `None` for local paths.
    /// No network access, safe on a background thread.
    fn unc(&self, path: &Path) -> Option<PathBuf>;
    /// Whether the server is reachable (touches the network, up to a few seconds).
    fn reach(&self, server: &str) -> Reach;
    /// Connects the mapped drive `path` is on if Windows remembers it but hasn't connected it
    /// (after a restart a mapped drive stays unavailable until it's first opened; File Explorer
    /// reconnects it then). `None` when there's nothing to reconnect. Touches the network.
    fn reconnect(&self, _path: &Path) -> Option<io::Result<()>> {
        None
    }
    /// The shares `server` offers, as it reports them (`\\server` is listed with
    /// [`share_entries`]). Touches the network; call from a background thread.
    fn shares(&self, server: &str) -> io::Result<Vec<Share>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("listing the shares of {server}"),
        ))
    }
}

/// One share a server offers, as `NetShareEnum` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Share {
    /// Share name (`docs`, `C$`).
    pub name: String,
    /// `STYPE_*` bits: the low byte is the type, the high bits flag special (administrative) and
    /// temporary shares.
    pub kind: u32,
}

/// Disk share (the type in the low byte of [`Share::kind`]).
pub const STYPE_DISKTREE: u32 = 0;
/// Mask for the type part of [`Share::kind`].
const STYPE_MASK: u32 = 0xFF;
/// Folder attribute bit.
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
/// Hidden attribute bit.
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;

/// Printer queue (the type in the low byte of [`Share::kind`]).
const STYPE_PRINTQ: u32 = 1;

/// Whether `path` is a `\\server` that shares printers and no folder (hidden `$` ones aside, such
/// as a print server's `print$` with its drivers): File Explorer lists the printers, Arke folders
/// only, so it is File Explorer's to show (#2142). Asks the server; call from a background thread.
pub fn printers_only(probe: &dyn NetProbe, path: &Path) -> bool {
    let Some(server) = share_server(path) else {
        return false;
    };
    probe.shares(server).is_ok_and(|shares| {
        let of = |kind: u32| shares.iter().filter(move |s| s.kind & STYPE_MASK == kind);
        of(STYPE_PRINTQ).next().is_some() && of(STYPE_DISKTREE).all(|s| s.name.ends_with('$'))
    })
}

/// The server of a bare server path, `\\server` or `\\server\` (no share). `None` for anything
/// else, including device paths (`\\?\`, `\\.\`). String handling only.
pub fn bare_server(path: &Path) -> Option<&str> {
    let rest = path.to_str()?.strip_prefix(r"\\")?;
    let server = rest.strip_suffix('\\').unwrap_or(rest);
    let valid =
        !server.is_empty() && !server.contains(['\\', '/']) && server != "?" && server != ".";
    valid.then_some(server)
}

/// Whether typed or pasted `text` addresses an SMB share: `smb://server/share` or
/// `\\server\share` (not a device path, `\\?\` or `\\.\`). String handling only.
pub fn is_smb_address(text: &str) -> bool {
    let text = text.trim().trim_matches('"').trim();
    let url = text
        .get(..6)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("smb://"));
    url || bare_server(Path::new(text)).is_some() || {
        // `\\server\share[\folder]`: bare_server only takes the server alone.
        text.strip_prefix(r"\\").is_some_and(|rest| {
            let server = rest.split('\\').next().unwrap_or_default();
            !server.is_empty() && server != "?" && server != "." && rest.contains('\\')
        })
    }
}

/// The server, the share and the folders below it of a typed SMB address ([`is_smb_address`]),
/// `smb://server/share/a` or `\\server\share\a`, slashes either way; `None` without a share.
/// String handling only, so it reads Windows' addresses on any system.
pub fn smb_parts(text: &str) -> Option<(String, String, Vec<String>)> {
    let text = text.trim().trim_matches('"').trim();
    let rest = match text.get(..6) {
        Some(scheme) if scheme.eq_ignore_ascii_case("smb://") => &text[6..],
        _ => text
            .strip_prefix(r"\\")
            .or_else(|| text.strip_prefix("//"))?,
    };
    let mut parts = rest.split(['\\', '/']).filter(|p| !p.is_empty());
    let server = parts.next()?.to_owned();
    let share = parts.next()?.to_owned();
    if server == "?" || server == "." {
        return None;
    }
    Some((server, share, parts.map(str::to_owned).collect()))
}

/// [`smb_parts`] written as Windows writes the place, `\\server\share\a`.
pub fn smb_unc(text: &str) -> Option<String> {
    let (server, share, below) = smb_parts(text)?;
    let mut out = format!(r"\\{server}\{share}");
    for part in below {
        out.push('\\');
        out.push_str(&part);
    }
    Some(out)
}

/// `\\server\share` itself (with or without the trailing backslash), not a folder inside it.
pub fn is_share_root(path: &Path) -> bool {
    let mut components = path.components();
    let unc = matches!(
        components.next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::UNC(..))
    );
    unc && components.all(|c| c == Component::RootDir)
}

/// The server of a bare server path whose shares can be listed with `NetShareEnum`: not WSL
/// (Windows lists its distros like a folder) and not WebDAV (`server@SSL`).
pub fn share_server(path: &Path) -> Option<&str> {
    let server = bare_server(path)?;
    let lower = server.to_ascii_lowercase();
    let listed_as_folder = lower == "wsl$" || lower == "wsl.localhost" || lower.contains('@');
    (!listed_as_folder).then_some(server)
}

/// Whether the UNC path `\\server\share\...` (or `\\?\UNC\...`) is served by the WebDAV
/// redirector: a server written `server@SSL` or `server@8080`, or a share or folder named
/// `DavWWWRoot`. String handling only.
pub fn is_webdav_unc(path: &Path) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    let Some(rest) = text
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| text.strip_prefix(r"\\"))
    else {
        return false;
    };
    let mut parts = rest.split(['\\', '/']);
    let server = parts.next().unwrap_or_default();
    server.contains('@') || parts.any(|p| p.eq_ignore_ascii_case("DavWWWRoot"))
}

/// Whether `path` is on a WebDAV server reached through Windows' WebDAV redirector: a UNC path of
/// that kind, or a mapped drive `unc` says points to one. Such locations throttle and drop the
/// connection when walked whole, so they are never added to the index automatically.
pub fn is_webdav_location(path: &Path, unc: impl Fn(&Path) -> Option<PathBuf>) -> bool {
    is_webdav_unc(path) || unc(path).is_some_and(|target| is_webdav_unc(&target))
}

/// Whether `path` is inside a WSL distro (`\\wsl$\<distro>\...` or `\\wsl.localhost\<distro>\...`).
/// The 9P share behind it sends no change notifications, so a view of it learns about changes
/// only by listing again. String handling only.
pub fn is_wsl(path: &Path) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    let rest = text
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| text.strip_prefix(r"\\"));
    let Some(rest) = rest else {
        return false;
    };
    let server = rest.split(['\\', '/']).next().unwrap_or_default();
    server.eq_ignore_ascii_case("wsl$") || server.eq_ignore_ascii_case("wsl.localhost")
}

/// The shares of a server shown as folders, like Explorer: disk shares only (no printers, IPC or
/// devices). Administrative and other `$` shares (`C$`, `ADMIN$`) are marked hidden, so they only
/// show with "Hidden items" on.
pub fn share_entries(shares: &[Share]) -> Vec<Entry> {
    shares
        .iter()
        .filter(|s| s.kind & STYPE_MASK == STYPE_DISKTREE && !s.name.is_empty())
        .map(|s| {
            let hidden = if s.name.ends_with('$') {
                FILE_ATTRIBUTE_HIDDEN
            } else {
                0
            };
            Entry::new(
                s.name.as_str(),
                EntryKind::Dir,
                0,
                None,
                FILE_ATTRIBUTE_DIRECTORY | hidden,
            )
        })
        .collect()
}

/// Kind of listing failure (decides which button the UI offers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailKind {
    /// Any other error (not found, access denied...): no special action.
    Other,
    /// Server unreachable: offer "Retry".
    Offline,
    /// Needs sign-in: offer "Sign in..." (Windows credential dialog).
    NeedsLogin,
    /// The user was asked for something it takes (an archive's password) and said no: nothing to
    /// report where there is something else to show.
    Declined,
}

/// An error that already knows how to present itself: remote locations (SFTP, WebDAV) wrap their
/// failures in this so the directory service shows the right message and button without knowing
/// the protocol. Travels inside an `io::Error`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct LocationError {
    /// Localized message for display.
    pub message: String,
    /// Which action the UI offers.
    pub kind: FailKind,
}

impl LocationError {
    /// Wraps into an `io::Error` with the given kind (callers matching on `ErrorKind` still work).
    pub fn into_io(self, kind: io::ErrorKind) -> io::Error {
        io::Error::new(kind, self)
    }

    /// The `LocationError` inside an `io::Error`, if any.
    pub fn of(err: &io::Error) -> Option<&Self> {
        err.get_ref()?.downcast_ref::<Self>()
    }
}

/// Server name of `\\server\share\...` (or a bare `\\server`). WSL, WebDAV and local paths are not
/// SMB servers and are not probed.
pub fn server_of(unc: &Path) -> Option<String> {
    let server = if let Some(server) = bare_server(unc) {
        server
    } else {
        let Some(Component::Prefix(prefix)) = unc.components().next() else {
            return None;
        };
        match prefix.kind() {
            Prefix::UNC(server, _) | Prefix::VerbatimUNC(server, _) => server.to_str()?,
            _ => return None,
        }
    };
    let lower = server.to_ascii_lowercase();
    let special = [
        "wsl$",
        "wsl.localhost",
        "localhost",
        ".",
        "?",
        "127.0.0.1",
        "::1",
    ];
    if special.contains(&lower.as_str()) || lower.contains('@') || lower.is_empty() {
        return None;
    }
    Some(server.to_string())
}

/// `\\server\share\a\b` -> `\\server\share` (sign-in targets the share itself).
pub fn share_root(unc: &Path) -> Option<PathBuf> {
    let Some(Component::Prefix(prefix)) = unc.components().next() else {
        return None;
    };
    match prefix.kind() {
        Prefix::UNC(server, share) => {
            let mut s = std::ffi::OsString::from(r"\\");
            s.push(server);
            s.push(r"\");
            s.push(share);
            Some(PathBuf::from(s))
        }
        _ => None,
    }
}

/// Tries the SMB port on `server`. Name resolution gets at most `resolve_budget`, each
/// address at most `connect_timeout`.
pub fn tcp_reach(server: &str, resolve_budget: Duration, connect_timeout: Duration) -> Reach {
    tcp_reach_with(server, std_resolve, resolve_budget, connect_timeout)
}

/// Resolves a server name to its addresses.
pub type Resolve = fn(&str) -> io::Result<Vec<IpAddr>>;

/// The standard library's resolver. On Windows it hands the name to the ANSI `getaddrinfo`, which
/// mangles names that aren't ASCII (#262); the app passes a wide-character resolver there.
pub fn std_resolve(host: &str) -> io::Result<Vec<IpAddr>> {
    (host, 445)
        .to_socket_addrs()
        .map(|addrs| addrs.map(|a| a.ip()).collect())
}

/// [`tcp_reach`] with the name resolved by `resolve`.
pub fn tcp_reach_with(
    server: &str,
    resolve: Resolve,
    resolve_budget: Duration,
    connect_timeout: Duration,
) -> Reach {
    // Name resolution can hang (NetBIOS/LLMNR), so it runs on another thread; past the budget we
    // report Unknown.
    let (tx, rx) = flume::bounded(1);
    let host = server.to_string();
    let spawned = std::thread::Builder::new()
        .name("net-resolve".into())
        .spawn(move || {
            let addrs: io::Result<Vec<SocketAddr>> = resolve(&host)
                .map(|ips| ips.into_iter().map(|ip| SocketAddr::new(ip, 445)).collect());
            let _ = tx.send(addrs);
        });
    if spawned.is_err() {
        return Reach::Unknown;
    }
    let addrs = match rx.recv_timeout(resolve_budget) {
        Ok(Ok(addrs)) if !addrs.is_empty() => addrs,
        Ok(_) => return Reach::NoSuchHost,
        Err(_) => return Reach::Unknown,
    };
    // Try 445 and 139 on every address at once (old servers may only have NetBIOS); any
    // success counts. If all fail we wait at most one `connect_timeout`.
    let targets: Vec<SocketAddr> = addrs
        .iter()
        .take(4)
        .flat_map(|a| [445, 139].map(|port| SocketAddr::new(a.ip(), port)))
        .collect();
    let (tx, rx) = flume::unbounded::<bool>();
    let mut started = 0;
    for target in targets {
        let tx = tx.clone();
        let spawned = std::thread::Builder::new()
            .name("net-probe".into())
            .spawn(move || {
                let _ = tx.send(TcpStream::connect_timeout(&target, connect_timeout).is_ok());
            });
        if spawned.is_ok() {
            started += 1;
        }
    }
    drop(tx);
    let deadline = std::time::Instant::now() + connect_timeout + Duration::from_millis(200);
    for _ in 0..started {
        match rx.recv_deadline(deadline) {
            Ok(true) => return Reach::Up,
            Ok(false) => {}
            Err(_) => break,
        }
    }
    Reach::Down
}

/// The Win32 error code in an `HRESULT_FROM_WIN32` value (`0x8007xxxx`), which shell APIs return
/// for the same errors; other codes as they are. Without this, "network path not found" arriving
/// as 0x80070035 showed its raw number and no Retry.
pub(crate) const fn win32_code(code: i32) -> i32 {
    const FACILITY_WIN32: u32 = 0x8007_0000;
    let bits = code.cast_unsigned();
    if bits & 0xFFFF_0000 == FACILITY_WIN32 {
        (bits & 0xFFFF).cast_signed()
    } else {
        code
    }
}

/// Turns a listing error into a user-facing message and the button to offer.
/// `network`: whether the location is remote (access denied there usually means sign-in).
pub fn describe(err: &io::Error, network: bool) -> (String, FailKind) {
    // Windows error codes (https://learn.microsoft.com/windows/win32/debug/system-error-codes)
    const ACCESS_DENIED: i32 = 5;
    const BAD_NETPATH: i32 = 53;
    const UNEXP_NET_ERR: i32 = 59;
    const NETNAME_DELETED: i32 = 64;
    const BAD_NET_NAME: i32 = 67;
    const INVALID_PASSWORD: i32 = 86;
    const SEM_TIMEOUT: i32 = 121;
    const NO_NET_OR_BAD_PATH: i32 = 1203;
    const SESSION_CREDENTIAL_CONFLICT: i32 = 1219;
    const NO_NETWORK: i32 = 1222;
    const NETWORK_UNREACHABLE: i32 = 1231;
    const HOST_UNREACHABLE: i32 = 1232;
    const NOT_AUTHENTICATED: i32 = 1244;
    const LOGON_FAILURE: i32 = 1326;
    const ACCOUNT_RESTRICTION: i32 = 1327;
    const PASSWORD_EXPIRED: i32 = 1330;
    const ACCOUNT_DISABLED: i32 = 1331;
    const ACCOUNT_LOCKED_OUT: i32 = 1909;
    // Listing a server's shares goes over RPC (`NetShareEnum`).
    const RPC_SERVER_UNAVAILABLE: i32 = 1722;
    const RPC_CALL_FAILED: i32 = 1726;
    // Remote locations (SFTP, WebDAV) already know their message and button.
    if let Some(located) = LocationError::of(err) {
        return (located.message.clone(), located.kind);
    }
    match err.raw_os_error().map(win32_code) {
        Some(BAD_NETPATH) => (t!("io.net_not_found").into_owned(), FailKind::Offline),
        Some(
            UNEXP_NET_ERR
            | NETNAME_DELETED
            | SEM_TIMEOUT
            | NO_NET_OR_BAD_PATH
            | NO_NETWORK
            | NETWORK_UNREACHABLE
            | HOST_UNREACHABLE
            | RPC_SERVER_UNAVAILABLE
            | RPC_CALL_FAILED,
        ) => (t!("io.net_offline").into_owned(), FailKind::Offline),
        Some(BAD_NET_NAME) => (t!("io.net_no_share").into_owned(), FailKind::Other),
        Some(SESSION_CREDENTIAL_CONFLICT) => {
            (t!("io.net_other_account").into_owned(), FailKind::Other)
        }
        Some(LOGON_FAILURE | INVALID_PASSWORD | NOT_AUTHENTICATED) => {
            (t!("io.net_login").into_owned(), FailKind::NeedsLogin)
        }
        Some(ACCOUNT_RESTRICTION | PASSWORD_EXPIRED | ACCOUNT_DISABLED | ACCOUNT_LOCKED_OUT) => {
            (t!("io.net_account").into_owned(), FailKind::NeedsLogin)
        }
        Some(ACCESS_DENIED) if network => (t!("io.net_denied").into_owned(), FailKind::NeedsLogin),
        _ => (crate::service::describe_io_error(err), FailKind::Other),
    }
}

/// Probe result -> error message (only when definitely unreachable).
pub fn describe_reach(reach: Reach, server: &str) -> Option<String> {
    match reach {
        Reach::NoSuchHost => Some(t!("io.net_no_host", server = server).into_owned()),
        Reach::Down => Some(t!("io.net_down", server = server).into_owned()),
        Reach::Up | Reach::Unknown => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smb_addresses_are_recognised() {
        for yes in [
            "smb://host/share",
            " \"SMB://host/share/dir\" ",
            r"\\host\share",
            r"\\host\share\dir",
            r"\\host",
        ] {
            assert!(is_smb_address(yes), "{yes}");
        }
        for no in [
            "",
            "/home/me",
            r"C:\docs",
            r"\\?\C:\docs",
            r"\\.\pipe\x",
            "sftp://host/share",
            "smb:/host",
        ] {
            assert!(!is_smb_address(no), "{no}");
        }
    }

    #[test]
    fn smb_addresses_are_taken_apart() {
        let parts = |s: &str, sh: &str, below: &[&str]| {
            Some((
                s.to_owned(),
                sh.to_owned(),
                below.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>(),
            ))
        };
        assert_eq!(smb_parts("smb://nas/media"), parts("nas", "media", &[]));
        assert_eq!(
            smb_parts(r#" "\\nas\media\films\2026\" "#),
            parts("nas", "media", &["films", "2026"])
        );
        assert_eq!(smb_parts("SMB://nas/a/b"), parts("nas", "a", &["b"]));
        assert_eq!(smb_parts(r"\\nas"), None);
        assert_eq!(smb_parts(r"\\?\C:\x"), None);
        assert_eq!(smb_parts("/home/me"), None);
        assert_eq!(
            smb_unc("smb://nas/media/films").as_deref(),
            Some(r"\\nas\media\films")
        );
    }

    #[test]
    fn wsl_paths_are_recognised() {
        for yes in [
            r"\\wsl$\Ubuntu\home",
            r"\\wsl.localhost\Ubuntu",
            r"\\WSL.LOCALHOST\Ubuntu\home\me",
            r"\\?\UNC\wsl$\Ubuntu\tmp",
        ] {
            assert!(is_wsl(Path::new(yes)), "{yes}");
        }
        for no in [
            r"\\nas\share\wsl$",
            r"\\wsl-server\share",
            r"C:\wsl$\x",
            r"\\?\C:\wsl$",
            "wsl$",
        ] {
            assert!(!is_wsl(Path::new(no)), "{no}");
        }
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "UNC paths")]
    fn finds_the_server_of_unc_paths() {
        assert_eq!(
            server_of(Path::new(r"\\nas\share\docs")),
            Some("nas".into())
        );
        assert_eq!(
            server_of(Path::new(r"\\10.0.0.5\x")),
            Some("10.0.0.5".into())
        );
        assert_eq!(
            server_of(Path::new(r"\\?\UNC\nas\share\a")),
            Some("nas".into())
        );
        assert_eq!(server_of(Path::new(r"C:\Users")), None);
        assert_eq!(
            server_of(Path::new(r"\\wsl.localhost\Ubuntu\home")),
            None,
            "WSL is not SMB"
        );
        assert_eq!(server_of(Path::new(r"\\wsl$\Ubuntu")), None);
        assert_eq!(server_of(Path::new(r"\\localhost\c$")), None);
        assert_eq!(
            server_of(Path::new(r"\\server@SSL\DavWWWRoot")),
            None,
            "WebDAV"
        );
        assert_eq!(
            share_root(Path::new(r"\\nas\share\a\b")),
            Some(PathBuf::from(r"\\nas\share"))
        );
        assert_eq!(share_root(Path::new(r"C:\a")), None);
    }

    #[test]
    fn webdav_locations_are_recognized() {
        for dav in [
            r"\\contoso.sharepoint.com@SSL\DavWWWRoot\sites\team",
            r"\\server@8080\share",
            r"\\server@SSL",
            r"\\server\DavWWWRoot\docs",
            r"\\server\davwwwroot",
            r"\\?\UNC\server@SSL\DavWWWRoot\x",
        ] {
            assert!(is_webdav_unc(Path::new(dav)), "{dav}");
        }
        for plain in [
            r"\\nas\docs",
            r"\\nas\docs\DavWWWRootNot",
            r"\\wsl$\Ubuntu",
            r"C:\Users",
            r"X:\",
            "sftp://host/dav",
        ] {
            assert!(!is_webdav_unc(Path::new(plain)), "{plain}");
        }
        let mapped = |p: &Path| {
            (p == Path::new(r"X:\")).then(|| PathBuf::from(r"\\host@SSL\DavWWWRoot\lib"))
        };
        assert!(is_webdav_location(Path::new(r"X:\"), mapped));
        assert!(!is_webdav_location(Path::new(r"Y:\"), mapped));
        assert!(is_webdav_location(Path::new(r"\\h@SSL\DavWWWRoot"), |_| {
            None
        }));
    }

    /// #2142: a server with printers and no folder of its own is File Explorer's.
    #[test]
    #[cfg_attr(not(windows), ignore = "UNC paths")]
    fn a_print_server_is_told_from_a_file_server() {
        struct Server(Vec<(&'static str, u32)>);
        impl NetProbe for Server {
            fn unc(&self, _path: &Path) -> Option<PathBuf> {
                None
            }
            fn reach(&self, _server: &str) -> Reach {
                Reach::Unknown
            }
            fn shares(&self, _server: &str) -> io::Result<Vec<Share>> {
                Ok(self
                    .0
                    .iter()
                    .map(|&(name, kind)| Share {
                        name: name.into(),
                        kind,
                    })
                    .collect())
            }
        }
        let is = |shares: &[(&'static str, u32)], path: &str| {
            printers_only(&Server(shares.to_vec()), Path::new(path))
        };
        // Administrative shares carry the special bit.
        let printers = [("Laser", 1), ("print$", 0), ("IPC$", 0x8000_0003)];
        assert!(is(&printers, r"\\print"));
        assert!(!is(&printers, r"\\print\Laser"));
        assert!(!is(&[("Laser", 1), ("docs", 0)], r"\\nas"));
        assert!(!is(&[("IPC$", 0x8000_0003)], r"\\empty"));
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "UNC paths")]
    fn bare_server_paths_are_recognized() {
        assert_eq!(bare_server(Path::new(r"\\192.0.2.10")), Some("192.0.2.10"));
        assert_eq!(bare_server(Path::new(r"\\nas\")), Some("nas"));
        assert_eq!(bare_server(Path::new(r"\\nas\share")), None);
        assert_eq!(bare_server(Path::new(r"\\nas\share\")), None);
        assert_eq!(bare_server(Path::new(r"\\")), None);
        assert_eq!(bare_server(Path::new(r"\\?\C:\x")), None);
        assert_eq!(bare_server(Path::new(r"\\?")), None, "device namespace");
        assert_eq!(bare_server(Path::new(r"\\.")), None, "device namespace");
        assert_eq!(bare_server(Path::new(r"C:\nas")), None);
        assert_eq!(bare_server(Path::new("sftp://h")), None);
        assert_eq!(share_server(Path::new(r"\\nas")), Some("nas"));
        assert_eq!(share_server(Path::new(r"\\localhost")), Some("localhost"));
        assert_eq!(
            share_server(Path::new(r"\\wsl$")),
            None,
            "WSL lists its distros"
        );
        assert_eq!(share_server(Path::new(r"\\wsl.localhost\")), None);
        assert_eq!(share_server(Path::new(r"\\nas@SSL")), None, "WebDAV");
        assert_eq!(server_of(Path::new(r"\\nas")), Some("nas".into()));
        assert_eq!(server_of(Path::new(r"\\localhost")), None, "not probed");
        assert!(is_share_root(Path::new(r"\\nas\team")));
        assert!(is_share_root(Path::new(r"\\nas\team\")));
        assert!(is_share_root(&PathBuf::from(r"\\nas").join("team")));
        assert!(!is_share_root(Path::new(r"\\nas\team\docs")));
        assert!(!is_share_root(Path::new(r"\\nas")));
        assert!(!is_share_root(Path::new(r"C:\")));
    }

    #[test]
    fn only_disk_shares_are_listed_and_dollar_shares_are_hidden() {
        const STYPE_PRINTQ: u32 = 1;
        const STYPE_IPC: u32 = 3;
        const STYPE_SPECIAL: u32 = 0x8000_0000;
        let share = |name: &str, kind: u32| Share {
            name: name.into(),
            kind,
        };
        let entries = share_entries(&[
            share("team", STYPE_DISKTREE),
            share("報告 — 2026", STYPE_DISKTREE),
            share("C$", STYPE_DISKTREE | STYPE_SPECIAL),
            share("ADMIN$", STYPE_DISKTREE | STYPE_SPECIAL),
            share("IPC$", STYPE_IPC | STYPE_SPECIAL),
            share("Printer", STYPE_PRINTQ),
            share("", STYPE_DISKTREE),
        ]);
        let names: Vec<&str> = entries.iter().map(|e| &*e.name).collect();
        assert_eq!(names, ["team", "報告 — 2026", "C$", "ADMIN$"]);
        assert!(entries.iter().all(|e| e.kind == EntryKind::Dir));
        let shown = |show_hidden: bool| -> Vec<&str> {
            entries
                .iter()
                .filter(|e| !e.concealed_with(show_hidden, false, false))
                .map(|e| &*e.name)
                .collect()
        };
        assert_eq!(shown(false), ["team", "報告 — 2026"]);
        assert_eq!(
            shown(true),
            ["team", "報告 — 2026", "C$", "ADMIN$"],
            "administrative shares show with hidden items"
        );
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows error codes")]
    fn network_errors_get_the_right_button() {
        let kind =
            |code: i32, network: bool| describe(&io::Error::from_raw_os_error(code), network).1;
        assert_eq!(kind(53, true), FailKind::Offline);
        // The same error as an HRESULT (0x80070035), the way shell APIs report it.
        let hresult = 0x8007_0035_u32.cast_signed();
        assert_eq!(
            kind(hresult, true),
            FailKind::Offline,
            "network path as HRESULT"
        );
        assert_eq!(
            describe(&io::Error::from_raw_os_error(hresult), true).0,
            describe(&io::Error::from_raw_os_error(53), true).0
        );
        // No permission on a local folder, as an HRESULT (0x80070005): in words (#1069).
        let denied = 0x8007_0005_u32.cast_signed();
        assert_eq!(
            describe(&io::Error::from_raw_os_error(denied), false).0,
            t!("io.denied")
        );
        assert_eq!(kind(64, true), FailKind::Offline, "connection dropped");
        assert_eq!(kind(121, true), FailKind::Offline, "timeout");
        assert_eq!(kind(1326, true), FailKind::NeedsLogin, "bad credentials");
        assert_eq!(kind(5, true), FailKind::NeedsLogin, "remote access denied");
        assert_eq!(kind(5, false), FailKind::Other, "local: no permission");
        assert_eq!(kind(67, true), FailKind::Other, "no such share");
        assert_eq!(kind(1219, true), FailKind::Other, "other user connected");
        assert_eq!(kind(1722, true), FailKind::Offline, "share list: no RPC");
        assert_eq!(kind(2, false), FailKind::Other);
        let remote = LocationError {
            message: "host key changed".into(),
            kind: FailKind::NeedsLogin,
        }
        .into_io(io::ErrorKind::PermissionDenied);
        assert_eq!(
            describe(&remote, true),
            ("host key changed".into(), FailKind::NeedsLogin)
        );
    }

    /// The name goes through the resolver it is given (on Windows, a wide-character one, since
    /// the standard library's mangles names that aren't ASCII: #262).
    #[test]
    fn the_given_resolver_resolves_the_name() {
        fn nowhere(_: &str) -> io::Result<Vec<IpAddr>> {
            Err(io::Error::from(io::ErrorKind::NotFound))
        }
        #[expect(
            clippy::unnecessary_wraps,
            reason = "a resolver: the same signature as one that can fail"
        )]
        fn here(host: &str) -> io::Result<Vec<IpAddr>> {
            assert_eq!(host, "文件服务器");
            Ok(vec![IpAddr::from([127, 0, 0, 2])])
        }
        let quick = |resolve| {
            tcp_reach_with(
                "文件服务器",
                resolve,
                Duration::from_secs(2),
                Duration::from_millis(500),
            )
        };
        assert_eq!(quick(nowhere), Reach::NoSuchHost);
        assert_ne!(quick(here), Reach::NoSuchHost);
    }

    #[test]
    fn unreachable_hosts_are_reported_quickly() {
        // Nothing listens on this local port: refused immediately.
        let started = std::time::Instant::now();
        let reach = tcp_reach(
            "127.0.0.2",
            Duration::from_secs(2),
            Duration::from_millis(500),
        );
        // 127.0.0.2 may have a service in some environments; only require no hang and not
        // NoSuchHost.
        assert_ne!(reach, Reach::NoSuchHost);
        assert!(started.elapsed() < Duration::from_secs(3));
        // `.invalid` is reserved to never resolve.
        assert_eq!(
            tcp_reach(
                "arke-test.invalid",
                Duration::from_secs(5),
                Duration::from_millis(500)
            ),
            Reach::NoSuchHost
        );
    }
}
