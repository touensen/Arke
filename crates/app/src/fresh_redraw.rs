// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A command for tests that makes every window draw again from nothing, so a picture taken before
//! and one taken after can be compared: a difference is something that was drawn from an old state.
//!
//! It is hidden. It exists only in a process started with `ARKE_TEST_COMMANDS` set (the sender
//! and the Arke it asks both need it), is no command of the palette or a setting, and is asked for
//! through the integration API's channel (it is not in `docs/integration.md`):
//!
//! ```text
//! set ARKE_TEST_COMMANDS=1
//! arke.exe --api {"v":1,"cmd":"fresh_redraw"}
//! ```
//!
//! What it forgets (the UI thread, once, then every window is drawn again):
//! - GPUI's shaped lines and its font lookups, so every text is laid out again
//!   (`TextSystem::add_fonts` with no fonts: it only advances the generation the line layout
//!   caches go by);
//! - every window's reuse of what it drew last: [`App::refresh_windows`] marks them all as
//!   refreshing, which turns off cached views and the replay of the last frame's paint;
//! - the decoded pictures and the thumbnails held in memory, as when the last window closes
//!   ([`crate::droppable::drop_all`]): they load again from the disk cache, so wait for
//!   them before the second picture;
//! - each pane's layouts made from the list: the sections and the grouped grid, the List view's
//!   cell width, the flattened tree and the selection's totals ([`Workspace::forget_drawn`]).
//!
//! What it can't, or doesn't:
//! - The photo wall keeps where each picture is on purpose, so one that changed is not laid out
//!   again from scratch: its places can differ from a wall laid out anew, and that is the design.
//! - What a frame measured of itself for the next (`measured`, the scroll handles, the text
//!   preview's model of its lines) is state, not a copy: wiping it would change what is shown.
//! - The glyph and image atlases of the renderer and the vector graphics cache are GPUI's, with no
//!   way to empty them from outside; their contents depend only on what is drawn.
//! - Settings, the stored orders and the display preferences are the source, not copies: a stale
//!   one is a bug of its own (`redraw.rs`), and this does not reload them.

use gpui::App;

use crate::workspace::Workspace;

/// The environment variable that turns the test commands on.
const ENV: &str = "ARKE_TEST_COMMANDS";

/// Whether this process takes the test commands.
pub(crate) fn enabled() -> bool {
    std::env::var_os(ENV).is_some()
}

/// Does what the module says, for every window.
pub(crate) fn run(cx: &mut App) {
    for window in cx.windows() {
        if let Some(workspace) = window.downcast::<Workspace>() {
            let _ = workspace.update(cx, |workspace, _, cx| workspace.forget_drawn(cx));
        }
    }
    crate::droppable::drop_all(cx, crate::droppable::Reason::NoWindow);
    if let Err(error) = cx.text_system().add_fonts(Vec::new()) {
        log::warn!("fresh_redraw: the shaped lines were not forgotten: {error:#}");
    }
    cx.refresh_windows();
    log::info!("fresh_redraw: every window draws again from nothing");
}
