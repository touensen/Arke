// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Windows context menu ("More options") is read and invoked in a separate
//! process, `arke.exe --shell-host`.
//!
//! Arke never loads third-party shell extensions in its own process, so a crashing or
//! hung extension can't take it down. Reading the menu always loads them, hence:
//!
//! - A standby host starts in the background and warms up as a spare does (below), so slow
//!   first-time parts like "Send to" are already warm.
//! - The host is asked to read as soon as the context menu opens (`platform/src/windows/menu.rs`
//!   runs inside it), so the menu is usually ready by the time "More options" is reached.
//! - A read with no answer [`QUERY_TIMEOUT`] after the host got to it means the host is stuck:
//!   kill it and start a new one later. A crash looks the same to Arke: the read just fails. The
//!   host reads whole menus one at a time, so the time a menu waits behind an earlier one (a menu
//!   the user already closed, waiting on a slow extension) doesn't count: it used to, and the warm
//!   host was killed for it (#726). A menu asked while the host has been on an earlier one for
//!   [`HAND_OVER_AFTER`] goes to the spare instead, when the spare is warm; the busy host retires.
//! - A whole menu that took [`SLOW_READ`] or more is described in the log: how long it waited for
//!   the host, how long the extensions took to add their items, and which submenus took a while
//!   to fill. Those submenus are left, from then on, to fill right after the menu is in
//!   (`learned.rs`), as File Explorer fills a submenu only when it opens (#726).
//! - An invoked item runs in the host that read it (some commands open dialogs or keep
//!   working in the background). That host then retires: it takes no new requests and
//!   exits once its windows have been closed for a while. A spare takes its place at once.
//! - The spare starts a moment after the first menu read and warms up at low priority (EcoQoS, low
//!   memory priority) with the menus of the kinds of items last right-clicked (`learned.rs`, which
//!   keeps them for the next start), so their extensions are loaded before it takes over: warmed
//!   with arke.exe's menu only, its first menu took 2.5 to 9.4 s on a developer's PC (#726). Where
//!   fewer kinds were right-clicked, a folder, its empty space and a file of no type stand in for
//!   the rest, and what their menus had is kept, so the first right-click has them too
//!   (`warm_up.rs`, #2394). A kind it hangs or ends on is left out from then on. It then gives its
//!   memory back to Windows until it takes over:
//!   about 0 MB in use instead of about 10 MB, and its first read is only a few ms slower than a
//!   warm host's, against about 1.2 s for a host started then (#278).
//! - A host that only read menus exits as soon as Arke closes it (Arke quitting, the installer
//!   replacing the exe): nothing of the user's is running in it.
//! - A host is replaced after [`RECYCLE_AFTER`] menus: some Windows extensions leave a thread
//!   behind every time they are loaded (Work Folders, `WorkfoldersShell.dll`, on a PC where it
//!   isn't set up), so a host kept for days would collect hundreds. The spare takes over when the
//!   next menu opens; the old one stays a minute for menus it still holds.
//!
//! - With no window open and nothing needing one, while the user is away (the session locked, the
//!   display off, the computer asleep: the detector the GPU devices follow), the standby host, the
//!   spare and the retired host are ended, and started again ahead as the user comes back or a
//!   window is asked for (`away.rs`, #2157).
//!
//! - Single extensions (`platform/src/windows/menu_parts.rs`) are found and read as soon as they
//!   are asked for, each on a thread of its own, and answer as each one is ready, even while a
//!   whole menu is still being read.
//! - A submenu filled only when opened (`platform::context_menu::fill_submenu`) is filled in the
//!   host that read its menu, answered the same way.
//! - The drag-and-drop handlers of a folder (an archiver's "Extract here") are found and read the
//!   same way, one at a time, for Arke's drop menu, and their items run here too.
//! - A file's "Open with" submenu (#821): the apps Windows offers for its type are listed here
//!   (answered beside a whole menu, like a single extension), and a file is opened with one of
//!   them here; the host then retires, as after a command.
//!
//! Transport is one JSON message per line over stdin/stdout. Arke reads and writes on
//! dedicated threads; the UI thread never waits on the host.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use rust_i18n::t;
use serde::{Deserialize, Serialize};

use crate::host_pipe::{self, Out, start_writer, wait_written};
use crate::platform::context_menu::{self as platform_menu, ReadTiming};
use crate::shell::MenuHandler;
use crate::shell::WindowRef;
use crate::shell::{AssocApp, ShellError, ShellMenu, ShellMenuEntry};

mod again;
mod away;
mod learned;
mod warm_up;

// The hosts follow the user being away while Arke waits with no window (see `away.rs`).
#[cfg(test)]
pub(crate) use away::steps_for_test as away_steps_for_test;
pub(crate) use away::{no_window_needed, user_presence, window_wanted};

use learned::{StandIn, Warmer};

/// Starts arke.exe as a menu host only: no window, no tray, no settings.
pub(crate) const HOST_ARG: &str = "--shell-host";
/// Second argument of a spare host, one waiting to take over.
const SPARE_ARG: &str = "--spare";
/// A menu read longer than this counts as hung (a cold "Send to" takes about 0.7 s), counted from
/// when the host got to it ([`WholeReads::deadline`]).
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);
/// Id of the line a host sends once it has warmed up; requests are numbered from 1.
const WARM_REPLY: u64 = 0;
/// Id of the line a host sends, unasked, about a whole menu it has been reading for
/// [`STUCK_AFTER`] ([`Reply::Stuck`]).
const STUCK_REPLY: u64 = u64::MAX;
/// Id of the line a host sends, unasked, right before it runs a menu item ([`Reply::Begun`]).
const BEGUN_REPLY: u64 = u64::MAX - 1;
/// Id of the line a host sends, unasked, before each menu it warms up with ([`Reply::Warming`]).
const WARMING_REPLY: u64 = u64::MAX - 2;
/// Id of the line a host sends, unasked, with a line of its log ([`Reply::Note`]), which Arke
/// writes to its own (#1877).
const NOTE_REPLY: u64 = u64::MAX - 3;
/// Id of the line a host sends, unasked, with a menu it warmed up with ([`Reply::Warmed`]).
const WARMED_REPLY: u64 = u64::MAX - 4;
/// A whole menu read this long is described while it goes on, before it is given up on at
/// [`QUERY_TIMEOUT`]: where it is and the modules on its stack, for the log (#726).
const STUCK_AFTER: Duration = Duration::from_secs(5);
/// How long a new host waits to be told what to warm up with ([`HostRequest::Warm`], sent to a
/// spare as it starts) or to be asked for a menu (a host started for one), before it warms up with
/// arke.exe's menu.
const WARM_WAIT: Duration = Duration::from_millis(300);
/// A host that has been on one menu of its warm-up this long hangs on it, and isn't waited for when
/// a menu is asked. Longer than [`QUERY_TIMEOUT`]: it warms up at low priority, the first time with
/// nothing loaded, and only loses what it learned if it is given up on too early.
const WARM_HUNG: Duration = Duration::from_secs(30);
/// A retired host exits after its windows have been closed this long; some extensions
/// keep working after the command returns.
const LINGER: Duration = Duration::from_secs(20);
/// Reply for a query skipped because a later one replaced it.
const SUPERSEDED: &str = "superseded";

#[derive(Debug, Serialize, Deserialize)]
enum HostRequest {
    Query {
        id: u64,
        paths: Vec<PathBuf>,
        /// Menu for the folder background.
        #[serde(default)]
        background: bool,
        /// Shift was held: commands that show only then too.
        #[serde(default)]
        extended: bool,
        /// Labels of submenus left to fill right after the menu is in (`learned.rs`).
        #[serde(default)]
        defer: Vec<String>,
    },
    /// What a spare reads to warm up: sent as it starts, before anything else. Not a request: the
    /// spare stays one.
    Warm {
        menus: Vec<Warmer>,
    },
    Invoke {
        id: u64,
        session: u64,
        item: u32,
        client_point: (i32, i32),
        owner: Option<WindowRef>,
    },
    Release {
        session: u64,
    },
    /// The extensions that apply (answered at once, beside a whole menu being read).
    Handlers {
        id: u64,
        paths: Vec<PathBuf>,
        background: bool,
    },
    /// One extension's menu (answered when ready, beside a whole menu being read).
    QueryHandler {
        id: u64,
        paths: Vec<PathBuf>,
        background: bool,
        #[serde(default)]
        extended: bool,
        handler: MenuHandler,
        /// Arke's menu asking; older menus' extension menus are released.
        group: u64,
    },
    /// The drag-and-drop handlers of `folder` (answered at once, beside a whole menu being read).
    DropHandlers {
        id: u64,
        folder: PathBuf,
    },
    /// One drag-and-drop handler's menu for `paths` dropped on `folder` (answered when ready).
    QueryDropHandler {
        id: u64,
        paths: Vec<PathBuf>,
        folder: PathBuf,
        handler: MenuHandler,
        /// Arke's menu asking; older menus' extension menus are released.
        group: u64,
    },
    /// A submenu its extension fills only when opened (answered when ready, beside a whole menu
    /// being read).
    FillSubmenu {
        id: u64,
        session: u64,
        index: u32,
    },
    /// A drop for the shell (#553): the drop's data object, marshaled, dropped on `folder`'s drop
    /// target (`platform/src/windows/shell_drop.rs`). The host retires after it, as after a
    /// command: the folder's drag-and-drop handlers may go on working in it.
    DropOn {
        id: u64,
        folder: PathBuf,
        data: Vec<u8>,
        keys: u32,
        allowed: u32,
    },
    /// The clipboard dropped on `folder`'s drop target to have a virtual machine's tools bring over
    /// the files it lists (#678, `platform/src/windows/shell_drop.rs`). Answered once they are
    /// there; the host retires after it, as after a command.
    BringOver {
        id: u64,
        folder: PathBuf,
    },
    /// A shell verb on a drive's root: `eject` for an optical drive (a mounted image can't be
    /// released from a standard user's process otherwise), `unlock-bde` for a locked BitLocker
    /// drive (#623). The host retires after it, as after a command.
    DriveVerb {
        id: u64,
        root: PathBuf,
        verb: String,
    },
    /// A disc drive's default command, run unless it is opening the drive (#2316: the program an
    /// `autorun.inf` names). The host retires after it, as after a command.
    DiscDefault {
        id: u64,
        root: PathBuf,
    },
    /// The apps Windows offers for `path`'s type, for a file's "Open with" submenu (#821;
    /// answered when ready, beside a whole menu being read).
    OpenWithApps {
        id: u64,
        path: PathBuf,
    },
    /// Opens `path` with the app Windows names `app` (an [`AssocApp::id`]), as the "Open with"
    /// submenu does (#821). The host retires after it, as after a command: the app may have been
    /// started through objects of its own in the host.
    OpenWithInvoke {
        id: u64,
        path: PathBuf,
        app: String,
        /// The sort of the folder view it is opened from (`SortSpec::keys`), `None` outside one
        /// (#2172).
        #[serde(default)]
        view: Option<Vec<arke_core::SortKey>>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
enum Reply {
    /// A whole menu, and how long reading it took and where.
    Menu {
        menu: ShellMenu,
        timing: ReadTiming,
    },
    Invoked,
    Handlers(Vec<MenuHandler>),
    /// One extension's menu, and how long it took to load and read.
    Part {
        menu: ShellMenu,
        ms: u64,
    },
    /// A submenu filled as it is opened.
    Submenu(Vec<ShellMenuEntry>),
    /// A drop for the shell was taken.
    Dropped,
    /// The verb was run on the drive.
    DriveVerbRan,
    /// Whether the disc drive's default command was run ([`HostRequest::DiscDefault`]): `false`
    /// when it is opening the drive.
    DiscDefaultRan(bool),
    /// Where the files a virtual machine's tools brought over are ([`HostRequest::BringOver`]);
    /// `None` when the shell copied them itself.
    BroughtOver(Option<Vec<PathBuf>>),
    /// The apps for a file's type ([`HostRequest::OpenWithApps`]).
    OpenWithApps(Vec<AssocApp>),
    /// Whether the file was handed to the app ([`HostRequest::OpenWithInvoke`]): `false` when
    /// Windows no longer offers it for the type.
    OpenedWith(bool),
    /// The host has warmed up (sent as [`WARM_REPLY`], unasked).
    Warm,
    /// The host is about to read the menu at this place in [`HostRequest::Warm`] (sent as
    /// [`WARMING_REPLY`], unasked): the one to blame if nothing more comes.
    Warming(usize),
    /// The menu at this place in [`HostRequest::Warm`] was read, of `item` (sent as
    /// [`WARMED_REPLY`], unasked). Nothing in it can be picked: only what it had counts.
    Warmed {
        at: usize,
        item: PathBuf,
        menu: ShellMenu,
    },
    /// The menu at this place in [`HostRequest::Warm`] is still not read after [`WARM_HUNG`], while
    /// the rest went on without it (sent as [`WARMING_REPLY`], unasked).
    WarmHung(usize),
    /// A menu item is about to run (sent as [`BEGUN_REPLY`], unasked). A host gone without it
    /// never ran the item, so it can be run in another one (#949).
    Begun,
    /// A whole menu has been read for [`STUCK_AFTER`] (sent as [`STUCK_REPLY`], unasked): where it
    /// is, and the modules on the reading thread's stack, innermost first.
    Stuck {
        secs: u64,
        phase: String,
        modules: Vec<String>,
    },
    /// A line of the host's log (sent as [`NOTE_REPLY`], unasked): the host has no log file of
    /// its own (#1877).
    Note(String),
}

/// One reply on the wire. Errors cross the process boundary as their display text and come
/// back as [`ShellError::Host`].
#[derive(Debug, Serialize, Deserialize)]
struct HostReply {
    id: u64,
    result: Result<Reply, String>,
}

// ───────────────────────── Host side ─────────────────────────

/// Entry point of `arke.exe --shell-host`. Serves requests from stdin until Arke closes it.
pub(crate) fn run() {
    crate::platform::sys::keep_stdio_private();
    if std::env::args_os().nth(2).is_some_and(|a| a == SPARE_ARG) {
        spare::begin();
    }
    idle::watch();
    host_pipe::notes::install();
    serve(
        BufReader::new(std::io::stdin()),
        std::io::stdout(),
        true,
        LINGER,
    );
}

/// The reply to request `id` from what the platform call returned.
fn host_reply(id: u64, result: Result<Reply, crate::shell::PlatformError>) -> HostReply {
    HostReply {
        id,
        result: result.map_err(|e| ShellError::from(e).to_string()),
    }
}

/// Serves requests until input ends, then returns: right away if no command ran here,
/// else once this process has had no visible window for `linger`.
#[expect(
    clippy::too_many_lines,
    reason = "one short arm for each request the host serves"
)]
fn serve<R, W>(input: R, output: W, warm: bool, linger: Duration)
where
    R: BufRead + Send + 'static,
    W: Write + Send + 'static,
{
    let (out_tx, writer) = start_writer(output, "shell-host-out");
    let send_reply = reply_sender(out_tx.clone());
    send_notes_with(send_reply.clone());
    let (tx, rx) = flume::unbounded::<HostRequest>();
    start_reader(input, tx, send_reply.clone());
    let watch = watch_whole_reads(send_reply.clone());
    // A request that came before warming up was done: served first.
    let mut first = warm
        .then(|| warm_up::warm_and_say_so(&rx, &send_reply))
        .flatten();
    let mut invoked = false;
    while let Some(head) = first.take().or_else(|| rx.recv().ok()) {
        // Of queued queries only the last is read; earlier menus were already closed.
        let mut batch = vec![head];
        batch.extend(rx.drain());
        let last_query = batch
            .iter()
            .rposition(|r| matches!(r, HostRequest::Query { .. }));
        for (i, request) in batch.into_iter().enumerate() {
            let reply = match request {
                HostRequest::Query {
                    id,
                    paths,
                    background,
                    extended,
                    defer,
                } => HostReply {
                    id,
                    result: if Some(i) == last_query {
                        read_watched(&watch, &paths, background, extended, &defer)
                    } else {
                        Err(SUPERSEDED.into())
                    },
                },
                HostRequest::Invoke {
                    id,
                    session,
                    item,
                    client_point,
                    owner,
                } => {
                    invoked = true;
                    send_reply(&HostReply {
                        id: BEGUN_REPLY,
                        result: Ok(Reply::Begun),
                    });
                    wait_written(&out_tx);
                    HostReply {
                        id,
                        result: crate::platform::context_menu::invoke(
                            session,
                            item,
                            client_point,
                            owner,
                        )
                        .map(|()| Reply::Invoked)
                        .map_err(|e| e.to_string()),
                    }
                }
                HostRequest::Release { session } => {
                    crate::platform::context_menu::release(session);
                    continue;
                }
                HostRequest::DropOn {
                    id,
                    folder,
                    data,
                    keys,
                    allowed,
                } => {
                    invoked = true;
                    let dropped =
                        crate::platform::sys::drop_marshaled_on_folder(data, folder, keys, allowed);
                    host_reply(id, dropped.map(|()| Reply::Dropped))
                }
                HostRequest::BringOver { id, folder } => {
                    invoked = true;
                    let brought = crate::platform::sys::bring_over_clipboard(folder);
                    host_reply(id, brought.map(Reply::BroughtOver))
                }
                HostRequest::DriveVerb { id, root, verb } => {
                    invoked = true;
                    let ran = crate::platform::sys::run_shell_verb(root, verb);
                    host_reply(id, ran.map(|()| Reply::DriveVerbRan))
                }
                HostRequest::DiscDefault { id, root } => {
                    invoked = true;
                    let ran = crate::platform::sys::run_drive_default(root);
                    host_reply(id, ran.map(Reply::DiscDefaultRan))
                }
                HostRequest::OpenWithInvoke {
                    id,
                    path,
                    app,
                    view,
                } => {
                    invoked = true;
                    let opened =
                        crate::platform::context_menu::open_with_app(&path, &app, view.as_deref());
                    host_reply(id, opened.map(Reply::OpenedWith))
                }
                // Told what to warm up with after warming up already: too late to matter.
                HostRequest::Warm { .. }
                | HostRequest::Handlers { .. }
                | HostRequest::QueryHandler { .. }
                | HostRequest::DropHandlers { .. }
                | HostRequest::QueryDropHandler { .. }
                | HostRequest::FillSubmenu { .. }
                | HostRequest::OpenWithApps { .. } => continue,
            };
            send_reply(&reply);
        }
    }
    // Write what is queued, then stop the writer (extension threads still running are dropped).
    host_pipe::notes::stop();
    let _ = out_tx.send(Out::End);
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    if !invoked {
        return;
    }
    let step = Duration::from_millis(500);
    let mut idle = Duration::ZERO;
    while idle < linger {
        std::thread::sleep(step);
        idle = if crate::platform::sys::has_visible_window() {
            Duration::ZERO
        } else {
            idle + step
        };
    }
    // After a command like Copy the clipboard data lives in this process; hand it to
    // the system before exiting.
    crate::platform::context_menu::flush_clipboard();
}

