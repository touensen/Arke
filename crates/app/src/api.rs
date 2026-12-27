// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The integration API: one JSON interface for launchers and scripts (ALTRun, Listary, AutoHotkey,
//! PowerShell) to read what Arke shows and ask it to open a folder or run a command. The format is
//! documented in `docs/integration.md`; Arke has no code for any single tool.
//!
//! Two channels carry the same JSON:
//! - A message sent to one of Arke's windows (Windows: `WM_COPYDATA` to an `ArkeWindow`, see
//!   `platform::sys::serve_window_requests`). It is answered inside the window procedure, where
//!   GPUI may be in the middle of anything.
//! - `arke.exe --api <json>`, through the single instance pipe (`instance.rs`), answered on the
//!   pipe thread.
//!
//! Neither may touch GPUI, so both answer from a snapshot each window keeps fresh as it renders
//! ([`publish`]), and `open` and `run` are checked as far as they can be there and then queued
//! for the UI thread ([`Action`]), with `{"v":1,"ok":true}` as the reply at once. `search` asks
//! the computer index the app published (`global_search::search_published`) on a helper thread,
//! and is answered with its hits when they arrive, or `unavailable` after [`SEARCH_TIMEOUT`].

use std::collections::{BTreeMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use arke_core::archive_path::in_archive;
use arke_core::index_query::{Clock, Kind, NameMatch, Query};
use arke_core::site::{Site, off_disk, site_of};
use parking_lot::Mutex;
use serde_json::{Map, Value, json};

use crate::explorer::Explorer;
use crate::explorer::scope::Scope;
use crate::text_input::TextInput;

/// `arke.exe --api <json>`.
pub(crate) const ARG: &str = "--api";

/// The request given as `arke.exe --api <json>`: the parsed argument `arg`, or, when that isn't
/// JSON, what follows `--api` on the raw command line `raw` (`GetCommandLineW`).
pub(crate) fn command_line_request(arg: &str, raw: &str) -> String {
    if serde_json::from_str::<serde_json::Value>(arg).is_ok() {
        return arg.to_owned();
    }
    // Windows PowerShell 5.1 passes the JSON without escaping its quotes, and wraps it in one more
    // pair when it holds a space: the parsed argument lost them, the raw command line still has
    // the request as written.
    let Some(at) = raw
        .match_indices(ARG)
        .find(|&(i, _)| i == 0 || raw[..i].ends_with([' ', '\t', '"']))
        .map(|(i, _)| i + ARG.len())
    else {
        return arg.to_owned();
    };
    let rest = raw[at..].trim();
    let unwrapped = rest
        .strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .filter(|inner| inner.trim_start().starts_with('{'))
        .unwrap_or(rest);
    if serde_json::from_str::<serde_json::Value>(unwrapped).is_ok() {
        unwrapped.to_owned()
    } else {
        arg.to_owned()
    }
}

/// A request piped to `arke.exe --api -` as text: UTF-8 with or without a byte order mark, or
/// UTF-16 with one (PowerShell pipes what its `$OutputEncoding` says, which varies).
pub(crate) fn stdin_text(bytes: &[u8]) -> String {
    let utf16 = |bytes: &[u8], little: bool| {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| {
                if little {
                    u16::from_le_bytes(pair)
                } else {
                    u16::from_be_bytes(pair)
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        [0xFF, 0xFE, rest @ ..] => utf16(rest, true),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, false),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// The format version requests name and replies carry.
pub(crate) const VERSION: u64 = 1;

/// How long checking that an `open` path exists may take (a share that stopped answering).
/// Past that the path is taken as it is, and opening it shows what went wrong.
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);

// ─── Requests

/// A parsed request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Request {
    State {
        /// List each pane's selected items (`"selection": false` leaves them out: a launcher that
        /// only wants the folders asks often, and thousands of selected items make a large reply)
        selection: bool,
    },
    Commands,
    Open {
        path: PathBuf,
        new_tab: bool,
        /// Names of items in that folder to select once it is listed
        select: Vec<String>,
    },
    Run {
        id: String,
    },
    Search(Search),
    /// New text for the rename box that is open, which the user still confirms (#1879)
    RenameText {
        text: String,
        /// Where the caret goes, in UTF-16 units; `None` for the end
        caret: Option<usize>,
    },
    /// Tests only, and only with `ARKE_TEST_COMMANDS` set: every window draws again from nothing
    /// (`fresh_redraw.rs`). Not in `docs/integration.md`.
    FreshRedraw,
}

/// A search of the whole computer's index, as the This PC search runs it, or of one folder and what
/// is below it, as its Subfolders search does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Search {
    /// Arke's own search syntax (`report ext:pdf`)
    pub(crate) query: String,
    /// Most hits to return, 1 to [`MAX_SEARCH_LIMIT`]
    pub(crate) limit: usize,
    /// Only below this folder (#953)
    pub(crate) folder: Option<PathBuf>,
    /// Only files or only folders (#953)
    pub(crate) kind: Option<Kind>,
}

impl Search {
    /// The query with [`Self::kind`] as the filter it stands for. In front, where nothing the
    /// query leaves open (a quote) can swallow it.
    fn text(&self) -> String {
        match self.kind {
            Some(Kind::File) => format!("file: {}", self.query),
            Some(Kind::Folder) => format!("folder: {}", self.query),
            None => self.query.clone(),
        }
    }
}

const fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::File => "file",
        Kind::Folder => "folder",
    }
}

/// How many hits a `search` returns when it doesn't say.
const DEFAULT_SEARCH_LIMIT: usize = 50;
/// The most hits one `search` returns; a larger `limit` is cut to this.
const MAX_SEARCH_LIMIT: usize = 1_000;
/// How long a `search` may take before it is answered as `unavailable`. Shorter than the
/// command line's wait for Arke's reply ([`crate::instance::CLIENT_TIMEOUT`]).
const SEARCH_TIMEOUT: Duration = Duration::from_millis(2_000);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ErrorCode {
    /// Not valid JSON, not an object, or a field missing or of the wrong type
    BadRequest,
    /// An unknown `cmd`, or a `run` id no command has
    UnknownCommand,
    /// `v` is not 1
    UnsupportedVersion,
    /// `run` of a command that changes files
    NotAllowed,
    /// `open` or `search` of a path that doesn't exist
    NotFound,
    /// `rename_text` with no rename box open
    NotRenaming,
    /// `arke.exe --api`: Arke is running but didn't answer in time, or isn't running for a
    /// request that needs it (`search`); `search`: the computer index is off or not built yet
    Unavailable,
}

impl ErrorCode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::BadRequest => "bad_request",
            Self::UnknownCommand => "unknown_command",
            Self::UnsupportedVersion => "unsupported_version",
            Self::NotAllowed => "not_allowed",
            Self::NotFound => "not_found",
            Self::NotRenaming => "not_renaming",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApiError {
    pub(crate) code: ErrorCode,
    pub(crate) message: String,
}

