// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Windows side of network (SMB) locations: mapped drive targets, server reachability, sign-in.
//!
//! - Credentials come from Arke's own dialog (`net_dialog.rs`) and go to `WNetAddConnection2W`.
//!   The password is used for that one call, then zeroed; never logged or stored. Only
//!   "Remember" hands it to Windows Credential Manager. Connecting never asks for
//!   `CONNECT_UPDATE_PROFILE`, which would persist the connection in the registry; disconnecting
//!   does, so that a drive Windows remembered is forgotten.
//! - The network is touched only when a network folder is opened or sign-in is requested.

use crate::error::NetError;
use crate::types::WindowRef;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use std::time::Duration;

use arke_core::net::{NetProbe, Reach, Share};
use arke_core::wide;
use windows::Win32::Foundation::{HWND, WIN32_ERROR};
use windows::Win32::NetworkManagement::WNet::{
    NETRESOURCEW, RESOURCETYPE_DISK, WNetConnectionDialog, WNetDisconnectDialog,
    WNetGetConnectionW, WNetGetProviderNameW, WNetGetResourceInformationW,
};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::core::{PCWSTR, PWSTR};

/// Under `HKEY_CURRENT_USER`: the mapped drives Windows remembers for this account, a subkey per
/// letter.
pub(crate) const REMEMBERED_DRIVES: &str = "Network";

const DRIVE_REMOTE: u32 = 4;

/// Windows remembers the connection, but it isn't there now.
const ERROR_CONNECTION_UNAVAIL: u32 = 1201;

/// Maps a WNet result code to an error.
fn net_error(code: WIN32_ERROR) -> NetError {
    match code.0 {
        // Access denied, bad password, logon failure, bad user name.
        5 | 86 | 1326 | 2202 => NetError::BadLogin,
        // Already connected to this server with different credentials.
        1219 => NetError::Conflict,
        // Network path or share name not found.
        53 | 67 => NetError::NotFound,
        // Drive letter already in use.
        85 => NetError::LetterUsed,
        _ => NetError::Os(windows::core::Error::from_hresult(code.to_hresult()).into()),
    }
}
/// Name resolution budget; past this, fall through to the normal directory listing wait.
const RESOLVE_BUDGET: Duration = Duration::from_secs(3);
/// Connect timeout per address.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);

/// Windows' error for a DLL that isn't there (`ERROR_MOD_NOT_FOUND`).
const MOD_NOT_FOUND: u32 = 126;

/// Whether `mpr.dll` (the `WNet*` functions) is there. A stripped Windows can lack it, and a
/// delayed load that fails would end the process, so every `WNet*` caller asks first.
fn mpr() -> bool {
    crate::windows::dll::system_dll("mpr.dll")
}

/// The error for a `WNet*` call without `mpr.dll`.
fn no_mpr() -> NetError {
    NetError::Os(windows::core::Error::from_hresult(WIN32_ERROR(MOD_NOT_FOUND).to_hresult()).into())
}

/// Resolves `host` with `GetAddrInfoW`. The standard library's resolver hands the name to the
/// ANSI `getaddrinfo`, which reads it in the system code page: a computer named in Chinese never
/// resolved, and its shares were reported unreachable while Windows reached them fine (#262).
pub(crate) fn resolve_wide(host: &str) -> std::io::Result<Vec<std::net::IpAddr>> {
    use windows::Win32::Networking::WinSock::{
        ADDRINFOW, AF_INET, AF_INET6, FreeAddrInfoW, GetAddrInfoW, SOCKADDR_IN, SOCKADDR_IN6,
        WSADATA, WSAStartup,
    };
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let mut data = WSADATA::default();
        // Logged, not returned: when WinSock didn't start, GetAddrInfoW fails and says so.
        // SAFETY: data is a valid out pointer. WinSock stays started for the process.
        let started = unsafe { WSAStartup(0x0202, &raw mut data) };
        if started != 0 {
            log::debug!("WinSock did not start: error {started}");
        }
    });
    let name = wide(host);
    let mut found: *mut ADDRINFOW = std::ptr::null_mut();
    // SAFETY: name is NUL-terminated; found receives a list freed below.
    let status =
        unsafe { GetAddrInfoW(PCWSTR(name.as_ptr()), PCWSTR::null(), None, &raw mut found) };
    if status != 0 {
        return Err(std::io::Error::from_raw_os_error(status));
    }
    let mut ips = Vec::new();
    let mut at = found;
    // SAFETY: `at` is null or a node of the list GetAddrInfoW returned, allocated until it is
    // freed below.
    while let Some(info) = unsafe { at.as_ref() } {
        if info.ai_family == i32::from(AF_INET.0) && !info.ai_addr.is_null() {
            // SAFETY: the ai_addr of an AF_INET entry points at a SOCKADDR_IN.
            let addr = unsafe { info.ai_addr.cast::<SOCKADDR_IN>().read_unaligned() };
            // SAFETY: every variant of this union is the same four bytes, all of them valid.
            let ip = unsafe { addr.sin_addr.S_un.S_addr };
            ips.push(std::net::IpAddr::from(ip.to_ne_bytes()));
        } else if info.ai_family == i32::from(AF_INET6.0) && !info.ai_addr.is_null() {
            // SAFETY: the ai_addr of an AF_INET6 entry points at a SOCKADDR_IN6.
            let addr = unsafe { info.ai_addr.cast::<SOCKADDR_IN6>().read_unaligned() };
            // SAFETY: every variant of this union is the same sixteen bytes, all of them valid.
            let ip = unsafe { addr.sin6_addr.u.Byte };
            ips.push(std::net::IpAddr::from(ip));
        }
        at = info.ai_next;
    }
    // SAFETY: found is the list GetAddrInfoW returned; nothing points into it after this.
    unsafe { FreeAddrInfoW(Some(found)) };
    Ok(ips)
}

