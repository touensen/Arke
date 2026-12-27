// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Open folders in Arke": which File Explorer windows Arke takes over, and the bookkeeping for the
//! ones it must leave alone.
//!
//! The shell side (watching new Explorer windows, reading where they are, closing them) lives in
//! arke-platform's `windows/takeover.rs`; this module only decides from strings, so it can be
//! tested anywhere:
//! from the folder a window shows ([`classify`]) and, before any window exists, from the command
//! line of File Explorer's launcher ([`parse_explorer_args`], [`launch_target`]), with the same
//! answers.
//!
//! Only plain file-system folders Arke can list are taken over (local, mapped, UNC shares,
//! `\\wsl$`), archives it reads that Explorer shows as folders, plus Home / This PC / Quick access
//! (Arke's Home page) and the Recycle Bin. Everything else stays in Explorer: Control Panel,
//! network neighbourhood, phones, cabinets, search results, libraries and any other shell
//! namespace.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::archive_path::ArchivePath;

/// Where a taken-over Explorer window should open in Arke.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A file-system folder.
    Folder(PathBuf),
    /// Home, This PC or Quick access: Arke's Home page.
    Home,
    /// The Recycle Bin page.
    RecycleBin,
}

/// Shell attributes of the folder an Explorer window shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShellAttrs {
    /// `SFGAO_FILESYSTEM`: a real file-system location.
    pub filesystem: bool,
    /// `SFGAO_STREAM`: backed by a file, e.g. a .zip shown as a folder.
    pub stream: bool,
}

/// Home (Windows 11).
const HOME: &str = "::{F874310E-B6B7-47DC-BC84-B9E6B38F5903}";
/// Quick access (Windows 10).
const QUICK_ACCESS: &str = "::{679F85CB-0220-4080-B29B-5540CC05AAB6}";
/// This PC.
const THIS_PC: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
/// Recycle Bin.
const RECYCLE_BIN: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";

/// Files Explorer shows as folders. Told by name alone: a path through one is none on the disk.
const ARCHIVE_EXTENSIONS: &[&str] = &["zip", "cab"];

/// Decides what to do with an Explorer window showing `parsing_name` (the folder's
/// desktop-absolute parsing name). `None` leaves the window to Explorer.
pub fn classify(parsing_name: &str, attrs: ShellAttrs) -> Option<Target> {
    let name = parsing_name.trim();
    if name.starts_with("::") {
        // Only a bare namespace root; anything below one (devices, Control Panel pages) stays.
        let root = name.trim_end_matches('\\');
        return if root.eq_ignore_ascii_case(HOME)
            || root.eq_ignore_ascii_case(QUICK_ACCESS)
            || root.eq_ignore_ascii_case(THIS_PC)
        {
            Some(Target::Home)
        } else if root.eq_ignore_ascii_case(RECYCLE_BIN) {
            Some(Target::RecycleBin)
        } else {
            None
        };
    }
    if !is_listable_path(name) {
        return None;
    }
    // A saved search (Phone Link's `Saved Searches`, say) is a query the shell runs: it has no
    // folder Arke could list, so its window stays in Explorer.
    if crate::path::is_saved_search(Path::new(name)) {
        return None;
    }
    // An archive as a folder (a file), or a folder in one (nothing on the disk).
    if !attrs.filesystem || attrs.stream {
        return place_in_archive(name).map(Target::Folder);
    }
    if inside_archive(name) {
        return None;
    }
    Some(Target::Folder(PathBuf::from(name)))
}

/// The place in an archive that Explorer's parsing name `name` means, `C:\d\pack.zip\photos`, when
/// it leads through a file Arke reads as one. The last such name is it: Explorer doesn't go into an
/// archive in another, and a folder on the way may be called like one.
fn place_in_archive(name: &str) -> Option<PathBuf> {
    let ends = name.rmatch_indices('\\').map(|(at, _)| at);
    let end = std::iter::once(name.len()).chain(ends).find(|end| {
        let file = name[..*end].rsplit('\\').next().unwrap_or_default();
        crate::archive::archive_kind(file).is_some()
    })?;
    let place = ArchivePath::new(Path::new(&name[..end]), &name[end..])?;
    Some(place.to_path())
}

/// The classes of archives File Explorer shows as folders itself (`.zip`, and on Windows 11 the
/// other formats). Both run `explorer.exe`; the names are for a Windows that says no program for
/// them.
const FOLDER_CLASSES: &[&str] = &["CompressedFolder", "ArchiveFolder"];

/// Whether what Windows says of an archive type's default, its class and program, is File Explorer
/// or nothing at all: then a double click goes into the archive. `OpenWith.exe` is what Windows
/// runs for a type nothing is chosen for. A class without a program is an app's, packaged ones
/// have none.
pub fn archive_opens_as_folder(class: Option<&str>, program: Option<&Path>) -> bool {
    let Some(program) = program else {
        return class.is_none_or(|class| {
            FOLDER_CLASSES
                .iter()
                .any(|folder| folder.eq_ignore_ascii_case(class))
        });
    };
    let name = program.to_string_lossy();
    let name = name.rsplit(['\\', '/']).next().unwrap_or_default();
    ["explorer.exe", "openwith.exe"]
        .iter()
        .any(|shell| shell.eq_ignore_ascii_case(name))
}

/// Whether `name` leads through a file Explorer or Arke shows as a folder, as far as names say.
/// Only the folder itself tells then: a window known by its URL alone has to be looked at again.
pub fn may_be_in_archive(name: &str) -> bool {
    inside_archive(name) || through_archive(name)
}

/// Whether a name in the path `name` is one of an archive Arke reads.
fn through_archive(name: &str) -> bool {
    name.split('\\')
        .any(|part| crate::archive::archive_kind(part).is_some())
}

/// What `arke.exe <argument>` does when the shell starts it as the folder handler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// Arke shows it.
    Arke(Target),
    /// Arke can't: `explorer.exe` is started with this argument (which bypasses the folder verb,
    /// so nothing loops).
    Explorer(String),
}

/// Decides, before anything is initialized, where a folder argument goes. The shell passes `%1` for
/// every folder it opens, virtual ones included (`::{CLSID}` for Control Panel, This PC, ...).
/// Home, This PC, Quick access, the Recycle Bin and listable paths stay; Control Panel, search
/// folders, URLs, device paths, cabinets and every other namespace go to Explorer. Plain relative
/// paths (typed on a command line) are left to Arke. Uses [`classify`], so the Explorer window the
/// watcher sees for such a target is one it leaves alone, too.
pub fn route_argument(arg: &str) -> Route {
    let arg = arg.trim().trim_matches('"');
    let lower = arg.to_ascii_lowercase();
    let parsing = if let Some(rest) = lower.strip_prefix("shell:") {
        match rest {
            "recyclebinfolder" => return Route::Arke(Target::RecycleBin),
            "mycomputerfolder" | "homefolder" => return Route::Arke(Target::Home),
            // `shell:::{CLSID}`
            _ if rest.starts_with("::{") => &arg["shell:".len()..],
            _ => return Route::Explorer(arg.to_owned()),
        }
    } else {
        arg
    };
    if parsing.starts_with("::") {
        return classify(parsing, ShellAttrs::default())
            .map_or_else(|| Route::Explorer(format!("shell:{parsing}")), Route::Arke);
    }
    let bytes = parsing.as_bytes();
    let absolute = (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || parsing.starts_with(r"\\");
    if absolute {
        let attrs = ShellAttrs {
            filesystem: true,
            stream: false,
        };
        // Git Bash and friends pass `E:/notes`; the rest of Arke (and Explorer) want backslashes.
        // UNC paths are left alone.
        let drive = !parsing.starts_with(r"\\");
        // A bare `\\server` (Win+R `\\192.168.1.5`): Arke lists its shares (#676). Only here: an
        // Explorer window showing one is still left to Explorer ([`classify`]).
        if let Some(server) = bare_server(parsing) {
            return Route::Arke(Target::Folder(PathBuf::from(format!(r"\\{server}"))));
        }
        let parsing = if drive && parsing.contains('/') {
            std::borrow::Cow::Owned(parsing.replace('/', "\\"))
        } else {
            std::borrow::Cow::Borrowed(parsing)
        };
        // An archive Arke was asked to open (a type that opens with Arke, #1063), or a folder in
        // one: Arke looks whether it is a file.
        if is_listable_path(&parsing) && through_archive(&parsing) {
            return Route::Arke(Target::Folder(PathBuf::from(&*parsing)));
        }
        return classify(&parsing, attrs)
            .map_or_else(|| Route::Explorer(parsing.to_string()), Route::Arke);
    }
    // A place in an archive as Arke writes it (a new window of its own): nothing else knows it.
    if crate::archive_path::in_archive(Path::new(parsing)) {
        let place = crate::site::canonical(PathBuf::from(parsing));
        return Route::Arke(Target::Folder(place));
    }
    // `search-ms:...`, `ftp://...`, `ms-settings:`: a scheme, not a relative path.
    let scheme = parsing.split_once(':').is_some_and(|(s, _)| {
        s.len() > 1 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    });
    if scheme {
        return Route::Explorer(parsing.to_owned());
    }
    Route::Arke(Target::Folder(PathBuf::from(parsing)))
}

/// What `arke <uri>` does with a URI a Linux desktop hands its file manager (GIO's names for
/// places, through the desktop entry's `%U`) that Arke shows itself: `trash:` is the Recycle Bin
/// page, and a server Arke connects to (`sftp://`, `ssh://`, `ftp://`, WebDAV's `dav://`,
/// `davs://`) is opened as a remote folder. `None` for anything else (`file://` is a path before it gets here;
/// `smb://`, `network:///`, `http://` and the like go to [`route_argument`]).
pub fn route_desktop_uri(arg: &str) -> Option<Route> {
    let arg = arg.trim();
    let (scheme, _) = arg.split_once(':')?;
    match scheme.to_ascii_lowercase().as_str() {
        "trash" => Some(Route::Arke(Target::RecycleBin)),
        // A URI's `%20`s decoded, in Arke's own spelling.
        "sftp" | "ssh" | "ftp" | "dav" | "davs" | "webdav" | "webdavs" => {
            crate::remote::RemoteUrl::parse_input(arg)
                .map(|url| Route::Arke(Target::Folder(PathBuf::from(url.to_string()))))
        }
        _ => None,
    }
}

/// The server's name in a bare `\\server` (or `\\server\`); `None` for anything else, device paths
/// (`\\?\`, `\\.\`) included.
fn bare_server(name: &str) -> Option<&str> {
    let server = name.strip_prefix(r"\\")?.trim_end_matches('\\');
    (!server.is_empty() && !server.contains(['\\', '/']) && !matches!(server, "?" | "."))
        .then_some(server)
}

/// `X:\...` or `\\server\share\...`; not device paths (`\\?\`, `\\.\`) or a bare `\\server`.
fn is_listable_path(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return bytes.len() == 2 || bytes[2] == b'\\';
    }
    let Some(rest) = name.strip_prefix(r"\\") else {
        return false;
    };
    if rest.starts_with('?') || rest.starts_with('.') {
        return false;
    }
    let mut parts = rest.split('\\');
    let server = parts.next().unwrap_or_default();
    let share = parts.next().unwrap_or_default();
    !server.is_empty() && !share.is_empty()
}