impl ApiError {
    pub(crate) fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

fn bad(message: impl Into<String>) -> ApiError {
    ApiError::new(ErrorCode::BadRequest, message)
}

/// Reads a request. Fields it doesn't know are ignored, so tools can send newer requests.
pub(crate) fn parse(bytes: &[u8]) -> Result<Request, ApiError> {
    // `WM_COPYDATA` senders often count the string's terminating NUL.
    let end = bytes
        .iter()
        .rposition(|&b| b != 0)
        .map_or(0, |last| last + 1);
    let bytes = &bytes[..end];
    let value: Value =
        serde_json::from_slice(bytes).map_err(|err| bad(format!("not valid JSON: {err}")))?;
    let Some(object) = value.as_object() else {
        return Err(bad("the request is not a JSON object"));
    };
    match object.get("v") {
        None => return Err(bad("\"v\" is missing")),
        Some(v) if v.as_u64() == Some(VERSION) => {}
        Some(v) if v.is_number() => {
            return Err(ApiError::new(
                ErrorCode::UnsupportedVersion,
                format!("version {v} is not supported, only {VERSION}"),
            ));
        }
        Some(_) => return Err(bad("\"v\" is not a number")),
    }
    let cmd = match object.get("cmd") {
        None => return Err(bad("\"cmd\" is missing")),
        Some(Value::String(cmd)) => cmd.as_str(),
        Some(_) => return Err(bad("\"cmd\" is not a string")),
    };
    match cmd {
        "state" => match object.get("selection") {
            None => Ok(Request::State { selection: true }),
            Some(Value::Bool(selection)) => Ok(Request::State {
                selection: *selection,
            }),
            Some(_) => Err(bad("\"selection\" is not true or false")),
        },
        "commands" => Ok(Request::Commands),
        "open" => parse_open(object),
        "run" => match object.get("id") {
            Some(Value::String(id)) => Ok(Request::Run { id: id.clone() }),
            None => Err(bad("\"id\" is missing")),
            Some(_) => Err(bad("\"id\" is not a string")),
        },
        "search" => parse_search(object),
        "rename_text" => parse_rename_text(object),
        "fresh_redraw" if crate::fresh_redraw::enabled() => Ok(Request::FreshRedraw),
        other => Err(ApiError::new(
            ErrorCode::UnknownCommand,
            format!("unknown cmd \"{other}\""),
        )),
    }
}

fn parse_search(object: &Map<String, Value>) -> Result<Request, ApiError> {
    let query = match object.get("query") {
        Some(Value::String(query)) if !query.trim().is_empty() => query.clone(),
        Some(Value::String(_)) => return Err(bad("\"query\" is empty")),
        None => return Err(bad("\"query\" is missing")),
        Some(_) => return Err(bad("\"query\" is not a string")),
    };
    // Which items have a tag is known to the windows only, and no hits would say none has.
    if !Query::parse(&query, Clock::default()).tags.is_empty() {
        return Err(bad(
            "\"query\" has a tag: filter, which only the search box takes",
        ));
    }
    let limit = match object.get("limit") {
        None | Some(Value::Null) => DEFAULT_SEARCH_LIMIT,
        // A larger one is cut, not refused.
        Some(Value::Number(n)) => match (n.as_u64(), n.as_i64()) {
            (Some(0), _) | (None, Some(_)) => return Err(bad("\"limit\" is less than 1")),
            (Some(limit), _) => {
                usize::try_from(limit).map_or(MAX_SEARCH_LIMIT, |l| l.min(MAX_SEARCH_LIMIT))
            }
            (None, None) => return Err(bad("\"limit\" is not a whole number")),
        },
        Some(_) => return Err(bad("\"limit\" is not a number")),
    };
    let folder = match object.get("path") {
        None | Some(Value::Null) => None,
        Some(Value::String(path)) if !path.trim().is_empty() => Some(PathBuf::from(path)),
        Some(Value::String(_)) => return Err(bad("\"path\" is empty")),
        Some(_) => return Err(bad("\"path\" is not a string")),
    };
    match object.get("scope") {
        None | Some(Value::Null) => {}
        Some(Value::String(scope)) => match (scope.as_str(), &folder) {
            ("computer", None) | ("folder", Some(_)) => {}
            ("computer", Some(_)) => {
                return Err(bad("\"scope\" \"computer\" doesn't go with a \"path\""));
            }
            ("folder", None) => return Err(bad("\"scope\" \"folder\" needs a \"path\"")),
            (other, _) => {
                return Err(bad(format!(
                    "\"scope\" \"{other}\" is not supported, only \"computer\" and \"folder\""
                )));
            }
        },
        Some(_) => return Err(bad("\"scope\" is not a string")),
    }
    let kind = match object.get("kind") {
        None | Some(Value::Null) => None,
        Some(Value::String(kind)) if kind == kind_name(Kind::File) => Some(Kind::File),
        Some(Value::String(kind)) if kind == kind_name(Kind::Folder) => Some(Kind::Folder),
        Some(_) => return Err(bad("\"kind\" is not \"file\" or \"folder\"")),
    };
    Ok(Request::Search(Search {
        query,
        limit,
        folder,
        kind,
    }))
}

fn parse_rename_text(object: &Map<String, Value>) -> Result<Request, ApiError> {
    let text = match object.get("text") {
        // A box of one line: a line break or tab can't be typed there either.
        Some(Value::String(text)) if text.contains(char::is_control) => {
            return Err(bad("\"text\" holds a control character"));
        }
        Some(Value::String(text)) => text.clone(),
        None => return Err(bad("\"text\" is missing")),
        Some(_) => return Err(bad("\"text\" is not a string")),
    };
    let caret = match object.get("caret") {
        None | Some(Value::Null) => None,
        Some(caret) => Some(
            caret
                .as_u64()
                .and_then(|caret| usize::try_from(caret).ok())
                .ok_or_else(|| bad("\"caret\" is not a whole number"))?,
        ),
    };
    Ok(Request::RenameText { text, caret })
}

fn parse_open(object: &Map<String, Value>) -> Result<Request, ApiError> {
    let path = match object.get("path") {
        Some(Value::String(path)) if !path.trim().is_empty() => PathBuf::from(path),
        Some(Value::String(_)) => return Err(bad("\"path\" is empty")),
        None => return Err(bad("\"path\" is missing")),
        Some(_) => return Err(bad("\"path\" is not a string")),
    };
    let new_tab = match object.get("new_tab") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(new_tab)) => *new_tab,
        Some(_) => return Err(bad("\"new_tab\" is not true or false")),
    };
    let select = match object.get("select") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut names = Vec::with_capacity(items.len());
            for item in items {
                let Value::String(item) = item else {
                    return Err(bad("\"select\" holds something other than names"));
                };
                // A full path stands for its name.
                if let Some(name) = Path::new(item).file_name() {
                    names.push(name.to_string_lossy().into_owned());
                }
            }
            names
        }
        Some(_) => return Err(bad("\"select\" is not an array of names")),
    };
    Ok(Request::Open {
        path,
        new_tab,
        select,
    })
}

/// A request as JSON again, to pass on to the resident Arke.
pub(crate) fn encode_request(request: &Request) -> String {
    let value = match request {
        Request::State { selection: true } => json!({ "v": VERSION, "cmd": "state" }),
        Request::State { selection: false } => {
            json!({ "v": VERSION, "cmd": "state", "selection": false })
        }
        Request::Commands => json!({ "v": VERSION, "cmd": "commands" }),
        Request::Open {
            path,
            new_tab,
            select,
        } => json!({
            "v": VERSION,
            "cmd": "open",
            "path": path.to_string_lossy(),
            "new_tab": new_tab,
            "select": select,
        }),
        Request::Run { id } => json!({ "v": VERSION, "cmd": "run", "id": id }),
        Request::Search(search) => json!({
            "v": VERSION,
            "cmd": "search",
            "query": search.query,
            "limit": search.limit,
            "path": search.folder.as_deref().map(Path::to_string_lossy),
            "kind": search.kind.map(kind_name),
        }),
        Request::RenameText { text, caret } => {
            json!({ "v": VERSION, "cmd": "rename_text", "text": text, "caret": caret })
        }
        Request::FreshRedraw => json!({ "v": VERSION, "cmd": "fresh_redraw" }),
    };
    value.to_string()
}

/// A request from the command line with its relative path made absolute: it means the folder the
/// command runs in, not the resident Arke's.
pub(crate) fn absolute(mut request: Request) -> Request {
    if let Request::Open { path, .. }
    | Request::Search(Search {
        folder: Some(path), ..
    }) = &mut request
        && !path.is_absolute()
        && !off_disk(path)
        && let Ok(full) = std::path::absolute(&*path)
    {
        *path = full;
    }
    request
}

// ─── Replies

fn reply_bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}

pub(crate) fn error_reply(error: &ApiError) -> Vec<u8> {
    reply_bytes(&json!({
        "v": VERSION,
        "error": { "code": error.code.as_str(), "message": error.message },
    }))
}

fn ok_json() -> Value {
    json!({ "v": VERSION, "ok": true })
}

/// Whether a reply is an error reply (`arke.exe --api` exits with 1 then).
pub(crate) fn is_error(reply: &[u8]) -> bool {
    serde_json::from_slice::<Value>(reply)
        .ok()
        .is_none_or(|value| value.get("error").is_some())
}

/// The commands `run` takes, with their names in the current language.
fn commands_json() -> Value {
    let commands: Vec<Value> = crate::commands::runnable()
        .map(|c| json!({ "id": c.id, "name": c.plain_label() }))
        .collect();
    json!({ "v": VERSION, "commands": commands })
}

fn hwnd_text(hwnd: isize) -> String {
    format!("0x{:X}", hwnd as usize)
}

fn location_json(location: &Location) -> Value {
    match location {
        Location::Folder(path) => json!({ "kind": "folder", "path": path.to_string_lossy() }),
        Location::Remote(url) => json!({ "kind": "remote", "url": url }),
        Location::Search { path, query } => {
            let mut search = json!({ "kind": "search", "query": query });
            if let (Some(path), Some(object)) = (path, search.as_object_mut()) {
                object.insert("path".into(), Value::from(path.to_string_lossy()));
            }
            search
        }
        Location::Archive { file, inside } => json!({
            "kind": "archive",
            "path": file.to_string_lossy(),
            "inside": inside,
        }),
        Location::Home => json!({ "kind": "home" }),
        Location::RecycleBin => json!({ "kind": "recycle_bin" }),
        Location::Other => json!({ "kind": "other" }),
    }
}

/// An open rename box: `extension` only when the box leaves one out.
fn rename_json(rename: &RenameState) -> Value {
    let RenameState {
        text,
        selected,
        extension,
    } = rename;
    let units = |at: usize| text[..at].encode_utf16().count();
    let mut value = json!({
        "text": text,
        "selection": [units(selected.start), units(selected.end)],
    });
    if !extension.is_empty() {
        value["extension"] = json!(extension);
    }
    value
}

/// The `state` reply: windows front to back, the first being the one used last. Without
/// `selection` the panes have no `selection` field.
pub(crate) fn state_json(snapshot: &Snapshot, selection: bool) -> Value {
    let windows: Vec<Value> = snapshot
        .windows
        .iter()
        .enumerate()
        .map(|(w, window)| {
            let tabs: Vec<Value> = window
                .tabs
                .iter()
                .enumerate()
                .map(|(t, tab)| {
                    let panes: Vec<Value> = tab
                        .panes
                        .iter()
                        .enumerate()
                        .map(|(p, pane)| {
                            let mut value = json!({
                                "active": p == tab.active_pane,
                                "location": location_json(&pane.location),
                            });
                            if selection {
                                value["selection"] = json!(pane.selection);
                            }
                            if let Some(rename) = &pane.rename {
                                value["rename"] = rename_json(rename);
                            }
                            value
                        })
                        .collect();
                    let mut value = json!({ "active": t == window.active_tab, "panes": panes });
                    if tab.beside {
                        value["beside"] = json!(true);
                    }
                    value
                })
                .collect();
            json!({ "hwnd": hwnd_text(window.hwnd), "active": w == 0, "tabs": tabs })
        })
        .collect();
    json!({ "v": VERSION, "windows": windows })
}