/// Windows' answers about network paths for arke-core's [`NetProbe`]: where a mapped drive
/// points, and whether a server answers.
pub struct WinNetProbe;

impl NetProbe for WinNetProbe {
    fn unc(&self, path: &Path) -> Option<PathBuf> {
        let s = path.as_os_str().to_string_lossy();
        if s.starts_with(r"\\?\UNC\") || (s.starts_with(r"\\") && !s.starts_with(r"\\?\")) {
            return Some(path.to_path_buf());
        }
        mapped_drive(path)
    }

    fn reconnect(&self, path: &Path) -> Option<std::io::Result<()>> {
        unavailable_drive(path).map(reconnect_drive)
    }

    fn reach(&self, server: &str) -> Reach {
        arke_core::net::tcp_reach_with(server, resolve_wide, RESOLVE_BUDGET, CONNECT_TIMEOUT)
    }

    fn shares(&self, server: &str) -> std::io::Result<Vec<Share>> {
        server_shares(server).or_else(|err| {
            if has_no_share_list(&err)
                && let Some(shares) = shares_from_shell(server)
            {
                log::info!("{server}: {} shares from the shell", shares.len());
                return Ok(shares);
            }
            Err(err)
        })
    }
}

/// Whether [`server_shares`] failed because no Windows server is behind the name to ask for its
/// shares. `\\tsclient`, the drives redirected over Remote Desktop, is a network provider of its
/// own: there is nothing to connect the question to, and it fails as an invalid network address
/// (#1804).
fn has_no_share_list(err: &std::io::Error) -> bool {
    const ERROR_NOT_SUPPORTED: i32 = 50;
    const RPC_S_INVALID_NET_ADDR: i32 = 1707;
    matches!(
        err.raw_os_error(),
        Some(ERROR_NOT_SUPPORTED | RPC_S_INVALID_NET_ADDR)
    )
}

/// The shared folders of `server` as File Explorer lists them, which asks the network provider
/// the name belongs to. `None` when the shell can't list it. Touches the network; call from a
/// background thread.
fn shares_from_shell(server: &str) -> Option<Vec<Share>> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::SystemServices::SFGAO_FOLDER;
    use windows::Win32::UI::Shell::{
        BHID_EnumItems, IEnumShellItems, IShellItem, SHCreateItemFromParsingName,
        SIGDN_DESKTOPABSOLUTEPARSING,
    };
    use windows::core::HSTRING;

    let _com = super::fileops::Com::init().ok()?;
    let name = HSTRING::from(format!(r"\\{server}"));
    // Every call below runs on this thread, where COM is initialized, on interfaces freshly
    // obtained here.
    // SAFETY: as above; the name is NUL-terminated and outlives the call.
    let place: IShellItem = unsafe { SHCreateItemFromParsingName(&name, None) }.ok()?;
    // SAFETY: as above.
    let items = unsafe { place.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) }.ok()?;
    let mut shares = Vec::new();
    loop {
        let mut slot = [None];
        // Ignored: at the end nothing is returned, whatever the answer.
        // SAFETY: as above; slot has room for the one item asked for.
        let _ = unsafe { items.Next(&mut slot, None) };
        let [Some(item)] = slot else {
            return Some(shares);
        };
        // Printers are listed among the shares too.
        // SAFETY: as above.
        let folder = unsafe { item.GetAttributes(SFGAO_FOLDER) }
            .is_ok_and(|attributes| attributes.0 & SFGAO_FOLDER.0 != 0);
        if !folder {
            continue;
        }
        // SAFETY: as above.
        let Ok(text) = (unsafe { item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) }) else {
            continue;
        };
        // SAFETY: a NUL-terminated string the call allocated.
        let path = unsafe { text.to_string() }.unwrap_or_default();
        // SAFETY: allocated with CoTaskMemAlloc for this caller; copied above and not used after
        // this.
        unsafe { CoTaskMemFree(Some(text.0.cast_const().cast())) };
        if let Some(name) = share_name(&path) {
            shares.push(Share {
                name: name.to_owned(),
                kind: arke_core::net::STYPE_DISKTREE,
            });
        }
    }
}

/// `share` of `\\server\share`; `None` for anything else.
fn share_name(path: &str) -> Option<&str> {
    let (server, share) = path.strip_prefix(r"\\")?.split_once('\\')?;
    let share = share.trim_end_matches('\\');
    (!server.is_empty() && !share.is_empty() && !share.contains('\\')).then_some(share)
}