fn inside_archive(name: &str) -> bool {
    name.split('\\').any(|component| {
        Path::new(component)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| ARCHIVE_EXTENSIONS.iter().any(|a| a.eq_ignore_ascii_case(e)))
    })
}

/// Whether the window watcher moves an Explorer window showing `target` to Arke. A window that opens
/// at Home or This PC is File Explorer started on purpose (taskbar, Start, `explorer.exe`), so it
/// stays; Win+E reaches Arke through the folder handler instead. Folders and the Recycle Bin, which
/// some program asked Explorer to show, are moved.
pub const fn watcher_takes(target: &Target) -> bool {
    !matches!(target, Target::Home)
}

/// What `explorer.exe <arguments>` asks File Explorer to show (#285: read from the launcher process
/// before it hands the request to the shell).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplorerLaunch {
    /// The folder the window opens on: an absolute path or a `::{CLSID}` parsing name.
    pub location: String,
    /// The item `/select,` picks in that folder (a name directly in it).
    pub select: Option<String>,
}

/// The arguments of a command line: everything after the program name, which may be quoted (the
/// way `CommandLineToArgvW` reads the first argument).
pub fn command_line_arguments(command_line: &str) -> &str {
    let line = command_line.trim_start();
    let rest = if let Some(quoted) = line.strip_prefix('"') {
        quoted.find('"').map_or("", |end| &quoted[end + 1..])
    } else {
        line.find(char::is_whitespace)
            .map_or("", |end| &line[end..])
    };
    rest.trim()
}

/// Reads `explorer.exe`'s arguments as File Explorer does: switches and objects separated by commas
/// or spaces, quotes keeping both inside a path. Understood: one object (an absolute path,
/// `::{CLSID}`, `shell:::{CLSID}`, `shell:RecycleBinFolder`, `shell:MyComputerFolder`), given
/// plainly, after `/root,` or after `/select,` (which opens the parent and selects the item);
/// `/n`, `/e` and `/separate` change nothing about where. Anything else (no object, relative
/// paths, other `shell:` names, `/idlist`, `/factory`, `-Embedding`, more than one object) is
/// `None`: left to the window watcher.
pub fn parse_explorer_args(args: &str) -> Option<ExplorerLaunch> {
    let mut object: Option<String> = None;
    let mut select = false;
    let mut tokens = explorer_tokens(args)?.into_iter();
    while let Some(token) = tokens.next() {
        let lower = token.to_ascii_lowercase();
        match lower.as_str() {
            "/n" | "/e" | "/separate" => {}
            "/select" | "/root" => {
                let value = tokens.next()?;
                if object.is_some() {
                    return None;
                }
                select = lower == "/select";
                object = Some(value);
            }
            _ if token.starts_with(['/', '-']) => return None,
            _ => {
                if object.is_some() {
                    return None;
                }
                object = Some(token);
            }
        }
    }
    let object = object?;
    // A `file:` URI is read only after `/select,`: that is what programs hand over, and what the
    // window watcher can't recover (it opens the folder but doesn't know the item).
    let uri_path = if select { file_uri_path(&object) } else { None };
    let location = explorer_location(uri_path.as_deref().unwrap_or(&object))?;
    if !select {
        return Some(ExplorerLaunch {
            location,
            select: None,
        });
    }
    if location.starts_with("::") {
        return None;
    }
    // Selecting a drive shows This PC, which the watcher leaves alone anyway.
    let (parent, name) = location.rsplit_once('\\')?;
    if name.is_empty() {
        return None;
    }
    let parent = if parent.len() == 2 && parent.ends_with(':') {
        format!("{parent}\\")
    } else {
        parent.to_owned()
    };
    Some(ExplorerLaunch {
        location: parent,
        select: Some(name.to_owned()),
    })
}

/// The path a `file:` URI names, spelled the way Explorer reads it (`file:///D:/a%20b` is
/// `D:\a b`, `file://nas/share/x` is `\\nas\share\x`). Explorer accepts these as objects, so the
/// launch is understood the same way as for a plain path. `None` when `object` is not a `file:` URI
/// or is not one whose path is certain: a query or fragment, bad percent escapes, bytes that are not
/// UTF-8, control characters.
fn file_uri_path(object: &str) -> Option<String> {
    let scheme = object.get(..5)?;
    if !scheme.eq_ignore_ascii_case("file:") {
        return None;
    }
    let rest = object[5..].strip_prefix("//")?;
    if rest.contains(['?', '#']) {
        return None;
    }
    // `file:///D:/x` has an empty host; `file://nas/share/x` names the server.
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    // Separators are turned before decoding, so an encoded `%2F` stays a `/` that
    // `explorer_location` refuses.
    let path = percent_decode(&path.replace('/', "\\"))?;
    if path.chars().any(char::is_control) {
        return None;
    }
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        // `\D:\x`: the slash before the drive letter goes.
        return Some(path.strip_prefix('\\').unwrap_or(&path).to_owned());
    }
    Some(format!(r"\\{}{path}", percent_decode(host)?))
}

/// Decodes `%XX` escapes as UTF-8. `None` for a stray `%` or bytes that are not UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    if !text.contains('%') {
        return Some(text.to_owned());
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            // `from_str_radix` would take `+1`.
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Splits at commas and whitespace outside quotes; quotes are dropped, empty tokens skipped.
/// `None` for an unclosed quote.
fn explorer_tokens(args: &str) -> Option<Vec<String>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in args.chars() {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => tokens.push(std::mem::take(&mut current)),
            c if c.is_whitespace() && !quoted => tokens.push(std::mem::take(&mut current)),
            c => current.push(c),
        }
    }
    if quoted {
        return None;
    }
    tokens.push(current);
    tokens.retain(|t| !t.is_empty());
    Some(tokens)
}

/// The parsing name Explorer's window will show for one object, when that is certain from the text
/// alone: absolute paths (trailing separators dropped, `.`/`..` and `/` refused) and the shell
/// names Arke knows.
fn explorer_location(object: &str) -> Option<String> {
    let lower = object.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("shell:") {
        return match rest {
            "recyclebinfolder" => Some(RECYCLE_BIN.to_owned()),
            "mycomputerfolder" => Some(THIS_PC.to_owned()),
            _ if rest.starts_with("::{") => Some(object["shell:".len()..].to_owned()),
            _ => None,
        };
    }
    if object.starts_with("::") {
        return Some(object.to_owned());
    }
    let bytes = object.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if !(drive || object.starts_with(r"\\")) || object.contains('/') {
        return None;
    }
    if object.split('\\').any(|part| part == "." || part == "..") {
        return None;
    }
    let trimmed = object.trim_end_matches('\\');
    if drive && trimmed.len() == 2 {
        return Some(format!("{trimmed}\\"));
    }
    if trimmed.len() < 3 {
        return None;
    }
    // After `X:` or `\\`. Explorer would show a different spelling than the text for empty parts
    // (`C:\\a`), names Windows trims (`a.`, `a `), streams and device paths (`a::$DATA`,
    // `\\?\C:`); a `name.{CLSID}` folder shows a shell namespace instead of its files. The tab the
    // early path opens is matched to a late window by spelling, so these are left to the watcher,
    // which reads the real folder.
    let body = &trimmed[2..];
    // `C:dir` is relative to the launcher's current folder on C:.
    if (drive && !body.starts_with('\\'))
        || body.contains(r"\\")
        || body.contains(':')
        || body
            .split('\\')
            .any(|part| part.ends_with(['.', ' ']) || (part.ends_with('}') && part.contains(".{")))
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// What a path is, as far as the caller looked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnDisk {
    /// A folder.
    Folder,
    /// A file (Explorer opens it in its program, or shows a .zip as a folder).
    File,
    /// Not looked at: a network location (`\\server\share\...`, `\\wsl$\...`, a mapped drive),
    /// whose server could keep the caller waiting longer than File Explorer's launcher takes to
    /// hand over. Taken as a folder; Arke checks it after the launcher is ended and gives it back to
    /// File Explorer if it is not one ([`Launched::unchecked`]).
    Network,
    /// Missing, or not looked at for another reason (a drive type that isn't a local disk or a
    /// network drive, such as a CD drive or an unassigned letter).
    Unknown,
}