// ─── Answering

/// Which window an `open` or `run` is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// The window a `WM_COPYDATA` was sent to (its HWND); when that isn't a workspace window (a
    /// Properties window, a menu), the one used last
    Window(isize),
    /// The window used last (the command line)
    LastUsed,
}

/// Work for the UI thread, checked as far as it could be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Open {
        target: Target,
        /// A folder (an `open` of a file opens its folder with the file selected)
        path: PathBuf,
        new_tab: bool,
        select: Vec<String>,
    },
    Run {
        target: Target,
        id: &'static str,
    },
    /// [`Request::RenameText`], the caret as a byte offset in `text`
    RenameText {
        target: Target,
        text: String,
        caret: usize,
    },
    /// [`Request::FreshRedraw`]
    FreshRedraw,
}

/// What a path is, as far as could be told in time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Probe {
    Folder,
    File,
    /// A path through an archive file, or one with a separator behind it: this place in it
    Archive(PathBuf),
    Missing,
    /// Not told in time, not readable, or a remote location: opening it tells
    Unknown,
}

/// What answering needs from the outside, so tests can stand in for it.
pub(crate) trait Env {
    fn snapshot(&self) -> Snapshot;
    fn probe(&self, path: &Path) -> Probe;
    /// The best items that match, in the order the This PC (or Subfolders) search shows them. Runs
    /// on the thread that answers (never the UI thread's own work), so it must not touch GPUI.
    fn search(&self, search: &Search) -> Result<Found, ApiError>;
}

/// What a `search` found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Found {
    pub(crate) hits: Vec<Hit>,
    /// More items match than `hits` has, or not everything was looked through in time
    pub(crate) more: bool,
    /// How many match in all; `None` when that isn't known
    pub(crate) total: Option<usize>,
}

/// One item a `search` found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Hit {
    pub(crate) path: PathBuf,
    pub(crate) is_dir: bool,
    /// `None` for a folder, or when the index doesn't know
    pub(crate) size: Option<u64>,
}

/// The `search` reply.
fn search_json(found: &Found) -> Value {
    let hits: Vec<Value> = found
        .hits
        .iter()
        .map(|hit| {
            json!({
                "path": hit.path.to_string_lossy(),
                "is_dir": hit.is_dir,
                "size": hit.size,
            })
        })
        .collect();
    json!({ "v": VERSION, "hits": hits, "more": found.more, "total": found.total })
}

/// A reply and the work it promised.
#[derive(Debug)]
pub(crate) struct Answer {
    pub(crate) reply: Vec<u8>,
    pub(crate) action: Option<Action>,
}

/// Answers one request without touching GPUI.
pub(crate) fn answer(request: &[u8], target: Target, env: &impl Env) -> Answer {
    match parse(request).and_then(|request| respond(request, target, env)) {
        Ok((value, action)) => Answer {
            reply: reply_bytes(&value),
            action,
        },
        Err(error) => Answer {
            reply: error_reply(&error),
            action: None,
        },
    }
}

fn respond(
    request: Request,
    target: Target,
    env: &impl Env,
) -> Result<(Value, Option<Action>), ApiError> {
    match request {
        Request::State { selection } => Ok((state_json(&env.snapshot(), selection), None)),
        Request::Commands => Ok((commands_json(), None)),
        Request::FreshRedraw => Ok((ok_json(), Some(Action::FreshRedraw))),
        Request::Search(search) => {
            // A `WM_COPYDATA` is answered in the window procedure, on the UI thread, which a
            // query must never hold: only the pipe (`arke.exe --api`) searches.
            if matches!(target, Target::Window(_)) {
                return Err(ApiError::new(
                    ErrorCode::Unavailable,
                    "search is not answered over WM_COPYDATA, use arke.exe --api or its pipe",
                ));
            }
            if let Some(folder) = &search.folder {
                if !folder.is_absolute() || off_disk(folder) {
                    return Err(bad(
                        "\"path\" is not the full path of a folder on this computer or a share",
                    ));
                }
                match env.probe(folder) {
                    Probe::Missing => return Err(missing(folder)),
                    Probe::File | Probe::Archive(_) => return Err(bad("\"path\" is not a folder")),
                    Probe::Folder | Probe::Unknown => {}
                }
            }
            Ok((search_json(&env.search(&search)?), None))
        }
        Request::RenameText { text, caret } => rename_text(&env.snapshot(), target, text, caret),
        Request::Open {
            path,
            new_tab,
            mut select,
        } => {
            if !path.is_absolute() && !off_disk(&path) {
                return Err(bad("\"path\" is not a full path"));
            }
            let path = match env.probe(&path) {
                Probe::Missing => return Err(missing(&path)),
                // A file: its folder, with it selected.
                Probe::File => {
                    let parts = path.parent().map(Path::to_path_buf).zip(
                        path.file_name()
                            .map(|name| name.to_string_lossy().into_owned()),
                    );
                    match parts {
                        Some((folder, name)) => {
                            select.insert(0, name);
                            folder
                        }
                        None => path,
                    }
                }
                Probe::Archive(place) => place,
                Probe::Folder | Probe::Unknown => path,
            };
            Ok((
                ok_json(),
                Some(Action::Open {
                    target,
                    path,
                    new_tab,
                    select,
                }),
            ))
        }
        Request::Run { id } => {
            let Some(command) = crate::commands::find(&id) else {
                return Err(ApiError::new(
                    ErrorCode::UnknownCommand,
                    format!("no command has the id \"{id}\""),
                ));
            };
            if command.changes_files {
                return Err(ApiError::new(
                    ErrorCode::NotAllowed,
                    format!("\"{id}\" changes files, which the API doesn't do"),
                ));
            }
            Ok((
                ok_json(),
                Some(Action::Run {
                    target,
                    id: command.id,
                }),
            ))
        }
    }
}

fn missing(path: &Path) -> ApiError {
    ApiError::new(
        ErrorCode::NotFound,
        format!("{} does not exist", path.display()),
    )
}

/// Checks a [`Request::RenameText`] against the pane it is for: the active one of the window.
fn rename_text(
    snapshot: &Snapshot,
    target: Target,
    text: String,
    caret: Option<usize>,
) -> Result<(Value, Option<Action>), ApiError> {
    let rename = snapshot
        .window(target)
        .and_then(WindowState::active_pane)
        .and_then(|pane| pane.rename.as_ref())
        .ok_or_else(|| ApiError::new(ErrorCode::NotRenaming, "no item is being renamed"))?;
    // What the box takes when typed into: a name with the extension it leaves out.
    let room = arke_core::path::NAME_MAX.saturating_sub(rename.extension.len());
    if text.encode_utf16().count() > room {
        return Err(bad(format!("\"text\" is longer than {room} characters")));
    }
    let caret = byte_at(&text, caret);
    Ok((
        ok_json(),
        Some(Action::RenameText {
            target,
            text,
            caret,
        }),
    ))
}

/// The byte where the `units`th UTF-16 unit of `text` starts (the character's own start for one
/// in the middle of a pair), its end past the last one or with none given.
fn byte_at(text: &str, units: Option<usize>) -> usize {
    let Some(units) = units else {
        return text.len();
    };
    let mut before = 0;
    text.char_indices()
        .find(|(_, c)| {
            before += c.len_utf16();
            before > units
        })
        .map_or(text.len(), |(at, _)| at)
}

/// The live state: the windows this process published, in Z-order.
struct Live;

impl Env for Live {
    fn snapshot(&self) -> Snapshot {
        snapshot(Some(
            crate::platform::sys::windows_front_to_back().as_slice(),
        ))
    }

    fn probe(&self, path: &Path) -> Probe {
        probe(path)
    }

    /// Asks the index on a helper thread of its own, so a slow query can't hold the caller (a
    /// window procedure, a pipe thread) past [`SEARCH_TIMEOUT`]; the query is told to stop then.
    fn search(&self, search: &Search) -> Result<Found, ApiError> {
        let (query, limit) = (search.text(), search.limit);
        if let Some(folder) = &search.folder {
            let index: arke_core::search::TreeSource = Arc::new(crate::global_search::indexed_tree);
            return Ok(search_below(
                Arc::new(arke_core::fs::RealFs),
                Some(index),
                folder,
                &query,
                limit,
            ));
        }
        let unavailable = |why: &str| ApiError::new(ErrorCode::Unavailable, why);
        let (tx, rx) = flume::bounded(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        std::thread::Builder::new()
            .name("api-search".into())
            .spawn(move || {
                let _ = tx.send(crate::global_search::search_published(&query, limit, &flag));
            })
            .map_err(|e| unavailable(&format!("could not start the search: {e}")))?;
        let Ok(found) = rx.recv_timeout(SEARCH_TIMEOUT) else {
            cancel.store(true, Ordering::Relaxed);
            return Err(unavailable("the search did not finish in time"));
        };
        let (hits, total) = found.map_err(|why| unavailable(why.message()))?;
        let hits: Vec<Hit> = hits
            .into_iter()
            .map(|hit| Hit {
                size: (!hit.is_dir).then_some(hit.size),
                path: hit.path,
                is_dir: hit.is_dir,
            })
            .collect();
        Ok(Found {
            more: total != Some(hits.len()),
            total,
            hits,
        })
    }
}

/// The Subfolders search of `folder`: from the index where it covers the folder, from the disk
/// where it doesn't. What was found when [`SEARCH_TIMEOUT`] is up is the answer, with more to come.
fn search_below(
    fs: Arc<dyn arke_core::fs::Fs>,
    index: Option<arke_core::search::TreeSource>,
    folder: &Path,
    query: &str,
    limit: usize,
) -> Found {
    let (tx, rx) = flume::unbounded();
    let sink: arke_core::search::SearchSink = Arc::new(move |results| {
        let _ = tx.send(results);
    });
    // Dropped at the end, which stops what still runs.
    let service = arke_core::search::SearchService::with_index(fs, sink, index);
    let query = Query {
        names: NameMatch::Exact,
        ..Query::parse(query, crate::platform::sys::clock())
    };
    service.start_parsed(folder.to_path_buf(), false, query);
    let deadline = Instant::now() + SEARCH_TIMEOUT;
    let mut last = None;
    while let Ok(results) = rx.recv_deadline(deadline) {
        let done = !results.searching;
        last = Some(results);
        if done {
            break;
        }
    }
    let Some(results) = last else {
        return Found {
            more: true,
            ..Found::default()
        };
    };
    let hits: Vec<Hit> = results
        .hits
        .iter()
        .take(limit)
        .map(|hit| {
            let is_dir = hit.entry.is_dir_like();
            Hit {
                path: folder.join(&*hit.rel),
                is_dir,
                size: (!is_dir).then_some(hit.entry.size),
            }
        })
        .collect();
    let all = !results.searching && !results.truncated;
    let matched = results.matched as usize;
    Found {
        more: !all || matched > hits.len(),
        total: all.then_some(matched),
        hits,
    }
}

/// No Arke is running (`arke.exe --api` answering by itself): no windows.
pub(crate) struct NotRunning;

impl Env for NotRunning {
    fn snapshot(&self) -> Snapshot {
        Snapshot::default()
    }

