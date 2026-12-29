// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Menus outside the file list, drawn and walked by its code.
//!
//! The menu of a folder, a drive or a file that isn't in the list (a row or a tile of the
//! sidebar, a card or a recent file on Home, a folder of the path bar; [`PlaceMenu`]) is a menu
//! as the list's are. The window says which rows it has and runs them
//! ([`ExplorerEvent::SideMenu`]); the rest is the list's: the icons, the rows turned off and the
//! order of Settings › Context menu, "More options" or the Windows menu's items in its place, and
//! the commands pinned from them.
//!
//! The menu of the items a page over the list shows (the Recycle Bin's; [`PageMenu`]) has only
//! the page's rows, which the page runs. The list of the page's tab draws it.
//!
//! The window's other menus (a heading's, a bar's, a tab's) are its own
//! (`workspace/sidebar/menu.rs`), a single level each. A submenu of one is a menu here whose first
//! level is that one ([`SideMenu::parent`], drawn there) with one row, open: the level beside it
//! is drawn, and its hover and keys work, as under any other row.

use std::cell::Cell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use arke_core::path::NameError;
use arke_core::site::{Site, site_of};
use gpui::{AnyElement, App, Bounds, Context, FocusHandle, Pixels, Point, SharedString, Window};

use super::access::Cues;
use super::build::{add_custom_rows, as_set, more_options};
use super::{ContextMenu, LevelPopup, MenuCommand, MenuEntry, MenuItem, action, lab, text_row};
use crate::assets::Icon;
use crate::explorer::ops::{OpFollowUp, commit_problem};
use crate::explorer::{Explorer, ExplorerEvent};
use crate::shell::{Access, ClipboardFiles, FileOp};

/// The window's menu a submenu belongs to.
pub(crate) struct SideMenu {
    /// Which menu: its popup's number.
    pub(crate) serial: u64,
    /// The popup it is drawn in.
    pub(crate) parent: Rc<crate::popup::PopupState>,
    /// Where the row that opens the submenu is, in that popup.
    pub(crate) row: Rc<dyn Fn() -> Option<Bounds<Pixels>>>,
    /// What has that menu's keys: the keyboard goes back there.
    pub(crate) focus: FocusHandle,
    /// Set as the pointer comes onto a row of the submenu: a row of the window's menu it crossed
    /// on its way doesn't close it.
    pub(crate) entered: Rc<Cell<bool>>,
    /// Set when the submenu closed to go back to that menu (Left, Esc), which then stays open.
    pub(crate) back: Rc<Cell<bool>>,
}

/// What runs Arke's rows of a menu.
#[derive(Clone)]
pub(super) enum RunBy {
    /// The list, on what the menu was opened for.
    List,
    /// The window: the menu of a place outside the list ([`PlaceMenu`]).
    Window,
    /// A page over the list ([`PageMenu`]).
    Page(PageRun),
}

impl RunBy {
    /// Whether it isn't the list. Such a menu keeps its keys in the window, since this pane may be
    /// under a page.
    pub(super) const fn is_outside(&self) -> bool {
        !matches!(self, Self::List)
    }
}

/// Runs the row picked in a page's menu.
pub(crate) type PageRun = Rc<dyn Fn(MenuCommand, &mut Window, &mut App)>;

/// The menu of a page's items.
pub(crate) struct PageMenu {
    pub(crate) rows: Vec<SideRow>,
    /// Run once the menu has closed, outside this list's update.
    pub(crate) run: PageRun,
    /// Opened from the keyboard: the access keys are underlined from the start.
    pub(crate) by_key: bool,
    /// Where it opens, in the window.
    pub(crate) position: Point<Pixels>,
    /// What gets the keyboard when it closes.
    pub(crate) back: FocusHandle,
}

/// A row that the window or a page runs.
pub(crate) struct SideRow {
    pub(crate) label: SharedString,
    /// The command of the file list's menus that does the same: the row's icon, its switch in
    /// Settings › Context menu and the rows of Windows' it stands for come with it.
    /// [`MenuCommand::MoreOptions`]: the Windows menu goes here. [`MenuCommand::Side`]: a row of
    /// the window's own.
    pub(crate) command: MenuCommand,
    pub(crate) access: Option<Access>,
    /// The icon of a row of the window's own.
    pub(crate) icon: Option<Icon>,
    /// It shows a check.
    pub(crate) checked: bool,
    /// It can't be undone: drawn in the danger color.
    pub(crate) danger: bool,
    /// A line goes above it: it starts another group than the row above.
    pub(crate) line_before: bool,
    /// The key or click shown on its right ("Ctrl+click" for "Open in new tab").
    pub(crate) shortcut: Option<SharedString>,
    /// It opens a submenu, with these rows, and does nothing else. The entry of a
    /// [`MenuCommand::Side`] is then the submenu's.
    pub(crate) children: Vec<Self>,
}

