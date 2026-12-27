// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The system's context menu, read and invoked in this process. Arke itself never loads shell
//! extensions: `shell_host.rs` calls these in its helper process (`arke.exe --shell-host`), and in
//! Arke's own only when no helper can be started. Sessions, items and handlers are the menu's own
//! numbers, which only the process that read the menu understands.

#[cfg(windows)]
pub(crate) use super::windows::menu::{
    OpenContext, ReadTiming, fill_submenu, flush_clipboard, invoke, leave_warming, open_context,
    query, query_drop_handler, query_handler, query_timed, release, set_open_context, warm,
    warm_send_to, whole_read_stuck,
};
#[cfg(windows)]
pub(crate) use super::windows::menu_parts::{blocked_extensions, drop_handlers, handlers};
// A file's "Open with" (#821): the apps for its type, and opening it with one of them.
#[cfg(windows)]
pub(crate) use super::windows::open_with::{open_with_app, recommended_apps};