/// The shares `server` offers (`NetShareEnum`, level 1: name and type). Runs as the current user,
/// so it fails with access denied until signed in to a server that wants credentials.
/// Touches the network; call from a background thread.
fn server_shares(server: &str) -> std::io::Result<Vec<Share>> {
    use windows::Win32::NetworkManagement::NetManagement::NetApiBufferFree;
    use windows::Win32::Storage::FileSystem::{NetShareEnum, SHARE_INFO_1};
    /// "Return all available data" for `prefmaxlen`.
    const MAX_PREFERRED_LENGTH: u32 = u32::MAX;
    const NERR_SUCCESS: u32 = 0;
    const ERROR_MORE_DATA: u32 = 234;
    debug_assert!(!arke_core::fs::is_ui_thread());
    // Both functions are in netapi32.dll, which a stripped Windows can lack.
    if !crate::windows::dll::system_dll("netapi32.dll") {
        return Err(std::io::Error::from_raw_os_error(
            MOD_NOT_FOUND.cast_signed(),
        ));
    }
    let name = wide(format!(r"\\{server}"));
    let mut shares = Vec::new();
    let mut resume = 0u32;
    loop {
        let mut buf: *mut u8 = std::ptr::null_mut();
        let mut read = 0u32;
        let mut total = 0u32;
        // SAFETY: name is NUL-terminated and outlives the call; the out pointers are valid. On
        // success (or ERROR_MORE_DATA) buf holds `read` SHARE_INFO_1 records, freed below.
        let status = unsafe {
            NetShareEnum(
                PCWSTR(name.as_ptr()),
                1,
                &raw mut buf,
                MAX_PREFERRED_LENGTH,
                &raw mut read,
                &raw mut total,
                Some(&raw mut resume),
            )
        };
        if status != NERR_SUCCESS && status != ERROR_MORE_DATA {
            if !buf.is_null() {
                // SAFETY: buf was allocated by NetShareEnum.
                unsafe { NetApiBufferFree(Some(buf.cast())) };
            }
            log::info!("listing the shares of {server} failed: error {status}");
            return Err(std::io::Error::from_raw_os_error(
                i32::try_from(status).unwrap_or(i32::MAX),
            ));
        }
        if !buf.is_null() {
            #[expect(
                clippy::cast_ptr_alignment,
                reason = "NetApiBufferAllocate memory is aligned for any record type"
            )]
            // SAFETY: NetShareEnum returned `read` consecutive SHARE_INFO_1 records at buf.
            let records =
                unsafe { std::slice::from_raw_parts(buf.cast::<SHARE_INFO_1>(), read as usize) };
            for record in records {
                if record.shi1_netname.is_null() {
                    continue;
                }
                // SAFETY: shi1_netname is a NUL-terminated string inside buf.
                let name = unsafe { record.shi1_netname.as_wide() };
                shares.push(Share {
                    name: String::from_utf16_lossy(name),
                    kind: record.shi1_type.0,
                });
            }
            // SAFETY: buf was allocated by NetShareEnum and is not used after this.
            unsafe { NetApiBufferFree(Some(buf.cast())) };
        }
        if status == NERR_SUCCESS || read == 0 {
            return Ok(shares);
        }
    }
}

/// Mapped drive path (`Z:\a`) -> `\\server\share\a`. Reads Windows' mapping only; no network access.
/// A drive Windows remembers but hasn't connected yet counts too (see [`unavailable_drive`]).
fn mapped_drive(path: &Path) -> Option<PathBuf> {
    let (letter, rest) = drive_letter(path)?;
    let (mut unc, _) = drive_target(letter)?;
    if !rest.is_empty() {
        unc.push(rest);
    }
    Some(unc)
}

/// `Z:\a\b` -> (`Z`, `a\b`).
fn drive_letter(path: &Path) -> Option<(char, &str)> {
    let s = path.to_str()?;
    let letter = s.chars().next().filter(char::is_ascii_alphabetic)?;
    let rest = s.get(1..)?.strip_prefix(':')?;
    Some((letter, rest.trim_start_matches('\\')))
}

/// Where mapped drive `letter` points, and whether Windows has it connected. A remembered drive
/// that isn't connected (no drive yet, `ERROR_CONNECTION_UNAVAIL`) counts; local drives don't.
/// No network access.
fn drive_target(letter: char) -> Option<(PathBuf, bool)> {
    /// No such drive: an unconnected remembered drive has no root yet.
    const DRIVE_NO_ROOT_DIR: u32 = 1;
    const DRIVE_UNKNOWN: u32 = 0;
    if !mpr() {
        return None;
    }
    let root = wide(format!("{letter}:\\"));
    // SAFETY: root is NUL-terminated and outlives the call; only queries the drive type.
    let connected = match unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } {
        DRIVE_REMOTE => true,
        // Some providers' unconnected drives answer "unknown" instead.
        DRIVE_UNKNOWN | DRIVE_NO_ROOT_DIR => false,
        _ => return None,
    };
    let (result, target) = connection_of(letter);
    let expected = if connected {
        0
    } else {
        ERROR_CONNECTION_UNAVAIL
    };
    if result != WIN32_ERROR(expected) {
        return None;
    }
    Some((target, connected))
}

/// What Windows' stored mapping says of drive `letter`: the result of `WNetGetConnectionW` and the
/// remote name it gave. Whatever network provider made the connection. No network access.
fn connection_of(letter: char) -> (WIN32_ERROR, PathBuf) {
    let local = wide(format!("{letter}:"));
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: local is NUL-terminated; buf holds at least len u16s; len is a valid pointer.
    let result = unsafe {
        WNetGetConnectionW(
            PCWSTR(local.as_ptr()),
            Some(PWSTR(buf.as_mut_ptr())),
            &raw mut len,
        )
    };
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    (result, PathBuf::from(OsString::from_wide(&buf[..end])))
}

/// Whether the share `root` (`\\server\share`, or a mapped drive `Z:`) is connected to by Windows'
/// own file sharing (SMB), and not by another network client. False when nothing tells. Asks the
/// network clients, which may ask the server: background threads only.
pub fn is_windows_share(root: &Path) -> bool {
    /// `WNNC_NET_SMB`: the type of Windows' own network client.
    const SMB: u32 = 0x0002_0000;
    if !mpr() {
        return false;
    }
    let share = match drive_letter(root) {
        Some((letter, _)) => match connection_of(letter) {
            (WIN32_ERROR(0), share) => share,
            _ => return false,
        },
        None => root.to_path_buf(),
    };
    let client = client_of(&share);
    log::info!(
        "{}: connected to by {}",
        root.display(),
        client.as_deref().unwrap_or("an unknown network client")
    );
    client.is_some() && client == client_name(SMB)
}

