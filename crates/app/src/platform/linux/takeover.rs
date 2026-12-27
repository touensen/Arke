// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "Open folders in Arke" on Linux (`platform/takeover.rs` has what shared code needs of it):
//! Arke is made the app that opens folders in the user's `mimeapps.list`, and, while it runs,
//! answers for the desktop's file manager on the session bus (`org.freedesktop.FileManager1`),
//! which browsers' "Show in folder" and the desktops' own tools call. With no Arke running the
//! bus starts one for the call (`arke --file-manager-service`, by an activation file in the
//! user's data folder). Turning the setting off puts back what was there before
//! (`arke_platform::linux::folder_handler`).
//!
//! The bus's calls reach the app the way a second `arke` does: as requests on the resident
//! Arke's socket, from a thread of their own, so the bus never waits for Arke's UI. The name is
//! only taken while the setting is on, so Arke's own "Show in the file manager" never asks
//! itself ([`file_manager_is_arke`]).
//!
//! Windows' other pieces have nothing to stand in for here and stay the stand-ins: no file
//! manager windows to take over, no key that skips the registration (the desktops' "Home
//! folder" key opens the app that opens folders), no window to catch what a "Show in folder"
//! caller selects (the bus call names the items), no programs run as administrator.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use arke_platform::linux::DESKTOP_ID;
use arke_platform::linux::file_manager_service::{self as bus, Asked, Call, Service};
use arke_platform::linux::folder_handler::{self, Places};
use gpui::{App, Entity};
use parking_lot::Mutex;

pub(crate) use super::super::unported::takeover::{
    DirectLaunchWatch, KeyHook, ShowInFolder, Watcher, admin_programs_status, catch_show_in_folder,
    fix_admin_programs, key_skips_handler, key_skips_handler_details, set_key_wanted,
};

use crate::instance::{self, OpenRequest, Request, SendOutcome};
use crate::settings::SettingsStore;

/// `arke --file-manager-service`: how the session bus starts Arke for a call to the file manager.
const SERVICE_ARG: &str = "--file-manager-service";

/// Arke's record of what it replaced, in its settings folder.
const BACKUP_FILE: &str = "folder-handler.json";

/// How long an Arke that only passes calls on ([`forward_until_idle`]) stays after the last one.
const IDLE_EXIT: Duration = Duration::from_secs(10);

/// How long a call waits for the resident Arke's socket (the bus started Arke a moment ago).
const SOCKET_WAIT: Duration = Duration::from_secs(15);

/// Whether the resident Arke should own the file manager's bus name, for the thread that holds
/// its connection ([`serve`]).
static OWN_NAME: OnceLock<flume::Sender<bool>> = OnceLock::new();

/// When the last call came, for an Arke that only passes calls on.
static LAST_CALL: Mutex<Option<Instant>> = Mutex::new(None);

fn touch() {
    *LAST_CALL.lock() = Some(Instant::now());
}

/// Whether `arg` is how the session bus starts Arke to answer for the file manager.
pub(crate) fn is_server_start_arg(arg: &str) -> bool {
    arg == SERVICE_ARG
}

/// Where the registration goes, with Arke's record in its settings folder (Arke's own, not a
/// portable copy's: that never registers, and `--restore-explorer` from one undoes the other's).
/// String handling only.
fn places() -> Option<Places> {
    let dir = crate::paths::roaming_root()?.join(crate::paths::APP_DIR);
    Places::user(dir.join(BACKUP_FILE))
}

/// The program the activation file starts: the AppImage itself when Arke runs from one (its
/// executable is in a folder that is gone once it quits), else this executable.
fn own_exe() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
}

/// Whether this process may change how the desktop opens folders: not a portable copy, and not
/// when live checks or test runs keep the desktop alone (as on Windows).
pub(crate) fn registration_allowed() -> bool {
    !crate::paths::is_portable() && env_allows()
}

fn env_allows() -> bool {
    std::env::var_os("ARKE_TAKEOVER_TEST_ROOT").is_none()
        && std::env::var_os("ARKE_NO_FOLDER_HANDLER").is_none()
}