    fn probe(&self, path: &Path) -> Probe {
        probe(path)
    }

    fn search(&self, _: &Search) -> Result<Found, ApiError> {
        // The computer index lives in a running Arke (and `arke.exe --api` never reads it).
        Err(ApiError::new(ErrorCode::Unavailable, "Arke is not running"))
    }
}

/// Answers a request from either channel and queues its work for the UI thread.
pub(crate) fn serve(request: &[u8], target: Target, queue: &flume::Sender<Action>) -> Vec<u8> {
    let answer = answer(request, target, &Live);
    if let Some(action) = answer.action
        && queue.send(action).is_err()
    {
        return error_reply(&ApiError::new(ErrorCode::Unavailable, "Arke is quitting"));
    }
    answer.reply
}

/// What `path` is. Checked on a helper thread so a share that stopped answering can't hold the
/// caller (the window procedure) longer than [`PROBE_TIMEOUT`].
pub(crate) fn probe(path: &Path) -> Probe {
    if off_disk(path) {
        return Probe::Unknown;
    }
    let (tx, rx) = flume::bounded(1);
    let owned = path.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("api-probe".into())
        .spawn(move || {
            // `C:\docs\pack.zip\`: the archive as a folder, where `C:\docs\pack.zip` is the file.
            let as_folder = arke_core::path::ends_with_separator(&owned);
            let place = || crate::explorer::enter::place_through(&owned).map(Probe::Archive);
            let found = match std::fs::metadata(&owned) {
                Ok(meta) if meta.is_dir() => Probe::Folder,
                Ok(_) => as_folder.then(place).flatten().unwrap_or(Probe::File),
                Err(err) => place().unwrap_or_else(|| {
                    if err.kind() == std::io::ErrorKind::NotFound {
                        Probe::Missing
                    } else {
                        Probe::Unknown
                    }
                }),
            };
            let _ = tx.send(found);
        });
    if spawned.is_err() {
        return Probe::Unknown;
    }
    rx.recv_timeout(PROBE_TIMEOUT).unwrap_or(Probe::Unknown)
}

// ─── Snapshot

/// What a pane shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Location {
    Folder(PathBuf),
    /// SFTP or WebDAV
    Remote(String),
    Search {
        /// What is searched; `None` for the whole PC
        path: Option<PathBuf>,
        query: String,
    },
    /// A folder in an archive: it has no path another program could open
    Archive {
        /// The archive file
        file: PathBuf,
        /// Where in it, `/` between the names; empty at its top
        inside: String,
    },
    Home,
    RecycleBin,
    /// Settings, What's new and other pages
    Other,
}

/// A page over a pane (`workspace/pages.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    Home,
    RecycleBin,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PaneState {
    pub(crate) location: Location,
    /// Full paths (URLs on a server)
    pub(crate) selection: Vec<String>,
    /// The rename box, while one is open
    pub(crate) rename: Option<RenameState>,
}

/// An open rename box (#1879).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RenameState {
    pub(crate) text: String,
    /// The bytes selected in it (empty: the caret)
    pub(crate) selected: Range<usize>,
    /// The extension left out of the box, with its dot; empty when it holds the whole name
    pub(crate) extension: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TabState {
    pub(crate) panes: Vec<PaneState>,
    pub(crate) active_pane: usize,
    /// It is the one shown on the other side of a window in two sides.
    pub(crate) beside: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WindowState {
    pub(crate) hwnd: isize,
    pub(crate) tabs: Vec<TabState>,
    pub(crate) active_tab: usize,
}

impl WindowState {
    fn active_pane(&self) -> Option<&PaneState> {
        let tab = self.tabs.get(self.active_tab)?;
        tab.panes.get(tab.active_pane)
    }
}

/// The windows a reply describes.
#[derive(Clone, Debug, Default)]
pub(crate) struct Snapshot {
    pub(crate) windows: Vec<Arc<WindowState>>,
}

impl Snapshot {
    /// The window a request is for (see [`Target`]).
    fn window(&self, target: Target) -> Option<&WindowState> {
        let sent_to = match target {
            Target::Window(hwnd) => self.windows.iter().find(|w| w.hwnd == hwnd),
            Target::LastUsed => None,
        };
        sent_to.or_else(|| self.windows.first()).map(Arc::as_ref)
    }
}

/// A pane as a window renders it, for [`publish`].
pub(crate) struct PaneInput<'a> {
    pub(crate) explorer: &'a Explorer,
    pub(crate) page: Option<Page>,
    /// The rename box, while one is open: what it holds, and the extension left out of it.
    pub(crate) rename: Option<(&'a TextInput, &'a str)>,
}

pub(crate) struct TabInput<'a> {
    pub(crate) panes: Vec<PaneInput<'a>>,
    pub(crate) active_pane: usize,
    pub(crate) beside: bool,
}

/// What a pane's state is made from. Every frame compares it with the pane in place
/// ([`Self::matches`]), which reads a few numbers and one path and builds nothing; only when
/// something moved is the state built again and the key taken anew.
#[derive(Debug)]
struct PaneKey {
    spot: Spot,
    /// The selection's revision, which every change to it moves (names, cursor, anchor): which
    /// names are selected, without walking them however many there are.
    selection: u64,
    /// The listing (its order is the selection's order): its generation and version, which every
    /// change bumps (the list itself can change in place, at the same address).
    entries: (u64, u64),
    /// Search results shown: see [`SearchKey`].
    search: Option<SearchKey>,
    /// The rename box, compared in place.
    rename: Option<RenameState>,
}

/// Search results shown: the hits (by address), the cursor, whether the user picked a
/// selection, and that selection's revision.
type SearchKey = (usize, Option<usize>, bool, u64);

/// Where a pane is, as [`location_of`] reads it: what the location is made from (the path, not
/// the URL a server's location is written as), so a frame compares it without building it.
#[derive(Debug)]
enum Spot {
    Page(Page),
    Search {
        path: Option<PathBuf>,
        query: String,
    },
    Path(Option<PathBuf>),
}

impl Spot {
    fn of(pane: &PaneInput<'_>) -> Self {
        if let Some(page) = pane.page {
            return Self::Page(page);
        }
        let explorer = pane.explorer;
        if searching(explorer) {
            return Self::Search {
                path: search_root(explorer).map(Path::to_path_buf),
                query: explorer.query.clone(),
            };
        }
        Self::Path(explorer.display_path().map(Path::to_path_buf))
    }

    /// Whether `pane` is still where this says, compared in place.
    fn is(&self, pane: &PaneInput<'_>) -> bool {
        let explorer = pane.explorer;
        match (self, pane.page) {
            (Self::Page(was), Some(now)) => *was == now,
            (Self::Page(_), None) | (Self::Search { .. } | Self::Path(_), Some(_)) => false,
            (Self::Search { path, query }, None) => {
                searching(explorer)
                    && *query == explorer.query
                    && path.as_deref() == search_root(explorer)
            }
            (Self::Path(path), None) => {
                !searching(explorer) && path.as_deref() == explorer.display_path()
            }
        }
    }
}

impl PaneKey {
    fn of(pane: &PaneInput<'_>) -> Self {
        let explorer = pane.explorer;
        Self {
            spot: Spot::of(pane),
            selection: explorer.selection.revision(),
            entries: entries_key(explorer),
            search: search_key(explorer),
            rename: rename_of(pane),
        }
    }

    /// Whether the key taken now would be this one.
    fn matches(&self, pane: &PaneInput<'_>) -> bool {
        let explorer = pane.explorer;
        self.selection == explorer.selection.revision()
            && self.entries == entries_key(explorer)
            && self.search == search_key(explorer)
            && self.spot.is(pane)
            && match (&self.rename, pane.rename) {
                (None, None) => true,
                (Some(was), Some((input, extension))) => {
                    was.text == input.text()
                        && was.selected == input.selection()
                        && was.extension == extension
                }
                _ => false,
            }
    }
}