/// The name of the network client that connects to `share` (`\\server\share`).
fn client_of(share: &Path) -> Option<String> {
    /// The buffer is too small, and how large it has to be was written.
    const ERROR_MORE_DATA: u32 = 234;
    let mut name = wide(share);
    let asked = NETRESOURCEW {
        dwType: RESOURCETYPE_DISK,
        lpRemoteName: PWSTR(name.as_mut_ptr()),
        ..Default::default()
    };
    // u64s: the answer starts with a structure of pointers.
    let mut buf = vec![0u64; 256];
    loop {
        let mut bytes = u32::try_from(size_of_val(buf.as_slice())).ok()?;
        let mut rest = PWSTR::null();
        // SAFETY: `asked` and the name it points to outlive the call; `buf` is `bytes` long, and
        // the out pointers are valid.
        let result = unsafe {
            WNetGetResourceInformationW(
                &raw const asked,
                buf.as_mut_ptr().cast(),
                &raw mut bytes,
                &raw mut rest,
            )
        };
        let needed = (bytes as usize).div_ceil(size_of::<u64>());
        if result.0 == ERROR_MORE_DATA && needed > buf.len() {
            buf.resize(needed, 0);
            continue;
        }
        if result.0 != 0 {
            log::debug!("{}: {}", share.display(), net_error(result));
            return None;
        }
        break;
    }
    // SAFETY: the call succeeded, so the buffer starts with a NETRESOURCEW, whose strings are in
    // the buffer and NUL-terminated.
    let client = unsafe { (*buf.as_ptr().cast::<NETRESOURCEW>()).lpProvider };
    if client.is_null() {
        return None;
    }
    // SAFETY: as above.
    unsafe { client.to_string() }.ok()
}

