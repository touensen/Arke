// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Opening Arke's windows: on a folder, where "New windows open to" says, or the last
//! session's windows.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arke_core::takeover::Target;
use gpui::{App, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions};

use crate::bench::Bench;
use crate::explorer::Services;
use crate::window_place::{
    clear_of_open_windows, default_window_size, later_window_bounds, restored_bounds,
};
use crate::workspace::Workspace;
use crate::{explorer, platform, session, settings, theme, update, workspace};

/// How long after a maximized window opened behind the others Windows may still activate it: it
/// shows such a window later (`ShowWindowAsync(SW_MAXIMIZE)`), and maximizing always activates.
pub(crate) const BEHIND_SETTLE: Duration = Duration::from_millis(250);

/// Opens the windows of the last session (`windows`, the one used last first) beside `up`, the
/// window open already, which took the one at `took`; `None`: it took none, it opened on a folder
/// asked for in front of them all. Each opens where it was, in the order they had in the taskbar,
/// so the taskbar keeps it (#1730), a turn apart: the request that started the session, a second
/// `arke.exe` waiting for its answer (`instance.rs`), is answered once `up` is. Then they are
/// stacked as they were, the one used last in front, ahead of any of them that Windows activated
/// on showing it.
pub(crate) fn open_session_windows(
    cx: &mut App,
    services: &Services,
    windows: Vec<settings::SessionWindow>,
    took: Option<usize>,
    up: gpui::AnyWindowHandle,
) {
    let services = services.clone();
    cx.spawn(async move |cx| {
        let order = settings::SessionWindow::taskbar_order(&windows);
        // Each saved window's, by its place in `windows`.
        let mut handles: Vec<Option<gpui::AnyWindowHandle>> = vec![None; windows.len()];
        if let Some(ix) = took
            && let Some(slot) = handles.get_mut(ix)
        {
            *slot = Some(up);
        }
        let mut windows: Vec<Option<settings::SessionWindow>> =
            windows.into_iter().map(Some).collect();
        for ix in order {
            if took == Some(ix) {
                continue;
            }
            let Some(saved) = windows[ix].take() else {
                continue;
            };
            next_turn().await;
            let opened = cx.update(|cx| {
                let path = saved.first_folder().cloned()?;
                let restored = saved.place.and_then(|p| restored_bounds(p, cx));
                // Windows saved at the same place (opened on top of each other before) open
                // stepped apart.
                let bounds = restored.map(|r| clear_of_open_windows(r.bounds, cx));
                let start = WindowStart {
                    path,
                    default: false,
                    session: Some(saved.session),
                    bounds,
                    display: restored.and_then(|r| r.display),
                    focus: false,
                    asked: AskedFolder::None,
                };
                open_workspace_window(cx, &services, start, None, Instant::now(), None)
            });
            handles[ix] = opened.map(gpui::AnyWindowHandle::from);
        }
        cx.background_executor().timer(BEHIND_SETTLE).await;
        cx.update(|cx| {
            // Front to back: a window asked for in front of them all, then the session's by use.
            let stack: Vec<gpui::AnyWindowHandle> = took
                .is_none()
                .then_some(up)
                .into_iter()
                .chain(handles.into_iter().flatten())
                .collect();
            let Some(&front) = stack.first() else {
                return;
            };
            // Unless the user went on to another window meanwhile.
            let last = cx
                .try_global::<workspace::LastActiveWindow>()
                .and_then(|l| l.0);
            if last.is_some_and(|l| !stack.contains(&l)) {
                return;
            }
            session::restored(&stack, cx);
            let stacked: Vec<_> = stack
                .iter()
                .filter_map(|h| {
                    h.update(cx, |_, window, _| crate::shell::window_ref(window))
                        .ok()
                        .flatten()
                })
                .collect();
            platform::sys::stack_windows(&stacked);
            if front
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
            {
                // First in the session even if Windows doesn't let it take the foreground.
                session::activated(front, cx);
            }
        });
    })
    .detach();
}

