// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Single instance and background residency.
//!
//! The first Arke creates a named pipe and stays resident after its last window closes. Later
//! launches of `arke.exe` just pass the path to open to the resident process and exit, skipping GPU
//! init (about 260 ms). `arke.exe --api <json>` asks it integration API requests the same way
//! (`api.rs`); their reply is the JSON reply instead of a status byte.
//!
//! Guards against hangs:
//! - The sender's whole exchange has a timeout; if the resident process doesn't confirm a window in
//!   time, the sender opens one itself.
//! - The pipe (`platform/windows/pipe.rs`) accepts local clients only
//!   (`PIPE_REJECT_REMOTE_CLIENTS`), and its name includes the user and session plus
//!   debug/release, so instances never cross.
//! - No autostart of its own; residency only exists after the user launched Arke.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::bench::BenchMode;

/// How long the resident process waits for the window to open before replying failure so the sender
/// opens its own.
/// Long enough for a resident paged out while idle, or on a busy PC, to come back: at 2 s a second
/// Arke and window opened beside the one that was still coming (#933).
pub(crate) const SERVER_ACK_TIMEOUT: Duration = Duration::from_millis(8000);
/// Timeout for handing a window or a selection over to the resident process, past its own wait.
pub(crate) const OPEN_TIMEOUT: Duration = Duration::from_millis(9000);
/// Timeout for the sender's whole exchange (connect plus waiting for the ack).
pub(crate) const CLIENT_TIMEOUT: Duration = Duration::from_millis(3000);

// The transport, the system's own (Windows: a named pipe, `platform/windows/pipe.rs`; Linux: a
// Unix socket, `platform/linux/instance.rs`).
pub(crate) use crate::platform::sys::{
    Listener, ask, listen, process_exe, quit_resident_of, resident_exists, send, serve,
};

/// `arke.exe --new-window [path]`: a window of its own even in single window mode.
pub(crate) const NEW_WINDOW_ARG: &str = "--new-window";

/// Before a place that is no folder on the disk (a phone, a server, a place in an archive), in
/// Arke's own spelling: it is shown as it is. Without it `mtp://…` reads as a folder argument
/// Arke can't show and goes to File Explorer, which asks for an app to open the link.
pub(crate) const PLACE_ARG: &str = "--place";

/// What [`open_new_window`] starts Arke with.
fn new_window_args(path: Option<&Path>) -> Vec<std::ffi::OsString> {
    let mut args = vec![NEW_WINDOW_ARG.into()];
    if let Some(path) = path {
        if arke_core::site::off_disk(path) {
            args.push(PLACE_ARG.into());
        }
        args.push(path.into());
    }
    args
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OpenRequest {
    pub(crate) path: Option<PathBuf>,
    pub(crate) bench: Option<BenchMode>,
    pub(crate) bench_out: Option<PathBuf>,
    /// Sender start time in Unix ms, so measurements start from the moment of launch
    pub(crate) launched_unix_ms: u64,
    /// Open a page instead of a folder (the Recycle Bin; "home" from older versions' Win+E)
    pub(crate) page: Option<Page>,
    /// A window of its own even in single window mode ("Open in new window", the jump list's
    /// New window)
    pub(crate) new_window: bool,
    /// Asked for by the shell through the folder handler (`folder_com.rs`), not by a launch: the
    /// log says where a window came from, and single window mode overrides `new_window` there
    /// (`open_request::handle_open`).
    pub(crate) from_handler: bool,
}

/// A page Arke shows instead of a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    Home,
    RecycleBin,
}

