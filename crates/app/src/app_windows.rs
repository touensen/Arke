//! Opening Arke's windows: on a folder, where "New windows open to" says, or the last
//! session's windows.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arke_core::takeover::Target;
use gpui::{App, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowOptions, size};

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

/// Opens the other windows of the last session behind `front` (the window that took the one used
/// last, or the window something was asked for in), each where it was, a turn apart: the request
/// that started the session, a second `arke.exe` waiting for its answer (`instance.rs`), is
/// answered once `front` is up. Then `front` comes forward again, ahead of any of them that
/// Windows activated on showing it.
pub(crate) fn open_session_windows(
    cx: &mut App,
    services: &Services,
    windows: Vec<settings::SessionWindow>,
    front: gpui::AnyWindowHandle,
) {
    let services = services.clone();
    cx.spawn(async move |cx| {
        let mut behind = Vec::new();
        // The one used last of these opens last, so after `front` it is the next in line.
        for saved in windows.into_iter().rev() {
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
                    on_folder: false,
                };
                open_workspace_window(cx, &services, start, None, Instant::now(), None)
            });
            behind.extend(opened.map(gpui::AnyWindowHandle::from));
        }
        cx.background_executor().timer(BEHIND_SETTLE).await;
        cx.update(|cx| {
            // Unless the user went on to another window meanwhile.
            let last = cx
                .try_global::<workspace::LastActiveWindow>()
                .and_then(|l| l.0);
            if last.is_some_and(|l| l != front && !behind.contains(&l)) {
                return;
            }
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
    let windows: Vec<_> = cx
        .windows()
        .into_iter()
        .filter_map(|w| w.downcast::<Workspace>())
        .collect();
    let last = cx
        .try_global::<workspace::LastActiveWindow>()
        .and_then(|l| l.0)
        .and_then(|w| w.downcast::<Workspace>());
    pick_tab_host(&windows, last)
}

/// `last` if it is still open, otherwise the newest window.
fn pick_tab_host<H: Copy + PartialEq>(windows: &[H], last: Option<H>) -> Option<H> {
    last.filter(|l| windows.contains(l))
        .or_else(|| windows.last().copied())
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
    let (last, mut sessions, pinned, place, remembered, single_window, loaded) = {
        let store = settings::SettingsStore::global(cx).read(cx);
        let start = update::start_location(store.settings.start_location);
        let last =
            (asked.is_none() && store.loaded && start == settings::StartLocation::LastFolder)
                .then(|| store.settings.recent.first().cloned())
                .flatten();
        // Restore the last session only when no other window exists, otherwise each new window
        // would duplicate it. Read before any window opens and saves its own tabs over it.
        let sessions = if store.loaded
            && first_window
            && bench.is_none()
            && start == settings::StartLocation::LastSession
        {
            store.settings.last_windows()
        } else {
            Vec::new()
        };
        // Pinned tabs come back in front of a folder asked for whatever the start location is
        // (#298); with the last tabs they are part of the session.
        let pinned = (store.loaded
            && first_window
            && bench.is_none()
            && start != settings::StartLocation::LastSession)
            .then(|| store.settings.last_pinned_tabs())
            .filter(|s| !s.tabs.is_empty());
        // Window position: the first window uses the last one; later windows go beside the one in
        // use (`later_window_bounds`).
        let place = (first_window && bench.is_none())
            .then(|| store.settings.window.clone())
            .flatten();
        if store.loaded {
            update::start_handled();
        }
        (
            last,
            sessions,
            pinned,
            place,
            store.settings.window.clone(),
            store.settings.single_window,
            store.loaded,
        )
    };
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
            on_folder: matches!(asked.target, Target::Folder(_)),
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
        });
        if !sessions.is_empty() {
            // Single window mode off: the session's windows open behind this one.
            open_session_windows(cx, services, sessions, handle.into());
        }
        return Some(handle);
    }
    // This window takes the one used last; the others open behind it once it is up.
    let front = (!sessions.is_empty()).then(|| sessions.remove(0));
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
        on_folder: false,
    };
    let handle = open_workspace_window(cx, services, start, bench, started_at, received)?;
    // The pinned tabs in front of the last folder (#1107); a start on Home gets them as it
    // switches there (`restore.rs`).
    if let Some(pinned) = pinned.filter(|_| !start_default) {
        let _ = handle.update(cx, |workspace, window, cx| {
            workspace.restore_session_before(&pinned, window, cx);
        });
    }
    if let Some(asked) = as_tab {
        let _ = handle.update(cx, |workspace, window, cx| {
            workspace.open_external(asked.target, asked.select, window, cx);
        });
    }
    if !sessions.is_empty() {
        open_session_windows(cx, services, sessions, handle.into());
    }
    Some(handle)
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
        on_folder: false,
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
    /// Opened on a folder asked for (`Workspace::mark_opened_on_folder`).
    on_folder: bool,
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
    // Opened from the tray or a hotkey, nothing has brought normal priority back yet.
    crate::resident::leave();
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
            window_min_size: Some(size(theme::scaled_px(720.), theme::scaled_px(480.))),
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
                if start.on_folder {
                    workspace.mark_opened_on_folder();
                }
                workspace
            })
        },
    );
    match opened {
        Ok(handle) => Some(handle),
        Err(err) => {
            log::error!("cannot open window: {err:#}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_from_other_apps_go_to_the_window_used_last() {
        assert_eq!(pick_tab_host(&[1, 2, 3], Some(1)), Some(1));
        // The window used last was closed, or none was active yet: the newest.
        assert_eq!(pick_tab_host(&[1, 2, 3], Some(9)), Some(3));
        assert_eq!(pick_tab_host(&[1, 2], None), Some(2));
        // No window (only the notification area icon): open one.
        assert_eq!(pick_tab_host::<u8>(&[], Some(1)), None);
    }
}