/// Watches the whole menus read here (told `true` as one starts, `false` as it ends): one still
/// going [`STUCK_AFTER`] in is described to Arke ([`Reply::Stuck`]), once. Sleeps on the channel
/// in between, so an idle host isn't woken.
fn watch_whole_reads(send_reply: impl Fn(&HostReply) + Send + 'static) -> flume::Sender<bool> {
    let (tx, rx) = flume::unbounded::<bool>();
    let _ = std::thread::Builder::new()
        .name("shell-host-watch".into())
        .spawn(move || {
            while let Ok(started) = rx.recv() {
                if !started {
                    continue;
                }
                match rx.recv_timeout(STUCK_AFTER) {
                    Ok(_) => continue,
                    Err(flume::RecvTimeoutError::Disconnected) => return,
                    Err(flume::RecvTimeoutError::Timeout) => {}
                }
                if let Some(stuck) = crate::platform::context_menu::whole_read_stuck() {
                    send_reply(&HostReply {
                        id: STUCK_REPLY,
                        result: Ok(Reply::Stuck {
                            // Its read may have begun a little after it was asked for.
                            secs: stuck.secs.max(STUCK_AFTER.as_secs()),
                            phase: stuck.phase,
                            modules: stuck.modules,
                        }),
                    });
                }
            }
        });
    tx
}

fn reply_sender(out_tx: flume::Sender<Out>) -> impl Fn(&HostReply) + Clone + Send + 'static {
    move |reply: &HostReply| {
        if let Ok(mut line) = serde_json::to_string(reply) {
            line.push('\n');
            let _ = out_tx.send(Out::Line(line));
        }
    }
}

/// While it serves Arke ([`serve`]), the host's log lines go to Arke as [`Reply::Note`]
/// (`host_pipe::notes`), and Arke writes them to its log: what a menu command did in the host
/// shows there (#1877).
fn send_notes_with(send_reply: impl Fn(&HostReply) + Send + 'static) {
    host_pipe::notes::send_with(move |text| {
        send_reply(&HostReply {
            id: NOTE_REPLY,
            result: Ok(Reply::Note(text)),
        });
    });
}

/// Reads requests. Extension requests are answered on their own threads, so they don't wait
/// behind a whole menu being read; the rest go to the request loop.
fn start_reader<R: BufRead + Send + 'static>(
    input: R,
    tx: flume::Sender<HostRequest>,
    send_reply: impl Fn(&HostReply) + Clone + Send + 'static,
) {
    let _ = std::thread::Builder::new()
        .name("shell-host-in".into())
        .spawn(move || {
            for line in input.lines() {
                let Ok(line) = line else { break };
                let Ok(request) = serde_json::from_str::<HostRequest>(&line) else {
                    continue;
                };
                // What to warm up with asks nothing: a spare stays one.
                if !matches!(request, HostRequest::Warm { .. }) {
                    // A spare taking over, even while it is still warming up.
                    spare::take_over();
                    idle::asked();
                }
                match request {
                    HostRequest::Handlers { .. }
                    | HostRequest::QueryHandler { .. }
                    | HostRequest::DropHandlers { .. }
                    | HostRequest::QueryDropHandler { .. }
                    | HostRequest::FillSubmenu { .. }
                    | HostRequest::OpenWithApps { .. } => {
                        serve_extension(request, send_reply.clone());
                    }
                    other => {
                        if tx.send(other).is_err() {
                            break;
                        }
                    }
                }
            }
        });
}

/// Answers a request about single extensions on a thread of its own.
fn serve_extension(request: HostRequest, send_reply: impl Fn(&HostReply) + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("shell-host-part".into())
        .spawn(move || {
            let reply = match request {
                HostRequest::Handlers {
                    id,
                    paths,
                    background,
                } => HostReply {
                    id,
                    result: Ok(Reply::Handlers(crate::platform::context_menu::handlers(
                        &paths, background,
                    ))),
                },
                HostRequest::QueryHandler {
                    id,
                    paths,
                    background,
                    extended,
                    handler,
                    group,
                } => {
                    let started = std::time::Instant::now();
                    let menu = crate::platform::context_menu::query_handler(
                        &paths, background, extended, &handler, group,
                    );
                    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    HostReply {
                        id,
                        result: menu
                            .map(|menu| Reply::Part { menu, ms })
                            .map_err(|e| e.to_string()),
                    }
                }
                HostRequest::DropHandlers { id, folder } => HostReply {
                    id,
                    result: Ok(Reply::Handlers(
                        crate::platform::context_menu::drop_handlers(&folder),
                    )),
                },
                HostRequest::QueryDropHandler {
                    id,
                    paths,
                    folder,
                    handler,
                    group,
                } => {
                    let started = std::time::Instant::now();
                    let menu = crate::platform::context_menu::query_drop_handler(
                        &paths, &folder, &handler, group,
                    );
                    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                    HostReply {
                        id,
                        result: menu
                            .map(|menu| Reply::Part { menu, ms })
                            .map_err(|e| e.to_string()),
                    }
                }
                HostRequest::FillSubmenu { id, session, index } => HostReply {
                    id,
                    result: crate::platform::context_menu::fill_submenu(session, index)
                        .map(Reply::Submenu)
                        .map_err(|e| e.to_string()),
                },
                HostRequest::OpenWithApps { id, path } => host_reply(
                    id,
                    crate::platform::context_menu::recommended_apps(&path).map(Reply::OpenWithApps),
                ),
                _ => return,
            };
            send_reply(&reply);
        });
}

/// Reads a whole menu for [`HostRequest::Query`].
fn read_menu(
    paths: &[PathBuf],
    background: bool,
    extended: bool,
    defer: &[String],
) -> Result<Reply, String> {
    crate::platform::context_menu::query_timed(paths, background, extended, defer)
        .map(|(menu, timing)| {
            note_slow_add(&timing);
            Reply::Menu { menu, timing }
        })
        .map_err(|e| e.to_string())
}

/// A whole menu whose extensions took [`SLOW_EXTENSIONS`] or more to add their items is described
/// with what the host was doing before it (#1925): Windows loads the extensions inside that one
/// call, so the extension that was slow is named by the single-extension reads
/// (`platform/src/windows/menu/timing.rs`) when Arke asks for those. A warning from [`SLOW_READ`].
fn note_slow_add(timing: &ReadTiming) {
    let added = Duration::from_millis(timing.add_ms);
    if added < SLOW_EXTENSIONS {
        return;
    }
    let line = format!(
        "menu host: the extensions took {} ms to add their items to the whole menu; {}",
        timing.add_ms,
        crate::platform::context_menu::open_context().describe()
    );
    if added >= SLOW_READ {
        log::warn!("{line}");
    } else {
        log::info!("{line}");
    }
}

/// [`read_menu`], with the watch told ([`watch_whole_reads`]).
fn read_watched(
    watch: &flume::Sender<bool>,
    paths: &[PathBuf],
    background: bool,
    extended: bool,
    defer: &[String],
) -> Result<Reply, String> {
    let _ = watch.send(true);
    let read = read_menu(paths, background, extended, defer);
    let _ = watch.send(false);
    read
}

/// A host asked nothing for [`idle::AFTER`] lowers its memory priority, so Windows takes its
/// pages first when memory runs short, and then hands its working set back (`EmptyWorkingSet`)
/// once no window of its own shows: about 14 MB in use to about 0. The next request puts the
/// priority back first. Its pages stay in memory as standby pages, so the next menu reads them
/// back for a few ms (measured: 388 ms against 384 ms for a host never trimmed); only when Windows
/// needed the memory meanwhile does it read them from disk, and then freeing them was the point.
/// Exiting instead would cost a cold start, about 1.2–1.7 s, on the next menu. Nothing wakes up
/// while it waits, except every [`idle::AFTER`] while an extension's window stays open.
mod idle {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use parking_lot::Mutex;

    use crate::platform::context_menu::OpenContext;

    /// How long without requests counts as idle.
    pub(super) const AFTER: Duration = Duration::from_secs(30);
    /// Requests this close together are of one menu being opened (a whole menu and each of its
    /// extensions are asked at once).
    const SAME_MENU: Duration = Duration::from_secs(2);
    /// Each request, for the watcher (only in a real host: tests serve in their own process).
    static ASKED: OnceLock<flume::Sender<()>> = OnceLock::new();
    /// Memory priority is low now.
    static LOW: AtomicBool = AtomicBool::new(false);
    /// The working set was handed back since the last request.
    static TRIMMED: AtomicBool = AtomicBool::new(false);
    /// This host started as a spare, which waits at low priority with its memory handed back.
    static WAS_SPARE: AtomicBool = AtomicBool::new(false);
    /// When the watcher started, which is when the host did.
    static STARTED: OnceLock<Instant> = OnceLock::new();
    /// What the log says of the menu being opened (#1925).
    static MENU: Mutex<Menu> = Mutex::new(Menu {
        last_request: None,
        context: OpenContext {
            idle_ms: 0,
            after_idle: false,
            lowered: false,
            trimmed: false,
        },
    });

    /// The requests of the menu being opened, as far as they are told apart.
    struct Menu {
        last_request: Option<Instant>,
        context: OpenContext,
    }

