// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The last session: the tabs and place of every open window, kept as they change (in memory,
//! written at the moments `session_state.rs` names), so "New windows open to: Last tabs" brings
//! all of them back, like a browser.
//!
//! The session is what was open when Arke last quit. Closing one of several windows drops it from
//! the session, all but its pinned tabs, which come back with the window used last (#2953); the
//! last window closing keeps it, and Quit in the notification area or Windows shutting down closes
//! no window one by one, so every window open then stays.
//!
//! The windows are kept the one used last first, which is how they come back stacked, each with
//! its place in the taskbar, the order they opened in, which is how they come back opened (#1730).

use gpui::{AnyWindowHandle, App, Global, WindowId};

use crate::settings::{Session, SessionTab, SessionWindow, SettingsStore, WindowPlace};
use crate::workspace::{LastActiveWindow, Workspace};

/// An open window's part of the session.
#[derive(Clone, PartialEq)]
struct Open {
    id: WindowId,
    /// The order it opened in ([`number_window`]).
    number: u64,
    saved: SessionWindow,
}

/// What the session is made of.
#[derive(Clone, Default, PartialEq)]
struct OpenWindows {
    /// The open windows' part, the window used last first.
    windows: Vec<Open>,
    /// The pinned tabs of windows closed while others stayed open.
    left: Vec<SessionTab>,
}

impl Global for OpenWindows {}

/// The number the last window that opened got.
#[derive(Default)]
struct Opened(u64);

impl Global for Opened {}

/// A number for a window that is opening, higher than any before it: the order the windows opened
/// in, which is the order of their buttons in the taskbar.
pub(crate) fn number_window(cx: &mut App) -> u64 {
    let opened = cx.default_global::<Opened>();
    opened.0 += 1;
    opened.0
}

/// Starts following windows closing, once per app, with the first window saved.
fn init(cx: &mut App) {
    if cx.has_global::<OpenWindows>() {
        return;
    }
    cx.set_global(OpenWindows::default());
    cx.on_window_closed(closed).detach();
}

/// A window's tabs changed, or are saved for the first time: a window new to the session is the
/// one used last. `number` is the window's from [`number_window`], `place` where a new one is.
pub(crate) fn save_tabs(
    window: WindowId,
    number: u64,
    session: Session,
    place: Option<WindowPlace>,
    cx: &mut App,
) {
    change(cx, |open| {
        if let Some(saved) = open.windows.iter_mut().find(|w| w.id == window) {
            saved.saved.session = session;
        } else {
            let saved = SessionWindow {
                session,
                place,
                taskbar: None,
            };
            open.windows.insert(
                0,
                Open {
                    id: window,
                    number,
                    saved,
                },
            );
        }
    });
}

/// A window moved or was resized. Asked on every step of a move: one that leaves the place as it
/// was copies nothing.
pub(crate) fn save_place(window: WindowId, place: WindowPlace, cx: &mut App) {
    let same = cx.try_global::<OpenWindows>().is_some_and(|open| {
        open.windows
            .iter()
            .any(|w| w.id == window && w.saved.place.as_ref() == Some(&place))
    });
    if same {
        return;
    }
    change(cx, |open| {
        if let Some(saved) = open.windows.iter_mut().find(|w| w.id == window) {
            saved.saved.place = Some(place);
        }
    });
}

/// A window became the active one: it is where folders from outside go
/// ([`LastActiveWindow`]), and it comes first in the session, so a restore puts it in front again.
pub(crate) fn activated(handle: AnyWindowHandle, cx: &mut App) {
    cx.set_global(LastActiveWindow(Some(handle)));
    let window = handle.window_id();
    change(cx, |open| {
        if let Some(ix) = open.windows.iter().position(|w| w.id == window)
            && ix > 0
        {
            let entry = open.windows.remove(ix);
            open.windows.insert(0, entry);
        }
    });
}

/// The last session's windows came back, `front_to_back` as they were stacked: they were used last
/// in that order, whatever order they opened and saved themselves in. Any other keeps its order
/// after them.
pub(crate) fn restored(front_to_back: &[AnyWindowHandle], cx: &mut App) {
    change(cx, |open| {
        open.windows.sort_by_key(|w| {
            front_to_back
                .iter()
                .position(|h| h.window_id() == w.id)
                .unwrap_or(usize::MAX)
        });
    });
}

/// Every window is about to close for a quit (`finish_first.rs`): the saved session keeps them
/// all.
pub(crate) fn keep_all(cx: &mut App) {
    if cx.has_global::<OpenWindows>() {
        cx.set_global(OpenWindows::default());
    }
}

fn closed(cx: &mut App, window: WindowId) {
    let others = cx
        .windows()
        .iter()
        .any(|w| w.downcast::<Workspace>().is_some());
    if others {
        change(cx, |open| {
            let Some(ix) = open.windows.iter().position(|w| w.id == window) else {
                return;
            };
            let tabs = open.windows.remove(ix).saved.session.tabs;
            open.left.extend(tabs.into_iter().filter(|tab| tab.pinned));
        });
    } else {
        // The last window: the saved session keeps it. The next window to save starts the session
        // anew, so this one isn't saved beside it.
        cx.set_global(OpenWindows::default());
    }
    // A window closing is a moment the session is written at (`session_state.rs`).
    crate::session_state::save_soon(cx);
}

impl OpenWindows {
    /// Lets go of the pinned tabs left that are pinned in a window again, or twice.
    fn tidy(&mut self) {
        let mut left: Vec<SessionTab> = Vec::new();
        for tab in std::mem::take(&mut self.left) {
            let pinned = self
                .windows
                .iter()
                .flat_map(|w| &w.saved.session.tabs)
                .filter(|t| t.pinned)
                .chain(&left)
                .any(|t| t.same_pin(&tab));
            if !pinned {
                left.push(tab);
            }
        }
        self.left = left;
    }

    /// The windows as the session keeps them: the one used last first and with the pinned tabs of
    /// those closed, each with its place in the taskbar.
    fn in_session(&self) -> Vec<SessionWindow> {
        let mut numbers: Vec<u64> = self.windows.iter().map(|w| w.number).collect();
        numbers.sort_unstable();
        let mut windows: Vec<SessionWindow> = self
            .windows
            .iter()
            .map(|w| SessionWindow {
                taskbar: numbers
                    .binary_search(&w.number)
                    .ok()
                    .and_then(|ix| u32::try_from(ix).ok()),
                ..w.saved.clone()
            })
            .collect();
        if let Some(front) = windows.first_mut() {
            // A page open there already is open once in a window.
            let there = |tab: &SessionTab| {
                tab.page.is_some() && front.session.tabs.iter().any(|t| t.page == tab.page)
            };
            let left = self.left.iter().filter(|tab| !there(tab)).cloned();
            let left = left.collect();
            front.session.put_in_front(left);
        }
        windows
    }
}

/// Applies `f` to the open windows and puts the session in the session state if that changed
/// anything. Nothing is written here, and no one is notified.
fn change(cx: &mut App, f: impl FnOnce(&mut OpenWindows)) {
    init(cx);
    let open = cx.global_mut::<OpenWindows>();
    let before = open.clone();
    f(open);
    open.tidy();
    if *open == before || open.windows.is_empty() {
        return;
    }
    let mut windows = open.in_session();
    SettingsStore::global(cx).read(cx).state.change(|st| {
        // Built from what is on screen: keep the unknown keys the saved session had.
        SessionWindow::keep_unknown_keys_of(&mut windows, &st.session_windows);
        st.session_windows = windows;
    });
}