/// What the early path takes from File Explorer's launcher ([`launch_target`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launched {
    /// Where the window would open.
    pub target: Target,
    /// The folder is on the network and was not looked at ([`OnDisk::Network`]): Arke checks it
    /// first and gives it back to File Explorer when it can't show it.
    pub unchecked: bool,
}

/// The target Arke would take from the window `launch` is about to open: the same answer
/// [`classify`] gives for that window. A folder must be one on disk (a file such as a .zip shown as
/// a folder is a stream, left alone); a `/select,` item must exist (Explorer opens its default
/// folder otherwise). `on_disk` is asked only for paths [`classify`] could take. A network folder
/// ([`OnDisk::Network`]) is taken without looking, its `/select,` item too, and comes back marked
/// [`Launched::unchecked`].
pub fn launch_target(
    launch: &ExplorerLaunch,
    on_disk: impl Fn(&Path) -> OnDisk,
) -> Option<Launched> {
    if launch.location.starts_with("::") {
        return if launch.select.is_some() {
            None
        } else {
            classify(&launch.location, ShellAttrs::default()).map(|target| Launched {
                target,
                unchecked: false,
            })
        };
    }
    let fs = ShellAttrs {
        filesystem: true,
        stream: false,
    };
    let target = classify(&launch.location, fs)?;
    match on_disk(Path::new(&launch.location)) {
        OnDisk::Network => {
            return Some(Launched {
                target,
                unchecked: true,
            });
        }
        OnDisk::Folder => {}
        OnDisk::File | OnDisk::Unknown => return None,
    }
    if let Some(name) = &launch.select
        && on_disk(Path::new(&launch.location).join(name).as_path()) == OnDisk::Unknown
    {
        return None;
    }
    Some(Launched {
        target,
        unchecked: false,
    })
}

/// A process as the early path (#285) tells them apart: its id and when it started (100 ns ticks
/// since 1601, as `GetProcessTimes` gives it), since a later process may get the same id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessKey {
    /// The process id.
    pub pid: u32,
    /// When it started; `None` when that wasn't read (it isn't File Explorer, or can't be opened).
    pub created: Option<u64>,
}

/// Size at which [`Judged`] looks for processes that ended but were not removed with
/// [`Judged::forget`] (a safety net: normally each goes the moment it ends).
pub const JUDGED_BOUND: usize = 64;

/// The processes the early path has judged (#285). Each is judged once, at the first window of it
/// that shows up, and never again while it runs, however many windows it makes later: one that was
/// left alone (Shift held, Arke's own, a `/separate` window) stays alone. `P` is what the caller
/// keeps for each, normally an open handle, which also keeps the id from going to another process
/// while it is noted: so on the hot path a process is found by id alone. The caller removes a
/// process when it ends ([`Self::forget`]); one whose end it couldn't learn of is dropped when the
/// list reaches its bound.
#[derive(Debug)]
pub struct Judged<P> {
    entries: Vec<(ProcessKey, P)>,
    bound: usize,
}

impl<P> Default for Judged<P> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            bound: JUDGED_BOUND,
        }
    }
}

impl<P> Judged<P> {
    /// Whether the process with id `pid` was judged already. No allocation, no system call.
    pub fn contains(&self, pid: u32) -> bool {
        self.entries.iter().any(|(key, _)| key.pid == pid)
    }

    /// The key noted for `pid`.
    pub fn key(&self, pid: u32) -> Option<ProcessKey> {
        self.entries
            .iter()
            .find(|(key, _)| key.pid == pid)
            .map(|(key, _)| *key)
    }

    /// Notes a judged process. When the list has reached its bound, first drops the processes
    /// `ended` says are gone, and the bound grows with the ones still running. A process noted
    /// with the id of one still in the list (it ended and the id was reused) replaces it.
    pub fn note(&mut self, key: ProcessKey, process: P, ended: impl Fn(&ProcessKey, &P) -> bool) {
        if self.entries.len() >= self.bound {
            self.entries.retain(|(k, p)| !ended(k, p));
            self.bound = (self.entries.len() * 2).max(JUDGED_BOUND);
        }
        self.entries.retain(|(noted, _)| noted.pid != key.pid);
        self.entries.push((key, process));
    }

    /// Removes and returns the first process `which` picks (one that ended); `None` when it is no
    /// longer noted (dropped or replaced already).
    pub fn forget(&mut self, which: impl Fn(&ProcessKey, &P) -> bool) -> Option<(ProcessKey, P)> {
        let ix = self.entries.iter().position(|(k, p)| which(k, p))?;
        Some(self.entries.remove(ix))
    }

    /// Number of processes noted.
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether none are noted.
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Whether a process that started at `created` came after the early path's hook was set at
/// `hooked` (same clock): File Explorer processes that were running before are never ended, whatever
/// their command line says (#285).
pub const fn started_after(created: u64, hooked: u64) -> bool {
    created > hooked
}

/// What Arke could not open after the early path ended its launcher, and gave back to File Explorer
/// (#285). The launcher that reopens each is left alone once, so a folder Arke keeps failing on
/// can't go round in a loop; the next launcher for that target uses the mark up.
#[derive(Debug, Default)]
pub struct GivenBack {
    targets: Vec<Target>,
}

impl GivenBack {
    /// Notes that `target` went back to File Explorer.
    pub fn add(&mut self, target: Target) {
        self.targets.push(target);
    }

    /// Whether a launcher for `target` is one Arke started to give it back; uses up the mark.
    pub fn take(&mut self, target: &Target) -> bool {
        let Some(ix) = self.targets.iter().position(|t| same_target(t, target)) else {
            return false;
        };
        self.targets.remove(ix);
        true
    }
}

fn same_target(a: &Target, b: &Target) -> bool {
    match (a, b) {
        (Target::Folder(a), Target::Folder(b)) => crate::path::same(a, b),
        (a, b) => a == b,
    }
}

/// Test-only restriction (`ARKE_TAKEOVER_TEST_ROOT`): with a root set, only folders inside it are
/// taken over, so live checks never touch the tester's own Explorer windows.
pub fn allowed_by_test_root(target: &Target, root: Option<&Path>) -> bool {
    match (root, target) {
        (None, _) => true,
        (Some(root), Target::Folder(path)) => crate::path::is_within(path, root),
        (Some(_), _) => false,
    }
}

/// Names of the selected items that sit directly in `folder` (what Arke can select there).
/// `items` are full parsing names; anything elsewhere is dropped, duplicates once.
pub fn selected_names(folder: &Path, items: &[String]) -> Vec<String> {
    // In an archive Explorer names them as the path bar does, `C:\d\pack.zip\photos\a.jpg`.
    let folder = &crate::path::shown(folder);
    let mut names: Vec<String> = Vec::new();
    for item in items {
        let item = Path::new(item);
        let (Some(parent), Some(name)) = (item.parent(), item.file_name()) else {
            continue;
        };
        if !crate::path::same(parent, folder) {
            continue;
        }
        let name = name.to_string_lossy().into_owned();
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    }
    names
}

/// How long a "leave this one to Explorer" mark stays valid.
pub const BYPASS_TTL: Duration = Duration::from_secs(10);

/// Folders Arke itself just handed to Explorer ("Show in File Explorer"): the next Explorer window
/// on each is left alone once, within [`BYPASS_TTL`].
#[derive(Debug, Default)]
pub struct Bypass {
    entries: Vec<(PathBuf, Instant)>,
}

impl Bypass {
    /// Marks the folder Explorer will show for `path`: the parent when Explorer selects `path`,
    /// otherwise `path` itself.
    pub fn add(&mut self, path: &Path, select: bool, now: Instant) {
        let folder = if select {
            path.parent().unwrap_or(path)
        } else {
            path
        };
        self.prune(now);
        self.entries.push((folder.to_path_buf(), now + BYPASS_TTL));
    }

    /// Whether an Explorer window on `location` should be left alone; uses up the mark.
    pub fn take(&mut self, location: &Path, now: Instant) -> bool {
        self.prune(now);
        let Some(ix) = self
            .entries
            .iter()
            .position(|(folder, _)| crate::path::same(folder, location))
        else {
            return false;
        };
        self.entries.remove(ix);
        true
    }

    /// Whether there is a live mark for `location`, without using it up (the early path looks; the
    /// watcher, which sees the window Arke asked for, takes it).
    pub fn holds(&self, location: &Path, now: Instant) -> bool {
        self.entries
            .iter()
            .any(|(folder, until)| *until > now && crate::path::same(folder, location))
    }