/// The menu entries of `rows`, with the lines between their groups.
fn entries_of(rows: Vec<SideRow>) -> Vec<MenuEntry> {
    let mut entries = Vec::with_capacity(rows.len());
    for row in rows {
        if row.line_before {
            entries.push(MenuEntry::Separator);
        }
        entries.push(entry_of(row));
    }
    entries
}

/// The menu entry of `row`: an item, or a submenu of its own rows.
fn entry_of(row: SideRow) -> MenuEntry {
    if row.children.is_empty() {
        let shortcut = row.shortcut.as_deref().map(kept);
        return MenuEntry::Item(MenuItem {
            access: row.access,
            glyph: row.icon,
            checked: row.checked,
            danger: row.danger,
            ..text_row(row.label, shortcut, row.command, true)
        });
    }
    let key = match row.command {
        MenuCommand::Side(_, key) => key,
        _ => None,
    };
    MenuEntry::Submenu {
        label: row.label,
        access: row.access,
        enabled: true,
        icon: None,
        glyph: row.icon,
        children: entries_of(row.children),
        shell: false,
        lazy: None,
        key,
        pin: None,
    }
}

/// The menu of a folder, a drive or a file outside the file list.
pub(crate) struct PlaceMenu {
    pub(crate) path: PathBuf,
    pub(crate) folder: bool,
    pub(crate) rows: Vec<SideRow>,
    /// Shift was held: the whole menu, as in the list ([`as_set`], `add_windows_menu`).
    pub(crate) extended: bool,
    /// The entry the menu has even where Settings turned it off: a favorite's is the one that
    /// removes it, which nothing else does (#2785).
    pub(crate) keeps: Option<&'static str>,
    /// Opened from the keyboard: the access keys are underlined from the start.
    pub(crate) by_key: bool,
    /// Where it opens, in the window.
    pub(crate) position: Point<Pixels>,
    /// What has the keyboard now, and gets it back.
    pub(crate) back: Option<FocusHandle>,
}

/// `text` for as long as Arke runs: a row's shortcut, which the menu holds as `&'static str`.
/// Each distinct text is kept once (a few, one per language at most), not once per menu.
fn kept(text: &str) -> &'static str {
    static KEPT: parking_lot::Mutex<Vec<&'static str>> = parking_lot::Mutex::new(Vec::new());
    let mut kept = KEPT.lock();
    if let Some(&have) = kept.iter().find(|&&k| k == text) {
        return have;
    }
    let new: &'static str = Box::leak(text.to_owned().into_boxed_str());
    kept.push(new);
    new
}

/// The commands that are icon buttons in a menu, as in the list's, with the name of their letter:
/// together, in the menu of a folder that can be deleted. A menu with Copy alone of them has it as
/// a row.
const BUTTONS: [(MenuCommand, &str); 4] = [
    (MenuCommand::Cut, "cut"),
    (MenuCommand::Copy, "copy"),
    (MenuCommand::Rename, "rename"),
    (MenuCommand::Delete, "delete"),
];

/// Windows' rows never shown in the menu of a place, whether the menu has a row for them or not.
/// Open is a click there. The others change the place itself, and the menu has Arke's own where
/// that is offered: Windows' would run without Arke's undo and questions, for a drive or a
/// favorite too.
const LEFT_OUT: [MenuCommand; 7] = [
    MenuCommand::Open,
    MenuCommand::Cut,
    MenuCommand::Copy,
    MenuCommand::Paste,
    MenuCommand::PasteInto,
    MenuCommand::Rename,
    MenuCommand::Delete,
];