/// The name of the network client of this type (`WNNC_NET_*`), in Windows' language.
fn client_name(kind: u32) -> Option<String> {
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` is `len` u16s long; both outlive the call.
    let result = unsafe { WNetGetProviderNameW(kind, PWSTR(buf.as_mut_ptr()), &raw mut len) };
    let end = buf.iter().position(|&c| c == 0)?;
    (result.0 == 0).then(|| String::from_utf16_lossy(&buf[..end]))
}

/// Whether drive `letter` is a mapped drive Windows remembers (reconnect at sign-in) that isn't
/// connected now: File Explorer lists it with a red cross. Any network provider counts, not
/// only SMB shares. The drive type of such a letter says nothing (no root), so the stored mapping
/// is asked instead. No network access.
pub fn remembered_unconnected(letter: char) -> bool {
    mpr() && connection_of(letter).0 == WIN32_ERROR(ERROR_CONNECTION_UNAVAIL)
}

/// Whether `root` (`Z:\`) is a mapped drive Windows remembers that isn't connected and whose letter
/// nothing else uses: opening it reconnects it. No network access.
pub fn is_unconnected(root: &Path) -> bool {
    unavailable_drive(root).is_some()
}

/// Whether Windows has the connection of the mapped drive `root` (`Z:\`) down as lost. It has that
/// too of one it closed itself for not being used, which the next access opens again: only a drive
/// that also didn't answer is out of reach. From Windows' own record, for its own file sharing;
/// false for the drives of other network clients. No network access.
pub fn is_connection_lost(root: &Path) -> bool {
    use windows::Win32::NetworkManagement::NetManagement::{
        NetApiBufferFree, NetUseGetInfo, USE_INFO_1, USE_OK,
    };
    const NERR_SUCCESS: u32 = 0;
    let Some((letter, _)) = drive_letter(root) else {
        return false;
    };
    // Both functions are in netapi32.dll, which a stripped Windows can lack.
    if !crate::windows::dll::system_dll("netapi32.dll") {
        return false;
    }
    let name = wide(format!("{letter}:"));
    let mut buf: *mut u8 = std::ptr::null_mut();
    // SAFETY: name is NUL-terminated and outlives the call; buf is a valid out pointer.
    let status =
        unsafe { NetUseGetInfo(PCWSTR::null(), PCWSTR(name.as_ptr()), 1, Some(&raw mut buf)) };
    if status != NERR_SUCCESS || buf.is_null() {
        return false;
    }
    // SAFETY: the call succeeded, so buf holds a USE_INFO_1, which has no invalid values.
    let state = unsafe { buf.cast::<USE_INFO_1>().read_unaligned() }.ui1_status;
    // SAFETY: buf was allocated by NetUseGetInfo and is not used after this.
    unsafe { NetApiBufferFree(Some(buf.cast())) };
    state != USE_OK
}

/// The drive letter of `path` if it's on a mapped drive Windows remembers but hasn't connected:
/// after a restart, a mapped drive stays "unavailable" until something reconnects it (File
/// Explorer does when it's opened). No network access.
fn unavailable_drive(path: &Path) -> Option<char> {
    let (letter, _) = drive_letter(path)?;
    let (_, connected) = drive_target(letter)?;
    (!connected).then_some(letter)
}

/// Reconnects a remembered mapped drive the way File Explorer does, with the credentials Windows
/// has for it. No prompt: a sign-in failure comes back as an error, and Arke's own sign-in
/// applies. What lists drives is told, since it is no longer unconnected. Touches the network;
/// call from a background thread.
fn reconnect_drive(letter: char) -> std::io::Result<()> {
    // winnetwk.h; not in the windows crate.
    windows_core::link!("mpr.dll" "system" fn WNetRestoreSingleConnectionW(
        hwnd: HWND, device: PCWSTR, use_ui: windows::core::BOOL) -> u32);
    debug_assert!(!arke_core::fs::is_ui_thread());
    if !mpr() {
        return Err(std::io::Error::from_raw_os_error(
            MOD_NOT_FOUND.cast_signed(),
        ));
    }
    let device = wide(format!("{letter}:"));
    // SAFETY: device is NUL-terminated and outlives the call; no owner window, no UI.
    let result = unsafe {
        WNetRestoreSingleConnectionW(HWND::default(), PCWSTR(device.as_ptr()), false.into())
    };
    let mapping = connection_of(letter).0;
    reconnect_ended(letter, result, mapping, super::devnotify::tell_changed)
}

/// Windows answered `result` to reconnecting drive `letter`, whose mapping it now gives as
/// `mapping` ([`connection_of`]). `tell` has what lists drives read them again.
///
/// The letter is in use for as long as Windows tries, which for a server that is away takes many
/// seconds. A drive disconnected during that is forgotten at once, but its letter only goes when
/// the try ends, with no notice from Windows: until told, the lists kept it, as a drive without a
/// name.
fn reconnect_ended(
    letter: char,
    result: u32,
    mapping: WIN32_ERROR,
    tell: impl FnOnce(),
) -> std::io::Result<()> {
    if result == 0 {
        log::info!("reconnected mapped drive {letter}:");
        tell();
        return Ok(());
    }
    if mapping == WIN32_ERROR(0) {
        // Asked for twice at once (the tree and the list), or another program was faster.
        log::info!("mapped drive {letter}: was connected meanwhile");
        return Ok(());
    }
    log::info!("reconnecting mapped drive {letter}: failed: error {result}");
    if mapping != WIN32_ERROR(ERROR_CONNECTION_UNAVAIL) {
        log::info!("mapped drive {letter}: was disconnected meanwhile");
        tell();
    }
    Err(std::io::Error::from_raw_os_error(
        i32::try_from(result).unwrap_or(i32::MAX),
    ))
}

/// Name of a mapped network drive as File Explorer shows it (without the trailing `(X:)`):
/// the label the user set in Explorer, or `share (\\server)`.
///
/// Reads only Windows' stored mapping and the registry, never the network; a disconnected
/// drive (`ERROR_CONNECTION_UNAVAIL`) still gets its name. Call from a background thread.
/// `None` when unknown, so the caller falls back to the generic "Network Drive".
pub fn mapped_drive_label(letter: char) -> Option<String> {
    let (target, _) = drive_target(letter)?;
    let unc = target.to_string_lossy().into_owned();
    let custom = explorer_custom_label(&unc);
    format_mapped_label(&unc, custom.as_deref())
}

/// The drive letters connected to the network now, with the network provider each was connected
/// through ("Microsoft Windows Network"), from the list of connections Windows keeps: no server
/// is asked. For a problem report (`windows::diagnostics`).
pub fn drive_providers() -> Vec<(char, String)> {
    use windows::Win32::Foundation::{HANDLE, NO_ERROR};
    use windows::Win32::NetworkManagement::WNet::{
        RESOURCE_CONNECTED, WNET_OPEN_ENUM_USAGE, WNetCloseEnum, WNetEnumResourceW, WNetOpenEnumW,
    };
    if !mpr() {
        return Vec::new();
    }
    let mut handle = HANDLE::default();
    // SAFETY: no starting resource (the connected ones are listed); handle is a valid out pointer.
    let opened = unsafe {
        WNetOpenEnumW(
            RESOURCE_CONNECTED,
            RESOURCETYPE_DISK,
            WNET_OPEN_ENUM_USAGE(0),
            None,
            &raw mut handle,
        )
    };
    if opened != NO_ERROR {
        return Vec::new();
    }
    let mut out = Vec::new();
    // 16 KB, as the documentation suggests; u64s keep it aligned for NETRESOURCEW.
    let mut buf = vec![0u64; 2048];
    loop {
        // As many entries as fit.
        let mut count = u32::MAX;
        let mut size = u32::try_from(buf.len() * size_of::<u64>()).unwrap_or(u32::MAX);
        // SAFETY: handle is the enumeration opened above; buf is writable for `size` bytes and
        // aligned for NETRESOURCEW; both counters are valid pointers.
        let result = unsafe {
            WNetEnumResourceW(
                handle,
                &raw mut count,
                buf.as_mut_ptr().cast(),
                &raw mut size,
            )
        };
        // ERROR_NO_MORE_ITEMS ends the list; any other error ends it too.
        if result != NO_ERROR {
            break;
        }
        let count = (count as usize).min(buf.len() * size_of::<u64>() / size_of::<NETRESOURCEW>());
        // SAFETY: on success the buffer starts with `count` NETRESOURCEW entries (bounded by its
        // size above), whose strings point into the same buffer, unchanged until the next call.
        let entries =
            unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<NETRESOURCEW>(), count) };
        for entry in entries {
            if entry.lpLocalName.is_null() || entry.lpProvider.is_null() {
                continue;
            }
            // SAFETY: a non-null NUL-terminated string in the buffer (see above).
            let local = unsafe { entry.lpLocalName.to_string() }.unwrap_or_default();
            // SAFETY: as above.
            let provider = unsafe { entry.lpProvider.to_string() }.unwrap_or_default();
            if let Some(letter) = local
                .strip_suffix(':')
                .filter(|l| l.len() == 1)
                .and_then(|l| l.chars().next().filter(char::is_ascii_alphabetic))
                && !provider.is_empty()
            {
                out.push((letter.to_ascii_uppercase(), provider));
            }
        }
    }
    // Ignored: nothing to do if closing the list fails.
    // SAFETY: closes the enumeration opened above, once.
    let _ = unsafe { WNetCloseEnum(handle) };
    out
}

/// Drive name the user set in File Explorer
/// (`HKCU\...\Explorer\MountPoints2\##server#share\_LabelFromReg`). Read-only; `None` if unset.
fn explorer_custom_label(unc: &str) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let key = format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\MountPoints2\{}",
        unc.replace('\\', "#")
    );
    let key = wide(&key);
    let value = wide("_LabelFromReg");
    let mut buf = vec![0u16; 256];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: key and value are NUL-terminated; buf has `bytes` writable bytes; bytes is a valid pointer. Read-only.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&raw mut bytes),
        )
    };
    if result != WIN32_ERROR(0) {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let label = String::from_utf16_lossy(&buf[..end]);
    let label = label.trim();
    (!label.is_empty()).then(|| label.to_owned())
}

