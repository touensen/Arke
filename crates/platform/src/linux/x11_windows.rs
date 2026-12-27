// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What a program may ask of its own windows under X11, through the window manager's protocol
//! (EWMH): move and resize one, take it out of the maximized state, read the order the windows
//! are stacked in. Each call opens a connection of its own to the X server, as these are asked
//! rarely (a window placed as it opens, a button pressed, an API request) and GPUI's connection
//! belongs to its event loop.
//!
//! Wayland has none of this: its protocol gives a client no way to place a window, restore it
//! for itself or see other windows, so the app finds no window handle there to ask these for.
//! Raising a window needs nothing here: GPUI sends `_NET_ACTIVE_WINDOW` itself when a window is
//! activated.

use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{
    self, AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, EventMask,
};
use x11rb::rust_connection::RustConnection;

/// `_NET_WM_STATE`'s request to take a state away.
const STATE_REMOVE: u32 = 0;
/// The source of a request in EWMH: a normal application.
const SOURCE_APPLICATION: u32 = 1;

/// A connection to the X server and its root window.
struct Server {
    conn: RustConnection,
    root: xproto::Window,
}

impl Server {
    fn connect() -> Option<Self> {
        let (conn, screen) = RustConnection::connect(None).ok()?;
        let root = conn.setup().roots.get(screen)?.root;
        Some(Self { conn, root })
    }

    fn atom(&self, name: &str) -> Option<xproto::Atom> {
        Some(
            self.conn
                .intern_atom(false, name.as_bytes())
                .ok()?
                .reply()
                .ok()?
                .atom,
        )
    }
}

/// Moves and resizes `window` to `x`, `y` (its content's corner, in X pixels of the screen) and
/// `width` by `height`. `false` when the server can't be reached or refuses.
pub fn move_resize(window: u32, x: i32, y: i32, width: u32, height: u32) -> bool {
    let Some(server) = Server::connect() else {
        return false;
    };
    let aux = ConfigureWindowAux::new()
        .x(x)
        .y(y)
        .width(width.max(1))
        .height(height.max(1));
    let Ok(cookie) = server.conn.configure_window(window, &aux) else {
        return false;
    };
    cookie.check().is_ok()
}

/// Takes `window` out of the maximized state (`_NET_WM_STATE` asked of the window manager). It
/// goes back to the size it had; one that wasn't maximized stays as it is.
pub fn unmaximize(window: u32) -> bool {
    let Some(server) = Server::connect() else {
        return false;
    };
    let (Some(state), Some(vert), Some(horz)) = (
        server.atom("_NET_WM_STATE"),
        server.atom("_NET_WM_STATE_MAXIMIZED_VERT"),
        server.atom("_NET_WM_STATE_MAXIMIZED_HORZ"),
    ) else {
        return false;
    };
    let event = ClientMessageEvent::new(
        32,
        window,
        state,
        [STATE_REMOVE, vert, horz, SOURCE_APPLICATION, 0],
    );
    let sent = server.conn.send_event(
        false,
        server.root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        event,
    );
    sent.is_ok() && server.conn.flush().is_ok()
}

/// The size of the X screen in X pixels: what the displays' bounds are measured against.
pub fn screen_size() -> Option<(u32, u32)> {
    let server = Server::connect()?;
    let geometry = server.conn.get_geometry(server.root).ok()?.reply().ok()?;
    Some((u32::from(geometry.width), u32::from(geometry.height)))
}

/// The windows the window manager manages, front to back (`_NET_CLIENT_LIST_STACKING`, which
/// lists them bottom to top); none when it keeps no such list.
pub fn front_to_back() -> Vec<u32> {
    let Some(server) = Server::connect() else {
        return Vec::new();
    };
    let Some(list) = server.atom("_NET_CLIENT_LIST_STACKING") else {
        return Vec::new();
    };
    let reply = server
        .conn
        .get_property(false, server.root, list, AtomEnum::WINDOW, 0, 1 << 16)
        .ok()
        .and_then(|cookie| cookie.reply().ok());
    let mut windows: Vec<u32> = reply
        .and_then(|r| Some(r.value32()?.collect()))
        .unwrap_or_default();
    windows.reverse();
    windows
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without an X server (CI, Wayland only) nothing can be asked and nothing is found.
    #[test]
    fn without_a_server_nothing_is_found_and_nothing_fails_loudly() {
        if std::env::var_os("DISPLAY").is_some() {
            return;
        }
        assert!(front_to_back().is_empty());
        assert_eq!(screen_size(), None);
        assert!(!move_resize(1, 0, 0, 10, 10));
        assert!(!unmaximize(1));
    }
}