impl Explorer {
    /// Opens the submenu of row `label` of the window's menu `side`, holding `rows`. `by_key`:
    /// opened from the keyboard, so its first row is picked and the access keys are underlined.
    /// `position` is where that menu was opened.
    pub(crate) fn open_side_menu(
        &mut self,
        side: SideMenu,
        label: SharedString,
        rows: Vec<SideRow>,
        by_key: bool,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_early_menu();
        self.release_shell_menu();
        // The first level isn't drawn here.
        let entries = vec![MenuEntry::Submenu {
            label,
            access: None,
            enabled: true,
            icon: None,
            glyph: None,
            children: entries_of(rows),
            shell: false,
            lazy: None,
            key: None,
            pin: None,
        }];
        let mut menu = ContextMenu::new(position, entries, cx.focus_handle(), Vec::new(), None);
        menu.open = vec![0];
        menu.popups.push(LevelPopup {
            path: Vec::new(),
            state: Rc::clone(&side.parent),
        });
        menu.side = Some(side);
        // It opened under a pointer that moved there, or by a key.
        menu.pointer_moved = true;
        if by_key {
            menu.highlighted = menu.level(1).iter().position(MenuEntry::selectable);
            menu.keyboard = true;
            menu.cues.pressed();
        }
        window.focus(&menu.focus, cx);
        self.show_menu(menu, window, cx);
    }

    /// Opens the menu of a place, as the file list opens its own (`make_context_menu`).
    pub(crate) fn open_place_menu(
        &mut self,
        place: PlaceMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_early_menu();
        self.release_shell_menu();
        let mut entries: Vec<MenuEntry> = Vec::with_capacity(place.rows.len() * 2);
        let deletes = (place.rows.iter()).any(|row| row.command == MenuCommand::Delete);
        let mut buttons = Vec::new();
        for row in place.rows {
            let button = BUTTONS.iter().find(|(command, _)| *command == row.command);
            if let Some(&(command, letter)) = button.filter(|_| deletes) {
                buttons.push(action(lab(letter, row.label), command, true));
                continue;
            }
            if row.line_before {
                entries.push(MenuEntry::Separator);
            }
            // The letters were given out among these rows, each to one (`assign_access`).
            let letter = row.access;
            let mut entry = if row.command == MenuCommand::MoreOptions {
                more_options()
            } else {
                entry_of(row)
            };
            if let MenuEntry::Item(MenuItem { access, .. }) | MenuEntry::Submenu { access, .. } =
                &mut entry
            {
                *access = letter;
            }
            entries.push(entry);
        }
        if !buttons.is_empty() {
            entries.extend([MenuEntry::Separator, MenuEntry::Actions(buttons)]);
        }
        let targets = vec![(place.path, place.folder)];
        add_custom_rows(&mut entries, self.custom_rows(&targets, cx), None);
        let entries = as_set(entries, place.extended, place.keeps, cx);
        let entries = self.without_empty_more_options(entries, &targets);
        let mut menu = ContextMenu::new(place.position, entries, cx.focus_handle(), targets, None);
        menu.extended = place.extended;
        menu.covers = LEFT_OUT.to_vec();
        menu.run_by = RunBy::Window;
        menu.back = place.back;
        menu.cues = Cues::opened(place.by_key, false);
        self.add_windows_menu(&mut menu, cx);
        window.focus(&menu.focus, cx);
        self.show_menu(menu, window, cx);
    }

    /// Opens the menu of the items a page over this list shows.
    pub(crate) fn open_page_menu(
        &mut self,
        page: PageMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_early_menu();
        self.release_shell_menu();
        let entries = entries_of(page.rows);
        let focus = cx.focus_handle();
        let mut menu = ContextMenu::new(page.position, entries, focus, Vec::new(), None);
        menu.run_by = RunBy::Page(page.run);
        menu.back = Some(page.back);
        menu.cues = Cues::opened(page.by_key, false);
        window.focus(&menu.focus, cx);
        self.show_menu(menu, window, cx);
    }

    /// Closes the menu of a page's items, as the page is gone. The keyboard is where the page's
    /// closing put it.
    pub(crate) fn drop_page_menu(&mut self, cx: &mut Context<Self>) {
        if self.page_menu_open() {
            self.context_menu.open = None;
            cx.notify();
        }
    }

    /// Whether the menu of a page's items is open here.
    pub(crate) fn page_menu_open(&self) -> bool {
        let menu = self.context_menu.open.as_ref();
        menu.is_some_and(|menu| matches!(menu.run_by, RunBy::Page(_)))
    }