/// Keeps the registration in step with the setting in every Arke that runs, resident or not
/// (on its own thread; only the latest wish counts). Only the resident Arke answers on the bus,
/// so only it takes the bus name ([`serve`]) or gives it up.
pub(crate) fn follow_registration(store: &Entity<SettingsStore>, resident: bool, cx: &mut App) {
    if !registration_allowed() {
        log::info!("folder handler: left alone (portable, or the environment says so)");
        return;
    }
    let (Some(places), Some(exe)) = (places(), own_exe()) else {
        return;
    };
    let (tx, rx) = flume::unbounded::<bool>();
    crate::platform::spawn_thread("folder-handler", move || {
        while let Ok(mut wanted) = rx.recv() {
            while let Ok(newer) = rx.try_recv() {
                wanted = newer;
            }
            sync(&places, &exe, wanted);
            if resident && let Some(own) = OWN_NAME.get() {
                let _ = own.send(wanted);
            }
        }
    });
    let mut applied: Option<bool> = None;
    let mut follow = move |store: &SettingsStore| {
        // Before settings load the values are defaults.
        if !store.loaded {
            return;
        }
        let wanted = store.settings.folders_open_in_arke();
        if applied.replace(wanted) != Some(wanted) {
            let _ = tx.send(wanted);
        }
    };
    follow(store.read(cx));
    cx.observe(store, move |store, cx| follow(store.read(cx)))
        .detach();
}

/// Registers Arke (`wanted`) or puts back what it replaced. Blocking file and bus work.
fn sync(places: &Places, exe: &Path, wanted: bool) {
    let done = if wanted {
        folder_handler::register(places, DESKTOP_ID, exe, SERVICE_ARG)
    } else {
        folder_handler::unregister(places, DESKTOP_ID)
    };
    let what = if wanted { "register" } else { "restore" };
    match done {
        Ok(changed) if changed.files == 0 => {
            log::info!("folder handler: nothing to {what}");
        }
        Ok(changed) => {
            log::info!(
                "folder handler: {what}: {} files written, {} defaults left as the user set them",
                changed.files,
                changed.left_alone
            );
            // dbus-daemon sees the activation file come or go by itself, dbus-broker only when
            // asked.
            if let Err(err) = bus::reload_bus_config() {
                log::info!("folder handler: the bus did not reload its configuration: {err}");
            }
        }
        Err(err) => log::warn!("folder handler: cannot {what}: {err}"),
    }
}

/// Serves the file manager's object on the session bus for this process's life, the resident
/// Arke's. The name is taken at once when Arke's activation file is installed (Arke registered
/// at its last run, or the bus started it for a call), then as the setting says
/// ([`follow_registration`]). Doesn't wait: the receiver says whether the bus was reached.
pub(crate) fn serve() -> flume::Receiver<bool> {
    let (done_tx, done) = flume::bounded::<bool>(1);
    let (own_tx, own_rx) = flume::unbounded::<bool>();
    if OWN_NAME.set(own_tx).is_err() {
        let _ = done_tx.send(true);
        return done;
    }
    let calls = start_router();
    crate::platform::spawn_thread("file-manager-bus", move || {
        let service = match Service::start(move |asked| {
            let _ = calls.send(asked);
        }) {
            Ok(service) => service,
            Err(err) => {
                log::warn!("file manager bus: cannot serve: {err}");
                let _ = done_tx.send(false);
                return;
            }
        };
        let _ = done_tx.send(true);
        let registered = places().is_some_and(|places| folder_handler::service_is_ours(&places));
        let mut owned = registered && own(&service, false);
        // The connection, and the object on it, live as long as this loop.
        while let Ok(mut wanted) = own_rx.recv() {
            while let Ok(newer) = own_rx.try_recv() {
                wanted = newer;
            }
            if wanted && !owned {
                owned = own(&service, false);
            } else if !wanted && owned {
                match service.release() {
                    Ok(_) => log::info!("file manager bus: name given up"),
                    Err(err) => log::warn!("file manager bus: cannot give the name up: {err}"),
                }
                owned = false;
            }
        }
    });
    done
}

