// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Linux side of menus in windows of their own (`popup.rs`), under X11: the monitors' work areas,
//! moving a popup window and showing it, and letting the mouse through one that is fading out or
//! beside its panel. A popup is an override-redirect window (GPUI's `AnchoredPopup`, patched in
//! `third_party/gpui-pre-linux`), which the window manager leaves where it is put; any client may
//! move and shape it, so this keeps an X connection of its own instead of reaching into GPUI's.
//!
//! Under Wayland nothing here is reached: a window there has no id (`popup::hwnd_of`), so no
//! owner says it is on X11 ([`owner_on_x11`]) and the monitors are unknown, as before.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use x11rb::connection::Connection as _;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ClipOrdering, ConfigureWindowAux, ConnectionExt as _, Rectangle, StackMode, Window,
};
use x11rb::rust_connection::RustConnection;

use crate::popup::{Monitor, ScreenRect};

/// The connection and the root window of its default screen; `None` without an X display.
fn x() -> Option<&'static (RustConnection, Window)> {
    static X: OnceLock<Option<(RustConnection, Window)>> = OnceLock::new();
    X.get_or_init(|| {
        let (conn, screen) = x11rb::connect(None)
            .inspect_err(|err| log::debug!("no X display for popups: {err}"))
            .ok()?;
        let root = conn.setup().roots.get(screen)?.root;
        Some((conn, root))
    })
    .as_ref()
}

/// GPUI's scale on X11, the same for every window (from `Xft.dpi` or its own setting), as bits of
/// an `f32`; 0 until a popup's owner says it is on X11 ([`owner_on_x11`]). Only GPUI knows how
/// it chose the scale, so the owner tells it.
static SCALE: AtomicU32 = AtomicU32::new(0);

/// Says a popup's owner is an X11 window GPUI draws at `scale` (any of Arke's windows: X11 has
/// one scale for all).
pub(crate) fn owner_on_x11(scale: f32) {
    if scale.is_normal() && scale > 0. {
        SCALE.store(scale.to_bits(), Ordering::Relaxed);
    }
}

/// Every monitor with its work area (the screen minus panels and docks) and scale. Empty until
/// an owner is on X11 (not under Wayland, whose XWayland display isn't the one Arke is on), or
/// where the server can't tell.
#[cfg_attr(
    any(test, feature = "test-support"),
    expect(dead_code, reason = "tests place menus on monitors of their own")
)]
pub(crate) fn monitors() -> Vec<Monitor> {
    let scale = f32::from_bits(SCALE.load(Ordering::Relaxed));
    if scale == 0. {
        return Vec::new();
    }
    let Some((conn, root)) = x() else {
        return Vec::new();
    };
    let Some(reply) = conn
        .randr_get_monitors(*root, true)
        .ok()
        .and_then(|c| c.reply().ok())
    else {
        return Vec::new();
    };
    let work_areas = work_areas(conn, *root);
    reply
        .monitors
        .iter()
        .map(|m| {
            let bounds = ScreenRect::new(
                i32::from(m.x),
                i32::from(m.y),
                i32::from(m.width),
                i32::from(m.height),
            );
            // The work area on this monitor: the largest of the desktop's that overlaps it.
            let work = work_areas
                .iter()
                .filter_map(|area| intersect(*area, bounds))
                .max_by_key(|r| i64::from(r.width()) * i64::from(r.height()))
                .unwrap_or(bounds);
            Monitor {
                bounds,
                work,
                scale,
            }
        })
        .collect()
}

/// The current desktop's work areas: one per monitor where the window manager says so (Mutter's
/// `_GTK_WORKAREAS_D<n>`), else the one `_NET_WORKAREA` gives for the whole screen.
fn work_areas(conn: &RustConnection, root: Window) -> Vec<ScreenRect> {
    let cardinals = |name: &str| -> Option<Vec<u32>> {
        let atom = conn
            .intern_atom(true, name.as_bytes())
            .ok()?
            .reply()
            .ok()?
            .atom;
        if atom == 0 {
            return None;
        }
        let reply = conn
            .get_property(false, root, atom, AtomEnum::CARDINAL, 0, 1024)
            .ok()?
            .reply()
            .ok()?;
        Some(reply.value32()?.collect())
    };
    let rects = |values: &[u32]| -> Vec<ScreenRect> {
        values
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[x, y, w, h]| {
                let v = |n: u32| i32::try_from(n).unwrap_or(0);
                ScreenRect::new(v(x), v(y), v(w), v(h))
            })
            .collect()
    };
    let desktop = cardinals("_NET_CURRENT_DESKTOP")
        .and_then(|d| d.first().copied())
        .unwrap_or(0);
    if let Some(per_monitor) = cardinals(&format!("_GTK_WORKAREAS_D{desktop}"))
        && !per_monitor.is_empty()
    {
        return rects(&per_monitor);
    }
    let all = cardinals("_NET_WORKAREA").unwrap_or_default();
    let at = usize::try_from(desktop).unwrap_or(0) * 4;
    all.get(at..at + 4).map_or_else(Vec::new, rects)
}

fn intersect(a: ScreenRect, b: ScreenRect) -> Option<ScreenRect> {
    let r = ScreenRect {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    };
    (r.left < r.right && r.top < r.bottom).then_some(r)
}