    /// A request comes in at `now`, `quiet_for` after the one before it (since the host started,
    /// for the first), when the host's priority had been lowered (`lowered`) and its memory handed
    /// back (`trimmed`): what the log says of the menu it is for. Requests close to the one before
    /// are of the same menu and get its account, as the first of them is the one that found the host
    /// idle.
    fn account(menu: &mut Menu, quiet_for: Duration, now: Instant, lowered: bool, trimmed: bool) {
        let same_menu = menu.last_request.is_some() && quiet_for < SAME_MENU;
        menu.last_request = Some(now);
        if same_menu {
            return;
        }
        menu.context = OpenContext {
            idle_ms: u64::try_from(quiet_for.as_millis()).unwrap_or(u64::MAX),
            after_idle: quiet_for >= AFTER || lowered,
            lowered,
            trimmed,
        };
    }

    /// What the watcher does once the host is idle.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Step {
        /// Lower the memory priority.
        Lower,
        /// Hand the working set back.
        Trim,
    }

    /// Starts the watcher thread.
    pub(super) fn watch() {
        let _ = STARTED.set(Instant::now());
        let (tx, rx) = flume::unbounded::<()>();
        if ASKED.set(tx).is_err() {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("shell-host-idle".into())
            .spawn(move || {
                run(
                    &rx,
                    after(),
                    crate::platform::sys::has_visible_window,
                    |step| match step {
                        Step::Lower => {
                            LOW.store(true, Ordering::Release);
                            crate::platform::sys::set_memory_priority_low(true);
                        }
                        // A spare still waiting hands its memory back itself, on its own schedule.
                        Step::Trim if !super::spare::waiting() => trim(),
                        Step::Trim => {}
                    },
                );
            });
    }

    /// Waits for requests on `asked`. After `after` without one: [`Step::Lower`], then
    /// [`Step::Trim`] once `has_window` says no window of this process shows (checked again
    /// every `after`: an extension's dialog in use would only read its pages back), then sleeps
    /// until the next request. Returns when the requests end.
    fn run(
        asked: &flume::Receiver<()>,
        after: Duration,
        has_window: impl Fn() -> bool,
        mut step: impl FnMut(Step),
    ) {
        'serving: loop {
            match asked.recv_timeout(after) {
                Ok(()) => continue,
                Err(flume::RecvTimeoutError::Timeout) => {}
                Err(flume::RecvTimeoutError::Disconnected) => return,
            }
            step(Step::Lower);
            while has_window() {
                match asked.recv_timeout(after) {
                    Ok(()) => continue 'serving,
                    Err(flume::RecvTimeoutError::Timeout) => {}
                    Err(flume::RecvTimeoutError::Disconnected) => return,
                }
            }
            step(Step::Trim);
            // Asleep until the next request.
            if asked.recv().is_err() {
                return;
            }
        }
    }

    /// Moves this process's pages out of its working set; they stay in memory as standby pages
    /// until Windows needs the memory.
    fn trim() {
        if crate::platform::sys::trim_working_set() {
            TRIMMED.store(true, Ordering::Release);
        } else {
            log::debug!("menu host: working set not trimmed");
        }
    }

    /// This host is a spare: it waits at low priority with its memory handed back until asked.
    pub(super) fn started_as_spare() {
        WAS_SPARE.store(true, Ordering::Release);
    }

    /// [`AFTER`]; `ARKE_MENU_HOST_IDLE` (seconds) overrides it in debug builds, for measuring.
    fn after() -> Duration {
        #[cfg(debug_assertions)]
        if let Some(secs) = std::env::var("ARKE_MENU_HOST_IDLE")
            .ok()
            .and_then(|v| v.parse().ok())
        {
            return Duration::from_secs(secs);
        }
        AFTER
    }

    /// A request came in: normal memory priority before it is served.
    pub(super) fn asked() {
        let Some(tx) = ASKED.get() else {
            return;
        };
        let mut lowered = LOW.swap(false, Ordering::AcqRel);
        let mut trimmed = TRIMMED.swap(false, Ordering::AcqRel);
        if lowered {
            crate::platform::sys::set_memory_priority_low(false);
        }
        let now = Instant::now();
        {
            let mut menu = MENU.lock();
            // The first request of a spare finds it as it waited: at low priority, memory handed back.
            if menu.last_request.is_none() && WAS_SPARE.load(Ordering::Acquire) {
                lowered = true;
                trimmed = true;
            }
            let since = menu
                .last_request
                .or_else(|| STARTED.get().copied())
                .unwrap_or(now);
            account(
                &mut menu,
                now.saturating_duration_since(since),
                now,
                lowered,
                trimmed,
            );
            crate::platform::context_menu::set_open_context(menu.context);
        }
        let _ = tx.send(());
    }

    #[cfg(test)]
    mod tests {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::time::Duration;

        use std::time::Instant;

        use super::{Menu, OpenContext, Step, account, run};

        /// Long enough that a test waiting on a step never gives up on a loaded machine.
        const PATIENCE: Duration = Duration::from_secs(20);
        const AFTER: Duration = Duration::from_millis(20);

        struct Watcher {
            asked: Option<flume::Sender<()>>,
            steps: flume::Receiver<Step>,
            window: Arc<AtomicBool>,
            checks: Arc<AtomicUsize>,
            thread: Option<std::thread::JoinHandle<()>>,
        }

        impl Watcher {
            fn start(window: bool) -> Self {
                let (asked, rx) = flume::unbounded();
                let (step_tx, steps) = flume::unbounded();
                let window = Arc::new(AtomicBool::new(window));
                let checks = Arc::new(AtomicUsize::new(0));
                let thread = {
                    let window = Arc::clone(&window);
                    let checks = Arc::clone(&checks);
                    std::thread::spawn(move || {
                        run(
                            &rx,
                            AFTER,
                            || {
                                checks.fetch_add(1, Ordering::SeqCst);
                                window.load(Ordering::SeqCst)
                            },
                            |step| {
                                let _ = step_tx.send(step);
                            },
                        );
                    })
                };
                Self {
                    asked: Some(asked),
                    steps,
                    window,
                    checks,
                    thread: Some(thread),
                }
            }

            fn next(&self) -> Step {
                self.steps.recv_timeout(PATIENCE).expect("a step")
            }

            fn ask(&self) {
                self.asked.as_ref().unwrap().send(()).unwrap();
            }

            /// Waits until the window has been looked for `n` times in all.
            fn wait_checks(&self, n: usize) {
                let deadline = std::time::Instant::now() + PATIENCE;
                while self.checks.load(Ordering::SeqCst) < n {
                    assert!(std::time::Instant::now() < deadline, "not checked again");
                    std::thread::yield_now();
                }
            }

            /// Ends the requests; the watcher returns.
            fn stop(mut self) {
                drop(self.asked.take());
                self.thread.take().unwrap().join().unwrap();
            }
        }

        #[test]
        fn an_idle_host_lowers_its_priority_then_trims() {
            let w = Watcher::start(false);
            assert_eq!(w.next(), Step::Lower);
            assert_eq!(w.next(), Step::Trim);
            // Asleep: only a request wakes it, and it is idle again after it.
            w.ask();
            assert_eq!(w.next(), Step::Lower);
            assert_eq!(w.next(), Step::Trim);
            w.stop();
        }

        #[test]
        fn no_trim_while_a_window_of_its_own_shows() {
            let w = Watcher::start(true);
            assert_eq!(w.next(), Step::Lower);
            // Looked twice and still showing: no trim yet.
            w.wait_checks(2);
            assert!(w.steps.try_recv().is_err(), "trimmed with a window open");
            w.window.store(false, Ordering::SeqCst);
            assert_eq!(w.next(), Step::Trim);
            w.stop();
        }

        #[test]
        fn a_request_while_a_window_shows_starts_over() {
            let w = Watcher::start(true);
            assert_eq!(w.next(), Step::Lower);
            w.ask();
            // Idle again from the request on: lowered again, and still no trim.
            assert_eq!(w.next(), Step::Lower);
            w.window.store(false, Ordering::SeqCst);
            assert_eq!(w.next(), Step::Trim);
            w.stop();
        }

        /// #1925: the first request after a long quiet is the one that found the host idle; the
        /// requests right behind it, of the same menu, share its account.
        #[test]
        fn a_menu_is_accounted_for_by_its_first_request() {
            let start = Instant::now();
            let mut menu = Menu {
                last_request: None,
                context: OpenContext::default(),
            };
            let at = |secs: u64| start + Duration::from_secs(secs);
            account(&mut menu, Duration::from_secs(45), at(45), true, true);
            assert!(menu.context.after_idle);
            assert_eq!(menu.context.idle_ms, 45_000);
            assert!(menu.context.lowered && menu.context.trimmed);
            // 50 ms later, same menu: unchanged.
            account(
                &mut menu,
                Duration::from_millis(50),
                at(45) + Duration::from_millis(50),
                false,
                false,
            );
            assert_eq!(menu.context.idle_ms, 45_000);
            assert!(menu.context.lowered);
            // A menu ten seconds on: not after idle.
            account(&mut menu, Duration::from_secs(10), at(56), false, false);
            assert!(!menu.context.after_idle);
            assert_eq!(menu.context.idle_ms, 10_000);
        }

        #[test]
        fn the_watcher_ends_with_the_requests() {
            let w = Watcher::start(false);
            w.stop();
        }
    }
}

/// A spare host, one waiting to take over, until it is asked anything: it warms up at low
/// priority (EcoQoS, low memory priority), then gives its memory back to Windows and stays under
/// [`CAP`] until it takes over. Unlike Arke itself (`resident.rs`), a spare may never be used, and
/// its next read pays only a few ms for it.
mod spare {
    use std::time::Duration;

    use parking_lot::Mutex;

    enum State {
        Serving,
        /// Asked nothing yet; with the working set limits it had before [`CAP`], once capped.
        Idle {
            before_cap: Option<(usize, usize)>,
        },
    }

    /// Locked across each change, so a cap never lands after the host has taken over.
    static STATE: Mutex<State> = Mutex::new(State::Serving);
    /// Most memory an idle spare keeps. Measured: nothing touched it anymore once capped.
    const CAP: usize = 1 << 20;
    /// When memory is handed back, after warming up: right away, and again once the extensions it
    /// loaded are done setting themselves up on threads of their own (about 2.8 MB came back within
    /// 40 s of the first). The cap goes on with the second.
    const AFTER: [Duration; 2] = [Duration::from_secs(3), Duration::from_secs(57)];

    pub(super) fn begin() {
        *STATE.lock() = State::Idle { before_cap: None };
        super::idle::started_as_spare();
        crate::platform::sys::set_background_priority(true);
    }

    /// A spare not asked anything yet.
    pub(super) fn waiting() -> bool {
        matches!(*STATE.lock(), State::Idle { .. })
    }

    /// A request came in: normal priority and memory again.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "held across the change, so a cap never lands after the host has taken over"
    )]
    pub(super) fn take_over() {
        let mut state = STATE.lock();
        let State::Idle { before_cap } = *state else {
            return;
        };
        *state = State::Serving;
        if let Some((min, max)) = before_cap
            && let Err(e) = crate::platform::sys::lift_working_set_cap(min, max)
        {
            log::warn!("spare menu host: memory limit not lifted: {e}");
        }
        crate::platform::sys::set_background_priority(false);
    }

    /// Hands memory back on a thread of its own, per [`AFTER`], while still idle.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "held across the change, so a cap never lands after the host has taken over"
    )]
    pub(super) fn give_memory_back() {
        if !matches!(*STATE.lock(), State::Idle { .. }) {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("shell-host-trim".into())
            .spawn(|| {
                for (step, wait) in AFTER.into_iter().enumerate() {
                    std::thread::sleep(wait);
                    let mut state = STATE.lock();
                    let State::Idle { before_cap } = &mut *state else {
                        return;
                    };
                    if step + 1 == AFTER.len() {
                        *before_cap = crate::platform::sys::cap_working_set(CAP);
                    }
                    let _ = crate::platform::sys::trim_working_set();
                }
            });
    }
}

// ───────────────────────── Arke side ─────────────────────────

/// Requests awaiting a reply. `None` once the host has exited, so later requests fail
/// instead of waiting forever.
type Pending = Arc<Mutex<Option<HashMap<u64, flume::Sender<Result<Reply, ShellError>>>>>>;

struct Host {
    /// Host instance number, stored in the high 32 bits of each menu session so menus
    /// from an old host are recognized as stale.
    generation: u64,
    child: Child,
    /// Lines for the writer thread. Dropping it closes the host's stdin.
    tx: flume::Sender<String>,
    pending: Pending,
    /// Whole menus read.
    reads: u32,
    /// Whole menus asked of it and not answered yet.
    whole: Arc<Mutex<WholeReads>>,
    /// It has warmed up (said so with [`WARM_REPLY`]).
    warm: Arc<AtomicBool>,
    /// A menu item began to run in it (said so with [`BEGUN_REPLY`]).
    begun: Arc<AtomicBool>,
    /// What a host nothing was asked of yet was told to warm up with.
    warming: Vec<Warmer>,
    /// Where in `warming` it is, and since when (said so with [`WARMING_REPLY`]).
    warming_at: Arc<Mutex<Option<(usize, Instant)>>>,
    /// Arke ended it: what it was warming up with isn't to blame.
    ended: Arc<AtomicBool>,
    /// Where the whole menu it is reading is held up and the modules on its stack, as it last said
    /// ([`Reply::Stuck`]): what a host replaced for a timeout was waiting on (#1925).
    stuck: Arc<Mutex<Option<String>>>,
}

impl Host {
    /// Still running and answering: one that crashed may take a moment to end after its output
    /// has (#949).
    fn alive(&mut self) -> bool {
        self.pending.lock().is_some() && matches!(self.child.try_wait(), Ok(None))
    }

    /// The kind of item it is warming up with now, and for how long; `None` once it is warm.
    fn warming_now(&self) -> Option<(&str, Duration)> {
        if self.warm.load(Ordering::Acquire) {
            return None;
        }
        let (at, since) = (*self.warming_at.lock())?;
        Some((self.warming.get(at)?.kind.as_str(), since.elapsed()))
    }