/// Asks for the file manager's bus name ([`Service::own`]); whether Arke has it or waits for it.
fn own(service: &Service, passing_on: bool) -> bool {
    match service.own(passing_on) {
        Ok(owned) => owned,
        Err(err) => {
            log::warn!("file manager bus: cannot ask for the name: {err}");
            false
        }
    }
}

/// The bus started this Arke for a call though another one is resident (it hadn't taken the name
/// yet): takes the name, passes each call on to the resident Arke, and returns once nothing
/// called for a while.
pub(crate) fn forward_until_idle() {
    let calls = start_router();
    let service = match Service::start(move |asked| {
        let _ = calls.send(asked);
    }) {
        Ok(service) => service,
        Err(err) => {
            log::warn!("file manager bus: cannot serve: {err}");
            return;
        }
    };
    if !own(&service, true) {
        log::info!("file manager bus: the name is taken, nothing to pass on");
        return;
    }
    touch();
    loop {
        std::thread::sleep(Duration::from_millis(500));
        if LAST_CALL
            .lock()
            .is_none_or(|last| last.elapsed() >= IDLE_EXIT)
        {
            log::info!("file manager bus: idle, the forwarding Arke exits");
            return;
        }
    }
}

/// The thread that hands the bus's calls on to the resident Arke, one at a time.
fn start_router() -> flume::Sender<Asked> {
    let (tx, rx) = flume::unbounded::<Asked>();
    crate::platform::spawn_thread("file-manager-open", move || {
        while let Ok(asked) = rx.recv() {
            touch();
            hand_over(asked);
            touch();
        }
    });
    tx
}

/// Hands one call to the resident Arke as the requests a second `arke` sends: a folder opened,
/// items selected in their folder, the Properties window. The caller's startup id goes with the
/// first, whose window it lets take the focus (a token is good once).
fn hand_over(Asked { call, startup_id }: Asked) {
    let requests: Vec<Request> = match call {
        Call::ShowFolders(folders) => folders.into_iter().map(open_request).collect(),
        Call::ShowItems(items) => select_requests(items),
        Call::ShowItemProperties(items) => {
            let items = items
                .into_iter()
                .map(|item| {
                    let folder = item.is_dir();
                    (item, folder)
                })
                .collect();
            vec![Request::Properties(items)]
        }
    };
    let mut token = startup_id;
    for request in requests {
        send(&request, token.take());
    }
}

/// A request to open `path` as a second `arke <path>` sends it.
fn open_request(path: PathBuf) -> Request {
    Request::Open(OpenRequest {
        path: Some(path),
        bench: None,
        bench_out: None,
        launched_unix_ms: crate::open_request::unix_ms_now(),
        page: None,
        new_window: false,
        from_handler: false,
    })
}

/// The requests that show `items` selected: one per folder they are in, in the order they come;
/// the root, which is in no folder, opened.
fn select_requests(items: Vec<PathBuf>) -> Vec<Request> {
    let mut groups: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
    let mut roots = Vec::new();
    for item in items {
        let Some(folder) = item.parent().map(Path::to_path_buf) else {
            roots.push(open_request(item));
            continue;
        };
        match groups.iter_mut().find(|(f, _)| *f == folder) {
            Some((_, group)) => group.push(item),
            None => groups.push((folder, vec![item])),
        }
    }
    groups
        .into_iter()
        .map(|(folder, items)| Request::Select { folder, items })
        .chain(roots)
        .collect()
}

/// Sends `request` to the resident Arke with the activation token `token`, waiting for its socket
/// a while when the bus started Arke a moment ago.
fn send(request: &Request, token: Option<String>) {
    let deadline = Instant::now() + SOCKET_WAIT;
    loop {
        touch();
        match super::instance::send_with_token(request, token.clone(), instance::OPEN_TIMEOUT) {
            SendOutcome::NoServer if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            outcome => {
                log::info!("file manager bus: request handed over: {outcome:?}");
                return;
            }
        }
    }
}

