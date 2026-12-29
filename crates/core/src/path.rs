// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Path string helpers: path bar input, breadcrumbs, file name validation and unique names.

use rust_i18n::t;
use std::borrow::Cow;
use std::path::{Component, Path, PathBuf, Prefix};

use crate::archive_path::{ArchivePath, in_archive};
use crate::site::{Site, off_disk, site_of};

/// Turns path bar input into an absolute path. String handling only; never touches the
/// file system (network paths could block). Environment variables are expanded in the app
/// layer since that needs the Windows API.
pub fn resolve_input(current: &Path, input: &str) -> Option<PathBuf> {
    let trimmed = input.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(url) = crate::remote::RemoteUrl::parse_input(trimmed) {
        return Some(url.to_path());
    }
    // An address that names no server or device (`mtp://`, `sftp://`) stays as typed, so opening
    // it says there is nothing there, and no name like it is looked for in this folder (#2443).
    if crate::remote::names_no_target(trimmed) {
        return Some(PathBuf::from(trimmed));
    }
    // A place in an archive as Arke writes it. One that can't be read stays as it is: opening it
    // says it isn't there, where a name in this folder would be looked for on the disk.
    if in_archive(Path::new(trimmed)) {
        return Some(crate::site::canonical(PathBuf::from(trimmed)));
    }
    match site_of(current) {
        // Relative input inside a remote folder stays on that server; a local absolute path
        // (`C:\Windows`, `D:\`, `\\server\share`, `\\?\C:\x`) goes to that local location (#1343).
        Site::Server(here) if !is_local_absolute(trimmed) => {
            return Some(here.join(trimmed).to_path());
        }
        Site::Archive(here) => return here.resolve(trimmed),
        _ => {}
    }
    // Windows takes either slash; a backslash elsewhere is part of a name.
    #[cfg(windows)]
    let s = {
        let mut s = trimmed.replace('/', "\\");
        // "C:" -> "C:\"; bare "C:" means the drive's current directory, which is surprising.
        if s.len() == 2 && s.ends_with(':') {
            s.push('\\');
        }
        s
    };
    #[cfg(not(windows))]
    let s = trimmed.to_owned();
    let p = PathBuf::from(&s);
    let joined = if p.is_absolute() || (cfg!(windows) && s.starts_with("\\\\")) {
        p
    } else {
        current.join(p)
    };
    Some(normalize(&joined))
}

/// Whether typed text names a local absolute location whatever folder is open: a drive path or
/// drive root (`C:\Windows`, `D:\`, `D:`, `C:/x`), a UNC path (`\\server\share`, `//server`) or a
/// verbatim path (`\\?\C:\x`). String handling only. A remote URL is not one (its scheme has more
/// than one letter), and neither is drive-relative `C:name`.
fn is_local_absolute(text: &str) -> bool {
    let bytes = text.as_bytes();
    let is_sep = |b: u8| b == b'\\' || b == b'/';
    match bytes {
        [d, b':', rest @ ..] if d.is_ascii_alphabetic() => rest.first().is_none_or(|b| is_sep(*b)),
        [a, b, ..] => is_sep(*a) && is_sep(*b),
        _ => false,
    }
}

/// Removes `.` and resolves `..` without following symlinks.
pub fn normalize(path: &Path) -> PathBuf {
    match site_of(path) {
        Site::Server(url) => return url.to_path(),
        Site::Archive(place) => return place.to_path(),
        Site::Disk | Site::Unknown => {}
    }
    // `\\server` has no prefix in `std::path`, so rebuilding it from components would drop a
    // backslash.
    if let Some(server) = crate::net::bare_server(path) {
        return PathBuf::from(format!(r"\\{server}"));
    }
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                // Never go above the drive root.
                if out.parent().is_some() {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Parent directory. A UNC share root (\\server\share) goes up to its server (\\server). `None`
/// for a drive root (C:\), a server (\\server) and a remote server's root. An archive shown as a
/// folder goes up to the folder the archive file is in, which `Path::parent` doesn't know.
pub fn parent(path: &Path) -> Option<PathBuf> {
    match site_of(path) {
        Site::Server(url) => return url.parent().map(|u| u.to_path()),
        Site::Archive(place) => return place.folder_above(),
        Site::Disk | Site::Unknown => {}
    }
    if crate::net::bare_server(path).is_some() {
        return None;
    }
    if let Some(parent) = path.parent() {
        return Some(parent.to_path_buf());
    }
    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::UNC(server, _) => {
                let mut s = std::ffi::OsString::from(r"\\");
                s.push(server);
                Some(PathBuf::from(s))
            }
            _ => None,
        },
        _ => None,
    }
}

/// Name of the item in its parent folder: the last component, or the share name of a UNC share
/// root (`\\server\docs` -> `docs`, which is what its server lists). `None` for drive roots. The
/// archive file's name for an archive shown as a folder.
pub fn leaf_name(path: &Path) -> Option<String> {
    if let Some(place) = ArchivePath::from_path(path) {
        return Some(place.name());
    }
    if let Some(name) = path.file_name() {
        return Some(name.to_string_lossy().into_owned());
    }
    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::UNC(_, share) => Some(share.to_string_lossy().into_owned()),
            _ => None,
        },
        _ => None,
    }
}

/// Whether `path` is a saved search (`*.search-ms`): a query the shell runs, which has no folder
/// to list. Whatever opens one, a double click or a typed path or a window to take over, hands it to
/// the shell instead of listing it.
pub fn is_saved_search(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("search-ms"))
}

/// Whether `path` is written with a separator at its end: `C:\docs\pack.zip\` asks for the archive
/// as a folder, where `C:\docs\pack.zip` is the file. Comparing paths doesn't tell the two apart.
pub fn ends_with_separator(path: &Path) -> bool {
    let text = path.as_os_str().as_encoded_bytes();
    text.last()
        .is_some_and(|last| std::path::is_separator(char::from(*last)))
}

/// `path` the way people read and type it: a place in an archive as a path through the archive file
/// (`C:\docs\pack.zip\photos`), any other as it is. For showing and copying only: given back to
/// the system, the first kind names nothing.
pub fn shown(path: &Path) -> Cow<'_, Path> {
    ArchivePath::from_path(path).map_or(Cow::Borrowed(path), |place| Cow::Owned(place.shown()))
}