    /// Ends it, whatever it is doing.
    fn kill(&mut self) {
        self.ended.store(true, Ordering::Release);
        let _ = self.child.kill();
    }

    /// What the log says of it as a menu is asked for.
    fn describe(&self) -> String {
        format!(
            "{} with {}, {} menus read before",
            if self.warm.load(Ordering::Acquire) {
                "warm"
            } else {
                "not warm yet"
            },
            kinds_text(&self.warming),
            self.reads
        )
    }
}

/// `host`, if a menu can be asked of it: not one that ended (an extension it warmed up with
/// crashed), nor one that hangs on an item of its warm-up, which is ended and that kind left out
/// from then on.
fn usable(mut host: Host) -> Option<Host> {
    let hung = host
        .warming_now()
        .filter(|(_, took)| *took >= WARM_HUNG)
        .map(|(kind, took)| (kind.to_owned(), took));
    if let Some((kind, took)) = hung {
        log::warn!(
            "menu host: still warming up with {kind} after {} s; stopped",
            took.as_secs()
        );
        learned::gave_up_on(&kind);
        host.kill();
        return None;
    }
    host.alive().then_some(host)
}

/// What the next menu is read with and the next spare warms up with.
#[cfg(test)]
fn learned_now() -> learned::Learned {
    learned::now()
}

/// The whole menus a host was asked for and hasn't answered yet. It reads them one at a time, in
/// order, so a menu asked while it is still on an earlier one waits for that one first: a menu the
/// user has already closed, while an extension takes seconds over it (#726).
#[derive(Debug, Default)]
struct WholeReads {
    /// Ids of the menus asked and not answered yet, oldest first.
    waiting: Vec<u64>,
    /// When the host got to the menu it is on now; `None` while it waits for one.
    since: Option<Instant>,
    /// When it last answered one.
    answered: Option<Instant>,
}

impl WholeReads {
    fn asked(&mut self, id: u64, now: Instant) {
        if self.waiting.is_empty() {
            self.since = Some(now);
        }
        self.waiting.push(id);
    }

    /// Menu `id` was answered, or will never be; the host goes on to the next one, if any.
    fn answered(&mut self, id: u64, now: Instant) {
        let Some(at) = self.waiting.iter().position(|&w| w == id) else {
            return;
        };
        self.waiting.remove(at);
        self.answered = Some(now);
        self.since = (!self.waiting.is_empty()).then_some(now);
    }

    /// How long the host has been on the menu it is reading now; `None` when it reads none.
    fn busy_for(&self, now: Instant) -> Option<Duration> {
        self.since.map(|since| now.saturating_duration_since(since))
    }

    /// When a menu asked at `asked` counts as hung: `timeout` after the host got to it, that is
    /// after it was asked or after the host last answered one, whichever is later.
    fn deadline(&self, asked: Instant, timeout: Duration) -> Instant {
        self.answered.map_or(asked, |answered| answered.max(asked)) + timeout
    }
}

/// The current standby host.
static HOST: Mutex<Option<Host>> = Mutex::new(None);
/// The spare: it takes over when the current host retires (a command ran in it, or it read
/// [`RECYCLE_AFTER`] menus), is killed or stops.
static NEXT: Mutex<Option<Host>> = Mutex::new(None);
/// A spare is on its way.
static SPARE_STARTING: AtomicBool = AtomicBool::new(false);
/// A spare starts this long after the menu read that asks for one, out of its way.
const SPARE_AFTER: Duration = Duration::from_secs(3);
/// The host last replaced, kept [`RETIRED_LINGER`] for menus it still holds.
static RETIRED: Mutex<Option<Host>> = Mutex::new(None);
/// Whole menus a host reads before it is replaced.
const RECYCLE_AFTER: u32 = 100;
/// How long a replaced host stays for menus it still holds (one open while it was replaced).
const RETIRED_LINGER: Duration = Duration::from_secs(60);
/// A menu asked while the host has been reading an earlier one this long goes to the spare, when
/// it is warm, instead of waiting behind it (#726).
const HAND_OVER_AFTER: Duration = Duration::from_secs(1);
/// A submenu this slow to fill is left to fill right after the menu from then on (`learned.rs`).
const DEFER_AFTER: Duration = Duration::from_millis(200);
/// A whole menu that took this long in all is described in the log (#726).
const SLOW_READ: Duration = Duration::from_secs(1);
/// The extensions adding their items to a whole menu took this long: the host says so (#1925).
const SLOW_EXTENSIONS: Duration = Duration::from_millis(500);
/// When the host last failed to start (antivirus or group policy blocking child
/// processes). Retries are suppressed for a while and [`ShellError::HostBlocked`] is reported.
///
/// There is deliberately no fallback to reading in Arke's own process: that loads
/// third-party shell extensions into Arke and has crashed it in practice.
static SPAWN_FAILED: Mutex<Option<std::time::Instant>> = Mutex::new(None);
const SPAWN_RETRY_AFTER: Duration = Duration::from_secs(30);
/// High 32 bits of the session for menus read inside Arke's process.
const IN_PROCESS: u64 = 0;

/// Whether menus are read in the host process. Only `ARKE_NO_SHELL_HOST` turns this off,
/// for development and debugging; extensions then load into Arke and "More options" is
/// read only when opened.
pub(crate) fn isolated() -> bool {
    static FORCED_OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !*FORCED_OFF.get_or_init(|| std::env::var_os("ARKE_NO_SHELL_HOST").is_some())
}
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Why the menu host could not be started. Only logged; callers see
/// [`ShellError::HostBlocked`].
#[derive(Debug, thiserror::Error)]
enum SpawnError {
    /// `ARKE_TEST_HOST_BLOCKED` is set (simulates a machine that blocks child processes).
    #[error("{}", t!("menu.host_start_failed", error = "ARKE_TEST_HOST_BLOCKED"))]
    TestBlocked,
    /// Arke's own exe path is unknown.
    #[error("{0}")]
    Exe(#[source] std::io::Error),
    /// The child process could not be started.
    #[error("{}", t!("menu.host_start_failed", error = .0))]
    Spawn(#[source] std::io::Error),
    /// The child started without piped stdin/stdout.
    #[error("{}", t!("menu.host_start_failed", error = "stdio"))]
    Stdio,
    /// The pipe reader or writer thread could not start.
    #[error("{}", t!("menu.host_start_failed", error = .0))]
    Thread(#[source] std::io::Error),
}

impl SpawnError {
    /// The system's error code behind it, for the log line a host that fails to start leaves
    /// ("5" for access denied): the message the user sees names the failure, not the code.
    fn code(&self) -> String {
        match self {
            Self::Exe(e) | Self::Spawn(e) | Self::Thread(e) => crate::platform::os_code(e),
            Self::TestBlocked | Self::Stdio => "none".to_owned(),
        }
    }
}

/// The reply on a line of the host's output. What an extension printed without ending its line
/// comes before it; a line with only such output has none.
fn parse_reply(line: &[u8]) -> Option<HostReply> {
    host_pipe::parse_reply(line)
}

/// The command that starts a host: this exe with [`HOST_ARG`]; in tests the test binary running
/// only `again::tests::host_child`, a stand-in.
fn host_command(spare: bool) -> std::io::Result<Command> {
    const STAND_IN: host_pipe::StandIn = host_pipe::StandIn {
        test: "shell_host::again::tests::host_child",
        env: "ARKE_SHELL_HOST_CHILD",
    };
    let args: &[&str] = if spare {
        &[HOST_ARG, SPARE_ARG]
    } else {
        &[HOST_ARG]
    };
    host_pipe::host_command(args, &STAND_IN)
}

/// Starts a host. One on `standby`, not started for a menu, warms up with the kinds of items
/// right-clicked last, at low priority.
#[expect(
    clippy::too_many_lines,
    reason = "what the thread that reads a host's output does with each line reads best in order"
)]
fn spawn_host(standby: bool) -> Result<Host, SpawnError> {
    // ARKE_TEST_HOST_BLOCKED simulates a machine that blocks child processes.
    if std::env::var_os("ARKE_TEST_HOST_BLOCKED").is_some() {
        return Err(SpawnError::TestBlocked);
    }
    let mut command = host_command(standby).map_err(SpawnError::Exe)?;
    let mut child = crate::platform::sys::without_console(&mut command)
        .spawn()
        .map_err(SpawnError::Spawn)?;
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        return Err(SpawnError::Stdio);
    };
    let (tx, rx) = flume::unbounded::<String>();
    let pending: Pending = Arc::new(Mutex::new(Some(HashMap::new())));
    let whole = Arc::new(Mutex::new(WholeReads::default()));
    let warm = Arc::new(AtomicBool::new(false));
    let begun = Arc::new(AtomicBool::new(false));
    let ended = Arc::new(AtomicBool::new(false));
    let stuck: Arc<Mutex<Option<String>>> = Arc::default();
    let warming = if standby {
        learned::to_warm_up_with()
    } else {
        Vec::new()
    };
    let warming_at: Arc<Mutex<Option<(usize, Instant)>>> = Arc::default();
    let started = Instant::now();
    let spawned = std::thread::Builder::new()
        .name("shell-host-write".into())
        .spawn(move || {
            for line in rx {
                if stdin
                    .write_all(line.as_bytes())
                    .and_then(|()| stdin.flush())
                    .is_err()
                {
                    break;
                }
            }
        })
        .and_then(|_| {
            let pending = Arc::clone(&pending);
            let whole = Arc::clone(&whole);
            let warm = Arc::clone(&warm);
            let begun = Arc::clone(&begun);
            let ended = Arc::clone(&ended);
            let stuck = Arc::clone(&stuck);
            let warming = warming.clone();
            let warming_at = Arc::clone(&warming_at);
            std::thread::Builder::new()
                .name("shell-host-read".into())
                .spawn(move || {
                    // Bytes, not text: one line that isn't UTF-8 (an extension's own output, in
                    // the system's code page) would end the reading (#949).
                    for line in BufReader::new(stdout).split(b'\n') {
                        let Ok(line) = line else { break };
                        let Some(reply) = parse_reply(&line) else {
                            continue;
                        };
                        if reply.id == WARMING_REPLY {
                            match reply.result {
                                Ok(Reply::Warming(at)) => {
                                    *warming_at.lock() = Some((at, Instant::now()));
                                }
                                Ok(Reply::WarmHung(at)) => warm_up_hung(warming.get(at)),
                                _ => {}
                            }
                            continue;
                        }
                        if reply.id == WARMED_REPLY {
                            if let Ok(Reply::Warmed { at, item, menu }) = reply.result
                                && let Some(warmer) = warming.get(at)
                            {
                                let blocked = platform_menu::blocked_extensions();
                                let kind = &warmer.kind;
                                crate::explorer::learn_warmed_menu(kind, &item, menu, &blocked);
                            }
                            continue;
                        }
                        if reply.id == WARM_REPLY {
                            warm.store(true, Ordering::Release);
                            log::debug!(
                                "menu host: warm {} ms after it started, with {}",
                                started.elapsed().as_millis(),
                                kinds_text(&warming)
                            );
                            continue;
                        }
                        if reply.id == BEGUN_REPLY {
                            begun.store(true, Ordering::Release);
                            continue;
                        }
                        if reply.id == NOTE_REPLY {
                            if let Ok(Reply::Note(text)) = reply.result {
                                log::info!("menu host: {text}");
                            }
                            continue;
                        }
                        if reply.id == STUCK_REPLY {
                            if let Ok(Reply::Stuck {
                                secs,
                                phase,
                                modules,
                            }) = reply.result
                            {
                                log::info!("{}", describe_stuck(secs, &phase, &modules));
                                *stuck.lock() = Some(held_up_by(&phase, &modules));
                            }
                            continue;
                        }
                        // Before the waiter hears: it looks at what the host has answered.
                        whole.lock().answered(reply.id, Instant::now());
                        let waiter = pending.lock().as_mut().and_then(|m| m.remove(&reply.id));
                        if let Some(waiter) = waiter {
                            let _ = waiter.send(reply.result.map_err(ShellError::Host));
                        }
                    }
                    // Ended by itself while it warmed up: an extension of the item it was on
                    // crashes, and would crash the next one.
                    let on = (*warming_at.lock()).and_then(|(at, _)| warming.get(at));
                    if let Some(on) = on
                        && !warm.load(Ordering::Acquire)
                        && !ended.load(Ordering::Acquire)
                    {
                        log::warn!("menu host: ended while it warmed up with {}", on.kind);
                        learned::gave_up_on(&on.kind);
                    }
                    // Host exited: fail everything still waiting.
                    pending.lock().take();
                })
        });
    if let Err(e) = spawned {
        let _ = child.kill();
        return Err(SpawnError::Thread(e));
    }
    if standby {
        // What to warm up with, before anything else.
        let menus = warming.clone();
        if let Ok(mut line) = serde_json::to_string(&HostRequest::Warm { menus }) {
            line.push('\n');
            let _ = tx.send(line);
        }
    }
    Ok(Host {
        generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
        child,
        tx,
        pending,
        reads: 0,
        whole,
        warm,
        begun,
        warming,
        warming_at,
        ended,
        stuck,
    })
}

/// A host is still on the menu of `warmer` after [`WARM_HUNG`], beside whatever else it does: no
/// host warms up with that kind from then on.
fn warm_up_hung(warmer: Option<&Warmer>) {
    let Some(warmer) = warmer else { return };
    log::warn!(
        "menu host: still warming up with {} after {} s; left out from now on",
        warmer.kind,
        WARM_HUNG.as_secs()
    );
    learned::gave_up_on(&warmer.kind);
}

/// The kind of item a menu is for, which says which extensions it loads: that of `path`, or of the
/// folder's empty space. Looks at whether it is a folder: background thread.
fn kind_of(path: &Path, background: bool) -> Option<String> {
    let item = (path.to_path_buf(), !background && path.is_dir());
    crate::shell::item_kind_known(Some(&item), background)
}

