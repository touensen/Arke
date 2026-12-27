// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The desktop's "Open with" dialog, through the XDG desktop portal's `OpenURI.OpenFile` asked to
//! let the user choose (`ask`): the app chooser GNOME, KDE and the rest give every program, with
//! every app installed, not only the ones for the file's type. The desktop opens the file with
//! the pick; Arke never learns which app it was.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::path::Path;

use zbus::zvariant::{Fd, Value};

use super::file_chooser::{PORTAL, PORTAL_PATH, ask};

const OPEN_URI: &str = "org.freedesktop.portal.OpenURI";

/// Shows the chooser for `path` and waits for the user. `Ok(true)` when the desktop opened the
/// file with the app picked, `Ok(false)` when they closed the dialog. Blocks until it closes: a
/// background thread. Fails when there is no portal, it can't show the chooser, or the desktop
/// could not open the file with the app.
pub fn choose_app(path: &Path) -> std::io::Result<bool> {
    // The portal is handed the open file, not its name: it works the same inside a sandbox.
    let file = OwnedFd::from(std::fs::File::open(path)?);
    let answer = ask(|bus, token| {
        let mut options: HashMap<&'static str, Value<'static>> = HashMap::new();
        options.insert("handle_token", Value::from(token.to_owned()));
        options.insert("ask", Value::from(true));
        bus.call_method(
            Some(PORTAL),
            PORTAL_PATH,
            Some(OPEN_URI),
            "OpenFile",
            // No parent window: the portal can't be told one on every display server.
            &("", Fd::from(file), options),
        )
    })
    .map_err(std::io::Error::other)?;
    match answer.map(|(code, _)| code) {
        Some(0) => Ok(true),
        Some(1) | None => Ok(false),
        Some(_) => Err(std::io::Error::other(format!(
            "the desktop could not open {} with the app chosen",
            path.display()
        ))),
    }
}