/// [`shown`] as text.
pub fn shown_text(path: &Path) -> String {
    shown(path).display().to_string()
}

/// What a folder or file is called where it is named without its path: the last name in it, or all
/// of it when it has none (`C:\`, a share's root).
pub fn shown_name(path: &Path) -> String {
    if let Some(place) = ArchivePath::from_path(path) {
        return place.name();
    }
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// The folder an item is in and its name there, for showing it selected in that folder. `None` for
/// one that isn't in a folder: a drive's or a share's root.
pub fn folder_and_name(path: &Path) -> Option<(PathBuf, String)> {
    let name = if in_archive(path) {
        leaf_name(path)?
    } else {
        path.file_name()?.to_string_lossy().into_owned()
    };
    Some((folder_of(path)?, name))
}

/// The folder `path` is listed in: [`Path::parent`], but for an archive the folder its file is in,
/// which is nothing `Path::parent` can say of it. Unlike [`parent`] it doesn't go from a share to
/// its server.
pub fn folder_of(path: &Path) -> Option<PathBuf> {
    if in_archive(path) {
        parent(path)
    } else {
        path.parent().map(Path::to_path_buf)
    }
}

/// Path bar text with the quotes "Copy as path" adds removed: `"C:\a b\c.txt"` -> `C:\a b\c.txt`.
/// Only a single quoted string counts; `"C:\Program Files\app.exe" --flag` is left alone (a
/// command with arguments).
pub fn unquote(input: &str) -> &str {
    let trimmed = input.trim();
    trimmed
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .filter(|inner| !inner.contains('"'))
        .map_or(trimmed, str::trim)
}

/// Breadcrumbs: display name and full path of each segment.
pub fn breadcrumbs(path: &Path) -> Vec<(String, PathBuf)> {
    match site_of(path) {
        Site::Server(url) => return url.breadcrumbs(),
        Site::Archive(place) => return place.breadcrumbs(),
        Site::Disk | Site::Unknown => {}
    }
    if let Some(server) = crate::net::bare_server(path) {
        return vec![(server.to_string(), normalize(path))];
    }
    let mut out = Vec::new();
    let mut acc = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => {
                acc.push(comp.as_os_str());
                let label = match prefix.kind() {
                    // The server and the share are separate segments, like Explorer: the server
                    // lists its shares.
                    Prefix::UNC(server, share) => {
                        let mut root = std::ffi::OsString::from(r"\\");
                        root.push(server);
                        out.push((server.to_string_lossy().into_owned(), PathBuf::from(root)));
                        share.to_string_lossy().into_owned()
                    }
                    Prefix::VerbatimUNC(server, share) => format!(
                        "\\\\{}\\{}",
                        server.to_string_lossy(),
                        share.to_string_lossy()
                    ),
                    Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                        format!("{}:", letter as char)
                    }
                    _ => comp.as_os_str().to_string_lossy().into_owned(),
                };
                out.push((label, acc.clone()));
            }
            Component::RootDir => {
                // `\` on Windows, `/` elsewhere: pushing a `\` there would add a file named so.
                acc.push(std::path::MAIN_SEPARATOR_STR);
                if let Some(last) = out.last_mut() {
                    last.1.clone_from(&acc);
                } else {
                    out.push((std::path::MAIN_SEPARATOR_STR.into(), acc.clone()));
                }
            }
            Component::Normal(name) => {
                acc.push(name);
                out.push((name.to_string_lossy().into_owned(), acc.clone()));
            }
            Component::CurDir | Component::ParentDir => {}
        }
    }
    out
}

/// The longest name a folder can hold, in UTF-16 units: NTFS, exFAT, FAT32 and SMB all stop at
/// 255. File Explorer's rename box takes no more.
pub const NAME_MAX: usize = 255;

/// `MAX_PATH`: Windows functions that don't take `\\?\` paths (the shell, `ShellExecute`, most
/// programs) stop at a path this long, in UTF-16 units with its closing NUL. A longer path reaches
/// the file system only as a `\\?\` path ([`verbatim`]) or by its 8.3 short form.
pub const MAX_PATH: usize = 260;

/// Whether `path` is too long for what [`MAX_PATH`] binds: 260 UTF-16 units or more, since the
/// closing NUL has to fit too. String work only; stops counting at the limit.
pub fn over_max_path(path: &Path) -> bool {
    path.to_string_lossy()
        .encode_utf16()
        .nth(MAX_PATH - 1)
        .is_some()
}

/// Looks like an 8.3 short name (`REPORT~1.DOC`), which can be another long name's second name
/// on the drive.
pub(crate) fn short_name_like(name: &str) -> bool {
    name.as_bytes()
        .windows(2)
        .any(|pair| pair[0] == b'~' && pair[1].is_ascii_digit())
}

/// UNC path (network share).
pub fn is_unc(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    )
}

/// What the start of a path says about whether it is on the network ([`network_hint`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkHint {
    /// A UNC path: `\\server\share`, `//server/share` or `\\?\UNC\server\share`.
    Network,
    /// Not on a share whatever the drives are: relative, in the device namespace (`\\.\`) or on a
    /// volume named by its GUID.
    Not,
    /// On this drive letter (uppercase), a mapped network drive when its type says so.
    Drive(char),
}

