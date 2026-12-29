// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Properties window itself: opening it, where it goes on the screen, and sizing it to
//! what it shows.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, Context, Point, Size, TitlebarOptions, Window, WindowBounds, WindowHandle,
    WindowOptions, prelude::*, px, size,
};

use super::{Properties, leaf, sc};
use crate::explorer::Services;
use crate::settings::{KeepsUnknownKeys, PropertiesPlace, SettingsStore};
use crate::theme;

/// Window width and the height it starts with; it then grows to fit what is shown, up to the
/// height of the screen (only what does not fit on the screen scrolls).
const WIDTH: f32 = 760.;
const START_HEIGHT: f32 = 520.;
/// The window is never smaller than this, and keeps this much of the screen free.
const MIN_WIDTH: f32 = 620.;
const MIN_HEIGHT: f32 = 440.;
const SCREEN_MARGIN: f32 = 72.;
/// How long after the window resized itself a size change is still its own.
const OWN_RESIZE: Duration = Duration::from_millis(500);

/// Opens a Properties window for `targets` (full path, whether it is a folder).
pub(crate) fn open(
    services: Services,
    targets: Vec<(PathBuf, bool)>,
    cx: &mut App,
) -> Option<WindowHandle<Properties>> {
    // It would be a window of its own, and a page has room for one.
    if targets.is_empty() || cfg!(target_family = "wasm") {
        return None;
    }
    let title = window_title(&targets);
    // The window this one was opened from: the Properties window goes on its monitor.
    let source = cx.active_window().and_then(|handle| {
        handle
            .update(cx, |_, window, cx| Source {
                bounds: window.bounds(),
                scale: window.scale_factor(),
                display: window.display(cx).map(|d| d.id()),
            })
            .ok()
    });
    let bounds = start_bounds(source.as_ref(), cx);
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // The bounds are in that monitor's pixels (#466). Without it gpui reads them as the main
            // monitor's, and with another scale the window opens there or at a wrong size.
            display_id: source.as_ref().and_then(|s| s.display),
            // Like the main window: the title bar is drawn by us.
            titlebar: Some(TitlebarOptions {
                title: Some(title.into()),
                appears_transparent: true,
                ..Default::default()
            }),
            window_decorations: Some(crate::chrome::DECORATIONS),
            focus: true,
            app_id: crate::app_windows::window_app_id(),
            window_min_size: Some(size(px(sc(MIN_WIDTH)), px(sc(MIN_HEIGHT)))),
            window_background: if theme::mica() {
                gpui::WindowBackgroundAppearance::MicaBackdrop
            } else {
                gpui::WindowBackgroundAppearance::Opaque
            },
            ..Default::default()
        },
        move |window, cx| {
            // Pinned from its taskbar button, it starts Arke too (#589).
            if let Some(hwnd) = crate::shell::window_ref(window) {
                crate::platform::sys::label_app_window(hwnd);
            }
            cx.new(|cx| Properties::new(services, targets, window, cx))
        },
    );
    match opened {
        Ok(handle) => Some(handle),
        Err(err) => {
            log::error!("cannot open the Properties window: {err:#}");
            None
        }
    }
}

/// The window a Properties window is opened from.
pub(crate) struct Source {
    pub(crate) bounds: Bounds<gpui::Pixels>,
    pub(crate) scale: f32,
    /// Its monitor, which the Properties window opens on.
    pub(crate) display: Option<gpui::DisplayId>,
}

/// Where a new window goes: on the monitor of the window it was opened from (else the main one),
/// where the last one was if that is on the same monitor, else centered on the source.
pub(crate) fn start_bounds(source: Option<&Source>, cx: &mut App) -> Bounds<gpui::Pixels> {
    let saved = SettingsStore::global(cx)
        .read(cx)
        .state
        .get()
        .properties_window
        .clone();
    let height = saved
        .as_ref()
        .and_then(|p| p.height)
        .unwrap_or_else(|| sc(START_HEIGHT));
    // A width saved by the old, narrow window would only give a single column: start afresh.
    let narrow = saved.as_ref().is_some_and(|p| p.width < sc(MIN_WIDTH));
    let width = saved
        .as_ref()
        .filter(|p| !narrow && p.width >= sc(MIN_WIDTH))
        .map_or_else(|| sc(WIDTH), |p| p.width.min(sc(1200.)));
    let fresh = size(px(width), px(height));
    // Only the monitor `open` passes to gpui. Each monitor has its own logical pixels, so the
    // bounds of two can overlap and a search by position may pick the wrong one.
    let screen = source
        .and_then(|s| s.display)
        .and_then(|id| cx.find_display(id))
        .or_else(|| crate::window_place::main_display(cx));
    let displays: Vec<_> = screen.map(|d| d.bounds()).into_iter().collect();
    let source = source.map(|s| (s.bounds, s.scale));
    let saved = saved.map(|p| Saved {
        origin: gpui::point(px(p.x), px(p.y)),
        size: fresh,
        // The fresh width is already at this window's scale.
        scale: if narrow { None } else { p.scale },
    });
    place_window(source, &displays, fresh, saved)
        .unwrap_or_else(|| Bounds::centered(None, fresh, cx))
}

/// A saved Properties window: where and how big it was, and the scale of its monitor then.
pub(crate) struct Saved {
    pub(crate) origin: Point<gpui::Pixels>,
    pub(crate) size: Size<gpui::Pixels>,
    pub(crate) scale: Option<f32>,
}