impl Page {
    pub(crate) const fn target(self) -> arke_core::takeover::Target {
        match self {
            Self::Home => arke_core::takeover::Target::Home,
            Self::RecycleBin => arke_core::takeover::Target::RecycleBin,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Request {
    Open(OpenRequest),
    /// Select these items in the window showing their folder ("Show in folder" arrives after the
    /// folder was opened; see `platform/src/windows/openinfolder.rs`)
    Select {
        folder: PathBuf,
        items: Vec<PathBuf>,
    },
    Quit,
    /// `arke.exe --search <text>`: a window searching the whole computer for the text.
    Search(String),
    /// An integration API request (`api.rs`, `arke.exe --api <json>`): the JSON text. Its reply
    /// is the JSON reply, not a status byte.
    Api(String),
    /// Arke's Properties window for these items (full path, whether it is a folder): a program
    /// asked the desktop's file manager for them while Arke is it (Linux:
    /// `platform/linux/takeover.rs`).
    Properties(Vec<(PathBuf, bool)>),
}

/// The status byte that answers [`Request::Quit`] when file operations are running: Arke quits
/// once they are done (#1078).
pub(crate) const QUITS_LATER: u8 = 2;

/// The status byte that answers [`Request::Quit`] while the update Arke started as administrator
/// runs: Arke stays and starts the new version itself once that ends, so the installer that asked
/// needn't wait for it to be gone (#2165).
pub(crate) const STAYS_FOR_UPDATE: u8 = 3;

/// What the resident process answers a request with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    /// Handled or not (every request but [`Request::Api`])
    Status(bool),
    /// The reply to [`Request::Api`]
    Data(Vec<u8>),
}

impl From<bool> for Reply {
    fn from(handled: bool) -> Self {
        Self::Status(handled)
    }
}

// ─── Protocol: NUL-separated UTF-16 fields (Windows paths may not be valid UTF-8, so no string
// conversion)

fn push_field(out: &mut Vec<u16>, field: &[u16]) {
    out.extend_from_slice(field);
    out.push(0);
}

/// `s` in UTF-16, without a NUL: [`push_field`] ends each field.
fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

pub(crate) fn encode(req: &Request) -> Vec<u8> {
    let mut w = Vec::new();
    match req {
        Request::Quit => push_field(&mut w, &utf16("quit")),
        Request::Search(text) => {
            push_field(&mut w, &utf16("search"));
            push_field(&mut w, &utf16(text));
        }
        Request::Api(json) => {
            push_field(&mut w, &utf16("api"));
            push_field(&mut w, &utf16(json));
        }
        Request::Select { folder, items } => {
            push_field(&mut w, &utf16("select"));
            push_field(
                &mut w,
                &crate::platform::sys::os_str_to_wide(folder.as_os_str()),
            );
            for item in items {
                push_field(
                    &mut w,
                    &crate::platform::sys::os_str_to_wide(item.as_os_str()),
                );
            }
        }
        Request::Properties(items) => {
            push_field(&mut w, &utf16("properties"));
            for (item, folder) in items {
                push_field(&mut w, &utf16(if *folder { "d" } else { "f" }));
                push_field(
                    &mut w,
                    &crate::platform::sys::os_str_to_wide(item.as_os_str()),
                );
            }
        }
        Request::Open(open) => {
            push_field(&mut w, &utf16("open"));
            let path: Vec<u16> = open
                .path
                .as_ref()
                .map_or_default(|p| crate::platform::sys::os_str_to_wide(p.as_os_str()));
            push_field(&mut w, &path);
            let bench = match open.bench {
                None => "",
                Some(BenchMode::Startup) => "startup",
                Some(BenchMode::Scroll) => "scroll",
                Some(BenchMode::ScrollGrid) => "scroll-grid",
            };
            push_field(&mut w, &utf16(bench));
            let out: Vec<u16> = open
                .bench_out
                .as_ref()
                .map_or_default(|p| crate::platform::sys::os_str_to_wide(p.as_os_str()));
            push_field(&mut w, &out);
            push_field(&mut w, &utf16(&open.launched_unix_ms.to_string()));
            let page = match open.page {
                None => "",
                Some(Page::Home) => "home",
                Some(Page::RecycleBin) => "recycle",
            };
            push_field(&mut w, &utf16(page));
            push_field(&mut w, &utf16(if open.new_window { "new" } else { "" }));
            push_field(
                &mut w,
                &utf16(if open.from_handler { "handler" } else { "" }),
            );
        }
    }
    w.iter().flat_map(|u| u.to_le_bytes()).collect()
}

pub(crate) fn decode(bytes: &[u8]) -> Option<Request> {
    let (pairs, rest) = bytes.as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    let units: Vec<u16> = pairs.iter().map(|&c| u16::from_le_bytes(c)).collect();
    let mut fields = units.split(|&u| u == 0);
    let as_string = |f: &[u16]| String::from_utf16(f).ok();
    let as_path = |f: &[u16]| {
        (!f.is_empty()).then(|| PathBuf::from(crate::platform::sys::os_string_from_wide(f)))
    };
    match as_string(fields.next()?)?.as_str() {
        "quit" => Some(Request::Quit),
        "api" => Some(Request::Api(as_string(fields.next()?)?)),
        "search" => Some(Request::Search(as_string(fields.next()?)?)),
        "open" => {
            let path = as_path(fields.next()?);
            let bench = match as_string(fields.next()?)?.as_str() {
                "" => None,
                "scroll" => Some(BenchMode::Scroll),
                "scroll-grid" => Some(BenchMode::ScrollGrid),
                _ => Some(BenchMode::Startup),
            };
            let bench_out = as_path(fields.next()?);
            let launched_unix_ms = as_string(fields.next()?)?.parse().ok()?;
            // Absent when an older Arke sent it.
            let page = match fields.next().and_then(as_string).as_deref() {
                Some("home") => Some(Page::Home),
                Some("recycle") => Some(Page::RecycleBin),
                _ => None,
            };
            // Absent from older Arkes too.
            let new_window = fields.next().and_then(as_string).as_deref() == Some("new");
            let from_handler = fields.next().and_then(as_string).as_deref() == Some("handler");
            Some(Request::Open(OpenRequest {
                path,
                bench,
                bench_out,
                launched_unix_ms,
                page,
                new_window,
                from_handler,
            }))
        }
        "select" => {
            let folder = as_path(fields.next()?)?;
            // The last split piece is the empty tail after the final terminator.
            let items: Vec<PathBuf> = fields.filter_map(as_path).collect();
            Some(Request::Select { folder, items })
        }
        "properties" => {
            let mut items = Vec::new();
            // Pairs of a kind and a path; the empty tail after the final terminator ends them.
            while let Some(kind) = fields.next().filter(|f| !f.is_empty()) {
                let folder = as_string(kind)? == "d";
                items.push((as_path(fields.next()?)?, folder));
            }
            (!items.is_empty()).then_some(Request::Properties(items))
        }
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SendOutcome {
    /// Handled by the resident process
    Delivered,
    /// No resident process
    NoServer,
    /// Resident process exists but didn't handle it in time (or reported failure)
    Failed,
}

/// What [`ask`] got.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    /// The resident process's reply
    Replied(Vec<u8>),
    /// No resident process
    NoServer,
    /// Resident process exists but didn't answer in time, or is an Arke that doesn't know the API
    Failed,
}

/// What [`quit_resident_of`] did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Quit {
    /// No resident Arke, or it quit.
    Gone,
    /// It was asked but is still there after the timeout.
    StillRunning,
    /// The resident Arke runs another exe, so it was left alone.
    OtherCopy(PathBuf),
}

/// Whether two paths are the same file: compared after resolving links when both exist, and
/// without case (Windows paths).
pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    let text = |p: &Path| p.as_os_str().to_string_lossy().to_lowercase();
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => text(&a) == text(&b),
        _ => text(a) == text(b),
    }
}