/// Puts popup window `window` at `frame` (physical screen pixels), above its siblings, and shows
/// it. Run from a task, not while GPUI is drawing: GPUI answers the move when it reads it.
pub(crate) fn move_popup(window: isize, frame: ScreenRect) {
    let Some((conn, _)) = x() else {
        return;
    };
    let Ok(window) = Window::try_from(window) else {
        return;
    };
    let aux = ConfigureWindowAux::new()
        .x(frame.left)
        .y(frame.top)
        .width(u32::try_from(frame.width()).unwrap_or(1).max(1))
        .height(u32::try_from(frame.height()).unwrap_or(1).max(1))
        .stack_mode(StackMode::ABOVE);
    // Logged only: a popup closed meanwhile is gone, and there is nothing to retry.
    let sent = conn
        .configure_window(window, &aux)
        .and_then(|_| conn.map_window(window))
        .and_then(|_| conn.flush());
    if let Err(err) = sent {
        log::debug!("could not move a popup window: {err}");
    }
}

/// Whose window is in front; not asked for here.
#[cfg_attr(
    any(test, feature = "test-support"),
    expect(dead_code, reason = "tests say whose window is in front")
)]
pub(crate) const fn whose_in_front(_window: isize) -> crate::popup::InFront {
    crate::popup::InFront::Other
}

/// The window in front, for the log; not asked for here.
pub(crate) const fn in_front() -> &'static str {
    "unknown"
}

/// Lets the mouse through popup window `window` to what is below it (a menu fading out).
pub(crate) fn pass_mouse_through(window: isize) {
    set_input_shape(window, &[]);
}

/// Makes only `area` of popup window `window` (its physical pixels, here the panel) take the
/// mouse: presses and moves on the rest (the room around the panel for its shadow) go to what is
/// below it, as if the popup weren't there.
pub(crate) fn set_hit_area(window: isize, area: ScreenRect) {
    let clamp = |v: i32| i16::try_from(v).unwrap_or(if v < 0 { i16::MIN } else { i16::MAX });
    let size = |v: i32| u16::try_from(v.max(0)).unwrap_or(u16::MAX);
    set_input_shape(
        window,
        &[Rectangle {
            x: clamp(area.left),
            y: clamp(area.top),
            width: size(area.width()),
            height: size(area.height()),
        }],
    );
}

/// Cuts popup window `window` to `area` (the panel, as for [`set_hit_area`]) with corners rounded
/// by `radius` (physical pixels) when GPUI gave it an opaque visual (it does where 32-bit windows
/// stay black): the room around the panel for its shadow would be black; the menu loses its
/// shadow instead. A 32-bit window is left whole: a compositing manager shows its shadow, and
/// without one the X server shows a hole cut over another 32-bit window as black all the same.
pub(crate) fn cut_to_panel(window: isize, area: ScreenRect, radius: i32) {
    let Some((conn, _)) = x() else {
        return;
    };
    let Ok(window) = Window::try_from(window) else {
        return;
    };
    let opaque = conn
        .get_geometry(window)
        .ok()
        .and_then(|c| c.reply().ok())
        .is_some_and(|g| g.depth != 32);
    if !opaque {
        return;
    }
    let sent = conn
        .shape_rectangles(
            shape::SO::SET,
            shape::SK::BOUNDING,
            ClipOrdering::UNSORTED,
            window,
            0,
            0,
            &rounded_rect(area, radius),
        )
        .and_then(|_| conn.flush());
    if let Err(err) = sent {
        log::debug!("could not cut a popup to its panel: {err}");
    }
}

/// `area` as rectangles, one per row of the rounded corners (`radius` pixels) and one for the
/// middle.
fn rounded_rect(area: ScreenRect, radius: i32) -> Vec<Rectangle> {
    let clamp = |v: i32| i16::try_from(v).unwrap_or(if v < 0 { i16::MIN } else { i16::MAX });
    let size = |v: i32| u16::try_from(v.max(0)).unwrap_or(u16::MAX);
    let radius = radius.clamp(0, area.width().min(area.height()) / 2);
    let row = |y: i32, inset: i32| Rectangle {
        x: clamp(area.left + inset),
        y: clamp(y),
        width: size(area.width() - 2 * inset),
        height: 1,
    };
    let mut rects = Vec::with_capacity(2 * radius as usize + 1);
    for i in 0..radius {
        // How far in the edge is on row `i` of the corner, at the pixel's middle; a pixel the
        // edge only partly covers is left out, as its antialiased color would show dark.
        let dy = radius as f32 - i as f32 - 0.5;
        let inset =
            (radius as f32 - (radius as f32 * radius as f32 - dy * dy).sqrt()).ceil() as i32;
        rects.push(row(area.top + i, inset));
        rects.push(row(area.bottom - 1 - i, inset));
    }
    rects.push(Rectangle {
        x: clamp(area.left),
        y: clamp(area.top + radius),
        width: size(area.width()),
        height: size(area.height() - 2 * radius),
    });
    rects
}

/// The window's input shape: where it takes the mouse (nowhere for no rectangles).
fn set_input_shape(window: isize, rects: &[Rectangle]) {
    let Some((conn, _)) = x() else {
        return;
    };
    let Ok(window) = Window::try_from(window) else {
        return;
    };
    let sent = conn
        .shape_rectangles(
            shape::SO::SET,
            shape::SK::INPUT,
            ClipOrdering::UNSORTED,
            window,
            0,
            0,
            rects,
        )
        .and_then(|_| conn.flush());
    if let Err(err) = sent {
        log::debug!("could not set a popup's input shape: {err}");
    }
}
