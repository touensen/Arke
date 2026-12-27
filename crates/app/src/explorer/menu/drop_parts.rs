// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The folder's own items in the drop menu: what its drag-and-drop handlers add, as File Explorer
//! adds them to the menu of a drop with the right button (an archiver's "Extract here", a link
//! tool's "Drop as hardlink").
//!
//! The handlers (`shellex\DragDropHandlers`) are third-party shell extensions, so they are found,
//! loaded and run only in the menu host (`shell_host.rs`, `platform/src/windows/menu.rs`), each
//! on a thread of its own like a pinned command's extension (`parts.rs`). The host makes the data
//! object they get from the dropped paths, so they work the same for Arke's own drags and for
//! another program's, whose drag is over by the time the menu shows. Arke's own items (move, copy,
//! shortcuts) show at once; each handler's rows follow, after a separator and in the folder's
//! order, as it answers, drawn like Arke's own rows. A handler that adds nothing adds no row.
//! Virtual files, servers, phones and archives get none: the shell has nothing there to hand a
//! handler.

use std::sync::Arc;
use std::time::Duration;

use gpui::Context;

use super::{ContextMenu, MenuEntry, ShellMenuEvent, next_request};
use crate::explorer::dnd::dest_kind;
use crate::explorer::drop_policy::DestKind;
use crate::explorer::{AppEvent, Explorer, PendingDrop, spawn_thread};
use crate::shell::{ShellError, ShellMenu};

/// One drag-and-drop handler's menu, as it arrives.
pub(crate) type DropPartResult = Result<(ShellMenu, Duration), ShellError>;

impl Explorer {
    /// The drop menu `menu` is about to show for `drop`: reads, in the menu host, what the
    /// drag-and-drop handlers of the folder dropped on add.
    pub(super) fn request_drop_parts(&self, menu: &mut ContextMenu, drop: &PendingDrop) {
        let Some(dest) = drop.dest.clone() else {
            return;
        };
        let on_disk = drop.virtual_files.is_none()
            && !drop.sources.is_empty()
            && !drop.sources.iter().any(|p| arke_core::site::off_disk(p));
        // Only out of Arke's process: the handlers are third-party code.
        if !on_disk
            || !matches!(dest_kind(&dest), DestKind::Local | DestKind::Unc)
            || !self.services.shell.shell_menu_prefetch()
        {
            return;
        }
        let request = next_request();
        menu.drop_request = Some(request);
        let paths = drop.sources.clone();
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("drop-menu-handlers", move || {
            let handlers = match shell.shell_drop_handlers(&dest) {
                Ok(handlers) => handlers,
                Err(e) => {
                    log::info!("drop menu handlers of {}: {e}", dest.display());
                    return;
                }
            };
            for (order, handler) in handlers.into_iter().enumerate() {
                let (shell, tx) = (Arc::clone(&shell), tx.clone());
                let (paths, dest) = (paths.clone(), dest.clone());
                spawn_thread("drop-menu-handler", move || {
                    let result = shell.shell_drop_handler(&paths, &dest, &handler, request);
                    let _ = tx.send(AppEvent::ShellMenu(ShellMenuEvent::DropPart {
                        request,
                        order,
                        name: handler.name,
                        result,
                    }));
                });
            }
        });
    }

    /// One drag-and-drop handler's menu is in: its rows go in the drop menu if that is still
    /// open, else it is let go.
    pub(super) fn handle_drop_part(
        &mut self,
        request: u64,
        order: usize,
        name: &str,
        result: DropPartResult,
        cx: &mut Context<Self>,
    ) {
        let (part, took) = match result {
            Ok(part) => part,
            Err(e) => {
                log::info!("drop menu handler {name}: {e}");
                return;
            }
        };
        log::info!("drop menu handler {name}: {} ms", took.as_millis());
        let Some(menu) = self
            .context_menu
            .open
            .as_mut()
            .filter(|m| m.drop_request == Some(request))
        else {
            self.services.shell.release_shell_menu(part.session);
            return;
        };
        let mut rows: Vec<MenuEntry> = part
            .entries
            .into_iter()
            .map(|e| MenuEntry::from_shell_in(e, &[], Some(part.session)))
            .collect();
        without_pins(&mut rows);
        // Kept with the menu's other Windows menus, so it is let go with them; its rows are the
        // drop menu's own (not a pinned command's source).
        menu.parts.push((part.session, Vec::new()));
        if rows.iter().all(|row| matches!(row, MenuEntry::Separator)) {
            return;
        }
        menu.add_drop_rows(order, rows);
        cx.notify();
    }
}

