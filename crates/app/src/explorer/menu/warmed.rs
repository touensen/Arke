// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The menus the menu host reads to warm up (`shell_host/warm_up.rs`) are of the kinds of items
//! most right-clicked. What they had is known from then on, as after a right click: a new PC's
//! first menu has the other programs' items as it opens, and Settings can show them (#2394).

use std::path::Path;

use super::MenuEntry;
use super::recall::Recall;
use super::sample::MenuKind;
use super::windows_menu::{cut_short, without_blocked, without_duplicates};
use crate::menu_rows;
use crate::shell::ShellMenu;
use crate::shell::menu_handler::{BACKGROUND_KIND, DRIVE_KIND, FOLDER_KIND};

/// The host read `menu`, of `item`, to warm up; nobody right-clicked it. Known for the items of
/// `kind`, unless something is already. `blocked`: what File Explorer isn't to load. Background
/// thread.
pub(crate) fn learn_warmed_menu(kind: &str, item: &Path, menu: ShellMenu, blocked: &[String]) {
    if cut_short(&menu) || menu_rows::knows(kind) {
        return;
    }
    let ours = match kind {
        BACKGROUND_KIND => MenuKind::Background,
        FOLDER_KIND | DRIVE_KIND => MenuKind::Folder,
        _ => MenuKind::File,
    };
    let entries = without_blocked(menu.entries, blocked);
    let entries: Vec<MenuEntry> = without_duplicates(entries, &ours.built(), &[])
        .into_iter()
        .map(|entry| MenuEntry::from_shell_in(entry, &[], None))
        .collect();
    menu_rows::learn(kind, Recall::places_in(kind, item, entries));
}