/// Lets the UI thread get to other work (an answer to send, a frame to draw) before going on.
async fn next_turn() {
    let mut yielded = false;
    std::future::poll_fn(|task| {
        if yielded {
            std::task::Poll::Ready(())
        } else {
            yielded = true;
            task.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    })
    .await;
}

/// The Arke window used last, else the newest; `None` when no window is open.
pub(crate) fn last_window(cx: &App) -> Option<gpui::WindowHandle<Workspace>> {
    windows_last_used_first(cx).into_iter().next()
}

/// Arke's windows: the one used last, then the others from the newest to the oldest.
pub(crate) fn windows_last_used_first(cx: &App) -> Vec<gpui::WindowHandle<Workspace>> {
    let last = last_active(cx);
    let mut windows: Vec<_> = cx
        .windows()
        .into_iter()
        .rev()
        .filter_map(|w| w.downcast::<Workspace>())
        .collect();
    // Stable: the others keep their order.
    windows.sort_by_key(|&w| Some(w) != last);
    windows
}

/// The Arke window a request from outside reuses (a folder from another program, Win+E, Arke
/// started again, the "Search this PC" key): the one used last, else the newest, of those on the
/// virtual desktop in use. `None` when none is there: the request opens a window on this desktop,
/// as File Explorer does, instead of switching to another desktop (#664).
pub(crate) fn last_window_here(cx: &mut App) -> Option<gpui::WindowHandle<Workspace>> {
    let windows: Vec<_> = cx
        .windows()
        .into_iter()
        .filter_map(|w| w.downcast::<Workspace>())
        .collect();
    let last = last_active(cx);
    let refs: Vec<Option<crate::shell::WindowRef>> = windows
        .iter()
        .map(|w| {
            w.update(cx, |_, window, _| crate::shell::window_ref(window))
                .ok()
                .flatten()
        })
        .collect();
    // One question for all the windows that have a handle; one without counts as here.
    let known: Vec<_> = refs.iter().flatten().copied().collect();
    let mut answers = platform::sys::on_current_desktop(&known).into_iter();
    let here: Vec<bool> = refs
        .iter()
        .map(|r| r.is_none() || answers.next().unwrap_or(true))
        .collect();
    pick_tab_host(&windows, last, |w| {
        windows
            .iter()
            .position(|&open| open == w)
            .is_none_or(|ix| here[ix])
    })
}

/// The window used last, as far as Arke knows (it may be closed since).
fn last_active(cx: &App) -> Option<gpui::WindowHandle<Workspace>> {
    cx.try_global::<workspace::LastActiveWindow>()
        .and_then(|l| l.0)
        .and_then(|w| w.downcast::<Workspace>())
}

/// `last` if it is still open and `here`, otherwise the newest window that is.
fn pick_tab_host<H: Copy + PartialEq>(
    windows: &[H],
    last: Option<H>,
    here: impl Fn(H) -> bool,
) -> Option<H> {
    last.filter(|&l| windows.contains(&l) && here(l))
        .or_else(|| windows.iter().rev().copied().find(|&w| here(w)))
}

/// Brings Arke's window to the front, even when another program owns the foreground (a window
/// opened for a File Explorer window that was just replaced, or by a folder the shell handed over).
pub(crate) fn bring_to_front(window: &gpui::Window, explorer_thread: Option<u32>) {
    // Linux: GPUI raises its own windows, with the activation token the request came with
    // (`platform::sys::apply_activation_token`): xdg-activation on Wayland, `_NET_ACTIVE_WINDOW`
    // on X11, which also bring a minimized window back.
    #[cfg(target_os = "linux")]
    if !window.is_window_active() {
        window.activate_window();
    }
    if let Some(hwnd) = explorer::Explorer::owner_from(window) {
        platform::sys::bring_to_front(hwnd, explorer_thread.filter(|&t| t != 0));
    }
}

/// The user profile folder (string handling only).
pub(crate) fn home_folder() -> PathBuf {
    crate::platform::paths::home()
}

pub(crate) fn open_explorer(
    cx: &mut App,
    services: &Services,
    path: Option<PathBuf>,
    bench: Option<Bench>,
    started_at: Instant,
) -> bool {
    let asked = path.map(Asked::folder);
    open_explorer_window(cx, services, asked, bench, started_at, None).is_some()
}

/// Opens a window (at `path`, or where the settings say) and brings it to the front. `received`:
/// when the request for it arrived, which its start is timed from in the log.
pub(crate) fn open_in_front(
    cx: &mut App,
    services: &Services,
    path: Option<PathBuf>,
    bench: Option<Bench>,
    started_at: Instant,
    received: Instant,
) -> bool {
    let asked = path.map(Asked::folder);
    let Some(handle) = open_explorer_window(cx, services, asked, bench, started_at, Some(received))
    else {
        return false;
    };
    let _ = handle.update(cx, |_, window, _| bring_to_front(window, None));
    cx.activate(true);
    true
}

/// What a window is opened for: a folder (from the command line, another program or a second
/// `arke.exe`), Home or the Recycle Bin, with the items to select in it.
pub(crate) struct Asked {
    pub(crate) target: Target,
    pub(crate) select: Vec<Arc<str>>,
}

impl Asked {
    const fn folder(path: PathBuf) -> Self {
        Self {
            target: Target::Folder(path),
            select: Vec::new(),
        }
    }
}

/// Opens a window on what was `asked` for, or where "New windows open to" says. The first window
/// with "Last tabs" brings back the last session, also when something was asked for: that opens
/// as a tab of the window used last in single window mode, else in a window of its own in front of
/// the session's.
#[expect(
    clippy::too_many_lines,
    reason = "each way a window can open, in order"
)]
pub(crate) fn open_explorer_window(
    cx: &mut App,
    services: &Services,
    asked: Option<Asked>,
    bench: Option<Bench>,
    started_at: Instant,
    received: Option<Instant>,
) -> Option<gpui::WindowHandle<Workspace>> {
    // The startup path is string handling only; existence isn't checked, since startup must not
    // touch locations that might block. No path given: if settings say "last location/last tabs",
    // open there (switching once settings finish loading).
    let first_window = cx.windows().is_empty();
    let (last, sessions, pinned, place, remembered, single_window, loaded) = {
        let store = settings::SettingsStore::global(cx).read(cx);
        let state = store.state.get();
        let start = update::start_location(store.settings.start_location);
        let last = (asked.is_none() && store.loaded)
            .then(|| store.settings.start_path(start, state.recent.first()))
            .flatten();
        // Restore the last session only when no other window exists, otherwise each new window
        // would duplicate it. Read before any window opens and saves its own tabs over it.
        let sessions = if store.loaded
            && first_window
            && bench.is_none()
            && start == settings::StartLocation::LastSession
        {
            state.last_windows()
        } else {
            Vec::new()
        };
        // Pinned tabs come back in front of a folder asked for whatever the start location is
        // (#298); with the last tabs they are part of the session.
        let pinned = (store.loaded
            && first_window
            && bench.is_none()
            && start != settings::StartLocation::LastSession)
            .then(|| state.last_pinned_tabs())
            .filter(|s| !s.tabs.is_empty());
        // Window position: the first window uses the last one; later windows go beside the one in
        // use (`later_window_bounds`).
        let place = (first_window && bench.is_none())
            .then(|| state.window.clone())
            .flatten();
        let remembered = state.window.clone();
        drop(state);
        if store.loaded {
            update::start_handled();
        }
        (
            last,
            sessions,
            pinned,
            place,
            remembered,
            store.settings.single_window,
            store.loaded,
        )
    };
    let split = bench.is_none() && last_window_split(cx);
    // In single window mode the session comes back as usual, and what was asked for opens as a tab
    // of its front window.
    let (asked, as_tab) = match asked {
        Some(asked) if single_window && !sessions.is_empty() => (None, Some(asked)),
        asked => (asked, None),
    };
    if let Some(asked) = asked {
        let path = match &asked.target {
            Target::Folder(path) => path.clone(),
            Target::Home | Target::RecycleBin => home_folder(),
        };
        let restored = place
            .and_then(|p| restored_bounds(p, cx))
            .or_else(|| later_window_bounds(first_window, remembered, cx));
        let start = WindowStart {
            path,
            default: false,
            session: None,
            bounds: restored.map(|r| r.bounds),
            display: restored.and_then(|r| r.display),
            focus: true,
            asked: match asked.target {
                Target::Folder(_) if asked.select.is_empty() => AskedFolder::Plain,
                Target::Folder(_) => AskedFolder::Selecting,
                Target::Home | Target::RecycleBin => AskedFolder::None,
            },
        };
        let wait_for_session = first_window && !loaded && bench.is_none();
        let handle = open_workspace_window(cx, services, start, bench, started_at, received)?;
        let _ = handle.update(cx, |workspace, window, cx| {
            workspace.show_taken_over(asked.target, asked.select, window, cx);
            if let Some(pinned) = &pinned {
                workspace.restore_session_before(pinned, window, cx);
            }
            // Settings not read yet: the last session may still come back around this window.
            if wait_for_session {
                workspace.restore_session_when_read();
            }
            if split {
                workspace.start_split(window, cx);
            }
        });
        if !sessions.is_empty() {
            // Single window mode off: the session's windows open behind this one.
            open_session_windows(cx, services, sessions, None, handle.into());
        }
        return Some(handle);
    }
    // This window takes the first in the taskbar, or the one used last when what was asked for
    // opens as its tab and so has to be in front; the others open beside it once it is up.
    let took = (!sessions.is_empty()).then(|| {
        if as_tab.is_some() {
            0
        } else {
            settings::SessionWindow::first_in_taskbar(&sessions)
        }
    });
    let front = took.and_then(|ix| sessions.get(ix).cloned());
    let start_default = last.is_none() && front.is_none();
    let path = last
        .or_else(|| front.as_ref().and_then(|w| w.first_folder().cloned()))
        .unwrap_or_else(home_folder);
    let place = front.as_ref().and_then(|w| w.place.clone()).or(place);
    let restored = place
        .and_then(|p| restored_bounds(p, cx))
        .or_else(|| later_window_bounds(first_window, remembered, cx));
    let start = WindowStart {
        path,
        default: start_default,
        session: front.map(|w| w.session),
        bounds: restored.map(|r| r.bounds),
        display: restored.and_then(|r| r.display),
        focus: true,
        asked: AskedFolder::None,
    };
    // Or the workspace chosen to open first; a start on Home goes there as it switches
    // (`restore.rs`).
    let to_first = first_window && loaded && !start_default && bench.is_none() && as_tab.is_none();
    let handle = open_workspace_window(cx, services, start, bench, started_at, received)?;
    let pinned = if to_first {
        handle
            .update(cx, |workspace, _, cx| {
                workspace.go_to_start_workspace(&sessions, pinned, cx)
            })
            .ok()?
    } else {
        pinned
    };
    // The pinned tabs in front of the last folder (#1107); a start on Home gets them as it
    // switches there (`restore.rs`).
    if let Some(pinned) = pinned.filter(|_| !start_default) {
        let _ = handle.update(cx, |workspace, window, cx| {
            workspace.restore_session_before(&pinned, window, cx);
        });
    }
    // A window of the last session has the sides it was left with.
    if split && sessions.is_empty() {
        let _ = handle.update(cx, Workspace::start_split);
    }
    if let Some(asked) = as_tab {
        let _ = handle.update(cx, |workspace, window, cx| {
            workspace.open_external(asked.target, asked.select, window, cx);
        });
    }
    if sessions.len() > 1 {
        open_session_windows(cx, services, sessions, took, handle.into());
    }
    Some(handle)
}

