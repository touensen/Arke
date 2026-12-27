// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "New" in a folder's menu (#735): Folder, Shortcut, then the file types programs register for
//! it, as in File Explorer.
//!
//! Like Files, Arke reads those registrations itself (`ShellNew` and packaged apps' manifests,
//! `arke_platform::shell_new`) and lists them in its own "New"; Windows' "New" under "More options"
//! goes
//! (`windows_menu::without_duplicates`). Arke still makes the file and starts renaming it, as
//! "New text document" always did; a type's template, bytes or command are given to it once it is
//! there (`Shell::fill_new_file`). "Shortcut" makes the file and starts Windows' shortcut wizard
//! on it, as File Explorer does.
//!
//! Reading the registrations takes a while (every extension's key), so it is done in the
//! background, kept, and read again only now and then. A menu never waits for it: it lists what
//! was read last. The very first time that is Folder and the text document, and an open menu takes
//! the rest as soon as the read is done.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, Global};
use rust_i18n::t;

use super::{ContextMenu, KEYED, MenuCommand, MenuEntry, ShellMenuEvent, decorate, item, lab};
use crate::explorer::{AppEvent, Explorer, spawn_thread};
use crate::media::MenuIcon;
use crate::shell::{NewType, NewTypes};

/// How long what was read is listed before a menu asks for it again (a program installed
/// meanwhile shows from then on).
const KEPT_FOR: Duration = Duration::from_mins(10);

/// The size the types' icons are asked for, in physical pixels (a menu icon at 200 %).
const ICON_PX: u32 = 32;

/// A file type under "New", with its icon.
pub(crate) struct NewRow {
    pub(crate) kind: NewType,
    icon: Option<MenuIcon>,
}

/// What "New" lists besides Folder: the file types, and the shortcut when it is known.
#[derive(Clone)]
pub(crate) struct NewList {
    pub(crate) types: Arc<[NewRow]>,
    pub(crate) shortcut: Option<Arc<NewType>>,
}

impl Default for NewList {
    fn default() -> Self {
        Self {
            types: Vec::new().into(),
            shortcut: None,
        }
    }
}

/// What was read, as it comes back from the background: the types and each one's icon.
pub(crate) struct NewRead {
    found: NewTypes,
    icons: Vec<Option<arke_core::thumbs::Thumbnail>>,
}

/// The list every pane's menus show, and when it was read.
#[derive(Default)]
struct Known {
    list: NewList,
    read_at: Option<Instant>,
    reading: bool,
}

impl Global for Known {}

/// The rows of a folder's "New": Folder (F), Shortcut (S), then the types by name. The text
/// document is Arke's own command (its name, its key T); without a registration for it (or before
/// the first read) it is Arke's own row.
pub(super) fn new_rows(list: &NewList) -> Vec<MenuEntry> {
    use MenuCommand as C;
    let mut rows = vec![item(
        lab("new_sub_folder", t!("menu.new_sub_folder")),
        KEYED,
        C::NewFolder,
    )];
    if list.shortcut.is_some() {
        rows.push(item(
            lab("new_shortcut", t!("menu.new_shortcut")),
            None,
            C::NewShortcut,
        ));
    }
    rows.push(MenuEntry::Separator);
    let mut text = false;
    for (ix, row) in list.types.iter().enumerate() {
        let mut entry = if row.kind.ext == ".txt" {
            text = true;
            item(
                lab("new_text", row.kind.label.clone()),
                None,
                C::NewTextFile,
            )
        } else {
            item(row.kind.label.clone(), None, C::NewOfType(ix))
        };
        if let MenuEntry::Item(entry) = &mut entry {
            entry.icon.clone_from(&row.icon);
        }
        rows.push(entry);
    }
    if !text {
        let at = rows.len() - list.types.len();
        rows.insert(
            at,
            item(
                lab("new_text", t!("menu.new_text_file")),
                None,
                C::NewTextFile,
            ),
        );
    }
    decorate(&mut rows);
    rows
}