    /// Number of live marks.
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are no marks.
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn prune(&mut self, now: Instant) {
        self.entries.retain(|(_, until)| *until > now);
    }
}

/// How long a drive Arke handed to File Explorer stays with it after the last request for a folder
/// on it (#470).
pub const HANDOFF_TTL: Duration = Duration::from_mins(10);

/// Drives Arke handed to File Explorer, a blank disc to burn (#470): every request for a folder on
/// one is left to File Explorer while the mark lasts, so the windows Explorer opens on it while
/// it burns (after preparing the disc, say) aren't taken back. Each request seen keeps the drive
/// handed over for another [`HANDOFF_TTL`].
#[derive(Debug, Default)]
pub struct DriveHandoff {
    roots: Vec<(PathBuf, Instant)>,
}

impl DriveHandoff {
    /// Hands the drive at `root` to File Explorer.
    pub fn add(&mut self, root: &Path, now: Instant) {
        self.prune(now);
        self.roots.retain(|(r, _)| !crate::path::same(r, root));
        self.roots.push((root.to_path_buf(), now + HANDOFF_TTL));
    }

    /// Whether `location` is on a drive handed to File Explorer; if so, the drive stays handed
    /// over for another [`HANDOFF_TTL`].
    pub fn covers(&mut self, location: &Path, now: Instant) -> bool {
        self.prune(now);
        let at = crate::path::key(location);
        let Some(entry) = self
            .roots
            .iter_mut()
            .find(|(root, _)| at.starts_with(&crate::path::key(root)))
        else {
            return false;
        };
        entry.1 = now + HANDOFF_TTL;
        true
    }

    fn prune(&mut self, now: Instant) {
        self.roots.retain(|(_, until)| *until > now);
    }
}

/// How many times the same request may come within [`REPEAT_WINDOW`] before Arke stops acting on
/// it (#913): something Arke hands to the shell that the shell hands straight back to Arke would
/// otherwise go round for ever, a window each time.
pub const REPEAT_LIMIT: usize = 4;

/// See [`REPEAT_LIMIT`].
pub const REPEAT_WINDOW: Duration = Duration::from_secs(5);

/// What [`Repeats::note`] says about a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repeat {
    /// Act on it.
    Go,
    /// It came more than [`REPEAT_LIMIT`] times within [`REPEAT_WINDOW`]: leave it alone.
    Stop {
        /// The first refusal since it started coming back: the one to log.
        first: bool,
    },
}

/// The requests of the last [`REPEAT_WINDOW`] for each target, to stop a loop between Arke and the
/// shell ([`REPEAT_LIMIT`]). Times are milliseconds of a clock the caller picks (Unix time when
/// several processes share the record, [`Self::to_text`]); one that goes back drops what came
/// "later". Targets compare without case and without trailing separators.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Repeats {
    /// Each request: its target's key and when it came, oldest first.
    seen: Vec<(String, u64)>,
    /// Targets refused since they started coming back (logged once).
    stopped: Vec<String>,
}

impl Repeats {
    /// Notes a request for `target` at `now_ms` and says whether to act on it. A target that was
    /// stopped goes again once it has not come for [`REPEAT_WINDOW`].
    pub fn note(&mut self, target: &str, now_ms: u64) -> Repeat {
        let window = u64::try_from(REPEAT_WINDOW.as_millis()).unwrap_or(u64::MAX);
        let key = repeat_key(target);
        self.seen
            .retain(|(_, at)| *at <= now_ms && now_ms - *at < window);
        let seen = &self.seen;
        self.stopped
            .retain(|key| seen.iter().any(|(k, _)| k == key));
        let before = self.seen.iter().filter(|(k, _)| *k == key).count();
        self.seen.push((key.clone(), now_ms));
        if before < REPEAT_LIMIT {
            return Repeat::Go;
        }
        let first = !self.stopped.contains(&key);
        if first {
            self.stopped.push(key);
        }
        Repeat::Stop { first }
    }

    /// The record as text, for processes that each live too briefly to keep it (the folder
    /// handler's `arke.exe`): one line per request, `<ms>\t<target>`, and `!\t<target>` for each
    /// target stopped.
    pub fn to_text(&self) -> String {
        let seen = self.seen.iter().map(|(key, at)| format!("{at}\t{key}\n"));
        let stopped = self.stopped.iter().map(|key| format!("!\t{key}\n"));
        seen.chain(stopped).collect()
    }

    /// Reads [`Self::to_text`]'s text; lines it doesn't understand (a write another process cut
    /// short) are skipped.
    pub fn from_text(text: &str) -> Self {
        let mut repeats = Self::default();
        for line in text.lines() {
            let Some((head, key)) = line.split_once('\t') else {
                continue;
            };
            if key.is_empty() {
                continue;
            }
            if head == "!" {
                repeats.stopped.push(key.to_owned());
            } else if let Ok(at) = head.parse::<u64>() {
                repeats.seen.push((key.to_owned(), at));
            }
        }
        repeats
    }
}

/// How [`Repeats`] names a target: trimmed, without trailing separators, in lowercase, on one
/// line.
fn repeat_key(target: &str) -> String {
    target
        .trim()
        .trim_end_matches(['\\', '/'])
        .to_lowercase()
        .replace(['\t', '\r', '\n'], " ")
}