    /// Whether there is something to paste into the folder `dest` (a format check only), as
    /// `can_paste_here` says for the folder shown.
    pub(crate) fn can_paste_into(&self, dest: &Path) -> bool {
        let shell = &self.services.shell;
        match site_of(dest) {
            Site::Disk => shell.clipboard_can_paste(),
            // It can't be filled in with a picture or text; a device only where it takes files.
            Site::Server(_) => {
                let remotes = &self.services.remotes;
                let takes = crate::remote_shell::device_allows(remotes, dest)
                    .is_none_or(|allows| allows.create);
                takes && shell.clipboard_has_files()
            }
            Site::Archive(_) => self.fixed_archive(dest).is_none() && shell.clipboard_can_paste(),
            Site::Unknown => false,
        }
    }

    /// Puts the folder `path` on the clipboard to be moved, as Cut does for the selection.
    pub(crate) fn cut_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        let parent = parent.to_path_buf();
        let names = HashSet::from([Arc::from(name.to_string_lossy().as_ref())]);
        let files = ClipboardFiles {
            paths: vec![path],
            cut: true,
        };
        self.set_clipboard(files, parent, names, cx);
    }

    /// Renames the folder `path` to what was `typed` for it outside the list, by the operation the
    /// list's rename runs. The same name, or none, leaves it alone; one it can't have is refused,
    /// saying why.
    pub(crate) fn rename_folder(
        &mut self,
        path: &Path,
        typed: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), NameError> {
        if let Some(problem) = commit_problem(typed) {
            return Err(problem);
        }
        let new_name = typed.trim().to_owned();
        let same = path.file_name().is_some_and(|old| *old == *new_name);
        if !new_name.is_empty() && !same {
            let path = path.to_path_buf();
            let op = FileOp::Rename { path, new_name };
            self.run_op(op, OpFollowUp::default(), cx);
        }
        Ok(())
    }

    /// The submenu of the window's menu `serial`, if it is open.
    pub(crate) fn side_menu_open(&self, serial: u64) -> bool {
        self.side_menu().is_some_and(|side| side.serial == serial)
    }

    fn side_menu(&self) -> Option<&SideMenu> {
        self.context_menu.open.as_ref()?.side.as_ref()
    }

    /// Whether an open submenu of the window's menu has the keyboard.
    pub(crate) fn side_menu_has_keys(&self, window: &Window) -> bool {
        self.side_menu().is_some()
            && self
                .context_menu
                .open
                .as_ref()
                .is_some_and(|menu| menu.focus.is_focused(window))
    }

    /// Whether the submenu opened to the left of the window's menu.
    pub(crate) fn side_menu_opens_left(&self) -> bool {
        self.side_menu().is_some()
            && self
                .context_menu
                .open
                .as_ref()
                .and_then(|menu| menu.popups.get(1))
                .is_some_and(|popup| popup.state.opens_left())
    }

    /// What an open submenu of the window's menu keeps in the window (`render_context_menu`),
    /// drawn by the window beside its menu: this pane may be under a page.
    pub(crate) fn render_side_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.side_menu()?;
        self.render_menu_keys(cx)
    }

    /// The window's menu closed its submenu (another row, or the menu itself went).
    pub(crate) fn close_side_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.side_menu().is_some() {
            self.close_menu(window, cx);
        }
    }

    /// Left or Esc in the submenu's first level: back to the window's menu, which takes the
    /// keyboard. `false` elsewhere.
    pub(super) fn leave_side_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let first_level = self
            .context_menu
            .open
            .as_ref()
            .is_some_and(|menu| menu.open.len() == 1);
        let Some(side) = self.side_menu().filter(|_| first_level) else {
            return false;
        };
        side.back.set(true);
        self.close_menu(window, cx);
        true
    }

    /// The keyboard leaves `menu`: to the window's menu for a submenu of it and to where it was
    /// before the menu of a place (unless something else took it meanwhile), else to the file
    /// list.
    pub(super) fn give_back_keys(
        &self,
        menu: &ContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let side = menu.side.as_ref().map(|side| &side.focus);
        match side.or(menu.back.as_ref()) {
            Some(back) if menu.focus.is_focused(window) => window.focus(back, cx),
            Some(_) => {}
            None => window.focus(&self.list_focus, cx),
        }
    }

    /// A row the window runs was picked.
    pub(super) fn run_side_row(command: MenuCommand, cx: &mut Context<Self>) {
        cx.emit(ExplorerEvent::SideMenu(command));
    }
}