impl ContextMenu {
    /// Puts the `rows` of the drag-and-drop handler at `order` in the folder's list in, among the
    /// other handlers' rows by that order: after Arke's own items and a separator, before the
    /// separator above Cancel.
    fn add_drop_rows(&mut self, order: usize, rows: Vec<MenuEntry>) {
        // Arke's items, then [separator, handlers' rows], then the separator and Cancel.
        let Some(cancel_line) = self.entries.len().checked_sub(2) else {
            return;
        };
        let shown: usize = self.drop_rows.iter().map(|(_, n)| n).sum();
        let start = if self.drop_rows.is_empty() {
            self.insert_rows(cancel_line, vec![MenuEntry::Separator]);
            cancel_line + 1
        } else {
            cancel_line - shown
        };
        let before: usize = self
            .drop_rows
            .iter()
            .filter(|(o, _)| *o < order)
            .map(|(_, n)| n)
            .sum();
        let at = self.drop_rows.partition_point(|(o, _)| *o < order);
        self.drop_rows.insert(at, (order, rows.len()));
        self.insert_rows(start + before, rows);
    }

    /// Inserts `rows` in the top level at `at`, keeping the open submenu and the highlight on
    /// the rows they were on.
    fn insert_rows(&mut self, at: usize, rows: Vec<MenuEntry>) {
        let n = rows.len();
        let after = self.entries.split_off(at);
        self.entries.extend(rows);
        self.entries.extend(after);
        if let Some(open) = self.open.first_mut()
            && *open >= at
        {
            *open += n;
        }
        if self.open.is_empty()
            && let Some(h) = self.highlighted.as_mut()
            && *h >= at
        {
            *h += n;
        }
    }
}

/// Takes the pins off Windows rows: a drop menu's rows can't be pinned to the context menu.
pub(super) fn without_pins(entries: &mut [MenuEntry]) {
    for entry in entries {
        match entry {
            MenuEntry::Item(item) => item.pin = None,
            MenuEntry::Submenu { pin, children, .. } => {
                *pin = None;
                without_pins(children);
            }
            MenuEntry::Actions(_) | MenuEntry::Separator => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(menu: &ContextMenu) -> Vec<String> {
        menu.entries
            .iter()
            .map(|e| match e {
                MenuEntry::Item(item) => item.label.to_string(),
                MenuEntry::Submenu { label, .. } => label.to_string(),
                MenuEntry::Separator => "-".to_owned(),
                MenuEntry::Actions(_) => "actions".to_owned(),
            })
            .collect()
    }

    fn row(label: &str) -> MenuEntry {
        MenuEntry::from_shell_in(
            crate::shell::ShellMenuEntry::Item {
                id: 1,
                verb: None,
                label: label.to_owned(),
                access: None,
                enabled: true,
                checked: false,
                default: false,
                icon: None,
            },
            &[],
            Some(7),
        )
    }

    /// The handlers' rows go between Arke's items and Cancel, after a separator of their own, in
    /// the folder's order of the handlers whatever order they answer in.
    #[gpui::test]
    fn handler_rows_follow_arkes_items_in_the_folders_order(cx: &mut gpui::TestAppContext) {
        let mut menu = cx.update(|cx| {
            ContextMenu::new(
                gpui::Point::default(),
                vec![
                    row("Move"),
                    row("Copy"),
                    MenuEntry::Separator,
                    row("Cancel"),
                ],
                cx.focus_handle(),
                Vec::new(),
                None,
            )
        });
        menu.highlighted = Some(3);
        menu.add_drop_rows(2, vec![row("Last")]);
        menu.add_drop_rows(0, vec![row("First a"), row("First b")]);
        menu.add_drop_rows(1, vec![row("Middle")]);
        assert_eq!(
            labels(&menu),
            [
                "Move", "Copy", "-", "First a", "First b", "Middle", "Last", "-", "Cancel"
            ]
        );
        assert_eq!(menu.highlighted, Some(8), "still on Cancel");
    }

    #[test]
    fn drop_rows_have_no_pins() {
        let mut rows = vec![row("Extract here")];
        without_pins(&mut rows);
        let MenuEntry::Item(item) = &rows[0] else {
            panic!("an item");
        };
        assert_eq!(item.pin, None);
    }
}