/// Whether the window used last shows two folders beside each other: the next one opens so too
/// (#1090). With none open, as the last session left it.
fn last_window_split(cx: &mut App) -> bool {
    if let Some(last) = last_window(cx) {
        return last.read(cx).is_ok_and(Workspace::shows_two);
    }
    let store = settings::SettingsStore::global(cx).read(cx);
    store.loaded && store.state.get().last_window_split()
}

/// A window of its own for a saved workspace, beside the one in use.
pub(crate) fn open_saved_window(
    cx: &mut App,
    services: &Services,
    session: settings::Session,
) -> Option<gpui::WindowHandle<Workspace>> {
    let path = session.tabs.first()?.panes.first()?.clone();
    let remembered = (settings::SettingsStore::global(cx).read(cx).state.get())
        .window
        .clone();
    let restored = later_window_bounds(false, remembered, cx);
    let start = WindowStart {
        path,
        default: false,
        session: Some(session),
        bounds: restored.map(|r| r.bounds),
        display: restored.and_then(|r| r.display),
        focus: true,
        asked: AskedFolder::None,
    };
    open_workspace_window(cx, services, start, None, Instant::now(), None)
}

/// A window for a tab dragged out of another one, at `bounds` (screen coordinates), whatever
/// single window mode says: the drag asked for a window.
pub(crate) fn open_moved_tab_window(
    cx: &mut App,
    services: &Services,
    moved: workspace::MovedTab,
    bounds: Bounds<gpui::Pixels>,
) -> Option<gpui::WindowHandle<Workspace>> {
    let path = moved.first_folder()?.to_path_buf();
    let display = cx
        .displays()
        .iter()
        .find(|d| d.bounds().contains(&bounds.center()))
        .map(|d| d.id());
    let start = WindowStart {
        path,
        default: false,
        session: None,
        bounds: Some(WindowBounds::Windowed(bounds)),
        display,
        focus: true,
        asked: AskedFolder::None,
    };
    let handle = open_workspace_window(cx, services, start, None, Instant::now(), None)?;
    handle
        .update(cx, |ws, window, cx| ws.adopt_first(moved, window, cx))
        .ok()?;
    Some(handle)
}