/// The text [`Repeats`] counts a [`Target`] by.
pub fn target_key(target: &Target) -> String {
    match target {
        Target::Folder(path) => path.to_string_lossy().into_owned(),
        Target::Home => HOME.to_owned(),
        Target::RecycleBin => RECYCLE_BIN.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The desktop's URIs for places Arke shows open there; the rest are left to the other rules.
    #[test]
    fn desktop_uris_of_arke_s_places_open_in_arke() {
        assert_eq!(
            route_desktop_uri("trash:///"),
            Some(Route::Arke(Target::RecycleBin))
        );
        assert_eq!(
            route_desktop_uri("TRASH:"),
            Some(Route::Arke(Target::RecycleBin))
        );
        assert_eq!(
            route_desktop_uri("sftp://me@nas:2222/srv/My%20Docs/"),
            Some(Route::Arke(Target::Folder(PathBuf::from(
                "sftp://me@nas:2222/srv/My Docs"
            ))))
        );
        assert_eq!(
            route_desktop_uri("davs://cloud.example.com/remote.php/dav"),
            Some(Route::Arke(Target::Folder(PathBuf::from(
                "https://cloud.example.com/remote.php/dav"
            ))))
        );
        assert_eq!(
            route_desktop_uri("ftp://nas/pub/My%20Files/"),
            Some(Route::Arke(Target::Folder(PathBuf::from(
                "ftp://nas/pub/My Files"
            ))))
        );
        for other in [
            "smb://server/share",
            "network:///",
            "https://example.com",
            "mtp://Pixel/",
            "sftp://",
            "/home/me",
            "notes",
        ] {
            assert_eq!(route_desktop_uri(other), None, "{other}");
        }
    }

    /// #470: a drive handed to File Explorer covers its root and every folder on it, not other
    /// drives; each request keeps it handed over, and it lapses after [`HANDOFF_TTL`] without one.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_drive_handed_to_explorer_covers_its_folders_while_used() {
        let mut handoff = DriveHandoff::default();
        let t0 = Instant::now();
        handoff.add(Path::new(r"E:\"), t0);
        assert!(handoff.covers(Path::new(r"E:\"), t0));
        assert!(handoff.covers(Path::new(r"e:\Staging\a"), t0));
        assert!(!handoff.covers(Path::new(r"D:\"), t0));
        assert!(!handoff.covers(Path::new(r"C:\E"), t0));
        // A request near the end keeps it handed over.
        let almost = HANDOFF_TTL.saturating_sub(Duration::from_secs(1));
        let late = t0 + almost;
        assert!(handoff.covers(Path::new(r"E:\"), late));
        assert!(handoff.covers(Path::new(r"E:\"), late + almost));
        // Without one for that long, it lapses.
        let gone = late + HANDOFF_TTL * 2;
        assert!(!handoff.covers(Path::new(r"E:\"), gone));
    }

    const FS: ShellAttrs = ShellAttrs {
        filesystem: true,
        stream: false,
    };
    const VIRTUAL: ShellAttrs = ShellAttrs {
        filesystem: false,
        stream: false,
    };

    fn folder(p: &str) -> Target {
        Target::Folder(PathBuf::from(p))
    }

    #[test]
    fn takes_over_file_system_folders() {
        for p in [
            r"C:\",
            r"C:",
            r"D:\Projects\報告 2026",
            r"Z:\mapped\share",
            r"\\nas\share",
            r"\\nas\share\docs",
            r"\\wsl$\Ubuntu\home",
            r"\\wsl.localhost\Ubuntu",
            r"C:\Users\me\OneDrive",
        ] {
            assert_eq!(classify(p, FS), Some(folder(p)), "{p} should be taken over");
        }
    }

    #[test]
    fn leaves_remote_urls_alone() {
        for p in [
            "sftp://u@h/home",
            r"sftp:\\u@h\home",
            "https://dav.example/files",
        ] {
            assert_eq!(classify(p, FS), None, "{p} is not an Explorer folder");
        }
    }

    #[test]
    fn maps_home_this_pc_and_recycle_bin() {
        assert_eq!(classify(HOME, VIRTUAL), Some(Target::Home));
        assert_eq!(
            classify("::{f874310e-b6b7-47dc-bc84-b9e6b38f5903}", VIRTUAL),
            Some(Target::Home),
            "CLSIDs compare case-insensitively"
        );
        assert_eq!(classify(QUICK_ACCESS, VIRTUAL), Some(Target::Home));
        assert_eq!(classify(THIS_PC, VIRTUAL), Some(Target::Home));
        assert_eq!(classify(RECYCLE_BIN, VIRTUAL), Some(Target::RecycleBin));
    }

    #[test]
    fn leaves_everything_else_to_explorer() {
        let leave = [
            // Control Panel and one of its pages
            ("::{26EE0668-A00A-44D7-9371-BEB064C98683}", VIRTUAL),
            (
                r"::{26EE0668-A00A-44D7-9371-BEB064C98683}\0\::{BB06C0E4-D293-4F75-8A90-CB05B6477EEE}",
                VIRTUAL,
            ),
            // Network neighbourhood, a bare server, printers
            ("::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}", VIRTUAL),
            (r"\\nas", FS),
            ("::{2227A280-3AEA-1069-A2DE-08002B30309D}", VIRTUAL),
            // A phone under This PC (MTP)
            (
                r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\\?\usb#vid_04e8&pid_6860#r58m#{6ac27878-a6fa-4155-ba85-f98f491d4f33}",
                VIRTUAL,
            ),
            // Libraries, Gallery
            (
                r"::{031E4825-7B94-4DC3-B131-E946B44C8DD5}\Documents.library-ms",
                VIRTUAL,
            ),
            ("::{E88865EA-0E1C-4E20-9AA6-EDCD0212C87C}", VIRTUAL),
            // Search results, FTP
            (
                "search-ms:displayname=Search%20Results&crumb=location:C%3A%5C",
                VIRTUAL,
            ),
            ("ftp://example.com/pub", VIRTUAL),
            // A saved search, which the shell runs (Phone Link's `Saved Searches`, #1674)
            (
                r"C:\Users\u\CrossDevice\S23\Saved Searches\Camera.search-ms",
                FS,
            ),
            (r"C:\Users\u\Searches\Recent.SEARCH-MS", FS),
            // Inside files Arke doesn't read, and what may be a folder by an archive's name
            (
                r"C:\Downloads\b.cab",
                ShellAttrs {
                    filesystem: true,
                    stream: true,
                },
            ),
            (r"C:\Downloads\b.CAB\x", VIRTUAL),
            (r"C:\Downloads\b.CAB\x", FS),
            (r"C:\Downloads\a.zip\inner", FS),
            (r"C:\Downloads\docs\inner", VIRTUAL),
            // Device paths, odd strings
            (r"\\?\C:\x", FS),
            (r"\\.\PhysicalDrive0", FS),
            ("", FS),
            ("Desktop", FS),
        ];
        for (p, attrs) in leave {
            assert_eq!(classify(p, attrs), None, "{p} should stay in Explorer");
        }
    }

    /// File Explorer's own archive folders, and a type nothing opens, open in Arke; what another
    /// program opens stays with it.
    #[test]
    fn archives_open_as_folders_unless_a_program_has_them() {
        let opens =
            |class, program: Option<&str>| archive_opens_as_folder(class, program.map(Path::new));
        let explorer = Some(r"C:\WINDOWS\Explorer.exe");
        assert!(opens(Some("CompressedFolder"), explorer));
        assert!(opens(Some("ArchiveFolder"), explorer));
        assert!(opens(Some("archivefolder"), None));
        assert!(opens(None, None));
        assert!(opens(None, Some(r"C:\WINDOWS\system32\OpenWith.exe")));
        assert!(!opens(Some("Zipper.zip"), Some(r"C:\Zipper\zipper.exe")));
        // A packaged app: a class, and no program file.
        assert!(!opens(Some("AppX0000000000000000000000000000"), None));
    }

    /// An archive a program opened as a folder in File Explorer is one to Arke, too (#1063).
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn takes_over_archives_shown_as_folders() {
        let file = ShellAttrs {
            filesystem: true,
            stream: true,
        };
        for (name, attrs, place) in [
            (r"C:\d\a.zip", file, "archive://C:/d/a.zip!"),
            (r"C:\d\a.7z\in\b", VIRTUAL, "archive://C:/d/a.7z!/in/b"),
            (
                r"\\nas\s\x.tar.gz\in",
                VIRTUAL,
                "archive:////nas/s/x.tar.gz!/in",
            ),
        ] {
            assert_eq!(classify(name, attrs), Some(folder(place)), "{name}");
            assert!(may_be_in_archive(name), "{name}");
        }
        // What was selected there is named with the path as Explorer has it.
        let selected = [r"C:\d\a.7z\in\x.txt".to_owned()];
        assert_eq!(
            selected_names(Path::new("archive://C:/d/a.7z!/in"), &selected),
            ["x.txt"]
        );
        assert!(may_be_in_archive(r"C:\d\b.cab\x"));
        assert!(!may_be_in_archive(r"C:\d\zip\a.txt"));
    }

    #[test]
    fn routes_what_the_shell_passes_as_the_folder_handler() {
        let arke = Route::Arke;
        assert_eq!(route_argument(r"C:\Users\me"), arke(folder(r"C:\Users\me")));
        assert_eq!(route_argument(r#""D:\a b""#), arke(folder(r"D:\a b")));
        assert_eq!(route_argument(r"C:\"), arke(folder(r"C:\")));
        assert_eq!(
            route_argument(r"\\srv\share\x"),
            arke(folder(r"\\srv\share\x"))
        );
        assert_eq!(
            route_argument("docs"),
            arke(folder("docs")),
            "relative stays"
        );
        // A bare server (Win+R `\\192.168.1.5`, #676): Arke lists its shares.
        assert_eq!(route_argument(r"\\nas"), arke(folder(r"\\nas")));
        assert_eq!(
            route_argument(r"\\192.168.1.5\"),
            arke(folder(r"\\192.168.1.5"))
        );
        for not_a_server in [r"\\?\", r"\\.\", r"\\", r"\\nas\share", r"C:\"] {
            assert_eq!(bare_server(not_a_server), None, "{not_a_server}");
        }
        for home in [
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
            "shell:::{F874310E-B6B7-47DC-BC84-B9E6B38F5903}",
            "shell:MyComputerFolder",
        ] {
            assert_eq!(route_argument(home), arke(Target::Home), "{home}");
        }
        for bin in [
            "::{645FF040-5081-101B-9F08-00AA002F954E}",
            "shell:RecycleBinFolder",
        ] {
            assert_eq!(route_argument(bin), arke(Target::RecycleBin), "{bin}");
        }
        // Arke's own spelling of a place in an archive, which nothing else can open.
        let place = "archive://C:/docs/pack.zip!/photos";
        assert_eq!(route_argument(place), arke(folder(place)));
        // An archive file and a path through one, as they came: Arke looks what they are (#1063).
        for archive in [r"C:\d\a.zip", r"C:\Temp\a.7z\inner", r"\\nas\s\b.rar"] {
            assert_eq!(route_argument(archive), arke(folder(archive)), "{archive}");
        }
    }

    #[test]
    fn routes_everything_arke_cannot_show_to_explorer() {
        let explorer = |s: &str| Route::Explorer(s.to_owned());
        // Control Panel (category view), God Mode, Network, libraries.
        assert_eq!(
            route_argument("::{26EE0668-A00A-44D7-9371-BEB064C98683}"),
            explorer("shell:::{26EE0668-A00A-44D7-9371-BEB064C98683}")
        );
        assert_eq!(
            route_argument("::{ED7BA470-8E54-465E-825C-99712043E01C}"),
            explorer("shell:::{ED7BA470-8E54-465E-825C-99712043E01C}")
        );
        assert_eq!(
            route_argument("shell:NetworkPlacesFolder"),
            explorer("shell:NetworkPlacesFolder")
        );
        assert_eq!(
            route_argument("shell:Libraries"),
            explorer("shell:Libraries")
        );
        assert_eq!(
            route_argument("search-ms:query=a&crumb=location:C%3A"),
            explorer("search-ms:query=a&crumb=location:C%3A")
        );
        assert_eq!(route_argument("ftp://host/x"), explorer("ftp://host/x"));
        assert_eq!(route_argument(r"\\?\C:\x"), explorer(r"\\?\C:\x"));
        assert_eq!(
            route_argument(r"C:\Temp\a.cab\inner"),
            explorer(r"C:\Temp\a.cab\inner")
        );
    }

    #[test]
    fn forward_slash_drive_paths_are_routed_as_backslash_paths() {
        let folder = |p: &str| Route::Arke(Target::Folder(PathBuf::from(p)));
        assert_eq!(route_argument("E:/notes"), folder(r"E:\notes"));
        assert_eq!(route_argument("E:/a/b c/"), folder(r"E:\a\b c\"));
        assert_eq!(route_argument(r"E:\a/b"), folder(r"E:\a\b"));
        assert_eq!(route_argument("E:/"), folder(r"E:\"));
        // UNC paths keep their shape.
        assert_eq!(
            route_argument(r"\server\share\x"),
            folder(r"\server\share\x")
        );
        // Explorer is never handed a forward-slash path.
        let Route::Explorer(target) = route_argument("E:/a.cab/inner") else {
            panic!("a path inside a cabinet goes to Explorer");
        };
        assert_eq!(target, r"E:\a.cab\inner");
    }

    #[test]
    fn what_goes_to_explorer_is_never_taken_back_by_the_watcher() {
        // The Explorer window for these shows the same location; classify (the watcher's rule)
        // leaves it alone.
        for arg in [
            "::{26EE0668-A00A-44D7-9371-BEB064C98683}",
            "shell:NetworkPlacesFolder",
            r"C:\Temp\a.cab\inner",
        ] {
            let Route::Explorer(target) = route_argument(arg) else {
                panic!("{arg} should go to Explorer");
            };
            let parsing = target.strip_prefix("shell:").unwrap_or(&target);
            assert_eq!(classify(parsing, ShellAttrs::default()), None, "{arg}");
        }
    }

    #[test]
    fn explorer_started_on_purpose_is_left_alone() {
        assert!(!watcher_takes(&Target::Home));
        assert!(watcher_takes(&Target::RecycleBin));
        assert!(watcher_takes(&Target::Folder(PathBuf::from(r"C:\Users"))));
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn test_root_filter_limits_what_is_taken() {
        let root = Path::new(r"C:\Temp\arke-test");
        let inside = Target::Folder(PathBuf::from(r"C:\Temp\arke-test\sub"));
        let outside = Target::Folder(PathBuf::from(r"C:\Temp\arke-test2"));
        assert!(allowed_by_test_root(&inside, None));
        assert!(allowed_by_test_root(&outside, None));
        assert!(allowed_by_test_root(&Target::Home, None));
        assert!(allowed_by_test_root(&inside, Some(root)));
        assert!(!allowed_by_test_root(&outside, Some(root)));
        assert!(!allowed_by_test_root(&Target::Home, Some(root)));
        assert!(!allowed_by_test_root(&Target::RecycleBin, Some(root)));
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn selected_names_keep_items_of_the_folder() {
        let items = vec![
            r"C:\t\a.txt".to_string(),
            r"c:\T\b.txt".to_string(),
            r"C:\t\sub\deep.txt".to_string(),
            r"C:\t\A.TXT".to_string(),
            r"C:\other\c.txt".to_string(),
            "::{645FF040-5081-101B-9F08-00AA002F954E}".to_string(),
        ];
        assert_eq!(
            selected_names(Path::new(r"C:\t\"), &items),
            vec!["a.txt".to_string(), "b.txt".to_string()]
        );
        assert!(selected_names(Path::new(r"C:\t"), &[]).is_empty());
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn bypass_is_used_once_and_expires() {
        let t0 = Instant::now();
        let mut bypass = Bypass::default();
        bypass.add(Path::new(r"C:\t\a.txt"), true, t0);
        bypass.add(Path::new(r"C:\x"), false, t0);
        assert_eq!(bypass.len(), 2);
        // Selecting a file opens its folder.
        assert!(!bypass.take(Path::new(r"C:\t\a.txt"), t0));
        assert!(bypass.take(Path::new(r"c:\T\"), t0));
        assert!(!bypass.take(Path::new(r"C:\t"), t0), "used up");
        // Expired marks don't count.
        assert!(!bypass.take(Path::new(r"C:\x"), t0 + BYPASS_TTL));
        assert!(bypass.is_empty());
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "compared with what the parser gives, an Option"
    )]
    fn launch(location: &str, select: Option<&str>) -> Option<ExplorerLaunch> {
        Some(ExplorerLaunch {
            location: location.to_owned(),
            select: select.map(str::to_owned),
        })
    }

    #[test]
    fn command_line_arguments_follow_the_program_name() {
        assert_eq!(
            command_line_arguments(r#""C:\Windows\explorer.exe" /select,"C:\a b\x.txt""#),
            r#"/select,"C:\a b\x.txt""#
        );
        assert_eq!(command_line_arguments(r"explorer.exe  C:\dir "), r"C:\dir");
        assert_eq!(command_line_arguments(r"C:\Windows\explorer.exe"), "");
        assert_eq!(command_line_arguments(r#""C:\Windows\explorer.exe""#), "");
        assert_eq!(command_line_arguments(""), "");
    }

    #[test]
    fn parses_what_explorer_is_asked_to_show() {
        assert_eq!(parse_explorer_args(r"C:\dir"), launch(r"C:\dir", None));
        assert_eq!(parse_explorer_args(r"C:\dir\"), launch(r"C:\dir", None));
        assert_eq!(parse_explorer_args("C:"), launch(r"C:\", None));
        assert_eq!(parse_explorer_args(r"C:\"), launch(r"C:\", None));
        assert_eq!(
            parse_explorer_args(r#""D:\a b\報告""#),
            launch(r"D:\a b\報告", None)
        );
        assert_eq!(
            parse_explorer_args(r#""C:\a,b""#),
            launch(r"C:\a,b", None),
            "quotes keep commas"
        );
        assert_eq!(
            parse_explorer_args(r"\\nas\share\docs"),
            launch(r"\\nas\share\docs", None)
        );
        // Switches that don't change where.
        assert_eq!(parse_explorer_args(r"/e,C:\dir"), launch(r"C:\dir", None));
        assert_eq!(
            parse_explorer_args(r"/n, /e, C:\dir"),
            launch(r"C:\dir", None)
        );
        assert_eq!(
            parse_explorer_args(r#"/separate,"C:\a b""#),
            launch(r"C:\a b", None)
        );
        assert_eq!(
            parse_explorer_args(r"/root,C:\dir"),
            launch(r"C:\dir", None)
        );
        assert_eq!(
            parse_explorer_args(r"/E,/ROOT,C:\dir"),
            launch(r"C:\dir", None)
        );
    }

    #[test]
    fn parses_select_as_the_parent_folder_and_a_name() {
        assert_eq!(
            parse_explorer_args(r"/select,C:\dir\x.txt"),
            launch(r"C:\dir", Some("x.txt"))
        );
        assert_eq!(
            parse_explorer_args(r#"/select,"C:\a b\x y.txt""#),
            launch(r"C:\a b", Some("x y.txt"))
        );
        assert_eq!(
            parse_explorer_args(r#"/select, "C:\a b\x.txt""#),
            launch(r"C:\a b", Some("x.txt")),
            "a space after the comma"
        );
        assert_eq!(
            parse_explorer_args(r"/SELECT,C:\dir\sub\"),
            launch(r"C:\dir", Some("sub")),
            "selecting a folder opens its parent"
        );
        assert_eq!(
            parse_explorer_args(r"/select,C:\x.txt"),
            launch(r"C:\", Some("x.txt"))
        );
        assert_eq!(
            parse_explorer_args(r"/e,/select,\\nas\share\a.txt"),
            launch(r"\\nas\share", Some("a.txt"))
        );
        // A drive (This PC) or a namespace item: not understood.
        assert_eq!(parse_explorer_args(r"/select,C:\"), None);
        assert_eq!(
            parse_explorer_args("/select,::{645FF040-5081-101B-9F08-00AA002F954E}"),
            None
        );
        assert_eq!(parse_explorer_args("/select"), None);
    }

    /// #1255: a program hands over a `file:` URI after `/select,`.
    #[test]
    fn parses_select_with_a_file_uri() {
        assert_eq!(
            parse_explorer_args("/select,file:///D:/dir/x.txt"),
            launch(r"D:\dir", Some("x.txt"))
        );
        assert_eq!(
            parse_explorer_args("/select,file:///D:/%E5%A0%B1%E5%91%8A/%E6%AA%94%E6%A1%88.txt"),
            launch(r"D:\報告", Some("檔案.txt")),
            "non-ASCII names"
        );
        assert_eq!(
            parse_explorer_args("/select,file:///D:/a%20b/x%2Cy%3Dz.txt"),
            launch(r"D:\a b", Some("x,y=z.txt")),
            "an encoded comma and equals sign stay in the name"
        );
        assert_eq!(
            parse_explorer_args(r#"/select,"file:///D:/a%2Cb/c.txt""#),
            launch(r"D:\a,b", Some("c.txt"))
        );
        assert_eq!(
            parse_explorer_args("/SELECT,FILE:///D:/x.txt"),
            launch(r"D:\", Some("x.txt"))
        );
        assert_eq!(
            parse_explorer_args("/select,file://nas/share/a%20b.txt"),
            launch(r"\\nas\share", Some("a b.txt"))
        );
        assert_eq!(
            parse_explorer_args("/select,file://localhost/D:/x.txt"),
            launch(r"D:\", Some("x.txt"))
        );
        // Plain paths are read as before.
        assert_eq!(
            parse_explorer_args(r"/select,D:\a b\x,y.txt"),
            None,
            "an unquoted space still splits"
        );
        assert_eq!(
            parse_explorer_args(r#"/select,"D:\a b\報告 100%.txt""#),
            launch(r"D:\a b", Some("報告 100%.txt")),
            "a percent sign in a plain path is not an escape"
        );
        // Not certain: left to the watcher.
        for bad in [
            "/select,file:///D:/a%2Fb.txt",
            "/select,file:///D:/a%ZZ.txt",
            "/select,file:///D:/%FF.txt",
            "/select,file:///D:/x.txt#top",
            "/select,file:///D:/x.txt?a=1",
            "/select,file:///D:/..%2F..",
            "/select,file:///x.txt",
            "/select,file:D:/x.txt",
        ] {
            assert_eq!(parse_explorer_args(bad), None, "{bad}");
        }
    }

    #[test]
    fn parses_shell_names_arke_knows() {
        for bin in [
            "shell:RecycleBinFolder",
            r#""shell:recyclebinfolder""#,
            "::{645FF040-5081-101B-9F08-00AA002F954E}",
            "shell:::{645FF040-5081-101B-9F08-00AA002F954E}",
        ] {
            assert_eq!(parse_explorer_args(bin), launch(RECYCLE_BIN, None), "{bin}");
        }
        assert_eq!(
            parse_explorer_args("shell:MyComputerFolder"),
            launch(THIS_PC, None)
        );
        assert_eq!(parse_explorer_args(HOME), launch(HOME, None));
    }

    #[test]
    fn leaves_arguments_it_does_not_understand() {
        for args in [
            "",
            "/n",
            "/e,",
            "/factory,{75dff2b7-6936-4c06-a8bb-676a7b00b24b} -Embedding",
            "/idlist,:1234:5678",
            "/root,/idlist,:1234:5678",
            "docs",
            r".\docs",
            r"C:\Program Files",
            r"C:\a,b",
            r#""C:\unclosed"#,
            r"C:\a\..\b",
            "C:/dir",
            "shell:Downloads",
            "file:///C:/dir",
            r"C:\a C:\b",
            r"/root,C:\a,C:\b",
            r"/select,C:\a\x,/select,C:\b\y",
            // Switches alone, or with nothing after them.
            "/separate",
            "/root,",
            "/select,",
            ",",
            "-Embedding",
            r"/separate,/idlist,:1:2",
            // Unquoted spaces split the path.
            r"/select,C:\a b\x.txt",
            r#""/select,C:\dir\x.txt""#,
            // Relative, drive-relative and UNC forms Arke can't name for certain.
            ".",
            r"..\dir",
            r"C:dir",
            r"\dir",
            r"\\",
            r"\\?\C:\dir",
            r"\\.\C:\dir",
            // Spellings Explorer shows differently, streams, namespace junctions.
            r"C:\\dir",
            r"C:\a\\b",
            r#""C:\dir ""#,
            r"C:\dir.",
            r"C:\dir::$INDEX_ALLOCATION",
            r"C:\a:b",
            r"C:\GodMode.{ED7BA470-8E54-465E-825C-99712043E01C}",
            r"/select,C:\x.{645FF040-5081-101B-9F08-00AA002F954E}\a.txt",
            // Shell names: only the Recycle Bin and This PC; nothing below a namespace.
            "shell:RecycleBinFolder\\",
            "shell:Desktop",
            "shell:HomeFolder",
            "/select,shell:RecycleBinFolder",
            "/select,shell:::{645FF040-5081-101B-9F08-00AA002F954E}",
            "ms-settings:",
            "https://example.com",
        ] {
            assert_eq!(parse_explorer_args(args), None, "{args}");
        }
    }

    #[test]
    fn parses_other_spellings_explorer_accepts() {
        assert_eq!(
            parse_explorer_args(r#"/select,"C:\a,b\x,y.txt""#),
            launch(r"C:\a,b", Some("x,y.txt")),
            "quoted commas in a selection"
        );
        assert_eq!(
            parse_explorer_args(r#"/root,"shell:RecycleBinFolder""#),
            launch(RECYCLE_BIN, None)
        );
        assert_eq!(
            parse_explorer_args("::{645ff040-5081-101b-9f08-00aa002f954e}"),
            launch("::{645ff040-5081-101b-9f08-00aa002f954e}", None),
            "CLSIDs as given; classify compares them ignoring case"
        );
        assert_eq!(
            parse_explorer_args("\tC:\\dir\t/n"),
            launch(r"C:\dir", None),
            "tabs separate too; a switch after the object"
        );
        assert_eq!(
            parse_explorer_args(r#"C:\"a b"\c"#),
            launch(r"C:\a b\c", None),
            "quotes inside a token"
        );
        assert_eq!(
            parse_explorer_args(r"\\wsl$\Ubuntu\home"),
            launch(r"\\wsl$\Ubuntu\home", None)
        );
        assert_eq!(parse_explorer_args(r"C:\a {b}\c"), None, "unquoted space");
        assert_eq!(
            parse_explorer_args(r#""C:\a {b}""#),
            launch(r"C:\a {b}", None),
            "braces without a dot before them are a plain name"
        );
        assert_eq!(
            parse_explorer_args(r#""C:\v1.{x}""#),
            None,
            "anything shaped like a namespace junction is left alone"
        );
    }

    #[test]
    fn command_line_arguments_edge_cases() {
        assert_eq!(
            command_line_arguments(r#""C:\Windows\explorer.exe"C:\dir"#),
            r"C:\dir",
            "no space after the quoted program"
        );
        assert_eq!(
            command_line_arguments("explorer.exe\t/select,C:\\x.txt"),
            r"/select,C:\x.txt"
        );
        assert_eq!(command_line_arguments(r#""unclosed C:\dir"#), "");
        assert_eq!(command_line_arguments("   "), "");
    }

    /// Stands in for a process handle: whether that process still runs.
    #[derive(Debug)]
    struct Proc {
        running: std::rc::Rc<std::cell::Cell<bool>>,
    }

    fn spawn() -> (Proc, std::rc::Rc<std::cell::Cell<bool>>) {
        let running = std::rc::Rc::new(std::cell::Cell::new(true));
        let handle = Proc {
            running: std::rc::Rc::clone(&running),
        };
        (handle, running)
    }

    const fn key(pid: u32, created: u64) -> ProcessKey {
        ProcessKey {
            pid,
            created: Some(created),
        }
    }

    fn ended(_: &ProcessKey, p: &Proc) -> bool {
        !p.running.get()
    }

    #[test]
    fn each_process_is_judged_once() {
        let mut judged = Judged::default();
        assert!(!judged.contains(7));
        let (p, _running) = spawn();
        judged.note(key(7, 100), p, ended);
        assert!(judged.contains(7), "never judged again while it runs");
        // However many processes come and go after it, a running one stays noted.
        for pid in 1000..1000 + 10 * JUDGED_BOUND as u32 {
            let (p, running) = spawn();
            judged.note(key(pid, 200), p, ended);
            running.set(false);
        }
        assert!(judged.contains(7));
        assert!(judged.len() <= JUDGED_BOUND, "{}", judged.len());
    }

    #[test]
    fn a_reused_id_is_judged_again_once_its_process_ended() {
        let mut judged = Judged::default();
        let (p, running) = spawn();
        judged.note(key(7, 100), p, ended);
        running.set(false);
        // Still noted until the list is pruned: the handle keeps the id from being reused.
        assert_eq!(judged.key(7), Some(key(7, 100)));
        for pid in 1000..1000 + JUDGED_BOUND as u32 {
            let (p, _) = spawn();
            judged.note(key(pid, 200), p, ended);
        }
        assert!(!judged.contains(7), "pruned once it ended");
        // The id now names a new process, started later: judged on its own.
        let (p, _running) = spawn();
        judged.note(key(7, 300), p, ended);
        assert_eq!(judged.key(7), Some(key(7, 300)));
        // A key for an id still noted replaces it rather than doubling it.
        let (p, _running) = spawn();
        judged.note(key(7, 400), p, ended);
        assert_eq!(judged.key(7), Some(key(7, 400)));
        assert_eq!(judged.entries.iter().filter(|(k, _)| k.pid == 7).count(), 1);
    }

    #[test]
    fn an_ended_process_is_forgotten_at_once() {
        // `P` is the serial the caller's exit wait reports, as Arke's entries carry one.
        let mut judged = Judged::default();
        let never = |_: &ProcessKey, _: &u32| false;
        judged.note(key(7, 100), 1, never);
        judged.note(key(8, 100), 2, never);
        assert_eq!(
            judged.forget(|_, serial| *serial == 1),
            Some((key(7, 100), 1))
        );
        assert!(!judged.contains(7), "gone at once, not when the list fills");
        assert!(judged.contains(8));
        assert_eq!(
            judged.forget(|_, serial| *serial == 1),
            None,
            "gone already"
        );
        // A later process that got the id is judged on its own; a late report for the old one
        // doesn't remove it.
        judged.note(key(7, 300), 3, never);
        assert_eq!(judged.forget(|_, serial| *serial == 1), None);
        assert_eq!(judged.key(7), Some(key(7, 300)));
    }

    #[test]
    fn the_bound_grows_with_running_processes() {
        let mut judged = Judged::default();
        for pid in 0..3 * JUDGED_BOUND as u32 {
            let (p, _running) = spawn();
            judged.note(key(pid, 1), p, ended);
        }
        assert_eq!(judged.len(), 3 * JUDGED_BOUND, "none ended, none dropped");
        assert!((0..3 * JUDGED_BOUND as u32).all(|pid| judged.contains(pid)));
    }

    #[test]
    fn processes_from_before_the_hook_are_left_alone() {
        let hooked = 1_000;
        assert!(!started_after(999, hooked));
        assert!(!started_after(hooked, hooked), "same tick: not after");
        assert!(started_after(1_001, hooked));
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_target_goes_back_once_per_give_back() {
        let mut back = GivenBack::default();
        assert!(!back.take(&Target::RecycleBin));
        back.add(folder(r"C:\Work"));
        back.add(Target::RecycleBin);
        back.add(Target::RecycleBin);
        assert!(!back.take(&folder(r"C:\Other")));
        assert!(back.take(&folder(r"c:\work\")));
        assert!(!back.take(&folder(r"C:\Work")), "used up");
        assert!(back.take(&Target::RecycleBin));
        assert!(back.take(&Target::RecycleBin), "given back twice");
        assert!(!back.take(&Target::RecycleBin));
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn launch_target_gives_the_watchers_answer() {
        let disk = |p: &Path| match p.to_str().unwrap_or_default() {
            r"C:\dir" | r"C:\dir\sub" | r"C:\" | r"C:\t.zip\inner" => OnDisk::Folder,
            r"C:\dir\x.txt" | r"C:\t.zip" | r"C:\x.txt" => OnDisk::File,
            _ => OnDisk::Unknown,
        };
        let target = |args: &str| {
            let launched = launch_target(&parse_explorer_args(args)?, disk)?;
            assert!(!launched.unchecked, "{args}: looked at");
            Some(launched.target)
        };
        assert_eq!(target(r"C:\dir"), Some(folder(r"C:\dir")));
        assert_eq!(target(r"/select,C:\dir\x.txt"), Some(folder(r"C:\dir")));
        assert_eq!(target(r"/select,C:\dir\sub"), Some(folder(r"C:\dir")));
        assert_eq!(target(r"/select,C:\x.txt"), Some(folder(r"C:\")));
        assert_eq!(target("shell:RecycleBinFolder"), Some(Target::RecycleBin));
        // Home and This PC: what File Explorer started on purpose shows; the watcher leaves it.
        for home in [HOME, THIS_PC, "shell:MyComputerFolder"] {
            let got = target(home);
            assert_eq!(got, Some(Target::Home), "{home}");
            assert!(!got.as_ref().is_some_and(watcher_takes), "{home}");
        }
        // A file opens in its program; a .zip shows as a folder (a stream); missing paths and
        // missing selections make Explorer open its default folder.
        assert_eq!(target(r"C:\dir\x.txt"), None);
        assert_eq!(target(r"C:\t.zip"), None);
        assert_eq!(target(r"C:\t.zip\inner"), None);
        assert_eq!(target(r"C:\missing"), None);
        assert_eq!(target(r"/select,C:\dir\gone.txt"), None);
        assert_eq!(target(r"\\nas\share"), None, "unknown: declined");
        assert_eq!(target(r"\\nas"), None, "a bare server");
        // Control Panel stays in Explorer.
        assert_eq!(
            target("shell:::{26EE0668-A00A-44D7-9371-BEB064C98683}"),
            None
        );
    }

    /// #285: network folders are taken without looking (with or without `/select,`) and marked
    /// unchecked; local paths that weren't looked at are still declined.
    #[test]
    fn launch_target_takes_network_folders_unchecked() {
        let disk = |p: &Path| {
            let text = p.to_str().unwrap_or_default();
            if text.starts_with(r"\\") || text.starts_with(r"Z:\") {
                OnDisk::Network
            } else if text == r"C:\dir" {
                OnDisk::Folder
            } else {
                OnDisk::Unknown
            }
        };
        let launched = |args: &str| launch_target(&parse_explorer_args(args)?, disk);
        let unchecked = |path: &str| {
            Some(Launched {
                target: folder(path),
                unchecked: true,
            })
        };
        assert_eq!(launched(r"\\nas\share"), unchecked(r"\\nas\share"));
        assert_eq!(launched(r"\\nas\share\pic\"), unchecked(r"\\nas\share\pic"));
        assert_eq!(
            launched(r"\\wsl$\Ubuntu\home"),
            unchecked(r"\\wsl$\Ubuntu\home")
        );
        assert_eq!(launched(r"Z:\mapped"), unchecked(r"Z:\mapped"));
        assert_eq!(launched(r"Z:\"), unchecked(r"Z:\"));
        assert_eq!(
            launched(r"/select,\\nas\share\pic\a.jpg"),
            unchecked(r"\\nas\share\pic")
        );
        assert_eq!(
            launched(r"/select,Z:\mapped\a.jpg"),
            unchecked(r"Z:\mapped")
        );
        // What `classify` refuses is never asked about, network or not.
        assert_eq!(launched(r"\\nas"), None);
        assert_eq!(launched(r"\\nas\share\t.zip\inner"), None);
        // Local: looked at, or declined when not.
        assert_eq!(
            launched(r"C:\dir"),
            Some(Launched {
                target: folder(r"C:\dir"),
                unchecked: false,
            })
        );
        assert_eq!(launched(r"D:\unknown"), None);
        assert_eq!(launched(r"/select,C:\dir\unknown.txt"), None);
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn bypass_holds_without_using_up() {
        let t0 = Instant::now();
        let mut bypass = Bypass::default();
        bypass.add(Path::new(r"C:\t\a.txt"), true, t0);
        assert!(bypass.holds(Path::new(r"C:\T"), t0));
        assert!(bypass.holds(Path::new(r"C:\t"), t0), "still there");
        assert!(!bypass.holds(Path::new(r"C:\t\a.txt"), t0));
        assert!(!bypass.holds(Path::new(r"C:\t"), t0 + BYPASS_TTL));
        assert!(bypass.take(Path::new(r"C:\t"), t0));
    }

    /// #913: the same target coming back more than [`REPEAT_LIMIT`] times within
    /// [`REPEAT_WINDOW`] is stopped, logged once, and goes again once it has been quiet that long.
    /// Other targets are counted on their own; case and trailing separators don't matter.
    #[test]
    fn a_target_that_keeps_coming_back_is_stopped() {
        let mut repeats = Repeats::default();
        let window = u64::try_from(REPEAT_WINDOW.as_millis()).unwrap_or(u64::MAX);
        let mut t = 1_000_000;
        for _ in 0..REPEAT_LIMIT {
            assert_eq!(repeats.note(r"C:\dl\w.7z", t), Repeat::Go);
            t += 130;
        }
        assert_eq!(
            repeats.note(r"c:\DL\W.7z", t),
            Repeat::Stop { first: true },
            "the loop the email showed, a request every 130 ms"
        );
        t += 130;
        assert_eq!(
            repeats.note(r"C:\dl\w.7z\", t),
            Repeat::Stop { first: false },
            "logged once"
        );
        assert_eq!(repeats.note(r"C:\dl\other.7z", t), Repeat::Go);
        // Still coming: still stopped.
        for _ in 0..20 {
            t += 130;
            assert_eq!(
                repeats.note(r"C:\dl\w.7z", t),
                Repeat::Stop { first: false }
            );
        }
        // Quiet for the whole window: asked once more, it goes.
        t += window;
        assert_eq!(repeats.note(r"C:\dl\w.7z", t), Repeat::Go);
        // Requests spread out wider than the window never stop.
        let mut spread = Repeats::default();
        for n in 0..10 {
            assert_eq!(spread.note("shell:::{X}", n * (window / 2 + 1)), Repeat::Go);
        }
    }

    /// The folder handler's `arke.exe` lives too briefly to keep the count: it goes through a
    /// file, which reads back what it wrote and skips what a cut-short write left.
    #[test]
    fn repeats_survive_as_text() {
        let mut repeats = Repeats::default();
        for n in 0..=REPEAT_LIMIT as u64 {
            repeats.note("shell:::{20D04FE0}\\\\?\\usb#phone", 10 + n);
        }
        let text = repeats.to_text();
        let mut read = Repeats::from_text(&text);
        assert_eq!(read, repeats);
        assert_eq!(
            read.note("shell:::{20D04FE0}\\\\?\\usb#phone", 20),
            Repeat::Stop { first: false },
            "stopped, and already logged by an earlier process"
        );
        let garbage = Repeats::from_text("12\tc:\\a\nnot a line\n\t\n!\t\n34\n13\tc:\\a\n");
        assert_eq!(
            garbage,
            Repeats {
                seen: vec![(r"c:\a".to_owned(), 12), (r"c:\a".to_owned(), 13)],
                stopped: Vec::new(),
            }
        );
        // A clock that went back drops what came "later" rather than counting it.
        let mut back = Repeats::from_text("500\tx\n500\tx\n500\tx\n500\tx\n");
        assert_eq!(back.note("x", 100), Repeat::Go);
    }

    #[test]
    fn targets_have_keys() {
        assert_eq!(target_key(&folder(r"C:\dl")), r"C:\dl");
        assert_eq!(target_key(&Target::Home), HOME);
        assert_eq!(target_key(&Target::RecycleBin), RECYCLE_BIN);
    }

    #[test]
    fn bypass_counts_repeated_reveals() {
        let t0 = Instant::now();
        let mut bypass = Bypass::default();
        bypass.add(Path::new(r"C:\t"), false, t0);
        bypass.add(Path::new(r"C:\t"), false, t0 + Duration::from_secs(1));
        assert!(bypass.take(Path::new(r"C:\t"), t0 + Duration::from_secs(2)));
        assert!(bypass.take(Path::new(r"C:\t"), t0 + Duration::from_secs(2)));
        assert!(!bypass.take(Path::new(r"C:\t"), t0 + Duration::from_secs(2)));
    }
}