/// The kinds of `menus`, for the log: never their paths. Arke's own program where there are none,
/// as that is what a host warms up with then.
fn kinds_text(menus: &[Warmer]) -> String {
    if menus.is_empty() {
        return "arke.exe".to_owned();
    }
    let kinds: Vec<&str> = menus.iter().map(|w| w.kind.as_str()).collect();
    kinds.join(", ")
}

/// Menus a host reads before it is replaced; `ARKE_MENU_HOST_RECYCLE` overrides it in debug
/// builds, for testing by hand.
fn recycle_after() -> u32 {
    #[cfg(debug_assertions)]
    if let Some(n) = std::env::var("ARKE_MENU_HOST_RECYCLE")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return n;
    }
    RECYCLE_AFTER
}

/// A menu is opening: if the host has read enough menus and its replacement is ready, the
/// replacement takes over and the old host retires.
fn recycle_if_due() {
    let mut slot = HOST.lock();
    if slot.as_ref().is_none_or(|h| h.reads < recycle_after()) {
        return;
    }
    let next = NEXT.lock().take();
    let Some(next) = next.and_then(usable) else {
        return;
    };
    if let Some(old) = slot.replace(next) {
        log::info!("menu host replaced after {} menus", old.reads);
        retire(old);
    }
}

/// Starts a spare in the background, [`SPARE_AFTER`] from now, unless one is there or on its way.
fn ensure_spare() {
    if away::closed() || NEXT.lock().is_some() || SPARE_STARTING.swap(true, Ordering::AcqRel) {
        return;
    }
    let started = std::thread::Builder::new()
        .name("shell-host-spare".into())
        .spawn(|| {
            std::thread::sleep(SPARE_AFTER);
            match spawn_host(true) {
                Ok(mut host) => {
                    // The user went away while it started: it ends with the others.
                    if away::closed() {
                        host.kill();
                        SPARE_STARTING.store(false, Ordering::Release);
                        return;
                    }
                    let mut next = NEXT.lock();
                    if next.is_none() {
                        *next = Some(host);
                    }
                }
                Err(e) => {
                    log::warn!("spare menu host failed to start: {e} (code {})", e.code());
                }
            }
            SPARE_STARTING.store(false, Ordering::Release);
        });
    if started.is_err() {
        SPARE_STARTING.store(false, Ordering::Release);
    }
}

/// Keeps `host` a while for the menus it still holds, then closes it (dropping it closes its
/// stdin; a host that only read menus exits then).
fn retire(host: Host) {
    let generation = host.generation;
    // A host retired before this one is done with.
    *RETIRED.lock() = Some(host);
    let _ = std::thread::Builder::new()
        .name("shell-host-retire".into())
        .spawn(move || {
            std::thread::sleep(RETIRED_LINGER);
            drop(RETIRED.lock().take_if(|h| h.generation == generation));
        });
}

/// Runs `f` on the current host, starting one if none is alive.
fn with_host<T>(f: impl FnOnce(&mut Host) -> Result<T, ShellError>) -> Result<T, ShellError> {
    with_host_or_start(false, f)
}

/// [`with_host`]; on `standby`, nothing is asked of the host yet, and one started now warms up.
fn with_host_or_start<T>(
    standby: bool,
    f: impl FnOnce(&mut Host) -> Result<T, ShellError>,
) -> Result<T, ShellError> {
    let mut slot = HOST.lock();
    let current = slot.take();
    *slot = current.and_then(usable);
    if slot.is_none() {
        // A spare that died meanwhile (an extension it warmed up with crashed) is replaced.
        let spare = NEXT.lock().take();
        *slot = spare.and_then(usable);
        if slot.is_some() {
            log::info!("menu host: the spare took over");
        }
    }
    if slot.is_none() {
        // Check-then-set on SPAWN_FAILED is safe without holding its lock: `HOST` is held.
        if SPAWN_FAILED
            .lock()
            .is_some_and(|at| at.elapsed() < SPAWN_RETRY_AFTER)
        {
            return Err(ShellError::HostBlocked);
        }
        match spawn_host(standby) {
            Ok(host) => {
                *SPAWN_FAILED.lock() = None;
                *slot = Some(host);
            }
            Err(e) => {
                log::warn!("menu host failed to start: {e} (code {})", e.code());
                // The menu has room for one line; details go to the log.
                *SPAWN_FAILED.lock() = Some(std::time::Instant::now());
                return Err(ShellError::HostBlocked);
            }
        }
    }
    match slot.as_mut() {
        Some(host) => f(host),
        None => Err(ShellError::HostGone),
    }
}

fn submit(
    host: &Host,
    make: impl FnOnce(u64) -> HostRequest,
) -> Result<flume::Receiver<Result<Reply, ShellError>>, ShellError> {
    submit_as(host, false, make)
}

/// [`submit`]; `whole`: a whole menu, which the host reads one at a time ([`WholeReads`]).
fn submit_as(
    host: &Host,
    whole: bool,
    make: impl FnOnce(u64) -> HostRequest,
) -> Result<flume::Receiver<Result<Reply, ShellError>>, ShellError> {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (done, wait) = flume::bounded(1);
    host.pending
        .lock()
        .as_mut()
        .ok_or(ShellError::HostGone)?
        .insert(id, done);
    let mut line = serde_json::to_string(&make(id)).map_err(ShellError::Encode)?;
    line.push('\n');
    if whole {
        host.whole.lock().asked(id, Instant::now());
    }
    host.tx.send(line).map_err(|_hung_up| {
        host.whole.lock().answered(id, Instant::now());
        ShellError::HostGone
    })?;
    Ok(wait)
}

/// The host is still reading an earlier menu, one the user has most likely closed by now (an
/// extension taking seconds over it), and the spare is warm: the spare reads the new one instead
/// of it waiting behind that, and the busy host retires (#726).
fn hand_over_if_busy() {
    let mut slot = HOST.lock();
    let Some(busy) = slot
        .as_ref()
        .and_then(|h| h.whole.lock().busy_for(Instant::now()))
    else {
        return;
    };
    if busy < HAND_OVER_AFTER {
        return;
    }
    let spare = {
        let mut next = NEXT.lock();
        let ready = next
            .as_mut()
            .is_some_and(|n| n.warm.load(Ordering::Acquire) && n.alive());
        if !ready {
            return;
        }
        next.take()
    };
    let Some(spare) = spare else {
        return;
    };
    if let Some(old) = slot.replace(spare) {
        log::info!(
            "menu host: busy with an earlier menu for {} ms, the spare took over",
            busy.as_millis()
        );
        retire(old);
    }
}

/// A host was given up on for a menu: if the spare is still warming up with a menu of a kind given
/// up on, it is most likely stuck on the same extension, and taking over it would make the next
/// menu wait on that too (#726, about 4.4 s in the report). It is stopped instead, so the next
/// menu starts a host of its own, and a new spare warms up without those kinds.
fn replace_stuck_spare() {
    let stuck_spare = NEXT.lock().take_if(|spare| {
        !spare.warm.load(Ordering::Acquire)
            && spare.warming.iter().any(|w| learned::is_stuck(&w.kind))
    });
    if let Some(mut spare) = stuck_spare {
        spare.kill();
        log::info!("menu host: the spare was warming up with the same kind of item; replaced");
    }
}

/// Waits for whole menu `wait`, asked at `asked` of a host whose whole menus are `whole`, until
/// [`QUERY_TIMEOUT`] after the host got to it: the time it waited behind earlier ones doesn't
/// count (#726).
fn wait_for_whole(
    wait: &flume::Receiver<Result<Reply, ShellError>>,
    whole: &Mutex<WholeReads>,
    asked: Instant,
) -> Result<Result<Reply, ShellError>, flume::RecvTimeoutError> {
    loop {
        let deadline = whole.lock().deadline(asked, QUERY_TIMEOUT);
        match wait.recv_deadline(deadline) {
            // The host answered an earlier menu meanwhile, so it got to this one later.
            Err(flume::RecvTimeoutError::Timeout)
                if whole.lock().deadline(asked, QUERY_TIMEOUT) > Instant::now() => {}
            other => return other,
        }
    }
}

/// What a host's whole menu is held up by: where it is, and the modules on its stack (#1925).
fn held_up_by(phase: &str, modules: &[String]) -> String {
    if modules.is_empty() {
        phase.to_owned()
    } else {
        format!("{phase}, libraries on its stack: {}", modules.join(", "))
    }
}

/// What the log says of a single extension's read that got no answer: the extension by name and COM
/// class (#1925).
fn describe_pending(handler: &MenuHandler) -> String {
    format!("{} {}", handler.name, handler.clsid)
}

/// A host's account of a whole menu it has been reading `secs`, at `phase`, with `modules` on its
/// stack. A problem report counts these lines and the libraries on their stacks
/// (`report_page/diagnostics.rs`, `menu_trouble_line`): keep their wording.
fn describe_stuck(secs: u64, phase: &str, modules: &[String]) -> String {
    let on_stack = if modules.is_empty() {
        String::new()
    } else {
        format!("; on its stack: {}", modules.join(", "))
    };
    format!("menu host: a menu still not read after {secs} s, at {phase}{on_stack}")
}

/// A whole menu for `paths` took `total` in all, read as `timing` says: a slow one is described in
/// the log, and submenus slow to fill are left to fill after the menu from then on.
fn note_read(total: Duration, timing: &ReadTiming, paths: &[PathBuf]) {
    if total >= SLOW_READ {
        log::info!("{}", describe_read(total, timing));
    }
    for label in learned::slow_to_fill(timing, paths) {
        log::info!("menu host: \"{label}\" is filled right after the menu from now on");
    }
}

/// The log line for a whole menu that took `total` in all, read as `timing` says.
fn describe_read(total: Duration, timing: &ReadTiming) -> String {
    let total_ms = u64::try_from(total.as_millis()).unwrap_or(u64::MAX);
    let submenus = if timing.submenus.is_empty() {
        String::new()
    } else {
        let slow: Vec<String> = timing
            .submenus
            .iter()
            .map(|(label, ms)| format!("{label} {ms} ms"))
            .collect();
        format!("; submenus slow to fill: {}", slow.join(", "))
    };
    format!(
        "menu host: {total_ms} ms for the menu: {} ms waiting for the host, {} ms for the \
         extensions to add their items, {} ms reading them{submenus}",
        total_ms.saturating_sub(timing.read_ms),
        timing.add_ms,
        timing.read_ms.saturating_sub(timing.add_ms),
    )
}

/// Adds the submenus in `timing` that took [`DEFER_AFTER`] or more to fill to `known`; returns the
/// ones added. Past [`SLOW_SUBMENUS_KEPT`](learned::SLOW_SUBMENUS_KEPT) the oldest goes: they are
/// kept for good, also of programs that are gone.
fn learn_slow_submenus(known: &mut Vec<String>, timing: &ReadTiming) -> Vec<String> {
    let mut added = Vec::new();
    for (label, ms) in &timing.submenus {
        if u128::from(*ms) >= DEFER_AFTER.as_millis() && !known.contains(label) {
            if known.len() >= learned::SLOW_SUBMENUS_KEPT {
                known.remove(0);
            }
            known.push(label.clone());
            added.push(label.clone());
        }
    }
    added
}

/// Starts the standby host, which warms up with what was learned of this PC's menus, also before
/// Arke was started. Call from a background thread.
pub(crate) fn prewarm() {
    // Not while the user is away with no window: it starts again as they come back.
    if !isolated() || away::closed() {
        return;
    }
    learned::load();
    // Before a host tells what it read: what the menus had for the user goes before that.
    crate::menu_rows::load();
    if let Err(e) = with_host_or_start(true, |_| Ok(())) {
        log::warn!("menu host did not start: {e}");
    }
}

/// Whether the kinds of items right-clicked last may be kept for the next start.
pub(crate) fn keep_kinds(keep: bool) {
    learned::keep_kinds(keep);
}

/// Reads the Windows context menu for `paths`. Call from a background thread; waits at
/// most [`QUERY_TIMEOUT`] once the host gets to it.
pub(crate) fn query(
    paths: &[PathBuf],
    background: bool,
    extended: bool,
) -> Result<ShellMenu, ShellError> {
    if !isolated() {
        return crate::platform::context_menu::query(paths, background, extended)
            .map_err(ShellError::from);
    }
    query_host(paths, background, extended, true)
}