/// Whether asking the desktop's file manager on the bus would reach Arke: an Arke answers for it
/// now, or none does and the bus would start Arke by its activation file. Arke's "Show in the
/// file manager" then opens the folder with another app instead. Asks the bus: background
/// thread.
pub(crate) fn file_manager_is_arke() -> bool {
    match bus::owner_pid() {
        Ok(Some(pid)) => pid == std::process::id() || runs_arke(pid),
        Ok(None) => places().is_some_and(|places| folder_handler::service_is_ours(&places)),
        Err(_) => false,
    }
}

/// Whether the process `pid` runs an Arke: its program has this one's name (another copy hands
/// its calls to this one all the same, as on Windows).
fn runs_arke(pid: u32) -> bool {
    let name = |path: &Path| path.file_name().map(OsStr::to_owned);
    let ours = std::env::current_exe().ok();
    let ours = ours.as_deref().and_then(name);
    arke_platform::linux::instance::process_exe(pid)
        .is_some_and(|exe| ours.is_some() && name(&exe) == ours)
}

/// Who opens folders and answers for the file manager now, one line each (read only, for a bug
/// report). Reads files and asks the bus.
pub(crate) fn describe_registration() -> Vec<String> {
    let Some(places) = places() else {
        return Vec::new();
    };
    let handler = folder_handler::user_default(&places)
        .unwrap_or_else(|| "none in the user's lists (the system's default)".to_owned());
    let owner = match bus::owner_pid() {
        Ok(Some(pid)) => {
            let program = arke_platform::linux::instance::process_exe(pid)
                .and_then(|exe| exe.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "?".to_owned());
            format!("process {pid} ({program})")
        }
        Ok(None) => "none running".to_owned(),
        Err(err) => format!("unknown ({err})"),
    };
    vec![
        format!("- folders open with: {handler}"),
        format!(
            "- Arke's file manager activation file installed: {}",
            folder_handler::service_is_ours(&places)
        ),
        format!("- the bus's file manager: {owner}"),
    ]
}

/// `arke --restore-explorer`: puts back the app that opened folders before Arke and turns the
/// setting off so it is not registered again at the next start. Returns whether everything
/// worked. A portable copy may do it too: it undoes the installed Arke's, by its record.
pub(crate) fn restore_cli() -> bool {
    if !env_allows() {
        return false;
    }
    let Some(dir) = crate::paths::roaming_root().map(|root| root.join(crate::paths::APP_DIR))
    else {
        return false;
    };
    let Some(places) = places() else {
        return false;
    };
    let restored = match folder_handler::unregister(&places, DESKTOP_ID) {
        Ok(_) => {
            let _ = bus::reload_bus_config();
            true
        }
        Err(err) => {
            log::warn!("folder handler: cannot restore: {err}");
            false
        }
    };
    crate::settings::turn_off_takeover(&dir.join("settings.json")) && restored
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_are_selected_in_their_folders_one_request_each() {
        let p = PathBuf::from;
        let requests = select_requests(vec![
            p("/etc/hosts"),
            p("/home/a/x.txt"),
            p("/etc/passwd"),
            p("/"),
        ]);
        assert_eq!(
            requests[..2],
            [
                Request::Select {
                    folder: p("/etc"),
                    items: vec![p("/etc/hosts"), p("/etc/passwd")],
                },
                Request::Select {
                    folder: p("/home/a"),
                    items: vec![p("/home/a/x.txt")],
                },
            ]
        );
        // The root is in no folder: it opens.
        let [_, _, Request::Open(root)] = requests.as_slice() else {
            panic!("three requests, the last an open: {requests:?}");
        };
        assert_eq!(root.path.as_deref(), Some(Path::new("/")));
    }

    #[test]
    fn the_bus_starts_arke_with_its_own_argument() {
        assert!(is_server_start_arg("--file-manager-service"));
        assert!(!is_server_start_arg("--background"));
    }
}