/// What a new window starts on, and where.
struct WindowStart {
    path: PathBuf,
    /// No path was given: once settings load, go where "New windows open to" says.
    default: bool,
    /// Tabs to restore (the first opens on `path`).
    session: Option<settings::Session>,
    /// `None`: centered, at the default size.
    bounds: Option<WindowBounds>,
    /// The screen `bounds` are on; `None`: the main one.
    display: Option<gpui::DisplayId>,
    /// Takes the foreground; the other windows of a restored session open behind.
    focus: bool,
    /// Whether `path` is a folder asked for.
    asked: AskedFolder,
}

/// Whether a new window opens on a folder asked for (`Workspace::mark_opened_on_folder`), which
/// is listed while the window is made (`explorer/ahead.rs`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum AskedFolder {
    /// It isn't: where "New windows open to" says, a tab of the last session, Home.
    None,
    Plain,
    /// With items to select in it. The list only knows where to scroll for them once it was laid
    /// out, so it comes after the first frame.
    Selecting,
}

/// What Arke's windows go by for the desktop (Wayland's `app_id`, X11's `WM_CLASS`): the id of its
/// desktop entry on Linux, so the dock shows the entry's icon and name; `None` elsewhere.
#[cfg_attr(
    target_os = "linux",
    expect(clippy::unnecessary_wraps, reason = "None on the other systems")
)]
pub(crate) fn window_app_id() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        Some(arke_platform::linux::desktop_entry::APP_ID.to_owned())
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn open_workspace_window(
    cx: &mut App,
    services: &Services,
    start: WindowStart,
    bench: Option<Bench>,
    started_at: Instant,
    received: Option<Instant>,
) -> Option<gpui::WindowHandle<Workspace>> {
    // A page has room for one.
    if cfg!(target_family = "wasm") && last_window(cx).is_some() {
        return None;
    }
    // Opened from the tray or a hotkey, nothing has brought normal priority back yet.
    crate::resident::leave();
    // A benchmark measures the pane's own listing.
    if start.asked != AskedFolder::None && bench.is_none() {
        explorer::ahead::begin(&start.path, services, cx);
    }
    let services = services.clone();
    let window_bounds = start.bounds.unwrap_or_else(|| {
        WindowBounds::Windowed(Bounds::centered(None, default_window_size(cx), cx))
    });
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(window_bounds),
            // The title bar is drawn by us (the frame's top bar); the system keeps only the border
            // and snap layouts.
            titlebar: Some(TitlebarOptions {
                title: Some("Arke".into()),
                appears_transparent: true,
                ..Default::default()
            }),
            window_decorations: Some(crate::chrome::DECORATIONS),
            focus: start.focus,
            app_id: window_app_id(),
            display_id: start.display,
            window_min_size: Some(crate::window_place::min_window_size(start.display, cx)),
            // Windows 11: Mica shows through the frame (sidebar, top bar); the list is a layer on
            // top.
            window_background: if theme::mica() {
                gpui::WindowBackgroundAppearance::MicaBackdrop
            } else {
                gpui::WindowBackgroundAppearance::Opaque
            },
            ..Default::default()
        },
        move |window, cx| {
            if let Some(hwnd) = crate::shell::window_ref(window) {
                platform::sys::label_app_window(hwnd);
            }
            cx.new(|cx| {
                let mut workspace = Workspace::new(
                    services,
                    start.path,
                    start.default,
                    start.session,
                    bench,
                    started_at,
                    window,
                    cx,
                );
                // Before the first frame, which `open_window` draws before it returns.
                if let Some(received) = received {
                    workspace.time_from_request(received);
                }
                if start.asked != AskedFolder::None {
                    workspace.mark_opened_on_folder();
                }
                if start.asked == AskedFolder::Plain {
                    workspace.list_in_first_frame(cx);
                }
                workspace
            })
        },
    );
    match opened {
        Ok(handle) => Some(handle),
        Err(err) => {
            log::error!("cannot open window: {err:#}");
            explorer::ahead::end(cx);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_from_other_apps_go_to_the_window_used_last() {
        fn all<H>(_: H) -> bool {
            true
        }
        assert_eq!(pick_tab_host(&[1, 2, 3], Some(1), all), Some(1));
        // The window used last was closed, or none was active yet: the newest.
        assert_eq!(pick_tab_host(&[1, 2, 3], Some(9), all), Some(3));
        assert_eq!(pick_tab_host(&[1, 2], None, all), Some(2));
        // No window (only the notification area icon): open one.
        assert_eq!(pick_tab_host::<u8>(&[], Some(1), all), None);
    }

    /// #664: Win+E on another virtual desktop reuses a window there, never one on another desktop
    /// (which would switch desktops); with none there, a new window opens.
    #[test]
    fn requests_reuse_only_a_window_on_the_desktop_in_use() {
        // Windows 1 and 3 on the desktop in use, 2 on another.
        let here = |w: u8| w != 2;
        assert_eq!(pick_tab_host(&[1, 2, 3], Some(1), here), Some(1));
        // Used last on the other desktop: the newest one here instead.
        assert_eq!(pick_tab_host(&[1, 2, 3], Some(2), here), Some(3));
        assert_eq!(pick_tab_host(&[1, 3, 2], Some(2), here), Some(3));
        assert_eq!(pick_tab_host(&[1, 3, 2], None, here), Some(3));
        // Every window on another desktop: none, so the request opens one on this desktop.
        assert_eq!(pick_tab_host(&[2], Some(2), here), None);
        assert_eq!(pick_tab_host(&[2], None, here), None);
    }
}