/// The pure placement: the result is on the monitor of `source` (else the one the saved place is
/// on, else the first). The saved place is used only when it is on that monitor; otherwise the
/// window is centered on `source`, the way a dialog appears over its owner. A saved size is
/// adjusted to the monitor's scale, keeping its size in real pixels. `None` without monitors.
pub(crate) fn place_window(
    source: Option<(Bounds<gpui::Pixels>, f32)>,
    displays: &[Bounds<gpui::Pixels>],
    default: Size<gpui::Pixels>,
    saved: Option<Saved>,
) -> Option<Bounds<gpui::Pixels>> {
    // A corner of the title bar must be on a screen (a monitor may have been unplugged).
    let grab = |s: &Saved| s.origin + gpui::point(px(40.), px(20.));
    let display = match (&source, &saved) {
        (Some((b, _)), _) => displays.iter().find(|d| d.contains(&b.center())),
        (None, Some(s)) => displays.iter().find(|d| d.contains(&grab(s))),
        (None, None) => None,
    }
    .or_else(|| displays.first())?;
    let factor = match (saved.as_ref().and_then(|s| s.scale), &source) {
        (Some(was), Some((_, now))) if was > 0. && *now > 0. => was / now,
        _ => 1.,
    };
    let (w, h) = saved.as_ref().map_or_else(
        || (f32::from(default.width), f32::from(default.height)),
        |s| {
            (
                f32::from(s.size.width) * factor,
                f32::from(s.size.height) * factor,
            )
        },
    );
    let (dx, dy) = (f32::from(display.origin.x), f32::from(display.origin.y));
    let (dw, dh) = (
        f32::from(display.size.width),
        f32::from(display.size.height),
    );
    let (w, h) = (w.min(dw), h.min(dh));
    let (x, y) = if let Some(s) = saved.as_ref().filter(|s| display.contains(&grab(s))) {
        (f32::from(s.origin.x), f32::from(s.origin.y))
    } else {
        let c = source.map_or_else(|| display.center(), |(b, _)| b.center());
        (f32::from(c.x) - w / 2., f32::from(c.y) - h / 2.)
    };
    let (x, y) = (x.min(dx + dw - w).max(dx), y.min(dy + dh - h).max(dy));
    Some(Bounds::new(gpui::point(px(x), px(y)), size(px(w), px(h))))
}

pub(super) fn window_title(targets: &[(PathBuf, bool)]) -> String {
    let what = match targets {
        [(path, _)] => leaf(path),
        many => tn!("props.items", many.len()).into_owned(),
    };
    format!("{what} - {}", t!("menu.properties"))
}

impl Properties {
    /// The window moved or changed size: remember where it is, and whether the user sized it
    /// (a change the window did not make itself).
    pub(super) fn bounds_changed(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.fit_at.elapsed() < OWN_RESIZE {
            return;
        }
        let bounds = window.bounds();
        let height = f32::from(bounds.size.height);
        if self.fit_height > 0. && (height - self.fit_height).abs() > 3. {
            self.user_sized = true;
        }
        let place = PropertiesPlace {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            width: f32::from(bounds.size.width),
            height: self.user_sized.then_some(height),
            scale: Some(window.scale_factor()),
            other: serde_json::Map::new(),
        };
        // In memory as it moves, written with the session (`session_state.rs`).
        SettingsStore::global(cx).read(cx).state.change(|s| {
            let mut place = place;
            place.keep_unknown_keys_of(s.properties_window.as_ref());
            s.properties_window = Some(place);
        });
    }

    /// Sizes the window to what is drawn, unless the user sized it: as tall as the content, up
    /// to the screen it is on. A window that would grow past the bottom of the screen moves up.
    pub(super) fn fit_window(&mut self, window: &mut Window, cx: &App) {
        if self.user_sized || self.loaded.is_none() {
            return;
        }
        let screen = window
            .display(cx)
            .or_else(|| crate::window_place::main_display(cx));
        let area = screen.as_ref().map(|d| d.visible_bounds());
        let room = area.map_or(1000., |a| f32::from(a.size.height)) - SCREEN_MARGIN;
        let want = self
            .estimate
            .get()
            .clamp(sc(MIN_HEIGHT), room.max(sc(MIN_HEIGHT)));
        if (want - self.fit_height).abs() <= 6. {
            return;
        }
        self.fit_height = want;
        self.fit_at = Instant::now();
        let bounds = window.bounds();
        if let (Some(screen), Some(area)) = (screen, area) {
            let top = area.origin.y + px(SCREEN_MARGIN / 2.);
            let bottom = area.origin.y + area.size.height - px(SCREEN_MARGIN / 2.);
            // gpui can resize a window but not move it.
            if bounds.origin.y + px(want) > bottom
                && let Some(hwnd) = crate::explorer::Explorer::owner_from(window)
            {
                let y = (bottom - px(want)).max(top);
                let to = Bounds::new(
                    gpui::point(bounds.origin.x, y),
                    size(bounds.size.width, px(want)),
                );
                // Not while this frame is drawn: the window reads its new size from the
                // message Windows sends it, which would arrive in the middle of the frame.
                let (monitor, screen) = (u64::from(screen.id()), screen.bounds());
                cx.foreground_executor()
                    .spawn(
                        async move { crate::platform::sys::move_window(hwnd, monitor, screen, to) },
                    )
                    .detach();
                return;
            }
        }
        window.resize(size(bounds.size.width, px(want)));
    }
}