/// What the text of `path` says about the network, for every way Windows spells a location (a
/// drive, a share, with either slash, plain or `\\?\`). The one place that reads it, so that the
/// places that ask which drive is a network one all agree. String work only.
pub fn network_hint(path: &Path) -> NetworkHint {
    let text = path.to_string_lossy().replace('/', r"\");
    let drive = |s: &str| {
        let mut chars = s.chars();
        match (chars.next(), chars.next()) {
            (Some(letter), Some(':')) if letter.is_ascii_alphabetic() => {
                Some(letter.to_ascii_uppercase())
            }
            _ => None,
        }
    };
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        if rest
            .get(..4)
            .is_some_and(|head| head.eq_ignore_ascii_case(r"UNC\"))
        {
            return NetworkHint::Network;
        }
        return drive(rest).map_or(NetworkHint::Not, NetworkHint::Drive);
    }
    if text.starts_with(r"\\.\") {
        return NetworkHint::Not;
    }
    if text.starts_with(r"\\") {
        return NetworkHint::Network;
    }
    drive(&text).map_or(NetworkHint::Not, NetworkHint::Drive)
}

/// Whether `path` is on the network: a share, or a drive letter that `remote_drive` (told the
/// uppercase letter) says is a network drive.
pub fn is_network_with(path: &Path, remote_drive: impl FnOnce(char) -> bool) -> bool {
    match network_hint(path) {
        NetworkHint::Network => true,
        NetworkHint::Not => false,
        NetworkHint::Drive(letter) => remote_drive(letter),
    }
}

/// The `\\?\` form of an absolute path, which Windows' file functions take literally: no
/// 260-character limit, and a trailing period or space, or a device name like `con`, stays part of
/// the name instead of being stripped or turned into a device. `.` and `..` are resolved first,
/// since they would be taken literally too. Relative and already-verbatim paths come back as they
/// are.
pub fn verbatim(path: &Path) -> PathBuf {
    use std::ffi::{OsStr, OsString};
    let mut parts = path.components();
    let mut out = match parts.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) => OsString::from(format!(r"\\?\{}:", char::from(letter))),
            Prefix::UNC(server, share) => {
                let mut out = OsString::from(r"\\?\UNC\");
                out.push(server);
                out.push(r"\");
                out.push(share);
                out
            }
            _ => return path.to_path_buf(),
        },
        _ => return path.to_path_buf(),
    };
    if !matches!(parts.next(), Some(Component::RootDir)) {
        // `C:foo`, relative to the drive's current folder.
        return path.to_path_buf();
    }
    let mut names: Vec<&OsStr> = Vec::new();
    for part in parts {
        match part {
            Component::Normal(name) => names.push(name),
            Component::ParentDir => {
                names.pop();
            }
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    if names.is_empty() {
        out.push(r"\");
    }
    for name in names {
        out.push(r"\");
        out.push(name);
    }
    PathBuf::from(out)
}

/// The usual form of a `\\?\` path (`C:\…`, `\\server\share\…`), for showing it.
pub fn unverbatim(path: &Path) -> PathBuf {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return path.to_path_buf();
    };
    let rest = || path.components().skip(1).collect::<PathBuf>();
    match prefix.kind() {
        Prefix::VerbatimDisk(letter) => {
            PathBuf::from(format!("{}:", char::from(letter))).join(rest())
        }
        Prefix::VerbatimUNC(server, share) => {
            let mut root = std::ffi::OsString::from(r"\\");
            root.push(server);
            root.push(r"\");
            root.push(share);
            PathBuf::from(root).join(rest())
        }
        _ => path.to_path_buf(),
    }
}

/// The separator of a local path key.
#[cfg(windows)]
const SEP: char = '\\';
#[cfg(not(windows))]
const SEP: char = '/';

/// The one rule for "is this the same file or folder": two paths name the same item exactly when
/// their keys are equal. String work only; never asks the file system (no links, no 8.3 names, no
/// `.` or `..`).
///
/// - A remote URL ([`crate::remote::is_remote`]) is its canonical form, letter case kept: a server
///   may tell `Docs` from `docs`.
/// - A place in an archive ([`crate::archive_path`]) is its canonical form, with the archive file
///   keyed as below and what is in it as written: an archive can hold both `a.txt` and `A.TXT`.
/// - On Windows: lowercase (non-ASCII letters too, as NTFS compares them), `/` taken as `\`, no
///   `\\?\` or `\\?\UNC\` prefix, no trailing separator except a root's (`c:\`, since `c:` alone
///   is the current folder on C:, not its root).
/// - Elsewhere: as written (paths are case-sensitive), no trailing `/` except the root's.
///
/// Saved as the key of settings maps (custom place names and favorite names, with a drive root
/// written `c:` as older versions read it; `place_names::key` in the app): a change to its output
/// needs a settings migration that re-keys them (`Settings::migrate_to_2` in the app).
/// Frecency and folder views save paths, not keys, and key them again on load; the saved index
/// holds a hash of the excluded folders' keys, so a change there rebuilds it once
/// (`BuildRules::fingerprint`).
#[must_use]
pub fn key(path: &Path) -> String {
    match site_of(path) {
        Site::Disk => local_key(&path.to_string_lossy()),
        Site::Server(url) => url.to_string(),
        Site::Archive(place) => place.key(),
        Site::Unknown => path.to_string_lossy().into_owned(),
    }
}

/// The [`key`] of `name` (a name, or names joined by the separator) in the folder on the disk
/// keyed `folder`: the key of the joined path, without building the path first. For callers that
/// key many items of one folder.
#[must_use]
pub fn child_key(folder: &str, name: &str) -> String {
    let name = local_key(name);
    let mut key = String::with_capacity(folder.len() + 1 + name.len());
    key.push_str(folder);
    if !key.ends_with(SEP) {
        key.push(SEP);
    }
    key.push_str(&name);
    key
}

#[cfg(windows)]
fn local_key(text: &str) -> String {
    // Lowercase before taking the prefix off, so `\\?\unc\` (in keys saved by older versions, and
    // accepted by Windows) goes too.
    let lower = text.replace('/', "\\").to_lowercase();
    let mut key = if let Some(rest) = lower.strip_prefix(r"\\?\unc\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = lower.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        lower
    };
    while key.ends_with(SEP) && !is_root_key(&key) {
        key.pop();
    }
    key
}

#[cfg(not(windows))]
fn local_key(text: &str) -> String {
    let mut key = text.to_owned();
    while key.ends_with(SEP) && !is_root_key(&key) {
        key.pop();
    }
    key
}

/// A key that is a root and keeps its separator: `\` or a drive root `c:\` on Windows, `/`
/// elsewhere.
fn is_root_key(key: &str) -> bool {
    if cfg!(windows) {
        let bytes = key.as_bytes();
        key == r"\" || (bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    } else {
        key == "/"
    }
}

/// Whether `a` and `b` name the same item ([`key`]).
#[must_use]
pub fn same(a: &Path, b: &Path) -> bool {
    key(a) == key(b)
}

/// Whether `inner` is `outer` or inside it ([`key`]), on whole names only: `c:\ab` is not
/// within `c:\a`. Nothing is within an empty path. What is in an archive is within the archive
/// file too, and so within the folders that is in.
#[must_use]
pub fn is_within(inner: &Path, outer: &Path) -> bool {
    key_within(&key(inner), &key(outer))
}

/// [`is_within`] for keys made with [`key`], for callers that key each path once and compare it
/// many times.
#[must_use]
pub fn key_within(inner: &str, outer: &str) -> bool {
    if outer.is_empty() {
        return false;
    }
    let sep = if off_disk(Path::new(outer)) { '/' } else { SEP };
    let within = inner
        .strip_prefix(outer)
        .is_some_and(|rest| rest.is_empty() || outer.ends_with(sep) || rest.starts_with(sep));
    within
        || ArchivePath::from_path(Path::new(inner))
            .is_some_and(|place| key_within(&key(&place.archive()), outer))
}

/// Whether the Windows shell (Explorer's copy engine, the Recycle Bin) chokes on this name even
/// though NTFS stores it: a trailing period or space, or a device name such as `con` or `nul`.
/// Such names come from WSL, Git or archives; only `\\?\` paths reach them ([`verbatim`]).
pub fn shell_unsafe_name(name: &str) -> bool {
    matches!(
        validate_file_name(name),
        Err(NameError::Trailing | NameError::Reserved)
    )
}

/// A move between related folders, for synchronized browsing in dual pane: the other pane repeats
/// it from its own folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathMove {
    /// Into these subfolders, outermost first.
    Down(Vec<std::ffi::OsString>),
    /// Up this many levels.
    Up(usize),
}

/// The components of `path` after normalizing, as lowercase strings for comparing (Windows
/// paths are case-insensitive) next to the original components.
fn parts(path: &Path) -> Vec<(String, std::ffi::OsString)> {
    normalize(path)
        .components()
        .filter(|c| !matches!(c, Component::RootDir))
        .map(|c| {
            let os = c.as_os_str().to_os_string();
            (os.to_string_lossy().to_lowercase(), os)
        })
        .collect()
}

/// How `to` relates to `from`: inside it (down) or above it (up). `None` when they're the same
/// folder or unrelated (a sibling, another drive), since there is no move to repeat.
/// String handling only.
pub fn path_move(from: &Path, to: &Path) -> Option<PathMove> {
    let (from, to) = (parts(from), parts(to));
    let common = from.iter().zip(&to).take_while(|(a, b)| a.0 == b.0).count();
    // The roots differ (C: and D:): nothing in common.
    if common == 0 {
        return None;
    }
    if common == from.len() && to.len() > common {
        return Some(PathMove::Down(
            to[common..].iter().map(|(_, os)| os.clone()).collect(),
        ));
    }
    if common == to.len() && from.len() > common {
        return Some(PathMove::Up(from.len() - common));
    }
    None
}

/// Where `base` ends up after `step`. `None` if going up would pass the drive or share root, or
/// leave the archive `base` is in.
pub fn apply_move(base: &Path, step: &PathMove) -> Option<PathBuf> {
    let levels = match step {
        PathMove::Down(names) => {
            let mut out = base.to_path_buf();
            out.extend(names);
            return Some(out);
        }
        PathMove::Up(levels) => *levels,
    };
    match site_of(base) {
        // A server folder stops at the server's root, never at a bare `sftp:`.
        Site::Server(mut url) => {
            for _ in 0..levels {
                url = url.parent()?;
            }
            Some(url.to_path())
        }
        Site::Archive(mut place) => {
            for _ in 0..levels {
                place = place.parent_inside()?;
            }
            Some(place.to_path())
        }
        Site::Disk => {
            let mut out = normalize(base);
            for _ in 0..levels {
                if !out.pop() {
                    return None;
                }
            }
            Some(out)
        }
        Site::Unknown => None,
    }
}

/// Why a file name is not valid on Windows. Display is the localized, user-facing message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    /// Empty or only whitespace.
    #[error("{}", t!("name.empty"))]
    Empty,
    /// Contains `\ / : * ? " < > |` or a control character.
    #[error("{}", t!("name.bad_chars"))]
    BadChars,
    /// Ends with a period or a space.
    #[error("{}", t!("name.trailing"))]
    Trailing,
    /// Longer than [`NAME_MAX`] UTF-16 units.
    #[error("{}", t!("name.too_long"))]
    TooLong,
    /// A reserved device name (CON, NUL, COM1...), with or without an extension.
    #[error("{}", t!("name.reserved"))]
    Reserved,
}

/// Checks that a file name is valid on Windows.
pub fn validate_file_name(name: &str) -> Result<(), NameError> {
    if name.trim().is_empty() {
        return Err(NameError::Empty);
    }
    if name.chars().any(|c| {
        matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control()
    }) {
        return Err(NameError::BadChars);
    }
    if name.ends_with(['.', ' ']) {
        return Err(NameError::Trailing);
    }
    // Counted as the file system counts: a character outside the Basic Multilingual Plane (most
    // emoji) takes two units.
    if name.encode_utf16().nth(NAME_MAX).is_some() {
        return Err(NameError::TooLong);
    }
    // Reserved device names in any case and with any extension, e.g. CON, nul.txt, COM1.
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end()
        .to_ascii_uppercase();
    let numbered = (stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.len() == 4
        && matches!(stem.as_bytes()[3], b'1'..=b'9');
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered {
        return Err(NameError::Reserved);
    }
    Ok(())
}

/// Unique name: `New folder`, `New folder (2)`, `New folder (3)`, ...
/// `exists` receives lowercase names (Windows names are case-insensitive).
pub fn unique_name(base: &str, exists: impl Fn(&str) -> bool) -> String {
    let taken = |candidate: &str| exists(&candidate.to_lowercase());
    if !taken(base) {
        return base.to_owned();
    }
    // The cap is only a safety net.
    (2..100_000u32)
        .map(|n| format!("{base} ({n})"))
        .find(|c| !taken(c))
        .unwrap_or_else(|| base.to_owned())
}

/// Like [`unique_name`] but numbers before the extension ("New Text Document (2).txt"),
/// as Explorer does.
pub fn unique_file_name(stem: &str, ext: &str, exists: impl Fn(&str) -> bool) -> String {
    let taken = |candidate: &str| exists(&candidate.to_lowercase());
    let first = format!("{stem}.{ext}");
    if !taken(&first) {
        return first;
    }
    (2..100_000u32)
        .map(|n| format!("{stem} ({n}).{ext}"))
        .find(|c| !taken(c))
        .unwrap_or(first)
}

/// Default selection when renaming, as a byte range: the stem for files, everything for folders.
pub fn rename_selection(name: &str, is_dir: bool) -> std::ops::Range<usize> {
    if is_dir {
        return 0..name.len();
    }
    match name.rfind('.') {
        // Dot-prefixed names like ".gitignore" are selected whole.
        Some(0) | None => 0..name.len(),
        Some(dot) => 0..dot,
    }
}

/// Splits a file name into what shows with "Show file extensions" off and the extension that
/// stays hidden (with its dot): only the last extension is hidden, so `archive.tar.gz` is
/// `("archive.tar", ".gz")`. A name without an extension, or a dot-name like `.gitignore`, has
/// nothing hidden.
pub fn split_hidden_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn only_the_last_extension_is_hidden() {
        assert_eq!(split_hidden_extension("a.txt"), ("a", ".txt"));
        assert_eq!(
            split_hidden_extension("archive.tar.gz"),
            ("archive.tar", ".gz")
        );
        assert_eq!(split_hidden_extension(".gitignore"), (".gitignore", ""));
        assert_eq!(split_hidden_extension("README"), ("README", ""));
    }

    fn down(names: &[&str]) -> PathMove {
        PathMove::Down(names.iter().map(std::ffi::OsString::from).collect())
    }

    #[test]
    fn path_moves_between_related_folders() {
        let p = Path::new;
        assert_eq!(
            path_move(p(r"C:\a"), p(r"C:\a\b\c")),
            Some(down(&["b", "c"]))
        );
        assert_eq!(path_move(p(r"C:\a\b\c"), p(r"C:\a")), Some(PathMove::Up(2)));
        assert_eq!(path_move(p(r"C:\a"), p(r"C:\")), Some(PathMove::Up(1)));
        assert_eq!(path_move(p(r"C:\"), p(r"C:\Users")), Some(down(&["Users"])));
        // Case and trailing separators don't matter; the new folder keeps its own spelling.
        assert_eq!(
            path_move(p(r"c:\DATA\"), p(r"C:\data\Photos")),
            Some(down(&["Photos"]))
        );
        assert_eq!(
            path_move(p(r"\\nas\share"), p(r"\\NAS\Share\x")),
            Some(down(&["x"]))
        );
        // Same folder, siblings and other drives are not moves to repeat.
        assert_eq!(path_move(p(r"C:\a"), p(r"C:\A\")), None);
        assert_eq!(path_move(p(r"C:\a\b"), p(r"C:\a\c")), None);
        assert_eq!(path_move(p(r"C:\a"), p(r"D:\a\b")), None);
    }

    #[test]
    fn moves_apply_to_the_other_folder() {
        let p = Path::new;
        assert_eq!(
            apply_move(p(r"D:\backup"), &down(&["b", "c"])),
            Some(PathBuf::from(r"D:\backup\b\c"))
        );
        assert_eq!(
            apply_move(p(r"D:\x\y\z"), &PathMove::Up(2)),
            Some(PathBuf::from(r"D:\x"))
        );
        assert_eq!(
            apply_move(p(r"D:\x"), &PathMove::Up(1)),
            Some(PathBuf::from(r"D:\"))
        );
        assert_eq!(
            apply_move(p(r"D:\x"), &PathMove::Up(2)),
            None,
            "past the root"
        );
        assert_eq!(apply_move(p(r"\\nas\share"), &PathMove::Up(1)), None);
        // Server folders: up stops at the server root; local and server folders are unrelated.
        assert_eq!(
            apply_move(p("sftp://u@h/a/b"), &PathMove::Up(1)),
            Some(PathBuf::from("sftp://u@h/a"))
        );
        assert_eq!(apply_move(p("sftp://u@h/a"), &PathMove::Up(2)), None);
        assert_eq!(
            path_move(p("sftp://u@h/a"), p("sftp://u@h/a/b")),
            Some(down(&["b"]))
        );
        assert_eq!(path_move(p(r"C:\a"), p("sftp://u@h/a")), None);
    }

    #[test]
    fn resolve() {
        let cur = Path::new(r"C:\Users\me");
        assert_eq!(resolve_input(cur, "D:"), Some(PathBuf::from(r"D:\")));
        assert_eq!(
            resolve_input(cur, "..\\you"),
            Some(PathBuf::from(r"C:\Users\you"))
        );
        assert_eq!(
            resolve_input(cur, "\"C:/Windows\""),
            Some(PathBuf::from(r"C:\Windows"))
        );
        assert_eq!(resolve_input(cur, r"C:\..\.."), Some(PathBuf::from(r"C:\")));
        assert_eq!(resolve_input(cur, "  "), None);
        assert_eq!(
            resolve_input(cur, "sftp://u@h/home/My%20Docs/"),
            Some(PathBuf::from("sftp://u@h/home/My Docs"))
        );
        let remote = Path::new("sftp://h/home/u");
        assert_eq!(
            resolve_input(remote, "../v"),
            Some(PathBuf::from("sftp://h/home/v"))
        );
        assert_eq!(
            parent(Path::new("sftp://h/a")),
            Some(PathBuf::from("sftp://h"))
        );
        assert_eq!(parent(Path::new("sftp://h/")), None);
        assert_eq!(breadcrumbs(Path::new("https://h/a"))[0].0, "h");
    }

    /// #2443: a scheme with nothing after it is not a name in the folder shown.
    #[test]
    fn resolve_an_address_without_a_target() {
        for cur in [r"D:\", "sftp://h/home"] {
            for typed in ["mtp://", "sftp://", " ftp:// ", "https://"] {
                let resolved = resolve_input(Path::new(cur), typed).expect(typed);
                assert_eq!(resolved, PathBuf::from(typed.trim()), "{typed} in {cur}");
                assert_eq!(site_of(&resolved), Site::Unknown, "{typed} in {cur}");
            }
        }
    }

    #[test]
    fn resolve_local_absolute_from_remote() {
        let remote = Path::new("sftp://h/home/u");
        assert_eq!(
            resolve_input(remote, r"C:\Windows"),
            Some(PathBuf::from(r"C:\Windows"))
        );
        assert_eq!(resolve_input(remote, r"D:\"), Some(PathBuf::from(r"D:\")));
        assert_eq!(resolve_input(remote, "D:"), Some(PathBuf::from(r"D:\")));
        assert_eq!(
            resolve_input(remote, "C:/Users/me"),
            Some(PathBuf::from(r"C:\Users\me"))
        );
        assert_eq!(
            resolve_input(remote, r"\\nas\docs"),
            Some(PathBuf::from(r"\\nas\docs"))
        );
        assert_eq!(
            resolve_input(remote, r"\\?\C:\Temp"),
            Some(PathBuf::from(r"\\?\C:\Temp"))
        );
        // Relative input and another remote URL are unchanged.
        assert_eq!(
            resolve_input(remote, "docs"),
            Some(PathBuf::from("sftp://h/home/u/docs"))
        );
        assert_eq!(
            resolve_input(remote, "/etc"),
            Some(PathBuf::from("sftp://h/home/u/etc"))
        );
        assert_eq!(
            resolve_input(remote, "sftp://w/x"),
            Some(PathBuf::from("sftp://w/x"))
        );
    }

    #[test]
    fn local_absolute_detection() {
        for yes in [r"C:\a", "c:/a", "C:", r"\\s\x", "//s/x", r"\\?\C:\a"] {
            assert!(is_local_absolute(yes), "{yes}");
        }
        for no in ["", "docs", "C:name", "/etc", "sftp://h/a", r"a\b", "1:\\a"] {
            assert!(!is_local_absolute(no), "{no}");
        }
    }

    /// Every spelling of a share or a drive, with the drive `Z` mapped to a server.
    #[test]
    fn network_paths_by_every_spelling() {
        let remote = |letter: char| letter == 'Z';
        for (text, network) in [
            (r"\\server\share\a.txt", true),
            ("//server/share/a.txt", true),
            (r"\\?\UNC\server\share\a.txt", true),
            (r"\\?\unc\server\share\a.txt", true),
            (r"Z:\a.txt", true),
            (r"z:\a.txt", true),
            ("Z:", true),
            ("Z:a.txt", true),
            (r"\\?\Z:\a.txt", true),
            (r"C:\a.txt", false),
            (r"\\?\C:\a.txt", false),
            (r"\\.\PIPE\x", false),
            (
                r"\\?\Volume{0f1e2d3c-0000-0000-0000-000000000000}\a.txt",
                false,
            ),
            (r"\\?\Z", false),
            (r"1:\a.txt", false),
            ("relative.txt", false),
            ("", false),
        ] {
            assert_eq!(is_network_with(Path::new(text), remote), network, "{text}");
        }
    }

    #[test]
    fn crumbs() {
        let c = breadcrumbs(Path::new(r"C:\Users\me"));
        let labels: Vec<_> = c.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels, ["C:", "Users", "me"]);
        assert_eq!(c[0].1, PathBuf::from(r"C:\"));
        assert_eq!(c[2].1, PathBuf::from(r"C:\Users\me"));
        let u = breadcrumbs(Path::new(r"\\srv\share\dir"));
        let labels: Vec<_> = u.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels, ["srv", "share", "dir"]);
        assert_eq!(u[0].1, PathBuf::from(r"\\srv"));
        assert_eq!(u[1].1, PathBuf::from(r"\\srv\share\"));
        assert_eq!(u[2].1, PathBuf::from(r"\\srv\share\dir"));
        assert!(is_unc(Path::new(r"\\srv\share")));
        assert_eq!(parent(Path::new(r"C:\")), None);
    }

    #[test]
    fn servers_list_their_shares() {
        let cur = Path::new(r"C:\Users\me");
        assert_eq!(
            resolve_input(cur, r"\\192.0.2.10"),
            Some(PathBuf::from(r"\\192.0.2.10"))
        );
        assert_eq!(
            resolve_input(cur, r"\\nas\"),
            Some(PathBuf::from(r"\\nas")),
            "one spelling, so history and the sidebar compare right"
        );
        assert_eq!(resolve_input(cur, "//nas"), Some(PathBuf::from(r"\\nas")));
        assert_eq!(
            breadcrumbs(Path::new(r"\\nas")),
            [("nas".to_string(), PathBuf::from(r"\\nas"))]
        );
        // Up: folder -> share -> server, and no further.
        assert_eq!(
            parent(Path::new(r"\\nas\docs\a")),
            Some(PathBuf::from(r"\\nas\docs\"))
        );
        assert_eq!(
            parent(Path::new(r"\\nas\docs\")),
            Some(PathBuf::from(r"\\nas"))
        );
        assert_eq!(
            parent(Path::new(r"\\nas\docs")),
            Some(PathBuf::from(r"\\nas"))
        );
        assert_eq!(parent(Path::new(r"\\nas")), None);
        assert_eq!(parent(Path::new(r"\\?\UNC\nas\docs")), None);
        assert_eq!(
            leaf_name(Path::new(r"\\nas\docs\")).as_deref(),
            Some("docs")
        );
        assert_eq!(leaf_name(Path::new(r"\\nas\docs\a")).as_deref(), Some("a"));
        assert_eq!(leaf_name(Path::new(r"C:\")), None);
    }

    #[test]
    fn pasted_paths_lose_their_quotes() {
        assert_eq!(unquote(r#" "C:\a b\c.docx" "#), r"C:\a b\c.docx");
        assert_eq!(
            unquote(r#""\\192.0.2.10\team\報告\Q4 Review — 11月.docx""#),
            r"\\192.0.2.10\team\報告\Q4 Review — 11月.docx"
        );
        assert_eq!(unquote(r"C:\plain"), r"C:\plain");
        assert_eq!(
            unquote(r#""C:\Program Files\app.exe" --flag"#),
            r#""C:\Program Files\app.exe" --flag"#,
            "a quoted program with arguments stays a command"
        );
        assert_eq!(unquote(r#""a" "b""#), r#""a" "b""#);
        assert_eq!(unquote(r#"""#), r#"""#);
        let cur = Path::new(r"C:\Users\me");
        assert_eq!(
            resolve_input(cur, r#""\\nas\docs\週報 — v2.docx""#),
            Some(PathBuf::from(r"\\nas\docs\週報 — v2.docx"))
        );
    }

    #[test]
    fn validates_windows_file_names() {
        assert!(validate_file_name("Report 2026.docx").is_ok());
        assert!(validate_file_name("a.b.c").is_ok());
        assert_eq!(validate_file_name("  "), Err(NameError::Empty));
        for bad in [
            "a/b", r"a\b", "a:b", "a*b", "a?b", "a\"b", "a<b", "a>b", "a|b", "a\tb",
        ] {
            assert_eq!(validate_file_name(bad), Err(NameError::BadChars), "{bad:?}");
        }
        assert_eq!(validate_file_name("name."), Err(NameError::Trailing));
        assert_eq!(validate_file_name("name "), Err(NameError::Trailing));
        assert_eq!(
            validate_file_name(&"x".repeat(256)),
            Err(NameError::TooLong)
        );
        // The limit is 255 UTF-16 units, as the file system counts (#645).
        assert!(validate_file_name(&"x".repeat(NAME_MAX)).is_ok());
        assert!(validate_file_name(&"報".repeat(NAME_MAX)).is_ok());
        assert!(validate_file_name(&"😀".repeat(127)).is_ok(), "254 units");
        assert_eq!(
            validate_file_name(&"😀".repeat(128)),
            Err(NameError::TooLong),
            "128 characters, 256 units"
        );
        for reserved in ["CON", "con.txt", "Nul", "COM1", "lpt9.log"] {
            assert_eq!(
                validate_file_name(reserved),
                Err(NameError::Reserved),
                "{reserved}"
            );
        }
        assert!(validate_file_name("COM0").is_ok());
        assert!(validate_file_name("CONSOLE.txt").is_ok());
    }

    #[test]
    fn unique_names_like_explorer() {
        let existing = ["Photos", "Photos (2)"];
        let exists = |n: &str| existing.iter().any(|e| e.to_lowercase() == n);
        assert_eq!(unique_name("Photos", exists), "Photos (3)");
        assert_eq!(unique_name("Other", exists), "Other");
        let ci = |n: &str| n == "new folder";
        assert_eq!(unique_name("New Folder", ci), "New Folder (2)");
    }

    #[test]
    fn unique_file_names_keep_extension() {
        let existing = ["New Text Document.txt", "New Text Document (2).txt"];
        let exists = |n: &str| existing.iter().any(|e| e.to_lowercase() == n);
        assert_eq!(
            unique_file_name("New Text Document", "txt", exists),
            "New Text Document (3).txt"
        );
        assert_eq!(unique_file_name("a", "txt", |_| false), "a.txt");
    }

    #[test]
    fn rename_selects_stem() {
        // The range is in bytes: a multi-byte stem must not be counted in chars.
        assert_eq!(rename_selection("報告.docx", false), 0.."報告".len());
        assert_eq!(
            rename_selection("archive.tar.gz", false),
            0.."archive.tar".len()
        );
        assert_eq!(rename_selection(".gitignore", false), 0..10);
        assert_eq!(rename_selection("folder.v2", true), 0..9);
    }

    #[test]
    fn verbatim_paths_keep_names_literal() {
        let v = |s: &str| verbatim(Path::new(s));
        assert_eq!(v(r"C:\Temp\con"), PathBuf::from(r"\\?\C:\Temp\con"));
        assert_eq!(v(r"C:\Temp\x.\y "), PathBuf::from(r"\\?\C:\Temp\x.\y "));
        assert_eq!(v("C:/a/./b/../c"), PathBuf::from(r"\\?\C:\a\c"));
        assert_eq!(v(r"C:\"), PathBuf::from(r"\\?\C:\"));
        assert_eq!(
            v(r"\\server\share\dir\f.txt"),
            PathBuf::from(r"\\?\UNC\server\share\dir\f.txt")
        );
        // Already verbatim, relative or drive-relative: unchanged.
        assert_eq!(v(r"\\?\C:\a"), PathBuf::from(r"\\?\C:\a"));
        assert_eq!(v(r"rel\a"), PathBuf::from(r"rel\a"));
        assert_eq!(v("C:rel"), PathBuf::from("C:rel"));
        // And back.
        for plain in [r"C:\Temp\con", r"\\server\share\dir\f.txt", r"rel\a"] {
            assert_eq!(unverbatim(&v(plain)), PathBuf::from(plain));
        }
    }

    /// Paths past `MAX_PATH` keep every character through `verbatim` and back, on a drive and on a
    /// share, and are told apart from those that fit, counted in UTF-16 units (#645).
    #[test]
    fn long_paths_survive_verbatim_and_are_told_apart() {
        let name = "a".repeat(NAME_MAX);
        for root in [r"C:\Users\me\Desktop", r"\\nas\share\deep"] {
            let long = PathBuf::from(root).join(&name).join("abcdefg.zip");
            assert!(over_max_path(&long), "{}", long.display());
            let there = verbatim(&long);
            assert!(there.to_string_lossy().starts_with(r"\\?\"));
            assert_eq!(unverbatim(&there), long);
            assert_eq!(
                unverbatim(&there).extension().and_then(|e| e.to_str()),
                Some("zip"),
                "the extension is still there"
            );
        }
        let fits = |units: usize| PathBuf::from(format!(r"C:\{}", "b".repeat(units - 3)));
        assert!(
            !over_max_path(&fits(MAX_PATH - 1)),
            "259 units and the NUL fit"
        );
        assert!(over_max_path(&fits(MAX_PATH)));
        // Counted in UTF-16 units, not bytes: 200 CJK characters are 600 bytes but fit.
        let cjk = PathBuf::from(format!(r"C:\{}", "報".repeat(200)));
        assert!(!over_max_path(&cjk));
        let emoji = PathBuf::from(format!(r"C:\{}", "😀".repeat(129)));
        assert!(
            over_max_path(&emoji),
            "129 emoji are 258 units, past the limit with C:\\"
        );
    }

    #[test]
    fn keys_fold_every_spelling_of_a_path() {
        for (path, want) in [
            // Drive roots keep their separator; `c:` alone is another place.
            (r"C:\", r"c:\"),
            ("C:/", r"c:\"),
            (r"C:\\", r"c:\"),
            ("C:", "c:"),
            (r"\\?\C:\", r"c:\"),
            (r"\\?\c:", "c:"),
            // Trailing separators, `/`, case.
            (r"C:\Users\Me\", r"c:\users\me"),
            ("C:/Users/Me//", r"c:\users\me"),
            (r"C:\USERS\me", r"c:\users\me"),
            ("D:\\\u{c4}rger", "d:\\\u{e4}rger"),
            // `\\?\` and `\\?\UNC\`, in any case.
            (r"\\?\C:\X", r"c:\x"),
            (r"\\?\UNC\nas\Share\a", r"\\nas\share\a"),
            (r"\\?\unc\nas\share\a", r"\\nas\share\a"),
            // Shares and servers.
            (r"\\NAS\Docs\", r"\\nas\docs"),
            (r"\\NAS", r"\\nas"),
            // Remote URLs: canonical, letter case kept in the path.
            (
                "sftp://Alice@NAS:22/Home/Docs/",
                "sftp://Alice@nas/Home/Docs",
            ),
            (r"sftp:\\nas\Home\Docs", "sftp://nas/Home/Docs"),
            ("https://dav.example.com/", "https://dav.example.com"),
            ("", ""),
        ] {
            assert_eq!(key(Path::new(path)), want, "{path:?}");
        }
    }

    /// A child's key is the key of the joined path, below a drive root too.
    #[test]
    #[cfg(windows)]
    fn a_child_key_is_the_joined_paths() {
        for (folder, name) in [
            (r"C:\Users", "Me"),
            (r"C:\", "Users"),
            (r"\\?\D:\Data", r"Photos\2024"),
        ] {
            let joined = Path::new(folder).join(name);
            assert_eq!(
                child_key(&key(Path::new(folder)), name),
                key(&joined),
                "{joined:?}"
            );
        }
    }

    /// A key keyed again is the same key. (A drive root's key is `c:\`; `c:` is another place,
    /// although the custom names in settings still save a root that way for older versions.)
    #[test]
    fn keys_are_stable() {
        for path in [
            r"C:\Users\Me",
            r"\\?\UNC\nas\share",
            r"Z:\",
            "sftp://nas/Home",
            "D:\\\u{c4}",
        ] {
            let once = key(Path::new(path));
            assert_eq!(key(Path::new(&once)), once, "{path}");
        }
    }

    #[test]
    fn same_ignores_spelling_but_not_names() {
        let same = |a: &str, b: &str| same(Path::new(a), Path::new(b));
        assert!(same(r"C:\Work\", r"c:\WORK"));
        assert!(same("C:/Work/Docs", r"C:\work\docs\"));
        assert!(same(r"\\?\C:\Work", r"c:\work"));
        assert!(same(r"\\?\UNC\nas\d", r"\\NAS\D\"));
        assert!(same("D:\\\u{c4}rger", "d:\\\u{e4}RGER"));
        assert!(same(r"C:\", "c:/"));
        assert!(same("sftp://nas/A/", r"sftp:\\nas\A"));
        assert!(!same(r"C:\Work", r"C:\Work2"));
        assert!(!same(r"C:\Work", r"C:\Work\Docs"));
        assert!(!same(r"C:\", "C:"), "`C:` is the current folder on C:");
        assert!(
            !same("sftp://nas/A", "sftp://nas/a"),
            "servers may tell case apart"
        );
        assert!(!same("sftp://nas/A", "sftp://nas:2222/A"));
    }

    #[test]
    fn within_takes_whole_names() {
        let within = |a: &str, b: &str| is_within(Path::new(a), Path::new(b));
        assert!(within(r"C:\t\Folder\x.txt", r"c:\t\folder"));
        assert!(within("C:/t/folder/", r"C:\t\Folder"));
        assert!(within(r"C:\t\a", r"C:\t\a"));
        assert!(within(r"\\?\C:\t\a\b", r"C:\T\A\"));
        assert!(within(r"C:\x", r"C:\"));
        assert!(within(r"C:\x", "c:/"));
        assert!(within(r"\\nas\share\a", r"\\NAS\Share"));
        assert!(within(r"\\?\UNC\nas\share\a", r"\\nas\share"));
        assert!(within("D:\\\u{c4}rger\\x", "d:\\\u{e4}rger"));
        assert!(within("sftp://nas/a/b", "sftp://nas/a"));
        assert!(within("sftp://nas/a", "sftp://nas"));
        // Siblings sharing a prefix.
        assert!(!within(r"C:\t\Folder2\x", r"C:\t\Folder"));
        assert!(!within(r"C:\ab", r"C:\a"));
        assert!(!within(r"\\nas\share2", r"\\nas\share"));
        assert!(!within("sftp://nas/ab", "sftp://nas/a"));
        assert!(!within("sftp://nas2/a", "sftp://nas"));
        // Above, beside, nowhere.
        assert!(!within(r"C:\t", r"C:\t\Folder"));
        assert!(!within(r"D:\t", r"C:\t"));
        assert!(!within("sftp://nas/A/b", "sftp://nas/a"));
        assert!(!within(r"C:\x", ""));
        assert!(!within("", ""));
    }

    #[test]
    fn names_the_shell_cannot_handle() {
        for name in ["x.", "y ", "con", "NUL", "aux.txt", "com1"] {
            assert!(shell_unsafe_name(name), "{name}");
        }
        for name in ["a.txt", ".gitignore", "console", "x.y"] {
            assert!(!shell_unsafe_name(name), "{name}");
        }
    }
}

/// The same on systems with one kind of slash (the tests above are Windows' paths).
#[cfg(all(test, not(windows)))]
mod unix_tests {
    use std::path::{Path, PathBuf};

    use super::{breadcrumbs, resolve_input};

    #[test]
    fn crumbs_start_at_the_file_system_root() {
        let c = breadcrumbs(Path::new("/home/me"));
        assert_eq!(
            c,
            [
                ("/".to_string(), PathBuf::from("/")),
                ("home".to_string(), PathBuf::from("/home")),
                ("me".to_string(), PathBuf::from("/home/me")),
            ]
        );
    }

    /// Typed paths keep their slashes; a backslash is part of a name.
    #[test]
    fn typed_paths_resolve_as_unix_paths() {
        let cur = Path::new("/home/me");
        let at = |input| resolve_input(cur, input);
        assert_eq!(at("/etc"), Some(PathBuf::from("/etc")));
        assert_eq!(at(" \"/mnt/a b\" "), Some(PathBuf::from("/mnt/a b")));
        assert_eq!(
            at("Music/../.cache"),
            Some(PathBuf::from("/home/me/.cache"))
        );
        assert_eq!(at("../.."), Some(PathBuf::from("/")));
        assert_eq!(at(r"a\b"), Some(PathBuf::from(r"/home/me/a\b")));
    }
}