impl ContextMenu {
    /// A folder menu's "New" takes the list just read (one made before it was in shows Folder
    /// and the text document only). The highlight in it stays where it was.
    fn show_new_list(&mut self, list: &NewList, cx: &gpui::App) {
        if self.new_list.is_none() {
            return;
        }
        let Some(at) = self.entries.iter().position(|e| {
            matches!(
                e,
                MenuEntry::Submenu {
                    key: Some("new"),
                    shell: false,
                    ..
                }
            )
        }) else {
            return;
        };
        let mut rows = new_rows(list);
        super::show_keys(&mut rows, cx);
        let count = rows.len();
        if let Some(MenuEntry::Submenu { children, .. }) = self.entries.get_mut(at) {
            *children = rows;
        }
        self.new_list = Some(list.clone());
        if self.open.as_slice() == [at] && self.highlighted.is_some_and(|h| h >= count) {
            self.highlighted = None;
        }
    }
}

impl Explorer {
    /// What a folder's "New" lists now, for a menu opening; read again in the background when it
    /// is old or was never read. Never waits.
    pub(super) fn new_list(&self, cx: &mut Context<Self>) -> NewList {
        let known = cx.default_global::<Known>();
        let list = known.list.clone();
        let stale = known.read_at.is_none_or(|at| at.elapsed() >= KEPT_FOR);
        if stale && !known.reading {
            known.reading = true;
            let shell = Arc::clone(&self.services.shell);
            let tx = self.events_tx.clone();
            spawn_thread("new-types", move || {
                let found = shell.new_file_types();
                // Windows' icon for the extension, else the one the type's class names (a type
                // registered under a class the shell doesn't map back shows its blank document).
                let icons = found
                    .types
                    .iter()
                    .map(|t| {
                        shell
                            .type_icon(t.ext.trim_start_matches('.'), ICON_PX)
                            .or_else(|| {
                                let (file, index) = t.icon.as_ref()?;
                                shell.icon_resource(file, *index, ICON_PX)
                            })
                    })
                    .collect();
                let read = NewRead { found, icons };
                let _ = tx.send(AppEvent::ShellMenu(ShellMenuEvent::NewTypes(Box::new(
                    read,
                ))));
            });
        }
        list
    }

    /// The types under "New" were read: kept for every menu, and a folder menu open (or about to
    /// show) lists them now.
    pub(super) fn new_types_read(&mut self, read: NewRead, cx: &mut Context<Self>) {
        let NewRead { found, icons } = read;
        let rows: Vec<NewRow> = found
            .types
            .into_iter()
            .zip(icons)
            .map(|(kind, icon)| NewRow {
                kind,
                icon: icon
                    .and_then(crate::media::to_render_image)
                    .map(MenuIcon::new),
            })
            .collect();
        let list = NewList {
            types: rows.into(),
            shortcut: found.shortcut.map(Arc::new),
        };
        let known = cx.default_global::<Known>();
        known.list = list.clone();
        known.read_at = Some(Instant::now());
        known.reading = false;
        if let Some(early) = self.context_menu.early.as_mut() {
            early.menu.show_new_list(&list, cx);
        }
        if let Some(menu) = self.context_menu.open.as_mut() {
            menu.show_new_list(&list, cx);
            cx.notify();
        }
    }

    /// "Shortcut" in a folder's "New": an empty shortcut, given to Windows' wizard, as File
    /// Explorer does; not renamed (the wizard names it).
    pub(super) fn new_shortcut(&mut self, list: Option<&NewList>, cx: &mut Context<Self>) {
        let Some(kind) = list.and_then(|l| l.shortcut.as_deref()) else {
            return;
        };
        let stem = file_stem(kind, &t!("ops.new_shortcut_name"));
        self.create_new_of_type(&stem, ".lnk", kind.fill.clone(), false, cx);
    }

    /// File type `ix` of a folder's "New": made under its own name ("New Microsoft Word
    /// Document"), then renamed.
    pub(super) fn new_of_type(
        &mut self,
        list: Option<&NewList>,
        ix: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = list.and_then(|l| l.types.get(ix)) else {
            return;
        };
        let kind = &row.kind;
        let stem = file_stem(
            kind,
            &t!("ops.new_file_of_type", kind = kind.label.as_str()),
        );
        self.create_new_of_type(&stem, &kind.ext, kind.fill.clone(), kind.rename, cx);
    }
}

/// The new file's name for `kind`: its own, else `default`, fit for a file name.
fn file_stem(kind: &NewType, default: &str) -> String {
    crate::platform::shell_new::file_stem(kind, default)
}
