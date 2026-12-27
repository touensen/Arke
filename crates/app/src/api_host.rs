// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Where the integration API (`api.rs`) meets the app: requests sent to a window or the
//! resident pipe, and `arke.exe --api` on the command line.

use std::sync::Arc;
use std::time::{Duration, Instant};

use arke_core::takeover::Target;
use gpui::App;

use crate::app_windows::{bring_to_front, last_window};
use crate::explorer::Services;
use crate::open_request::{open_fresh, open_target};
use crate::workspace::Workspace;
use crate::{api, bench_index, commands, instance, platform};

/// The integration API (`api.rs`): requests sent to any window as `WM_COPYDATA` are answered in its
/// window procedure, and those from `arke.exe --api` on the resident pipe thread; both queue their
/// `open` and `run` here, for the UI thread. Returns the queue for the pipe.
pub(crate) fn start_api(cx: &mut App, services: &Services) -> flume::Sender<api::Action> {
    let (tx, rx) = flume::unbounded::<api::Action>();
    let queue = tx.clone();
    platform::sys::serve_window_requests(move |hwnd, request| {
        Some(api::serve(request, api::Target::Window(hwnd), &queue))
    });
    let services = services.clone();
    cx.spawn(async move |cx| {
        while let Ok(action) = rx.recv_async().await {
            cx.update(|cx| apply_api(cx, &services, action));
        }
    })
    .detach();
    cx.on_window_closed(|_, id| api::forget(id.as_u64()))
        .detach();
    tx
}

/// The window an API `open` or `run` is for: the one it was sent to when that is a workspace
/// window, else the one used last.
fn api_window(cx: &App, target: api::Target) -> Option<gpui::WindowHandle<Workspace>> {
    let sent_to = match target {
        api::Target::Window(hwnd) => api::window_of(hwnd).and_then(|id| {
            cx.windows()
                .into_iter()
                .find(|w| w.window_id().as_u64() == id)
                .and_then(|w| w.downcast::<Workspace>())
        }),
        api::Target::LastUsed => None,
    };
    sent_to.or_else(|| last_window(cx))
}

/// Does what an API request queued (`api.rs`).
fn apply_api(cx: &mut App, services: &Services, action: api::Action) {
    match action {
        api::Action::FreshRedraw => crate::fresh_redraw::run(cx),
        api::Action::Open {
            target,
            path,
            new_tab,
            select,
        } => {
            if let Some(host) = api_window(cx, target) {
                let names: Vec<Arc<str>> = select.iter().map(|n| Arc::from(n.as_str())).collect();
                let shown = host.update(cx, |workspace, window, cx| {
                    workspace.api_open(path.clone(), new_tab, names, window, cx);
                    bring_to_front(window, None);
                });
                if shown.is_ok() {
                    cx.activate(true);
                    return;
                }
            }
            // No window open (only the notification area icon): one opens on it.
            open_target(cx, services, Target::Folder(path), &select, None);
        }
        api::Action::RenameText {
            target,
            text,
            caret,
        } => {
            if let Some(host) = api_window(cx, target) {
                let _ = host.update(cx, |workspace, _, cx| {
                    workspace.api_rename_text(text, caret, cx);
                });
            }
        }
        api::Action::Run { target, id } => {
            let Some(command) = commands::find(id) else {
                return;
            };
            let host = api_window(cx, target).or_else(|| {
                open_fresh(cx, services, Instant::now())
                    .then(|| last_window(cx))
                    .flatten()
            });
            if let Some(host) = host {
                let front = commands::moves_focus(command.id);
                let _ = host.update(cx, |workspace, window, cx| {
                    if front {
                        bring_to_front(window, None);
                    }
                    workspace.api_run(command, window, cx);
                });
                if front {
                    cx.activate(true);
                }
            }
        }
    }
}

/// `arke.exe --api <json>`: asks the resident Arke and prints its reply. With no Arke running,
/// `state` and `commands` are answered here; `open` and `run` start one in the background first.
pub(crate) fn run_api_cli(json: &str) -> std::process::ExitCode {
    // A GUI program has no console of its own: write to the one it was started from.
    bench_index::console::attach();
    rust_i18n::set_locale(&platform::sys::ui_locale());
    api::print_reply(&api_cli_reply(json))
}

/// How long `arke.exe --api` waits for an Arke it started to answer.
const API_START_TIMEOUT: Duration = Duration::from_secs(20);

fn api_cli_reply(json: &str) -> Vec<u8> {
    let request = match api::parse(json.as_bytes()) {
        Ok(request) => request,
        Err(error) => return api::error_reply(&error),
    };
    let message = api::encode_request(&api::absolute(request));
    match instance::ask(&message, instance::CLIENT_TIMEOUT) {
        instance::Asked::Replied(reply) => return reply,
        instance::Asked::Failed => return api_unavailable(),
        instance::Asked::NoServer => {}
    }
    // Nothing is running: what needs no window is answered here, as are requests that fail.
    let local = api::answer(message.as_bytes(), api::Target::LastUsed, &api::NotRunning);
    if local.action.is_none() {
        return local.reply;
    }
    if !start_background_arke() {
        return api_unavailable();
    }
    let deadline = Instant::now() + API_START_TIMEOUT;
    while Instant::now() < deadline {
        match instance::ask(&message, Duration::from_secs(10)) {
            instance::Asked::Replied(reply) => return reply,
            instance::Asked::Failed => return api_unavailable(),
            instance::Asked::NoServer => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    api_unavailable()
}

fn api_unavailable() -> Vec<u8> {
    api::error_reply(&api::ApiError::new(
        api::ErrorCode::Unavailable,
        "Arke did not answer in time",
    ))
}

/// Starts Arke in the background (`--background`, no window) for an API request that needs one.
/// It gets no console handles, so a script reading this command's output isn't held open by it.
fn start_background_arke() -> bool {
    let Ok(exe) = crate::paths::own_exe() else {
        return false;
    };
    let mut command = std::process::Command::new(exe);
    command
        .arg("--background")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    platform::sys::without_any_console(&mut command)
        .spawn()
        .is_ok()
}