/// Reads a whole menu in the host. `retry`: once more if the host was gone before it answered and
/// had served menus before, so it was most likely on its way out already (an extension crashed in
/// it after an earlier menu, #949). A host gone on its first menu isn't tried again: reading it is
/// what crashes.
fn query_host(
    paths: &[PathBuf],
    background: bool,
    extended: bool,
    retry: bool,
) -> Result<ShellMenu, ShellError> {
    away::asked();
    recycle_if_due();
    hand_over_if_busy();
    let asked = Instant::now();
    let defer = learned::slow();
    let (generation, wait, whole, served, host) = with_host(|h| {
        let host = log::log_enabled!(log::Level::Debug).then(|| h.describe());
        let wait = submit_as(h, true, |id| HostRequest::Query {
            id,
            paths: paths.to_vec(),
            background,
            extended,
            defer,
        })?;
        h.reads += 1;
        let served = h.reads > 1;
        Ok((h.generation, wait, Arc::clone(&h.whole), served, host))
    })?;
    // A spare warms up with this kind of item. Not one on the network: a share gone meanwhile
    // would hold the spare's warm-up up. Looked up while the host reads, which doesn't wait for it.
    let first = paths
        .first()
        .filter(|first| !crate::platform::sys::is_network_path(first));
    let kind = first.and_then(|first| kind_of(first, background));
    if let (Some(first), Some(kind)) = (first, &kind) {
        learned::right_clicked(kind, first);
    }
    if let Some(host) = host {
        let kind = kind.as_deref().unwrap_or("an item on the network");
        log::debug!("menu host: a menu of {kind} asked for; host {host}");
    }
    ensure_spare();
    match wait_for_whole(&wait, &whole, asked) {
        Ok(Ok(Reply::Menu { mut menu, timing })) => {
            note_read(asked.elapsed(), &timing, paths);
            if let Some(kind) = &kind {
                learned::read_well(kind);
            }
            menu.session = (generation << 32) | (menu.session & 0xFFFF_FFFF);
            let source = again::Source::Whole {
                background,
                extended,
            };
            again::note(paths, source, &menu);
            Ok(menu)
        }
        Ok(Err(e)) => {
            // Skipped for a later menu: this one was closed already.
            if !matches!(&e, ShellError::Host(why) if why == SUPERSEDED) {
                log::warn!("menu host: menu not read: {e}");
            }
            Err(e)
        }
        Err(flume::RecvTimeoutError::Timeout) => {
            // Hung: kill it (retired meanwhile, if the spare read a later menu in its place); the
            // next request starts a new one.
            let stuck = HOST
                .lock()
                .take_if(|h| h.generation == generation)
                .or_else(|| RETIRED.lock().take_if(|h| h.generation == generation));
            if let Some(mut host) = stuck {
                // What it was waiting on, as it last said (#1925): the whole menu loads its
                // extensions in one call, so the libraries on its stack are the closest to a name.
                let pending = host
                    .stuck
                    .lock()
                    .clone()
                    .unwrap_or_else(|| "nothing said of where".to_owned());
                log::warn!(
                    "menu host: replaced after a timeout, {} ms since the menu was asked; it was \
                     waiting on: {pending}; {}",
                    asked.elapsed().as_millis(),
                    host.describe()
                );
                // Not warmed up with again (#726). A host still warming up never got to this menu:
                // what hangs is the item it is on.
                let warming = host.warming_now().map(|(kind, _)| kind.to_owned());
                if let Some(kind) = warming.or(kind) {
                    learned::gave_up_on(&kind);
                }
                host.kill();
                replace_stuck_spare();
            }
            // Counted by a problem report (see `describe_stuck`): keep its wording.
            log::warn!(
                "menu host: no menu {} s after it got to it; stopped",
                QUERY_TIMEOUT.as_secs()
            );
            Err(ShellError::HostTimeout)
        }
        Ok(Ok(_)) | Err(flume::RecvTimeoutError::Disconnected) => {
            log::warn!("menu host: gone before the menu was read");
            if retry && served {
                return query_host(paths, background, extended, false);
            }
            // Reading this menu is what ends a host: no other is to end on it as it warms up. One
            // that ended while still warming up never got to it.
            let warming = HOST
                .lock()
                .as_ref()
                .is_some_and(|h| h.generation == generation && h.warming_now().is_some());
            if let Some(kind) = kind.as_ref().filter(|_| !warming) {
                learned::gave_up_on(kind);
            }
            Err(ShellError::HostGone)
        }
    }
}

/// The context menu extensions that apply to `paths` (or the folder's empty space). Call from a
/// background thread.
pub(crate) fn menu_handlers(
    paths: &[PathBuf],
    background: bool,
) -> Result<Vec<MenuHandler>, ShellError> {
    if !isolated() {
        return Ok(crate::platform::context_menu::handlers(paths, background));
    }
    let wait = with_host(|h| {
        submit(h, |id| HostRequest::Handlers {
            id,
            paths: paths.to_vec(),
            background,
        })
    })?;
    match wait.recv_timeout(QUERY_TIMEOUT) {
        Ok(Ok(Reply::Handlers(found))) => Ok(found),
        Ok(Err(e)) => Err(e),
        Err(flume::RecvTimeoutError::Timeout) => Err(ShellError::HostTimeout),
        Ok(Ok(_)) | Err(flume::RecvTimeoutError::Disconnected) => Err(ShellError::HostGone),
    }
}

/// One extension's menu, read in the host on a thread of its own, and how long that took.
/// `group` is Arke's menu asking. A hung extension isn't killed here: the whole menu read beside
/// it hangs on it too, and that one restarts the host. Call from a background thread.
pub(crate) fn query_handler(
    paths: &[PathBuf],
    background: bool,
    extended: bool,
    handler: &MenuHandler,
    group: u64,
) -> Result<(ShellMenu, Duration), ShellError> {
    if !isolated() {
        let started = std::time::Instant::now();
        let menu = crate::platform::context_menu::query_handler(
            paths, background, extended, handler, group,
        )?;
        return Ok((menu, started.elapsed()));
    }
    let source = again::Source::Handler {
        background,
        extended,
        handler: handler.clone(),
        group,
    };
    read_part(paths, source, |id| HostRequest::QueryHandler {
        id,
        paths: paths.to_vec(),
        background,
        extended,
        handler: handler.clone(),
        group,
    })
}

/// Reads a single extension's menu for `paths` with the request `make` gives. Once more if the
/// host was gone before it answered, as for a whole menu ([`query_host`]).
fn read_part(
    paths: &[PathBuf],
    source: again::Source,
    make: impl Fn(u64) -> HostRequest,
) -> Result<(ShellMenu, Duration), ShellError> {
    let mut retry = true;
    loop {
        let (generation, wait, served) =
            with_host(|h| Ok((h.generation, submit(h, &make)?, h.reads > 1)))?;
        return match wait.recv_timeout(QUERY_TIMEOUT) {
            Ok(Ok(Reply::Part { mut menu, ms })) => {
                menu.session = (generation << 32) | (menu.session & 0xFFFF_FFFF);
                again::note(paths, source, &menu);
                Ok((menu, Duration::from_millis(ms)))
            }
            Ok(Err(e)) => Err(e),
            Err(flume::RecvTimeoutError::Timeout) => {
                // Not killed (see `query_handler`), but named: the extension that didn't answer.
                if let Some(handler) = source.handler() {
                    log::warn!(
                        "menu host: no answer from the extension {} in {} s",
                        describe_pending(handler),
                        QUERY_TIMEOUT.as_secs()
                    );
                }
                Err(ShellError::HostTimeout)
            }
            Err(flume::RecvTimeoutError::Disconnected) if retry && served => {
                retry = false;
                continue;
            }
            Ok(Ok(_)) | Err(flume::RecvTimeoutError::Disconnected) => Err(ShellError::HostGone),
        };
    }
}

/// The drag-and-drop handlers of `folder`, whose items go in Arke's drop menu. Call from a
/// background thread.
pub(crate) fn drop_menu_handlers(folder: &std::path::Path) -> Result<Vec<MenuHandler>, ShellError> {
    if !isolated() {
        return Ok(crate::platform::context_menu::drop_handlers(folder));
    }
    let wait = with_host(|h| {
        submit(h, |id| HostRequest::DropHandlers {
            id,
            folder: folder.to_path_buf(),
        })
    })?;
    match wait.recv_timeout(QUERY_TIMEOUT) {
        Ok(Ok(Reply::Handlers(found))) => Ok(found),
        Ok(Err(e)) => Err(e),
        Err(flume::RecvTimeoutError::Timeout) => Err(ShellError::HostTimeout),
        Ok(Ok(_)) | Err(flume::RecvTimeoutError::Disconnected) => Err(ShellError::HostGone),
    }
}

/// One drag-and-drop handler's menu for `paths` let go on `folder`, read in the host on a thread
/// of its own, and how long that took. Its items are invoked and released like a single
/// extension's ([`query_handler`]); `group` is the same. Call from a background thread.
pub(crate) fn query_drop_handler(
    paths: &[PathBuf],
    folder: &std::path::Path,
    handler: &MenuHandler,
    group: u64,
) -> Result<(ShellMenu, Duration), ShellError> {
    if !isolated() {
        let started = std::time::Instant::now();
        let menu =
            crate::platform::context_menu::query_drop_handler(paths, folder, handler, group)?;
        return Ok((menu, started.elapsed()));
    }
    let source = again::Source::Drop {
        folder: folder.to_path_buf(),
        handler: handler.clone(),
        group,
    };
    read_part(paths, source, |id| HostRequest::QueryDropHandler {
        id,
        paths: paths.to_vec(),
        folder: folder.to_path_buf(),
        handler: handler.clone(),
        group,
    })
}

/// Fills a submenu of menu `session` as it is opened, in the host that read the menu. Call from a
/// background thread.
pub(crate) fn fill_submenu(session: u64, index: u32) -> Result<Vec<ShellMenuEntry>, ShellError> {
    let generation = session >> 32;
    if generation == IN_PROCESS {
        return crate::platform::context_menu::fill_submenu(session, index)
            .map_err(ShellError::from);
    }
    let make = |id| HostRequest::FillSubmenu {
        id,
        session: session & 0xFFFF_FFFF,
        index,
    };
    let wait = [&HOST, &RETIRED]
        .into_iter()
        .find_map(|slot| {
            slot.lock()
                .as_ref()
                .filter(|h| h.generation == generation)
                .map(|host| submit(host, make))
        })
        .ok_or(ShellError::MenuExpired)??;
    match wait.recv_timeout(QUERY_TIMEOUT) {
        Ok(Ok(Reply::Submenu(entries))) => Ok(entries),
        Ok(Err(e)) => Err(e),
        Err(flume::RecvTimeoutError::Timeout) => Err(ShellError::HostTimeout),
        Ok(Ok(_)) | Err(flume::RecvTimeoutError::Disconnected) => Err(ShellError::HostGone),
    }
}

/// Why a menu item didn't run.
enum NotRun {
    /// Its host was gone before the item began, so running it elsewhere can't run it twice.
    NeverBegan(ShellError),
    /// It failed, or its host ended after it began: it may have done something already.
    Failed(ShellError),
}

/// Invokes a menu item in the host that read it. That host then retires and the spare takes its
/// place. If the host was gone before the item began (an extension crashed in it while the menu
/// was open), the menu is read again in the next one and the item runs there (#949). Call from a
/// background thread.
pub(crate) fn invoke(
    session: u64,
    item: u32,
    client_point: (i32, i32),
    owner: Option<WindowRef>,
) -> Result<(), ShellError> {
    if session >> 32 == IN_PROCESS {
        return crate::platform::context_menu::invoke(session, item, client_point, owner)
            .map_err(ShellError::from);
    }
    let read = again::take(session);
    let gone = match invoke_once(session, item, client_point, owner) {
        Ok(()) => return Ok(()),
        Err(NotRun::Failed(e)) => return Err(e),
        Err(NotRun::NeverBegan(e)) => e,
    };
    let Some((session, item)) = read.and_then(|read| read.again(item)) else {
        log::warn!("menu host: gone before a command began, not run");
        return Err(gone);
    };
    log::warn!("menu host: gone before a command began, running it in the next one");
    again::take(session);
    invoke_once(session, item, client_point, owner).map_err(|e| match e {
        NotRun::NeverBegan(e) | NotRun::Failed(e) => e,
    })
}

fn invoke_once(
    session: u64,
    item: u32,
    client_point: (i32, i32),
    owner: Option<WindowRef>,
) -> Result<(), NotRun> {
    let generation = session >> 32;
    let mut host = HOST
        .lock()
        .take_if(|h| h.generation == generation)
        .or_else(|| RETIRED.lock().take_if(|h| h.generation == generation))
        .ok_or(NotRun::NeverBegan(ShellError::MenuExpired))?;
    // Arke owns the foreground; let the program or dialog the command opens come to the front.
    crate::platform::sys::allow_foreground();
    let wait = submit(&host, |id| HostRequest::Invoke {
        id,
        session: session & 0xFFFF_FFFF,
        item,
        client_point,
        owner,
    });
    if let Err(e) = with_host_or_start(true, |_| Ok(())) {
        log::warn!("menu host did not start: {e}");
    }
    ensure_spare();
    let result = match wait.map_err(NotRun::NeverBegan)?.recv() {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(NotRun::Failed(e)),
        Err(_) => {
            // Its output ends a moment before the process does.
            std::thread::sleep(Duration::from_millis(200));
            let ended = host.child.try_wait().ok().flatten();
            match ended {
                // Its output was read to the end, so it would have said so.
                Some(status) if !host.begun.load(Ordering::Acquire) => {
                    log::warn!("menu host: ended before a command, {status}");
                    Err(NotRun::NeverBegan(ShellError::HostGone))
                }
                Some(status) => {
                    // Counted by a problem report (see `describe_stuck`): keep its wording.
                    log::warn!("menu host: ended during a command, {status}");
                    Err(NotRun::Failed(ShellError::HostGone))
                }
                None => {
                    log::warn!("menu host: no answer to a command, still running");
                    Err(NotRun::Failed(ShellError::HostGone))
                }
            }
        }
    };
    // Closing stdin retires the host; it exits once its windows are gone.
    drop(host);
    result
}

/// Drops a drop for the shell on `folder` in the host (`platform/src/windows/shell_drop.rs`):
/// `data` is the drop's data object, marshaled. That host then retires, as after a command, and
/// the spare takes its place. Waits for the drop target, at most [`QUERY_TIMEOUT`]: called on the
/// UI thread while the drop is handled, since the source looks at the outcome once the drop
/// returns.
pub(crate) fn drop_on_folder(
    folder: &std::path::Path,
    data: Vec<u8>,
    keys: u32,
    allowed: u32,
) -> Result<(), ShellError> {
    if !isolated() {
        return crate::platform::sys::drop_marshaled_on_folder(
            data,
            folder.to_path_buf(),
            keys,
            allowed,
        )
        .map_err(ShellError::from);
    }
    let (generation, wait) = with_host(|h| {
        // A handler may show a window of its own; let it come to the front.
        crate::platform::sys::allow_foreground();
        let wait = submit(h, |id| HostRequest::DropOn {
            id,
            folder: folder.to_path_buf(),
            data,
            keys,
            allowed,
        })?;
        Ok((h.generation, wait))
    })?;
    let result = match wait.recv_timeout(QUERY_TIMEOUT) {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(e),
        Err(flume::RecvTimeoutError::Timeout) => Err(ShellError::HostTimeout),
        Err(flume::RecvTimeoutError::Disconnected) => Err(ShellError::HostGone),
    };
    // Closing its stdin retires the host; it exits once its windows are gone. Starting the next
    // one stays off the UI thread.
    drop(HOST.lock().take_if(|h| h.generation == generation));
    let _ = std::thread::Builder::new()
        .name("shell-host-next".into())
        .spawn(|| {
            prewarm();
            ensure_spare();
        });
    result
}