/// Builds the File Explorer drive name from `\\server\share[\sub]` and the user's custom label.
/// The custom label wins; otherwise `last-component (\\parent)`, so a share root gives
/// `share (\\server)`. `None` if `unc` is not a UNC path.
fn format_mapped_label(unc: &str, custom: Option<&str>) -> Option<String> {
    if let Some(custom) = custom.map(str::trim).filter(|c| !c.is_empty()) {
        return Some(custom.to_owned());
    }
    let rest = unc.strip_prefix(r"\\")?.trim_end_matches('\\');
    let (head, name) = rest.rsplit_once('\\')?;
    if head.is_empty() || name.is_empty() {
        return None;
    }
    Some(format!(r"{name} (\\{head})"))
}

/// Connects to a share, optionally mapped to a drive letter. Without credentials the current
/// identity is used. No `CONNECT_UPDATE_PROFILE`, so the connection lasts only for this
/// logon session. `Ok(Some(code))`: connected, but "remember" was asked for and Windows refused
/// to save the credentials (its error code). Call from a background thread.
pub fn connect(request: &crate::types::NetConnect) -> Result<Option<u32>, NetError> {
    use windows::Win32::NetworkManagement::WNet::{NET_CONNECT_FLAGS, WNetAddConnection2W};
    if !mpr() {
        return Err(no_mpr());
    }
    // Signing in to a server itself (to list its shares) goes through its IPC$ share, like
    // Explorer does.
    let server = arke_core::net::bare_server(&request.share);
    let target = server.map_or_else(
        || request.share.clone(),
        |server| PathBuf::from(format!(r"\\{server}\IPC$")),
    );
    let mut remote = wide(target.as_os_str());
    let mut local = request.drive.map(|letter| wide(format!("{letter}:")));
    let resource = NETRESOURCEW {
        // IPC$ is not a disk share.
        dwType: if server.is_some() {
            windows::Win32::NetworkManagement::WNet::RESOURCETYPE_ANY
        } else {
            RESOURCETYPE_DISK
        },
        lpRemoteName: PWSTR(remote.as_mut_ptr()),
        lpLocalName: local
            .as_mut()
            .map_or(PWSTR::null(), |l| PWSTR(l.as_mut_ptr())),
        ..Default::default()
    };
    let user = request.credentials.as_ref().map(|(user, _)| wide(user));
    let mut password = request
        .credentials
        .as_ref()
        .map(|(_, password)| wide(password));
    // SAFETY: resource and all strings are valid for the call; null user/password means the
    // current identity.
    let result = unsafe {
        WNetAddConnection2W(
            &raw const resource,
            password
                .as_ref()
                .map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
            user.as_ref().map_or(PCWSTR::null(), |u| PCWSTR(u.as_ptr())),
            NET_CONNECT_FLAGS(0),
        )
    };
    // Zero the password right away instead of leaving it for the allocator.
    if let Some(password) = password.as_mut() {
        password.fill(0);
    }
    if result != WIN32_ERROR(0) {
        log::info!(
            "connecting to {} failed: error {}",
            request.share.display(),
            result.0
        );
        return Err(net_error(result));
    }
    if request.remember
        && let Some((user, password)) = &request.credentials
    {
        return Ok(remember(&request.share, user, password));
    }
    Ok(None)
}