#[derive(Debug)]
struct TabKey {
    active_pane: usize,
    beside: bool,
    panes: Vec<PaneKey>,
}

#[derive(Debug)]
struct WindowKey {
    hwnd: isize,
    active_tab: usize,
    tabs: Vec<TabKey>,
}

impl WindowKey {
    fn of(hwnd: isize, active_tab: usize, tabs: &[TabInput<'_>]) -> Self {
        Self {
            hwnd,
            active_tab,
            tabs: tabs
                .iter()
                .map(|tab| TabKey {
                    active_pane: tab.active_pane,
                    beside: tab.beside,
                    panes: tab.panes.iter().map(PaneKey::of).collect(),
                })
                .collect(),
        }
    }

    /// Whether the key taken now would be this one, compared in place.
    fn matches(&self, hwnd: isize, active_tab: usize, tabs: &[TabInput<'_>]) -> bool {
        self.hwnd == hwnd
            && self.active_tab == active_tab
            && self.tabs.len() == tabs.len()
            && self.tabs.iter().zip(tabs).all(|(was, tab)| {
                was.active_pane == tab.active_pane
                    && was.beside == tab.beside
                    && was.panes.len() == tab.panes.len()
                    && was
                        .panes
                        .iter()
                        .zip(&tab.panes)
                        .all(|(key, pane)| key.matches(pane))
            })
    }
}

struct Published {
    key: WindowKey,
    state: Arc<WindowState>,
}

/// Each workspace window's state, by GPUI window id.
static WINDOWS: Mutex<BTreeMap<u64, Published>> = Mutex::new(BTreeMap::new());

/// The pane is showing search results.
fn searching(explorer: &Explorer) -> bool {
    explorer.searching() && !explorer.query.trim().is_empty()
}

fn location_of(pane: &PaneInput<'_>) -> Location {
    match pane.page {
        Some(Page::Home) => return Location::Home,
        Some(Page::RecycleBin) => return Location::RecycleBin,
        Some(Page::Other) => return Location::Other,
        None => {}
    }
    let explorer = pane.explorer;
    if searching(explorer) {
        let path = search_root(explorer);
        if path.is_some_and(in_archive) {
            return Location::Other;
        }
        return Location::Search {
            path: path.map(Path::to_path_buf),
            query: explorer.query.clone(),
        };
    }
    let Some(path) = explorer.display_path() else {
        return Location::Other;
    };
    match site_of(path) {
        Site::Disk => Location::Folder(path.to_path_buf()),
        Site::Server(url) => Location::Remote(url.to_string()),
        Site::Archive(place) => {
            // Through every archive, for one in another: as the path bar shows it.
            let shown = place.shown();
            let inside = shown.strip_prefix(place.file()).unwrap_or(&shown);
            Location::Archive {
                file: place.file().to_path_buf(),
                inside: inside
                    .to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/"),
            }
        }
        Site::Unknown => Location::Other,
    }
}

/// What a search searches: `None` for the whole PC.
fn search_root(explorer: &Explorer) -> Option<&Path> {
    match explorer.active_scope() {
        Scope::Computer => None,
        Scope::Here | Scope::Subfolders => explorer
            .search
            .results
            .as_ref()
            .map(|r| r.root.as_path())
            .or_else(|| explorer.display_path()),
    }
}

/// A path as replies give it: a server location as its URL.
fn path_text(path: &Path) -> String {
    match site_of(path) {
        Site::Server(url) => url.to_string(),
        Site::Disk | Site::Archive(_) | Site::Unknown => path.to_string_lossy().into_owned(),
    }
}

fn rename_of(pane: &PaneInput<'_>) -> Option<RenameState> {
    pane.rename.map(|(input, extension)| RenameState {
        text: input.text().to_owned(),
        selected: input.selection(),
        extension: extension.to_owned(),
    })
}

/// The listing's generation and version (see [`PaneKey::entries`]).
fn entries_key(explorer: &Explorer) -> (u64, u64) {
    explorer
        .model
        .as_ref()
        .map_or((0, 0), |m| (m.generation, m.version))
}

/// See [`SearchKey`]; `None` while no search results are shown.
fn search_key(explorer: &Explorer) -> Option<SearchKey> {
    let pick = &explorer.search_pick;
    explorer
        .search
        .results
        .as_ref()
        .filter(|_| searching(explorer))
        .map(|r| {
            (
                Arc::as_ptr(&r.hits) as usize,
                explorer.search.cursor,
                pick.picked,
                pick.selection.revision(),
            )
        })
}

/// The selection as full paths: the items selected in list order, or in a search the results
/// selected (as the menus take them). None in an archive, whose items have no path to give.
fn selection_of(pane: &PaneInput<'_>) -> Vec<String> {
    if pane.page.is_some() {
        return Vec::new();
    }
    let explorer = pane.explorer;
    if searching(explorer) {
        if search_root(explorer).is_some_and(in_archive) {
            return Vec::new();
        }
        return explorer
            .selected_hits()
            .iter()
            .map(|(path, _)| path_text(path))
            .collect();
    }
    let selection = &explorer.selection;
    let Some(model) = explorer.model.as_ref().filter(|_| !selection.is_empty()) else {
        return Vec::new();
    };
    if in_archive(&model.path) {
        return Vec::new();
    }
    let mut names: Vec<&Arc<str>> = model
        .entries
        .iter()
        .filter(|e| selection.contains(&e.name))
        .map(|e| &e.name)
        .collect();
    if names.len() < selection.len() {
        // Some aren't in the listing (still loading, or in an expanded tree folder): those go
        // after, by name.
        let seen: HashSet<Arc<str>> = names.iter().map(|n| Arc::clone(*n)).collect();
        let mut rest: Vec<&Arc<str>> = selection.names().filter(|n| !seen.contains(*n)).collect();
        rest.sort_unstable();
        names.extend(rest);
    }
    names
        .into_iter()
        .map(|name| path_text(&model.path.join(&**name)))
        .collect()
}

/// Keeps the state of one window fresh; called as it renders. When nothing it is made from
/// changed (nearly every frame) nothing is built: the last key is compared with the panes in
/// place. Returns whether the state was built and published again.
pub(crate) fn publish(window: u64, hwnd: isize, active_tab: usize, tabs: &[TabInput<'_>]) -> bool {
    let same = WINDOWS
        .lock()
        .get(&window)
        .is_some_and(|p| p.key.matches(hwnd, active_tab, tabs));
    if same {
        return false;
    }
    let key = WindowKey::of(hwnd, active_tab, tabs);
    let state = Arc::new(window_state(hwnd, active_tab, tabs));
    WINDOWS.lock().insert(window, Published { key, state });
    true
}

/// A window's state, selections listed.
pub(crate) fn window_state(hwnd: isize, active_tab: usize, tabs: &[TabInput<'_>]) -> WindowState {
    WindowState {
        hwnd,
        active_tab,
        tabs: tabs
            .iter()
            .map(|tab| TabState {
                active_pane: tab.active_pane,
                beside: tab.beside,
                panes: tab
                    .panes
                    .iter()
                    .map(|pane| PaneState {
                        location: location_of(pane),
                        selection: selection_of(pane),
                        rename: rename_of(pane),
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// A window closed.
pub(crate) fn forget(window: u64) {
    WINDOWS.lock().remove(&window);
}

/// The GPUI window id of the workspace window `hwnd`.
pub(crate) fn window_of(hwnd: isize) -> Option<u64> {
    WINDOWS
        .lock()
        .iter()
        .find(|(_, p)| p.state.hwnd == hwnd)
        .map(|(id, _)| *id)
}

/// The published windows: in `order` (HWNDs front to back), leaving out those not in it, or in
/// the order they opened.
pub(crate) fn snapshot(order: Option<&[isize]>) -> Snapshot {
    let mut windows: Vec<Arc<WindowState>> = WINDOWS
        .lock()
        .values()
        .map(|p| Arc::clone(&p.state))
        .collect();
    if let Some(order) = order {
        windows.retain(|w| order.contains(&w.hwnd));
        windows.sort_by_key(|w| order.iter().position(|h| *h == w.hwnd));
    }
    Snapshot { windows }
}

// ─── Command line

/// Writes a reply to the launching terminal (or wherever stdout goes) and returns the exit code:
/// 1 for an error reply.
pub(crate) fn print_reply(reply: &[u8]) -> std::process::ExitCode {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(reply);
    let _ = out.write_all(b"\n");
    let _ = out.flush();
    if is_error(reply) {
        std::process::ExitCode::FAILURE
    } else {
        std::process::ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_request_mangled_by_windows_powershell_is_read_from_the_raw_command_line() {
        // PowerShell 7.3+ and cmd: the argument is the JSON.
        let json = r#"{"v":1,"cmd":"state"}"#;
        assert_eq!(command_line_request(json, "ignored"), json);
        // Windows PowerShell 5.1: the quotes are gone from the argument, not from the line.
        let raw = r#""C:\Program Files\Arke\arke.exe" --api {"v":1,"cmd":"state"}"#;
        assert_eq!(command_line_request("{v:1,cmd:state}", raw), json);
        // ... and with a space in it, the whole request is wrapped in one more pair.
        let open = r#"{"v":1,"cmd":"open","path":"S:\\Studio\\Client work","new_tab":true}"#;
        let raw = format!(r#"arke.exe --api "{open}""#);
        assert_eq!(command_line_request("{v:1,cmd:open,path:S:", &raw), open);
        // Not JSON either way: the argument as given, for the bad_request reply.
        assert_eq!(
            command_line_request("state", "arke.exe --api state"),
            "state"
        );
        assert_eq!(command_line_request("", "arke.exe --api"), "");
    }

    #[test]
    fn piped_requests_are_read_in_any_encoding_powershell_uses() {
        let json = r#"{"v":1,"cmd":"state"}"#;
        assert_eq!(stdin_text(json.as_bytes()), json);
        let bom: Vec<u8> = [0xEF, 0xBB, 0xBF].into_iter().chain(json.bytes()).collect();
        assert_eq!(stdin_text(&bom), json);
        let le: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(json.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(stdin_text(&le), json);
        let be: Vec<u8> = [0xFE, 0xFF]
            .into_iter()
            .chain(json.encode_utf16().flat_map(u16::to_be_bytes))
            .collect();
        assert_eq!(stdin_text(&be), json);
    }

    use super::*;

    struct Fake {
        snapshot: Snapshot,
        probe: Probe,
    }

    impl Env for Fake {
        fn snapshot(&self) -> Snapshot {
            self.snapshot.clone()
        }

        fn probe(&self, _: &Path) -> Probe {
            self.probe.clone()
        }

        fn search(&self, _: &Search) -> Result<Found, ApiError> {
            Ok(Found::default())
        }
    }

    /// A computer index of a few items, which notes what it was asked and on which thread.
    struct FakeIndex {
        asked: Mutex<Vec<(Search, std::thread::ThreadId)>>,
        /// `Err` for an index that is off or still being built
        index: Result<Vec<Hit>, &'static str>,
    }

    impl Env for FakeIndex {
        fn snapshot(&self) -> Snapshot {
            Snapshot::default()
        }

        fn probe(&self, _: &Path) -> Probe {
            Probe::Unknown
        }

        fn search(&self, search: &Search) -> Result<Found, ApiError> {
            self.asked
                .lock()
                .push((search.clone(), std::thread::current().id()));
            match &self.index {
                Ok(hits) => Ok(Found {
                    hits: hits.iter().take(search.limit).cloned().collect(),
                    more: hits.len() > search.limit,
                    total: Some(hits.len()),
                }),
                Err(why) => Err(ApiError::new(ErrorCode::Unavailable, *why)),
            }
        }
    }

    fn hit(path: &str, is_dir: bool, size: Option<u64>) -> Hit {
        Hit {
            path: PathBuf::from(path),
            is_dir,
            size,
        }
    }

    fn env(probe: Probe) -> Fake {
        Fake {
            snapshot: Snapshot::default(),
            probe,
        }
    }

    fn reply(request: &str, probe: Probe) -> (Value, Option<Action>) {
        let answer = answer(request.as_bytes(), Target::LastUsed, &env(probe));
        (
            serde_json::from_slice(&answer.reply).unwrap(),
            answer.action,
        )
    }

    fn code(request: &str) -> String {
        let (value, action) = reply(request, Probe::Folder);
        assert!(action.is_none(), "an error queues nothing: {request}");
        assert_eq!(value["v"], 1);
        value["error"]["code"].as_str().unwrap().to_owned()
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn requests_parse() {
        assert_eq!(
            parse(br#"{"v":1,"cmd":"state","extra":[1,2]}"#),
            Ok(Request::State { selection: true })
        );
        assert_eq!(
            parse(br#"{"v":1,"cmd":"state","selection":false}"#),
            Ok(Request::State { selection: false })
        );
        assert_eq!(
            parse(br#"{"v":1,"cmd":"state","selection":"no"}"#).map_err(|e| e.code),
            Err(ErrorCode::BadRequest)
        );
        assert_eq!(parse(br#"{"cmd":"commands","v":1}"#), Ok(Request::Commands));
        // With the terminating NUL a `WM_COPYDATA` sender counted.
        assert_eq!(
            parse(b"{\"v\":1,\"cmd\":\"state\"}\0"),
            Ok(Request::State { selection: true })
        );
        assert_eq!(
            parse(br#"{"v":1,"cmd":"open","path":"C:\\work"}"#),
            Ok(Request::Open {
                path: PathBuf::from(r"C:\work"),
                new_tab: false,
                select: Vec::new(),
            })
        );
        assert_eq!(
            parse(
                r#"{"v":1,"cmd":"open","path":"C:\\測試","new_tab":true,"select":["a b.txt","C:\\測試\\c.txt"]}"#
                    .as_bytes()
            ),
            Ok(Request::Open {
                path: PathBuf::from(r"C:\測試"),
                new_tab: true,
                // A full path stands for its name.
                select: vec!["a b.txt".into(), "c.txt".into()],
            })
        );
        assert_eq!(
            parse(br#"{"v":1,"cmd":"run","id":"refresh"}"#),
            Ok(Request::Run {
                id: "refresh".into()
            })
        );
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn every_error_code() {
        for request in [
            "not json",
            "[1]",
            r#"{"cmd":"state"}"#,
            r#"{"v":"1","cmd":"state"}"#,
            r#"{"v":1}"#,
            r#"{"v":1,"cmd":5}"#,
            r#"{"v":1,"cmd":"open"}"#,
            r#"{"v":1,"cmd":"open","path":""}"#,
            r#"{"v":1,"cmd":"open","path":"C:\\x","new_tab":"yes"}"#,
            r#"{"v":1,"cmd":"open","path":"C:\\x","select":"a.txt"}"#,
            r#"{"v":1,"cmd":"open","path":"C:\\x","select":[1]}"#,
            r#"{"v":1,"cmd":"open","path":"relative\\x"}"#,
            r#"{"v":1,"cmd":"run"}"#,
            r#"{"v":1,"cmd":"search"}"#,
            r#"{"v":1,"cmd":"search","query":""}"#,
            r#"{"v":1,"cmd":"search","query":"  "}"#,
            r#"{"v":1,"cmd":"search","query":5}"#,
            r#"{"v":1,"cmd":"search","query":"report tag:work"}"#,
            r#"{"v":1,"cmd":"search","query":"a","limit":0}"#,
            r#"{"v":1,"cmd":"search","query":"a","limit":-3}"#,
            r#"{"v":1,"cmd":"search","query":"a","limit":2.5}"#,
            r#"{"v":1,"cmd":"search","query":"a","limit":"9"}"#,
            r#"{"v":1,"cmd":"search","query":"a","scope":"folder"}"#,
            r#"{"v":1,"cmd":"search","query":"a","scope":1}"#,
        ] {
            assert_eq!(code(request), "bad_request", "{request}");
        }
        assert_eq!(code(r#"{"v":2,"cmd":"state"}"#), "unsupported_version");
        assert_eq!(code(r#"{"v":0}"#), "unsupported_version");
        assert_eq!(code(r#"{"v":1,"cmd":"explode"}"#), "unknown_command");
        // The test command is there only in a process started for tests.
        if !crate::fresh_redraw::enabled() {
            assert_eq!(code(r#"{"v":1,"cmd":"fresh_redraw"}"#), "unknown_command");
        }
        assert_eq!(
            code(r#"{"v":1,"cmd":"run","id":"no_such_thing"}"#),
            "unknown_command"
        );
        assert_eq!(code(r#"{"v":1,"cmd":"run","id":"delete"}"#), "not_allowed");
        let (value, action) = reply(r#"{"v":1,"cmd":"open","path":"C:\\gone"}"#, Probe::Missing);
        assert_eq!(value["error"]["code"], "not_found");
        assert!(value["error"]["message"].as_str().is_some());
        assert!(action.is_none());
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn open_queues_the_folder_and_what_to_select() {
        let (value, action) = reply(
            r#"{"v":1,"cmd":"open","path":"C:\\work","new_tab":true,"select":["a.txt"]}"#,
            Probe::Folder,
        );
        assert_eq!(value, json!({ "v": 1, "ok": true }));
        assert_eq!(
            action,
            Some(Action::Open {
                target: Target::LastUsed,
                path: PathBuf::from(r"C:\work"),
                new_tab: true,
                select: vec!["a.txt".into()],
            })
        );
        // A file: its folder, with it selected.
        let (_, action) = reply(
            r#"{"v":1,"cmd":"open","path":"C:\\work\\report.docx"}"#,
            Probe::File,
        );
        assert_eq!(
            action,
            Some(Action::Open {
                target: Target::LastUsed,
                path: PathBuf::from(r"C:\work"),
                new_tab: false,
                select: vec!["report.docx".into()],
            })
        );
        // A path through an archive: the place in it.
        let place = PathBuf::from("archive://C:/work/a.zip!/in");
        let (_, action) = reply(
            r#"{"v":1,"cmd":"open","path":"C:\\work\\a.zip\\in"}"#,
            Probe::Archive(place.clone()),
        );
        let opened = match action {
            Some(Action::Open { path, .. }) => Some(path),
            _ => None,
        };
        assert_eq!(opened, Some(place));
        // A share that doesn't answer in time is opened as it is.
        let (value, action) = reply(
            r#"{"v":1,"cmd":"open","path":"\\\\nas\\x"}"#,
            Probe::Unknown,
        );
        assert_eq!(value["ok"], true);
        assert!(matches!(action, Some(Action::Open { .. })));
    }

    #[test]
    fn run_queues_allowed_commands_only() {
        let answer = answer(
            br#"{"v":1,"cmd":"run","id":"refresh"}"#,
            Target::Window(0x1234),
            &env(Probe::Folder),
        );
        assert_eq!(
            answer.action,
            Some(Action::Run {
                target: Target::Window(0x1234),
                id: "refresh",
            })
        );
        for blocked in [
            "paste",
            "paste_shortcut",
            "delete",
            "delete_permanently",
            "new_folder",
            "undo",
            "redo",
            "copy_to_peer",
            "move_to_peer",
        ] {
            let request = format!(r#"{{"v":1,"cmd":"run","id":"{blocked}"}}"#);
            assert_eq!(code(&request), "not_allowed", "{blocked}");
        }
    }

    #[test]
    fn commands_list_leaves_out_the_ones_that_change_files() {
        let (value, _) = reply(r#"{"v":1,"cmd":"commands"}"#, Probe::Folder);
        let ids: Vec<&str> = value["commands"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&"refresh") && ids.contains(&"new_tab"));
        for blocked in ["paste", "delete", "undo", "copy_to_peer", "move_to_peer"] {
            assert!(!ids.contains(&blocked), "{blocked}");
        }
        for command in value["commands"].as_array().unwrap() {
            assert!(!command["name"].as_str().unwrap().is_empty());
        }
    }

    #[test]
    fn no_arke_running_has_no_windows() {
        let answer = answer(br#"{"v":1,"cmd":"state"}"#, Target::LastUsed, &NotRunning);
        assert_eq!(
            serde_json::from_slice::<Value>(&answer.reply).unwrap(),
            json!({ "v": 1, "windows": [] })
        );
        assert!(!is_error(&answer.reply));
        assert!(is_error(&error_reply(&bad("x"))));
        assert!(is_error(b"garbage"));
    }

    #[test]
    fn state_lists_windows_front_to_back() {
        let window = |hwnd: isize, location: Location| {
            Arc::new(WindowState {
                hwnd,
                tabs: vec![TabState {
                    panes: vec![PaneState {
                        location,
                        selection: Vec::new(),
                        rename: None,
                    }],
                    active_pane: 0,
                    beside: false,
                }],
                active_tab: 0,
            })
        };
        let snapshot = Snapshot {
            windows: vec![
                window(0x1A2B3C, Location::Home),
                window(
                    0x10,
                    Location::Search {
                        path: None,
                        query: "report".into(),
                    },
                ),
            ],
        };
        let value = state_json(&snapshot, true);
        assert_eq!(
            value["windows"][0]["tabs"][0]["panes"][0]["selection"],
            json!([])
        );
        // Asked without the selection: the field isn't there, the rest is the same.
        let lean = state_json(&snapshot, false);
        let pane = &lean["windows"][0]["tabs"][0]["panes"][0];
        assert!(pane.get("selection").is_none(), "{pane}");
        assert_eq!(pane["location"], json!({ "kind": "home" }));
        assert_eq!(value["windows"][0]["hwnd"], "0x1A2B3C");
        assert_eq!(value["windows"][0]["active"], true);
        assert_eq!(value["windows"][1]["active"], false);
        assert_eq!(
            value["windows"][0]["tabs"][0]["panes"][0]["location"],
            json!({ "kind": "home" })
        );
        // The whole PC: no path.
        assert_eq!(
            value["windows"][1]["tabs"][0]["panes"][0]["location"],
            json!({ "kind": "search", "query": "report" })
        );
        assert_eq!(
            location_json(&Location::Search {
                path: Some(PathBuf::from(r"D:\Work")),
                query: "x".into(),
            }),
            json!({ "kind": "search", "path": r"D:\Work", "query": "x" })
        );
        assert_eq!(
            location_json(&Location::Remote("sftp://host/home".into())),
            json!({ "kind": "remote", "url": "sftp://host/home" })
        );
        assert_eq!(
            location_json(&Location::RecycleBin),
            json!({ "kind": "recycle_bin" })
        );
        assert_eq!(location_json(&Location::Other), json!({ "kind": "other" }));
        let archive = Location::Archive {
            file: PathBuf::from("pack.zip"),
            inside: String::from("photos/2024"),
        };
        assert_eq!(
            location_json(&archive),
            json!({ "kind": "archive", "path": "pack.zip", "inside": "photos/2024" })
        );
    }

    #[test]
    fn requests_encode_back_to_the_same_request() {
        for request in [
            Request::State { selection: true },
            Request::State { selection: false },
            Request::Commands,
            Request::Open {
                path: PathBuf::from(r"C:\測試\a b"),
                new_tab: true,
                select: vec!["x.txt".into()],
            },
            Request::Run {
                id: "refresh".into(),
            },
            whole_computer("報告 ext:pdf", 7),
            Request::Search(Search {
                query: "x".into(),
                limit: 1,
                folder: Some(PathBuf::from(r"D:\工作 a")),
                kind: Some(Kind::Folder),
            }),
            Request::RenameText {
                text: "報告.docx".into(),
                caret: Some(2),
            },
            Request::RenameText {
                text: String::new(),
                caret: None,
            },
        ] {
            assert_eq!(parse(encode_request(&request).as_bytes()), Ok(request));
        }
    }

    #[test]
    fn relative_paths_become_absolute_on_the_command_line() {
        let Request::Open { path, .. } = absolute(Request::Open {
            path: PathBuf::from("sub"),
            new_tab: false,
            select: Vec::new(),
        }) else {
            panic!("still an open request");
        };
        assert!(
            path.is_absolute() && path.ends_with("sub"),
            "{}",
            path.display()
        );
        let Request::Search(search) = absolute(Request::Search(Search {
            query: "x".into(),
            limit: 1,
            folder: Some(PathBuf::from("sub")),
            kind: None,
        })) else {
            panic!("still a search");
        };
        assert_eq!(search.folder, Some(path));
        assert_eq!(absolute(whole_computer("x", 1)), whole_computer("x", 1));
    }

    fn whole_computer(query: &str, limit: usize) -> Request {
        Request::Search(Search {
            query: query.into(),
            limit,
            folder: None,
            kind: None,
        })
    }

    #[test]
    fn search_requests_parse_with_defaults_and_a_capped_limit() {
        let search = |json: &str| parse(json.as_bytes());
        let request = |query: &str, limit: usize| Ok(whole_computer(query, limit));
        assert_eq!(
            search(r#"{"v":1,"cmd":"search","query":"report ext:pdf"}"#),
            request("report ext:pdf", 50)
        );
        assert_eq!(
            search(
                r#"{"v":1,"cmd":"search","query":"report ext:pdf","limit":50,"scope":"computer"}"#
            ),
            request("report ext:pdf", 50)
        );
        // `null` is as good as leaving it out.
        assert_eq!(
            search(r#"{"v":1,"cmd":"search","query":"a","limit":null,"scope":null}"#),
            request("a", 50)
        );
        assert_eq!(
            search(r#"{"v":1,"cmd":"search","query":"a","limit":1}"#),
            request("a", 1)
        );
        assert_eq!(
            search(r#"{"v":1,"cmd":"search","query":"a","limit":1000}"#),
            request("a", 1000)
        );
        // Larger is cut to 1000, not refused, however large.
        assert_eq!(
            search(r#"{"v":1,"cmd":"search","query":"a","limit":1001}"#),
            request("a", 1000)
        );
        assert_eq!(
            search(r#"{"v":1,"cmd":"search","query":"a","limit":18446744073709551615}"#),
            request("a", 1000)
        );
        // The query is kept as written.
        assert_eq!(
            search(r#"{"v":1,"cmd":"search","query":" size:>1mb dm:today "}"#),
            request(" size:>1mb dm:today ", 50)
        );
    }

    #[test]
    fn search_replies_have_hits_and_no_ok() {
        let index = FakeIndex {
            asked: Mutex::new(Vec::new()),
            index: Ok(vec![
                hit(r"C:\docs\report.pdf", false, Some(12345)),
                hit(r"C:\docs\reports", true, None),
            ]),
        };
        let answer = answer(
            br#"{"v":1,"cmd":"search","query":"report"}"#,
            Target::LastUsed,
            &index,
        );
        assert!(answer.action.is_none());
        assert!(!is_error(&answer.reply));
        assert_eq!(
            serde_json::from_slice::<Value>(&answer.reply).unwrap(),
            json!({
                "v": 1,
                "hits": [
                    { "path": r"C:\docs\report.pdf", "is_dir": false, "size": 12345 },
                    { "path": r"C:\docs\reports", "is_dir": true, "size": null },
                ],
                "more": false,
                "total": 2,
            })
        );
        // Nothing found is an empty list, not an error; a total that isn't known is null.
        let empty = search_json(&Found::default());
        assert_eq!(
            empty,
            json!({ "v": 1, "hits": [], "more": false, "total": null })
        );
        let asked = index.asked.lock()[0].0.clone();
        assert_eq!(Request::Search(asked), whole_computer("report", 50));
    }

    /// A folder to search below and what to look for (#953): checked before anything is searched.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_search_can_be_of_one_folder_and_one_kind() {
        let search = |rest: &str| {
            parse(format!(r#"{{"v":1,"cmd":"search","query":"a \"b",{rest}}}"#).as_bytes())
        };
        let Ok(Request::Search(found)) =
            search(r#""path":"D:\\Work","scope":"folder","kind":"file""#)
        else {
            panic!("a search");
        };
        assert_eq!(found.folder, Some(PathBuf::from(r"D:\Work")));
        assert_eq!(found.kind, Some(Kind::File));
        // An open quote in the query doesn't take the filter along.
        let parsed = Query::parse(&found.text(), arke_core::index_query::Clock::default());
        assert_eq!(parsed.kind, Some(Kind::File));
        for wrong in [
            r#""path":"""#,
            r#""path":3"#,
            r#""path":"D:\\Work","scope":"computer""#,
            r#""scope":"folder""#,
            r#""scope":"drive""#,
            r#""kind":"image""#,
            r#""kind":true"#,
        ] {
            assert_eq!(
                search(wrong).map_err(|e| e.code),
                Err(ErrorCode::BadRequest),
                "{wrong}"
            );
        }
        let below = |path: &str, probe: Probe| {
            let request = format!(r#"{{"v":1,"cmd":"search","query":"a","path":"{path}"}}"#);
            let (value, _) = reply(&request, probe);
            value["error"]["code"].as_str().map(str::to_owned)
        };
        assert_eq!(below(r"D:\\Work", Probe::Folder), None);
        assert_eq!(
            below(r"D:\\Work", Probe::Missing).as_deref(),
            Some("not_found")
        );
        assert_eq!(
            below(r"D:\\a.txt", Probe::File).as_deref(),
            Some("bad_request")
        );
        assert_eq!(below("Work", Probe::Folder).as_deref(), Some("bad_request"));
        assert_eq!(
            below("sftp://host/x", Probe::Unknown).as_deref(),
            Some("bad_request")
        );
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_folder_is_searched_with_all_that_is_below_it() {
        let file = |name: &str| arke_core::Entry::new(name, arke_core::EntryKind::File, 7, None, 0);
        let dir = |name: &str| arke_core::Entry::new(name, arke_core::EntryKind::Dir, 0, None, 0);
        let fs = arke_core::fake::FakeFs::new();
        fs.insert_dir(
            r"D:\Work",
            vec![dir("reports"), file("report.txt"), file("b.txt")],
        );
        fs.insert_dir(
            r"D:\Work\reports",
            vec![file("report 2.txt"), file("r_eport.txt")],
        );
        let below = |search: &Search| {
            let fs = Arc::clone(&fs);
            let folder = search.folder.as_deref().unwrap();
            search_below(fs, None, folder, &search.text(), search.limit)
        };
        let mut search = Search {
            query: "report".into(),
            limit: 10,
            folder: Some(PathBuf::from(r"D:\Work")),
            kind: None,
        };
        let paths = |found: &Found| {
            let mut paths: Vec<String> = found
                .hits
                .iter()
                .map(|h| h.path.to_string_lossy().into_owned())
                .collect();
            paths.sort_unstable();
            paths
        };
        let found = below(&search);
        assert_eq!(
            paths(&found),
            [
                r"D:\Work\report.txt",
                r"D:\Work\reports",
                r"D:\Work\reports\report 2.txt"
            ]
        );
        assert_eq!((found.total, found.more), (Some(3), false));
        search.limit = 1;
        let found = below(&search);
        assert_eq!(
            (found.hits.len(), found.total, found.more),
            (1, Some(3), true)
        );
        search.kind = Some(Kind::Folder);
        let found = below(&search);
        assert_eq!(found.hits, [hit(r"D:\Work\reports", true, None)]);
        assert!(!found.more);
    }

    /// Text for the rename box (#1879): only while one is open in the window's active pane, its
    /// caret counted as Windows counts it, and nothing the box itself wouldn't take.
    #[test]
    fn rename_text_is_for_the_open_box() {
        let window = |hwnd: isize, extension: Option<&str>| {
            Arc::new(WindowState {
                hwnd,
                tabs: vec![TabState {
                    panes: vec![PaneState {
                        location: Location::Home,
                        selection: Vec::new(),
                        rename: extension.map(|extension| RenameState {
                            text: "😀a".into(),
                            selected: 4..5,
                            extension: extension.into(),
                        }),
                    }],
                    active_pane: 0,
                    beside: false,
                }],
                active_tab: 0,
            })
        };
        let env = Fake {
            snapshot: Snapshot {
                windows: vec![window(1, None), window(2, Some(".docx"))],
            },
            probe: Probe::Unknown,
        };
        let state = state_json(&env.snapshot, false);
        let pane = |w: usize| state["windows"][w]["tabs"][0]["panes"][0].clone();
        assert!(pane(0).get("rename").is_none());
        assert_eq!(
            pane(1)["rename"],
            json!({ "text": "😀a", "selection": [2, 3], "extension": ".docx" })
        );

        let ask = |rest: &str, target: Target| {
            let request = format!(r#"{{"v":1,"cmd":"rename_text",{rest}}}"#);
            let answer = answer(request.as_bytes(), target, &env);
            let value: Value = serde_json::from_slice(&answer.reply).unwrap();
            let code = value["error"]["code"].as_str().map(str::to_owned);
            (code, answer.action)
        };
        let second = Target::Window(2);
        for (caret, at) in [("null", 5), ("0", 0), ("1", 0), ("2", 4), ("99", 5)] {
            let (code, action) = ask(&format!(r#""text":"😀b","caret":{caret}"#), second);
            assert_eq!(code, None);
            assert_eq!(
                action,
                Some(Action::RenameText {
                    target: second,
                    text: "😀b".into(),
                    caret: at,
                }),
                "caret {caret}"
            );
        }
        // The window used last has no box open.
        let (code, action) = ask(r#""text":"b""#, Target::LastUsed);
        assert_eq!(code.as_deref(), Some("not_renaming"));
        assert!(action.is_none());
        let long = "x".repeat(251);
        for wrong in [
            r#""caret":1"#.to_owned(),
            r#""text":1"#.to_owned(),
            r#""text":"a\nb""#.to_owned(),
            r#""text":"b","caret":-1"#.to_owned(),
            format!(r#""text":"{long}""#),
        ] {
            let (code, action) = ask(&wrong, second);
            assert_eq!(code.as_deref(), Some("bad_request"), "{wrong}");
            assert!(action.is_none());
        }
    }

    #[test]
    fn a_search_is_answered_from_the_index_without_the_ui_thread() {
        let index = Arc::new(FakeIndex {
            asked: Mutex::new(Vec::new()),
            index: Ok((0..5)
                .map(|n| hit(&format!(r"C:\x\{n}.txt"), false, Some(n)))
                .collect()),
        });
        let caller = std::thread::current().id();
        // The window procedure and the pipe thread answer on threads of their own; the answer
        // needs nothing but the index (no GPUI context is made here).
        let on_pipe_thread = Arc::clone(&index);
        let reply = std::thread::spawn(move || {
            answer(
                br#"{"v":1,"cmd":"search","query":"x","limit":3}"#,
                Target::LastUsed,
                &*on_pipe_thread,
            )
            .reply
        })
        .join()
        .unwrap();
        let value: Value = serde_json::from_slice(&reply).unwrap();
        assert_eq!(value["hits"].as_array().unwrap().len(), 3);
        assert_eq!(value["hits"][2]["path"], r"C:\x\2.txt");
        let asked = index.asked.lock();
        assert_eq!(asked.len(), 1);
        assert_eq!((asked[0].0.query.as_str(), asked[0].0.limit), ("x", 3));
        assert_ne!(asked[0].1, caller, "asked from the thread that answered");
    }

    #[test]
    fn a_search_over_wm_copydata_is_not_run() {
        let index = FakeIndex {
            asked: Mutex::new(Vec::new()),
            index: Ok(vec![hit(r"C:\a.txt", false, Some(1))]),
        };
        let answer = answer(
            br#"{"v":1,"cmd":"search","query":"a"}"#,
            Target::Window(0x1234),
            &index,
        );
        let value: Value = serde_json::from_slice(&answer.reply).unwrap();
        assert_eq!(value["error"]["code"], "unavailable");
        assert!(
            value["error"]["message"]
                .as_str()
                .unwrap()
                .contains("--api")
        );
        assert!(index.asked.lock().is_empty(), "the index was not asked");
    }

    #[test]
    fn a_search_without_an_index_is_unavailable() {
        for why in ["the computer index is off", "still being built"] {
            let index = FakeIndex {
                asked: Mutex::new(Vec::new()),
                index: Err(why),
            };
            let answer = answer(
                br#"{"v":1,"cmd":"search","query":"x"}"#,
                Target::LastUsed,
                &index,
            );
            assert!(is_error(&answer.reply));
            let value: Value = serde_json::from_slice(&answer.reply).unwrap();
            assert_eq!(value["error"]["code"], "unavailable");
            assert_eq!(value["error"]["message"], why);
        }
        // `arke.exe --api` with no Arke running: there is no index to ask.
        let answer = answer(
            br#"{"v":1,"cmd":"search","query":"x"}"#,
            Target::LastUsed,
            &NotRunning,
        );
        let value: Value = serde_json::from_slice(&answer.reply).unwrap();
        assert_eq!(value["error"]["code"], "unavailable");
        assert!(answer.action.is_none());
    }

    #[test]
    fn existing_and_missing_paths_probe() {
        let here = std::env::current_dir().unwrap();
        assert_eq!(probe(&here), Probe::Folder);
        assert_eq!(probe(&here.join("arke-api-no-such-thing")), Probe::Missing);
        assert_eq!(probe(Path::new("sftp://host/x")), Probe::Unknown);
    }

    /// An archive's own path stays a file's, whose folder opens with it selected: the answer
    /// version 1 promised. With a separator behind it, or a path into it, it is a folder.
    #[test]
    fn a_path_through_an_archive_probes_as_the_place_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.zip");
        std::fs::write(&file, b"PK").unwrap();
        assert_eq!(probe(&file), Probe::File);
        let place = |inner| {
            let place = arke_core::archive_path::ArchivePath::new(&file, inner);
            Probe::Archive(place.unwrap().to_path())
        };
        assert_eq!(probe(&file.join("in").join("b")), place("in/b"));
        assert_eq!(probe(&file.join("")), place(""));
    }
}