/// Has a virtual machine's tools bring over the files the clipboard lists, through `folder`'s drop
/// target in the shell, in the host (#678, `platform/src/windows/shell_drop.rs`): the folder's
/// drag-and-drop handlers run there, not in Arke. Where they are now; `None` when the shell copied
/// them itself. Waits until they are there, however long it takes; the host is out of service
/// from the start, so menus meanwhile go to the next one. Background thread.
pub(crate) fn bring_over_clipboard(folder: &Path) -> Result<Option<Vec<PathBuf>>, ShellError> {
    if !isolated() {
        return crate::platform::sys::bring_over_clipboard(folder.to_path_buf())
            .map_err(ShellError::from);
    }
    let (generation, wait) = with_host(|h| {
        // Should the shell copy after all, its errors are in a window of its own; let it come to
        // the front.
        crate::platform::sys::allow_foreground();
        let wait = submit(h, |id| HostRequest::BringOver {
            id,
            folder: folder.to_path_buf(),
        })?;
        Ok((h.generation, wait))
    })?;
    // Kept until it answers; closing its stdin then retires it.
    let host = HOST.lock().take_if(|h| h.generation == generation);
    let _ = std::thread::Builder::new()
        .name("shell-host-next".into())
        .spawn(|| {
            prewarm();
            ensure_spare();
        });
    let result = match wait.recv() {
        Ok(Ok(Reply::BroughtOver(paths))) => Ok(paths),
        Ok(Err(e)) => Err(e),
        Ok(Ok(_)) | Err(_) => Err(ShellError::HostGone),
    };
    drop(host);
    result
}

/// Runs the shell's `eject` verb on optical drive `root` in the host, as File Explorer does for
/// a mounted image (`platform/src/windows/eject.rs`). `None` when there is no host to run it in
/// (the caller ejects the device instead); otherwise the outcome, with the reason on failure.
/// The host then retires, as after a command, and the spare takes its place. Background thread.
pub(crate) fn eject_with_verb(root: &std::path::Path) -> Option<Result<(), String>> {
    run_drive_verb(root, "eject")
}

/// Runs the shell's verb `verb` on drive `root` in the host, as [`eject_with_verb`] does for
/// `eject`: `unlock-bde` shows Windows' dialog for a locked BitLocker drive (#623). Returns once
/// the verb was started, not once the dialog it opens is closed. `None` when there is no host to
/// run it in. Background thread.
pub(crate) fn run_drive_verb(root: &std::path::Path, verb: &str) -> Option<Result<(), String>> {
    let ran = on_drive(|id| HostRequest::DriveVerb {
        id,
        root: root.to_path_buf(),
        verb: verb.to_owned(),
    })?;
    Some(ran.map(|_| ()))
}

/// Runs the disc drive at `root`'s default command in the host unless it is opening the drive
/// (#2316), as [`run_drive_verb`] runs a verb: `Ok(false)` when the drive is to be opened. `None`
/// when there is no host to ask. Background thread.
pub(crate) fn run_drive_default(root: &std::path::Path) -> Option<Result<bool, String>> {
    let ran = on_drive(|id| HostRequest::DiscDefault {
        id,
        root: root.to_path_buf(),
    })?;
    Some(ran.map(|reply| matches!(reply, Reply::DiscDefaultRan(true))))
}

/// Sends a request about a drive that runs the drive's own shell code, [`run_drive_verb`]'s or
/// [`run_drive_default`]'s, and waits for the reply. The host then retires, as after a command.
fn on_drive(request: impl FnOnce(u64) -> HostRequest) -> Option<Result<Reply, String>> {
    if !isolated() {
        return None;
    }
    let started = with_host(|h| {
        // What it runs may show a window of its own; let it come to the front.
        crate::platform::sys::allow_foreground();
        let wait = submit(h, request)?;
        Ok((h.generation, wait))
    });
    let (generation, wait) = match started {
        Ok(started) => started,
        Err(e) => {
            log::warn!("menu host unavailable for a drive's command: {e}");
            return None;
        }
    };
    let result = match wait.recv_timeout(QUERY_TIMEOUT) {
        Ok(Ok(reply)) => Ok(reply),
        Ok(Err(e)) => Err(e.to_string()),
        Err(flume::RecvTimeoutError::Timeout) => Err(ShellError::HostTimeout.to_string()),
        Err(flume::RecvTimeoutError::Disconnected) => Err(ShellError::HostGone.to_string()),
    };
    // Closing its stdin retires the host; it exits once its windows are gone.
    drop(HOST.lock().take_if(|h| h.generation == generation));
    let _ = std::thread::Builder::new()
        .name("shell-host-next".into())
        .spawn(|| {
            prewarm();
            ensure_spare();
        });
    Some(result)
}

/// The apps Windows offers for `path`'s type, for a file's "Open with" submenu (#821), read in
/// the host beside whatever it is reading: Arke creates none of the shell's handler objects for
/// them. A host that doesn't answer within [`QUERY_TIMEOUT`] is given up on for this. Call from a
/// background thread.
pub(crate) fn open_with_apps(path: &Path) -> Result<Vec<AssocApp>, ShellError> {
    if !isolated() {
        return crate::platform::context_menu::recommended_apps(path).map_err(ShellError::from);
    }
    let wait = with_host(|h| {
        submit(h, |id| HostRequest::OpenWithApps {
            id,
            path: path.to_path_buf(),
        })
    })?;
    match wait.recv_timeout(QUERY_TIMEOUT) {
        Ok(Ok(Reply::OpenWithApps(apps))) => Ok(apps),
        Ok(Err(e)) => Err(e),
        Err(flume::RecvTimeoutError::Timeout) => Err(ShellError::HostTimeout),
        Ok(Ok(_)) | Err(flume::RecvTimeoutError::Disconnected) => Err(ShellError::HostGone),
    }
}

/// Opens `path` with the app Windows names `app` (from [`open_with_apps`]) in the host, as File
/// Explorer's "Open with" submenu does, from a folder view sorted by `sort` (`None` outside
/// one), which a packaged app such as Photos steps through (#2172). `Ok(false)` when Windows no
/// longer offers it for the type. That host then retires, as after a command (the app may have
/// been started through objects of its own in it), and the spare takes its place. Background
/// thread.
pub(crate) fn open_with_invoke(
    path: &Path,
    app: &str,
    sort: Option<arke_core::SortSpec>,
) -> Result<bool, ShellError> {
    let view: Option<Vec<arke_core::SortKey>> = sort.map(|sort| sort.keys().collect());
    if !isolated() {
        return crate::platform::context_menu::open_with_app(path, app, view.as_deref())
            .map_err(ShellError::from);
    }
    let (generation, wait) = with_host(|h| {
        // The app starts from the host; let it come to the front.
        crate::platform::sys::allow_foreground();
        let wait = submit(h, |id| HostRequest::OpenWithInvoke {
            id,
            path: path.to_path_buf(),
            app: app.to_owned(),
            view: view.clone(),
        })?;
        Ok((h.generation, wait))
    })?;
    let result = match wait.recv() {
        Ok(Ok(Reply::OpenedWith(opened))) => Ok(opened),
        Ok(Err(e)) => Err(e),
        Ok(Ok(_)) | Err(_) => Err(ShellError::HostGone),
    };
    // Closing its stdin retires the host; it exits once its windows are gone.
    drop(HOST.lock().take_if(|h| h.generation == generation));
    let _ = std::thread::Builder::new()
        .name("shell-host-next".into())
        .spawn(|| {
            prewarm();
            ensure_spare();
        });
    result
}