/// The `TargetName` and `UserName` Credential Manager gets for the share `\\server\share` and the
/// user the person typed: the bare server (with a backslash `CredWriteW` fails with 87), and the
/// user as typed. `.\user` signs in but isn't taken there (error 2202), so it goes as the bare
/// name, which the server looks up among its own accounts as well. A bare name stays bare: with
/// the server as its domain, an account of the domain the server is in wouldn't be found. `None`
/// where there is no server or no user.
fn credential_names(share: &str, user: &str) -> Option<(String, String)> {
    let share = share.strip_prefix(r"\\?\UNC\").unwrap_or(share);
    let server = share
        .trim_start_matches('\\')
        .split('\\')
        .next()
        .filter(|s| !s.is_empty())?;
    let user = user.trim();
    let user = user.strip_prefix(r".\").unwrap_or(user);
    (!user.is_empty()).then(|| (server.to_owned(), user.to_owned()))
}

/// Saves credentials in Windows Credential Manager, like "Remember my credentials" in
/// Windows' own prompt. When Windows refuses, the error code comes back (and is logged, without
/// the user name or password); the connection itself still counts as successful.
fn remember(share: &Path, user: &str, password: &str) -> Option<u32> {
    use windows::Win32::Security::Credentials::{
        CRED_PERSIST_ENTERPRISE, CRED_TYPE_DOMAIN_PASSWORD, CREDENTIALW, CredWriteW,
    };
    let (server, user) = credential_names(&share.to_string_lossy(), user)?;
    let server = server.as_str();
    let mut target = wide(server);
    let mut name = wide(&user);
    let mut blob: Vec<u8> = password.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let credential = CREDENTIALW {
        Type: CRED_TYPE_DOMAIN_PASSWORD,
        TargetName: PWSTR(target.as_mut_ptr()),
        CredentialBlobSize: u32::try_from(blob.len()).unwrap_or(0),
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_ENTERPRISE,
        UserName: PWSTR(name.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: the buffers credential points to are valid for the call.
    let written = unsafe { CredWriteW(&raw const credential, 0) };
    blob.fill(0);
    let Err(err) = written else {
        log::info!("Credential Manager saved the credentials for {server}");
        return None;
    };
    log::warn!("Credential Manager did not save credentials for {server}: {err}");
    // The Win32 code inside the HRESULT.
    Some(u32::try_from(err.code().0 & 0xFFFF).unwrap_or(0))
}

/// Disconnects a mapped drive (`Z:\`) for good: Windows forgets it too, or it would stay listed as
/// one to reconnect. One that isn't connected is only forgotten. Windows refuses while files are
/// open; not forced. Call from a background thread.
pub fn disconnect(drive: &Path) -> Result<(), NetError> {
    use windows::Win32::NetworkManagement::WNet::{CONNECT_UPDATE_PROFILE, WNetCancelConnection2W};
    /// Nothing was connected; what Windows remembered of it is forgotten all the same.
    const ERROR_NOT_CONNECTED: u32 = 2250;
    if !mpr() {
        return Err(no_mpr());
    }
    let text = drive.to_string_lossy();
    let name = wide(text.trim_end_matches('\\'));
    // SAFETY: name is a NUL-terminated wide string; force is false.
    let result =
        unsafe { WNetCancelConnection2W(PCWSTR(name.as_ptr()), CONNECT_UPDATE_PROFILE, false) };
    let forgotten = result == WIN32_ERROR(ERROR_NOT_CONNECTED) && !is_unconnected(drive);
    if forgotten {
        // Its letter may still be in use, while it is being reconnected ([`reconnect_ended`]).
        log::info!("{}: wasn't connected, forgotten", drive.display());
    }
    if result == WIN32_ERROR(0) || forgotten {
        Ok(())
    } else {
        Err(NetError::Os(
            windows::core::Error::from_hresult(result.to_hresult()).into(),
        ))
    }
}

/// Shows Windows' "Map network drive" (`map`) or "Disconnect network drive" dialog; options
/// like reconnect at logon are chosen there. Returns `true` if a drive was mapped or
/// disconnected, `false` on cancel. Call from a background thread.
pub fn drive_dialog(owner: Option<WindowRef>, map: bool) -> Result<bool, NetError> {
    debug_assert!(!arke_core::fs::is_ui_thread());
    if !mpr() {
        return Err(no_mpr());
    }
    let owner = owner.map_or_else(HWND::default, |h| HWND(h.raw() as *mut _));
    let result = if map {
        // SAFETY: owner is the Arke window or null; the call returns once the dialog closes.
        unsafe { WNetConnectionDialog(owner, RESOURCETYPE_DISK.0) }
    } else {
        // SAFETY: as above.
        unsafe { WNetDisconnectDialog(Some(owner), RESOURCETYPE_DISK.0) }
    };
    match result.0 {
        0 => Ok(true),
        // Cancelled (-1).
        u32::MAX => Ok(false),
        _ => Err(NetError::Os(
            windows::core::Error::from_hresult(result.to_hresult()).into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    /// The credential is stored for the bare server and the user as typed, except `.\user`, which
    /// Windows refuses there (#1650). Checked against `CredWriteW` itself: a target with a
    /// backslash gives 87, `.\user` 2202, and all of the stored forms below are taken.
    #[test]
    fn credential_names_are_ones_windows_takes() {
        let names = super::credential_names;
        let pair = |server: &str, user: &str| Some((server.to_owned(), user.to_owned()));
        // (share, user typed, target name, user name stored)
        let table = [
            (r"\\server\share", "user", "server", "user"),
            (r"\\server\share\sub\dir", "user", "server", "user"),
            (r"\\server\share", r".\user", "server", "user"),
            (r"\\10.169.1.1\data", "admin", "10.169.1.1", "admin"),
            (
                r"\\fe80--1ff-fe23-4567-890a.ipv6-literal.net\s",
                "me",
                "fe80--1ff-fe23-4567-890a.ipv6-literal.net",
                "me",
            ),
            (r"\\nas.example.com\s", "user", "nas.example.com", "user"),
            (r"\\server\share", r"DOMAIN\user", "server", r"DOMAIN\user"),
            (
                r"\\server\share",
                "user@example.com",
                "server",
                "user@example.com",
            ),
            (r"\\?\UNC\server\share", "user", "server", "user"),
            (r"\\server", " user ", "server", "user"),
        ];
        for (share, user, target, stored) in table {
            assert_eq!(names(share, user), pair(target, stored), "{share} {user}");
        }
        assert_eq!(names(r"\\server\share", ""), None, "no user");
        assert_eq!(names(r"\\server\share", r".\"), None, "no user");
        assert_eq!(names("", "user"), None, "no server");
        assert_eq!(names(r"\\", "user"), None, "no server");
    }

    /// The wide-character resolver finds this computer by name, including one that isn't
    /// ASCII the way the probe would see it (#262).
    #[test]
    fn resolves_names_with_the_wide_api() {
        let local = super::resolve_wide("localhost").expect("localhost resolves");
        assert!(local.iter().any(std::net::IpAddr::is_loopback), "{local:?}");
        let me = std::env::var("COMPUTERNAME").expect("computer name");
        assert!(
            !super::resolve_wide(&me)
                .expect("this computer resolves")
                .is_empty()
        );
        assert!(super::resolve_wide("arke-test.invalid").is_err());
    }

    use super::*;

    #[test]
    fn unc_paths_are_network_and_local_drives_are_not() {
        let probe = WinNetProbe;
        assert_eq!(
            probe.unc(Path::new(r"\\nas\share\a")),
            Some(PathBuf::from(r"\\nas\share\a"))
        );
        assert!(probe.unc(Path::new(r"\\?\UNC\nas\share")).is_some());
        assert_eq!(probe.unc(Path::new(r"\\?\C:\Windows")), None);
        assert_eq!(probe.unc(Path::new(r"C:\Windows")), None);
        assert_eq!(probe.unc(Path::new("relative")), None);
    }

    /// #1804: the shell is asked only where no server is there to give its shares. One that is
    /// down or wants a sign-in is told as before.
    #[test]
    fn only_a_place_without_a_server_is_listed_by_the_shell() {
        let asks = |code: i32| has_no_share_list(&std::io::Error::from_raw_os_error(code));
        assert!(asks(1707), "Remote Desktop's redirected drives");
        assert!(asks(50));
        for code in [5, 53, 67, 1219, 1326, 1702, 1722] {
            assert!(!asks(code), "{code}");
        }
    }

    #[test]
    fn a_share_is_named_by_its_path() {
        assert_eq!(share_name(r"\\tsclient\C"), Some("C"));
        assert_eq!(share_name(r"\\tsclient\My files\"), Some("My files"));
        assert_eq!(share_name(r"\\tsclient"), None);
        assert_eq!(share_name(r"\\tsclient\C\sub"), None);
        assert_eq!(share_name("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"), None);
    }

    #[test]
    fn mapped_label_matches_file_explorer() {
        assert_eq!(
            format_mapped_label(r"\\10.16.20.142\dad", None).as_deref(),
            Some(r"dad (\\10.16.20.142)")
        );
        assert_eq!(
            format_mapped_label(r"\\nas\share\sub\", None).as_deref(),
            Some(r"sub (\\nas\share)")
        );
        assert_eq!(
            format_mapped_label(r"\\nas\share", Some("  Photos ")).as_deref(),
            Some("Photos")
        );
        // blank custom label falls back to the share name
        assert_eq!(
            format_mapped_label(r"\\nas\share", Some(" ")).as_deref(),
            Some(r"share (\\nas)")
        );
        assert_eq!(format_mapped_label(r"\\nas", None), None);
        assert_eq!(format_mapped_label("", None), None);
        assert_eq!(format_mapped_label(r"C:\x", None), None);
    }

    /// Without `mpr.dll` and `netapi32.dll` the network actions fail with an error and the
    /// lookups find nothing, and no `WNet*` or `Net*` function is called.
    #[test]
    fn missing_network_dlls_are_errors_not_crashes() {
        crate::windows::dll::assert_not_loaded(&["mpr.dll", "netapi32.dll"], "before the test");
        let _missing = crate::windows::dll::pretend_missing(&["mpr.dll", "netapi32.dll"]);
        assert!(matches!(
            disconnect(Path::new(r"Z:\")),
            Err(NetError::Os(_))
        ));
        assert!(matches!(drive_dialog(None, true), Err(NetError::Os(_))));
        assert!(drive_target('Z').is_none());
        assert!(mapped_drive_label('Z').is_none());
        assert!(!is_windows_share(Path::new(r"\\arke-test-server\share")));
        assert!(reconnect_drive('Z').is_err());
        assert!(server_shares("arke-test-server").is_err());
        crate::windows::dll::assert_not_loaded(
            &["mpr.dll", "netapi32.dll"],
            "after the gated calls",
        );
    }

    /// A drive disconnected while Windows still tried to reach its server keeps its letter until
    /// the try ends: what lists drives is told then, or its row would stay. One that only
    /// couldn't be reached is still there, unconnected.
    #[test]
    fn a_drive_disconnected_while_it_was_reconnected_leaves_the_lists() {
        const BAD_NET_PATH: u32 = 53;
        const NOT_CONNECTED: u32 = 2250;
        let end = |result: u32, mapping: u32| {
            let told = std::cell::Cell::new(false);
            let answer = reconnect_ended('V', result, WIN32_ERROR(mapping), || told.set(true));
            (answer.is_ok(), told.get())
        };
        assert_eq!(end(BAD_NET_PATH, NOT_CONNECTED), (false, true), "gone");
        assert_eq!(end(BAD_NET_PATH, ERROR_CONNECTION_UNAVAIL), (false, false));
        assert_eq!(end(BAD_NET_PATH, 0), (true, false), "connected meanwhile");
        assert_eq!(end(0, 0), (true, true));
    }

    #[test]
    fn unmapped_drive_returns_none_quickly() {
        // Q: is almost never mapped; the call must not touch the network or hang.
        let start = std::time::Instant::now();
        let _ = mapped_drive_label('Q');
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