/// Opens a new window by launching Arke again, on a background thread: at `path`, or where a new
/// window starts without one. In background mode the running process takes it over, so it's fast.
/// Marked as a new window, so single window mode doesn't turn it into a tab.
pub(crate) fn open_new_window(path: Option<PathBuf>) {
    // Tests run inside the test binary, which must not launch itself: they read what was asked.
    #[cfg(test)]
    NEW_WINDOWS.with(|asked| asked.borrow_mut().push(path));
    #[cfg(not(test))]
    crate::explorer::spawn_thread("new-window", move || {
        let spawned = crate::paths::own_exe().and_then(|exe| {
            let mut command = std::process::Command::new(exe);
            command.args(new_window_args(path.as_deref()));
            command.spawn()
        });
        match spawned {
            // Waited for on this thread: it hands the window to this process and ends at once
            // (or opens it itself, if that fails), and a process nobody waits for stays a zombie
            // on Linux until this one quits.
            Ok(mut child) => {
                if let Err(err) = child.wait() {
                    log::warn!("new window process: {err}");
                }
            }
            Err(err) => log::warn!("failed to open a new window: {err}"),
        }
    });
}

#[cfg(test)]
thread_local! {
    /// What `open_new_window` was asked for, in order.
    static NEW_WINDOWS: std::cell::RefCell<Vec<Option<PathBuf>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Takes the new windows asked for since the last call.
#[cfg(test)]
pub(crate) fn take_new_windows() -> Vec<Option<PathBuf>> {
    NEW_WINDOWS.with(|asked| std::mem::take(&mut *asked.borrow_mut()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Open in new window" on a phone or server folder: the Arke started for it takes the place
    /// as it is, not as a link to hand to File Explorer.
    #[test]
    fn a_new_window_keeps_a_place_that_is_on_no_disk() {
        for place in [
            "mtp://Phone/Internal%20storage/DCIM",
            "sftp://me@host/home/me",
            "https://host/dav",
        ] {
            let args =
                crate::cli::parse_args_from(new_window_args(Some(Path::new(place))).into_iter());
            assert!(args.new_window && args.own_place, "{place}");
            let shown = arke_core::site::canonical(PathBuf::from(place));
            assert_eq!(args.path, Some(shown), "{place}");
        }
        let folder = new_window_args(Some(Path::new(r"C:\work")));
        assert!(!crate::cli::parse_args_from(folder.into_iter()).own_place);
    }

    #[test]
    fn protocol_round_trip() {
        let reqs = [
            Request::Quit,
            Request::Open(OpenRequest {
                // Non-ASCII and a space, to cover the encoding.
                path: Some(PathBuf::from(r"C:\Users\測試\報告 2026")),
                bench: Some(BenchMode::Scroll),
                bench_out: Some(PathBuf::from(r"C:\Temp\out.txt")),
                launched_unix_ms: 1_762_000_000_123,
                page: Some(Page::RecycleBin),
                new_window: false,
                from_handler: true,
            }),
            Request::Open(OpenRequest {
                path: None,
                bench: None,
                bench_out: None,
                launched_unix_ms: 0,
                page: None,
                new_window: false,
                from_handler: false,
            }),
            Request::Open(OpenRequest {
                path: Some(PathBuf::from(r"C:\work")),
                bench: None,
                bench_out: None,
                launched_unix_ms: 5,
                page: None,
                new_window: true,
                from_handler: false,
            }),
        ];
        for req in reqs {
            assert_eq!(decode(&encode(&req)), Some(req));
        }
    }

    /// A request from an Arke before "Open in new window" was marked is no new window request.
    #[test]
    fn older_open_requests_ask_for_no_new_window() {
        // Path, no benchmark, no output file, launch time 5, no page.
        let fields = ["open", r"C:\work", "", "", "5", ""];
        let old: Vec<u8> = fields
            .iter()
            .flat_map(|f| utf16(f).into_iter().chain([0]))
            .flat_map(u16::to_le_bytes)
            .collect();
        let Some(Request::Open(open)) = decode(&old) else {
            panic!("an older request still decodes");
        };
        assert_eq!(open.path, Some(PathBuf::from(r"C:\work")));
        assert!(!open.new_window);
    }

    #[test]
    fn select_requests_carry_every_item() {
        let req = Request::Select {
            folder: PathBuf::from(r"C:\Users\測試"),
            items: vec![
                PathBuf::from(r"C:\Users\測試\a b.txt"),
                PathBuf::from(r"C:\Users\測試\c.txt"),
            ],
        };
        assert_eq!(decode(&encode(&req)), Some(req));
        let none = Request::Select {
            folder: PathBuf::from(r"C:\x"),
            items: Vec::new(),
        };
        assert_eq!(decode(&encode(&none)), Some(none));
    }

    #[test]
    fn properties_requests_carry_each_item_and_its_kind() {
        let req = Request::Properties(vec![
            (PathBuf::from("/home/測試/a b.txt"), false),
            (PathBuf::from("/home/測試/docs"), true),
        ]);
        assert_eq!(decode(&encode(&req)), Some(req));
        // Asking for nothing is no request.
        assert_eq!(decode(&encode(&Request::Properties(Vec::new()))), None);
    }

    #[test]
    fn api_requests_round_trip() {
        for json in [
            r#"{"v":1,"cmd":"state"}"#,
            // Non-ASCII, quotes and backslashes, as a path in a request has them.
            r#"{"v":1,"cmd":"open","path":"C:\\測試 \"x\"","select":["a b.txt"]}"#,
            "",
        ] {
            let req = Request::Api(json.to_owned());
            assert_eq!(decode(&encode(&req)), Some(req));
        }
    }

    #[test]
    fn protocol_keeps_non_utf8_paths() {
        // A lone surrogate is a valid Windows file name but not valid UTF-8.
        let raw = crate::platform::sys::os_string_from_wide(&[0x0041, 0xD800, 0x0042]);
        let req = Request::Open(OpenRequest {
            path: Some(PathBuf::from(raw)),
            bench: None,
            bench_out: None,
            launched_unix_ms: 1,
            page: None,
            new_window: false,
            from_handler: false,
        });
        assert_eq!(decode(&encode(&req)), Some(req));
    }

    #[test]
    fn search_requests_keep_their_text() {
        let req = Request::Search("annual report 日本語".to_owned());
        assert_eq!(decode(&encode(&req)), Some(req));
    }

    #[test]
    fn protocol_rejects_garbage() {
        assert_eq!(decode(&[1]), None);
        assert_eq!(decode(&encode(&Request::Quit)[..1]), None);
        assert_eq!(
            decode(
                &utf16("nope\0")
                    .iter()
                    .flat_map(|u| u.to_le_bytes())
                    .collect::<Vec<_>>()
            ),
            None
        );
    }
}