/// Releases a menu that was closed without a choice. Non-blocking; safe on the UI thread.
pub(crate) fn release(session: u64) {
    let generation = session >> 32;
    if generation == IN_PROCESS {
        crate::platform::context_menu::release(session);
        return;
    }
    let request = HostRequest::Release {
        session: session & 0xFFFF_FFFF,
    };
    // Spawning a host holds the lock briefly; keep that off the UI thread.
    let _ = std::thread::Builder::new()
        .name("shell-host-release".into())
        .spawn(move || {
            drop(again::take(session));
            let Ok(mut line) = serde_json::to_string(&request) else {
                return;
            };
            line.push('\n');
            for slot in [&HOST, &RETIRED] {
                if let Some(host) = slot.lock().as_ref().filter(|h| h.generation == generation) {
                    let _ = host.tx.send(line);
                    return;
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(entries: &[ShellMenuEntry]) -> usize {
        entries
            .iter()
            .map(|e| match e {
                ShellMenuEntry::Submenu { children, .. } => 1 + count(children),
                _ => 1,
            })
            .sum()
    }

    /// What the host wrote, shared with the writer thread.
    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Shared {
        fn take(&self) -> Vec<u8> {
            std::mem::take(&mut *self.0.lock())
        }
    }

    impl Write for Shared {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Host side reads a real menu and only serves the last queued query.
    #[test]
    fn host_serves_real_menus() {
        let notepad = PathBuf::from(r"C:\Windows\notepad.exe");
        if !notepad.exists() {
            return;
        }
        let mut input = String::new();
        for id in [1, 2] {
            input += &serde_json::to_string(&HostRequest::Query {
                id,
                paths: vec![notepad.clone()],
                background: false,
                extended: false,
                defer: Vec::new(),
            })
            .unwrap();
            input.push('\n');
        }
        let output = Shared::default();
        serve(
            std::io::Cursor::new(input.into_bytes()),
            output.clone(),
            false,
            Duration::ZERO,
        );
        let replies: Vec<HostReply> = String::from_utf8(output.take())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(replies.len(), 2);
        // The first query is either served or superseded, depending on whether the reader
        // thread queued both lines before the loop drained them.
        let first = replies.iter().find(|r| r.id == 1).unwrap();
        assert!(
            matches!(&first.result, Ok(Reply::Menu { .. }))
                || matches!(&first.result, Err(e) if e == SUPERSEDED)
        );
        let second = replies.iter().find(|r| r.id == 2).unwrap();
        match &second.result {
            Ok(Reply::Menu { menu, timing }) => {
                assert!(count(&menu.entries) > 3, "{menu:?}");
                assert!(timing.read_ms >= timing.add_ms, "{timing:?}");
                // Built-in items carry canonical verbs, which Arke uses to drop duplicates.
                assert!(
                    menu.entries.iter().any(|e| matches!(
                        e,
                        ShellMenuEntry::Item { verb: Some(v), .. } if v.eq_ignore_ascii_case("copy")
                    )),
                    "{menu:?}"
                );
            }
            other => panic!("{other:?}"),
        }
    }

    /// A menu still not read after [`STUCK_AFTER`] gets a note of where it is held up, unasked,
    /// and is still answered once it is read.
    #[test]
    fn host_names_a_stuck_menu() {
        let dir = tempfile::tempdir().unwrap();
        let item = dir.path().join("held.stall");
        std::fs::write(&item, b"").unwrap();
        // SAFETY: nextest runs each test in its own process, and no other thread is running yet.
        unsafe { std::env::set_var("ARKE_TEST_MENU_STALL", "stall:7") };
        let input = serde_json::to_string(&HostRequest::Query {
            id: 1,
            paths: vec![item],
            background: false,
            extended: false,
            defer: Vec::new(),
        })
        .unwrap()
            + "\n";
        let output = Shared::default();
        serve(
            std::io::Cursor::new(input.into_bytes()),
            output.clone(),
            false,
            Duration::ZERO,
        );
        let replies: Vec<HostReply> = String::from_utf8(output.take())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let ids: Vec<u64> = replies.iter().map(|r| r.id).collect();
        assert_eq!(ids, [STUCK_REPLY, 1], "{replies:?}");
        match &replies[0].result {
            Ok(Reply::Stuck { secs, phase, .. }) => {
                assert!(*secs >= STUCK_AFTER.as_secs(), "{secs}");
                assert_eq!(phase, "the extensions adding their items");
            }
            other => panic!("{other:?}"),
        }
        assert!(
            matches!(replies[1].result, Ok(Reply::Menu { .. })),
            "{replies:?}"
        );
    }

    /// A submenu to fill is answered by the host for the menu it read, here one with no such
    /// submenu: the answer comes back as an error instead of a hang.
    #[test]
    fn host_answers_submenu_fills() {
        let notepad = PathBuf::from(r"C:\Windows\notepad.exe");
        if !notepad.exists() {
            return;
        }
        let (reader, mut writer) = std::io::pipe().unwrap();
        let output = Shared::default();
        let out = output.clone();
        let host = std::thread::spawn(move || {
            serve(BufReader::new(reader), out, false, Duration::ZERO);
        });
        let mut replies: Vec<HostReply> = Vec::new();
        let mut send_and_wait = |request: &HostRequest, id: u64| -> HostReply {
            writeln!(writer, "{}", serde_json::to_string(request).unwrap()).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            loop {
                let text = String::from_utf8(output.take()).unwrap();
                replies.extend(text.lines().map(|l| serde_json::from_str(l).unwrap()));
                if let Some(at) = replies.iter().position(|r| r.id == id) {
                    return replies.remove(at);
                }
                assert!(std::time::Instant::now() < deadline, "no reply to {id}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let menu = send_and_wait(
            &HostRequest::Query {
                id: 1,
                paths: vec![notepad],
                background: false,
                extended: false,
                defer: Vec::new(),
            },
            1,
        );
        let Ok(Reply::Menu { menu, .. }) = menu.result else {
            panic!("{:?}", menu.result);
        };
        let filled = send_and_wait(
            &HostRequest::FillSubmenu {
                id: 2,
                session: menu.session,
                index: 999,
            },
            2,
        );
        assert!(filled.result.is_err(), "{:?}", filled.result);
        drop(send_and_wait);
        drop(writer);
        host.join().unwrap();
    }

    /// #949: what an extension prints, in any encoding, is passed over, and a reply right after
    /// it on the same line is still read.
    #[test]
    fn replies_are_found_among_other_output() {
        let reply = serde_json::to_string(&HostReply {
            id: 7,
            result: Ok(Reply::Invoked),
        })
        .unwrap();
        let mut line = b"\xcc\xe1\xbd\xbb ".to_vec();
        assert!(parse_reply(&line).is_none());
        line.extend(reply.as_bytes());
        assert_eq!(parse_reply(&line).map(|r| r.id), Some(7));
        assert_eq!(parse_reply(reply.as_bytes()).map(|r| r.id), Some(7));
        assert!(parse_reply(b"").is_none());
    }

    /// #821: the host answers a file's "Open with" apps (none for a file without a type), and an
    /// app Windows doesn't offer for the type opens nothing: the answer says so.
    #[test]
    fn host_lists_open_with_apps_and_opens_only_offered_ones() {
        let dir = tempfile::tempdir().unwrap();
        let notes = dir.path().join("notes.txt");
        let bare = dir.path().join("README");
        std::fs::write(&notes, b"").unwrap();
        std::fs::write(&bare, b"").unwrap();
        let (reader, mut writer) = std::io::pipe().unwrap();
        let output = Shared::default();
        let out = output.clone();
        let host = std::thread::spawn(move || {
            serve(BufReader::new(reader), out, false, Duration::ZERO);
        });
        let mut replies: Vec<HostReply> = Vec::new();
        let mut send_and_wait = |request: &HostRequest, id: u64| -> HostReply {
            writeln!(writer, "{}", serde_json::to_string(request).unwrap()).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            loop {
                let text = String::from_utf8(output.take()).unwrap();
                replies.extend(text.lines().map(|l| serde_json::from_str(l).unwrap()));
                if let Some(at) = replies.iter().position(|r| r.id == id) {
                    return replies.remove(at);
                }
                assert!(std::time::Instant::now() < deadline, "no reply to {id}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let listed = send_and_wait(&HostRequest::OpenWithApps { id: 1, path: notes }, 1);
        assert!(
            matches!(listed.result, Ok(Reply::OpenWithApps(_))),
            "{:?}",
            listed.result
        );
        let none = send_and_wait(&HostRequest::OpenWithApps { id: 2, path: bare }, 2);
        assert!(
            matches!(&none.result, Ok(Reply::OpenWithApps(apps)) if apps.is_empty()),
            "{:?}",
            none.result
        );
        let path = dir.path().join("notes.txt");
        let opened = send_and_wait(
            &HostRequest::OpenWithInvoke {
                id: 3,
                path,
                app: "no such app".into(),
                view: Some(
                    arke_core::SortSpec::by(arke_core::SortColumn::Modified, false, false)
                        .keys()
                        .collect(),
                ),
            },
            3,
        );
        assert!(
            matches!(opened.result, Ok(Reply::OpenedWith(false))),
            "{:?}",
            opened.result
        );
        drop(send_and_wait);
        drop(writer);
        host.join().unwrap();
    }

    /// A host that only read menus doesn't linger once Arke closes it, so quitting Arke (or the
    /// installer replacing the exe) isn't held up by it.
    #[test]
    fn a_host_without_commands_exits_when_closed() {
        let started = std::time::Instant::now();
        let input = serde_json::to_string(&HostRequest::Release { session: 1 }).unwrap()
            + "
";
        let output = Shared::default();
        serve(
            std::io::Cursor::new(input.into_bytes()),
            output.clone(),
            false,
            Duration::from_secs(30),
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(output.take().is_empty());
    }

    #[test]
    fn menu_icons_cross_the_wire() {
        let menu = ShellMenu {
            session: 3,
            entries: vec![ShellMenuEntry::Item {
                access: None,
                id: 9,
                verb: Some("copy".into()),
                label: "Compress".into(),
                enabled: true,
                checked: false,
                default: true,
                icon: Some(arke_core::thumbs::Thumbnail {
                    width: 1,
                    height: 2,
                    rgba: vec![0, 15, 16, 255, 1, 2, 3, 4],
                }),
            }],
            partial: true,
            filling: vec![(2, "Give access to".into())],
        };
        let json = serde_json::to_string(&menu).unwrap();
        let back: ShellMenu = serde_json::from_str(&json).unwrap();
        assert!(back.partial);
        assert_eq!(back.filling, menu.filling);
        match &back.entries[0] {
            ShellMenuEntry::Item { icon: Some(t), .. } => {
                assert_eq!((t.width, t.height), (1, 2));
                assert_eq!(t.rgba, [0, 15, 16, 255, 1, 2, 3, 4]);
            }
            other => panic!("{other:?}"),
        }
        // Icons whose size doesn't match the data are rejected.
        let bad = json.replace("\"000f10ff01020304\"", "\"000f\"");
        assert_ne!(bad, json);
        assert!(serde_json::from_str::<ShellMenu>(&bad).is_err());
    }

    /// #726: a menu asked while the host is still on an earlier one (a menu already closed,
    /// waiting on a slow extension) isn't counted as hung for the time it waits behind it, and
    /// how long the host has been on the one it reads is known, to hand the next menu to the spare.
    #[test]
    fn a_menu_behind_another_is_timed_from_when_the_host_gets_to_it() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let timeout = Duration::from_secs(10);
        let mut reads = WholeReads::default();
        assert_eq!(reads.busy_for(at(0)), None);

        reads.asked(1, at(0));
        assert_eq!(
            reads.busy_for(at(1_500)),
            Some(Duration::from_millis(1_500))
        );
        // The second menu is asked while the first takes 8 s.
        reads.asked(2, at(2_000));
        assert_eq!(reads.deadline(at(2_000), timeout), at(12_000));
        reads.answered(1, at(8_000));
        // Its 10 s start when the host gets to it, not when it was asked.
        assert_eq!(reads.deadline(at(2_000), timeout), at(18_000));
        assert_eq!(reads.busy_for(at(9_000)), Some(Duration::from_secs(1)));
        reads.answered(2, at(9_000));
        assert_eq!(reads.busy_for(at(9_500)), None);
        // A menu asked later counts from when it was asked.
        reads.asked(3, at(20_000));
        assert_eq!(reads.deadline(at(20_000), timeout), at(30_000));
        // Answers to other requests change nothing.
        reads.answered(99, at(21_000));
        assert_eq!(reads.deadline(at(20_000), timeout), at(30_000));
        assert_eq!(reads.busy_for(at(21_000)), Some(Duration::from_secs(1)));
    }

    /// What a menu is for is told by its kind, whatever the case of its extension; a folder isn't
    /// told by what follows a dot in its name.
    #[test]
    fn items_are_told_apart_by_kind() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("some.zip");
        std::fs::create_dir(&folder).unwrap();
        let kind = |path: &Path, background| kind_of(path, background).unwrap();
        assert_eq!(kind(&folder, false), "Directory");
        assert_eq!(kind(&folder, true), r"Directory\Background");
        assert_eq!(kind(&dir.path().join("a.ZIP"), false), ".zip");
        assert_eq!(kind(&dir.path().join("README"), false), "*");
    }

    /// #726: a host's account of a menu it is stuck on, as the log has it.
    #[test]
    fn a_stuck_menu_is_described() {
        assert_eq!(
            describe_stuck(5, "filling \"Open with\"", &["slowext.dll".into()]),
            "menu host: a menu still not read after 5 s, at filling \"Open with\"; on its stack: \
             slowext.dll"
        );
        assert_eq!(
            describe_stuck(6, "the extensions adding their items", &[]),
            "menu host: a menu still not read after 6 s, at the extensions adding their items"
        );
    }

    /// #1925: a host replaced for a timeout names what it was waiting on.
    #[test]
    fn what_a_hung_host_waited_on_is_named() {
        assert_eq!(
            held_up_by(
                "the extensions adding their items",
                &["slowext.dll".into(), "other.dll".into()]
            ),
            "the extensions adding their items, libraries on its stack: slowext.dll, other.dll"
        );
        assert_eq!(held_up_by("reading the items", &[]), "reading the items");
        let handler = MenuHandler {
            key: "*".into(),
            clsid: "{1234}".into(),
            name: "Slow".into(),
            kind: crate::shell::HandlerKind::Extension,
            parent: None,
        };
        assert_eq!(describe_pending(&handler), "Slow {1234}");
    }

    /// #726: submenus that took a while to fill are remembered once each, only the slow ones,
    /// and only a few of them, the latest.
    #[test]
    fn slow_submenus_are_learned_once() {
        let timing = |submenus: &[(&str, u64)]| ReadTiming {
            read_ms: 0,
            add_ms: 0,
            submenus: submenus
                .iter()
                .map(|(label, ms)| ((*label).to_owned(), *ms))
                .collect(),
        };
        let mut known = Vec::new();
        let added = learn_slow_submenus(&mut known, &timing(&[("Open with", 900), ("Git", 150)]));
        assert_eq!(added, ["Open with"]);
        let added = learn_slow_submenus(&mut known, &timing(&[("Open with", 1_200)]));
        assert!(added.is_empty());
        assert_eq!(known, ["Open with"]);
        let last = learned::SLOW_SUBMENUS_KEPT + 3;
        for n in 0..=last {
            let label = format!("Slow {n}");
            learn_slow_submenus(&mut known, &timing(&[(label.as_str(), 300)]));
        }
        assert_eq!(known.len(), learned::SLOW_SUBMENUS_KEPT);
        assert_eq!(known.last(), Some(&format!("Slow {last}")));
    }

    /// #726: a slow menu says in the log where its time went.
    #[test]
    fn a_slow_menu_is_described() {
        let timing = ReadTiming {
            read_ms: 2_500,
            add_ms: 1_000,
            submenus: vec![("Open with".into(), 1_200), ("7-Zip".into(), 150)],
        };
        assert_eq!(
            describe_read(Duration::from_millis(4_000), &timing),
            "menu host: 4000 ms for the menu: 1500 ms waiting for the host, 1000 ms for the \
             extensions to add their items, 1500 ms reading them; submenus slow to fill: Open \
             with 1200 ms, 7-Zip 150 ms"
        );
        let quick = ReadTiming {
            read_ms: 1_200,
            add_ms: 1_100,
            submenus: Vec::new(),
        };
        assert_eq!(
            describe_read(Duration::from_millis(1_100), &quick),
            "menu host: 1100 ms for the menu: 0 ms waiting for the host, 1100 ms for the \
             extensions to add their items, 100 ms reading them"
        );
    }

    /// #726: a host warms up with the menus it is told to read (a spare is told the kinds of items
    /// last right-clicked) before it says it is warm, and then serves menus as usual.
    /// #2394: an extension that holds a menu of the warm-up up keeps neither the menus after it nor
    /// one Arke asks for waiting.
    #[test]
    fn a_held_up_warm_up_holds_up_nothing_else() {
        // SAFETY: nextest runs each test in its own process, and no other thread is running yet.
        unsafe { std::env::set_var("ARKE_TEST_MENU_STALL", "stall:600") };
        let (reader, mut writer) = std::io::pipe().unwrap();
        let output = Shared::default();
        let out = output.clone();
        let host = std::thread::spawn(move || {
            serve(BufReader::new(reader), out, true, Duration::ZERO);
        });
        let told = |kind: &str| Warmer {
            kind: kind.into(),
            path: None,
        };
        let menus = vec![told(".stall"), told(".txt"), told(".stall")];
        let warm = serde_json::to_string(&HostRequest::Warm { menus }).unwrap();
        writeln!(writer, "{warm}").unwrap();
        let mut replies: Vec<HostReply> = Vec::new();
        let mut wait = |what: &str, came: &dyn Fn(&HostReply) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(40);
            loop {
                let text = String::from_utf8(output.take()).unwrap();
                replies.extend(text.lines().map(|l| serde_json::from_str(l).unwrap()));
                if replies.iter().any(came) {
                    return;
                }
                assert!(Instant::now() < deadline, "no {what}: {replies:?}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        wait("menu after the one held up", &|reply| {
            matches!(&reply.result, Ok(Reply::Warmed { at: 1, menu, .. })
                if count(&menu.entries) > 3)
        });
        wait("third menu begun", &|reply| {
            matches!(reply.result, Ok(Reply::Warming(2)))
        });
        // The third is held up, too, when Arke asks for one.
        let dir = tempfile::tempdir().unwrap();
        let item = dir.path().join("a.txt");
        std::fs::write(&item, b"").unwrap();
        let asked = Instant::now();
        let query = serde_json::to_string(&HostRequest::Query {
            id: 1,
            paths: vec![item],
            background: false,
            extended: false,
            defer: Vec::new(),
        });
        writeln!(writer, "{}", query.unwrap()).unwrap();
        wait("menu asked for", &|reply| {
            reply.id == 1 && matches!(reply.result, Ok(Reply::Menu { .. }))
        });
        assert!(asked.elapsed() < STUCK_AFTER, "{:?}", asked.elapsed());
        drop(writer);
        host.join().unwrap();
    }

    #[test]
    fn a_host_warms_up_with_what_it_is_told_then_serves() {
        let notepad = PathBuf::from(r"C:\Windows\notepad.exe");
        if !notepad.exists() {
            return;
        }
        let mut input = serde_json::to_string(&HostRequest::Warm {
            menus: vec![Warmer {
                kind: ".exe".into(),
                path: Some(notepad.clone()),
            }],
        })
        .unwrap();
        input.push('\n');
        input += &serde_json::to_string(&HostRequest::Query {
            id: 1,
            paths: vec![notepad],
            background: false,
            extended: false,
            defer: Vec::new(),
        })
        .unwrap();
        input.push('\n');
        let output = Shared::default();
        serve(
            std::io::Cursor::new(input.into_bytes()),
            output.clone(),
            true,
            Duration::ZERO,
        );
        // What it warms up with is said first, unless the request was there already by then.
        let replies: Vec<HostReply> = String::from_utf8(output.take())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .filter(|r: &HostReply| ![WARMING_REPLY, WARMED_REPLY].contains(&r.id))
            .collect();
        assert_eq!(replies.len(), 2, "{replies:?}");
        assert_eq!(replies[0].id, WARM_REPLY);
        assert!(matches!(replies[0].result, Ok(Reply::Warm)));
        assert_eq!(replies[1].id, 1);
        assert!(
            matches!(&replies[1].result, Ok(Reply::Menu { menu, .. }) if count(&menu.entries) > 3),
            "{:?}",
            replies[1].result
        );
    }
}
