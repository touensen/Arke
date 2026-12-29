// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What the window has the file list's menu draw (`explorer/menu/side.rs`): the menus of places,
//! and the submenus of the window's small menus ("Show hidden items ›" and "Add back default
//! folders ›").
//!
//! The menu of a folder, a drive or a file, wherever it is opened, is the list's menu with the
//! rows `folder_menu` or `file_menu` give, which the window runs, and their submenus ("Move to
//! group ›").
//!
//! The submenus open beside their row when the pointer rests on it, or with Right, Enter or a
//! click, so every submenu in Arke behaves alike. This keeps the two in step: which row's submenu
//! is open, and who closes whom.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{AnyElement, Bounds, Context, Entity, Pixels, Window};

use super::menu::{
    line_before, list_command, menu_access, menu_checked, menu_glyph, menu_place, place_entry,
};
use super::{SidebarAction, SidebarRow, row};
use crate::explorer::{Explorer, MenuCommand, PlaceMenu, SideMenu, SideRow};
use crate::settings::SettingsStore;
use crate::workspace::Workspace;
use crate::workspace::arrange::LayoutAction;

/// Hover delay before a submenu opens or closes, as the file list's menu has
/// (`explorer/menu/keys.rs`).
const SUBMENU_DELAY: std::time::Duration = std::time::Duration::from_millis(180);

/// Where the rows that open a submenu were drawn, in the menu's popup.
pub(super) type RowBounds = Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>;

/// The wait while the pointer rests on a row: for row `row`'s submenu to open, or (`None`) for the
/// one open to close. Dropped (so cancelled) when the pointer moves to another row.
pub(super) struct HoverWait {
    row: Option<usize>,
    _task: gpui::Task<()>,
}

/// The open submenu of the window's menu.
pub(in crate::workspace) struct SubMenu {
    /// The menu it belongs to: its popup's number.
    serial: u64,
    /// The row it is beside.
    from: usize,
    /// The pane that draws it.
    view: Entity<Explorer>,
    /// What its rows do, for the ones the window runs.
    actions: Vec<SidebarAction>,
    /// [`SideMenu::entered`].
    entered: Rc<Cell<bool>>,
    /// [`SideMenu::back`].
    back: Rc<Cell<bool>>,
}

/// The window's menu rows `rows` as the file list's menu draws them: each as the `command` it
/// stands for there, with the key or click `shortcut` gives it on its right.
fn side_rows(
    rows: &[SidebarRow],
    command: impl Fn(usize, &SidebarAction) -> MenuCommand,
    shortcut: impl Fn(&SidebarAction) -> Option<gpui::SharedString>,
) -> Vec<SideRow> {
    let access = menu_access(rows);
    rows.iter()
        .zip(access)
        .enumerate()
        .map(|(ix, ((label, action), access))| SideRow {
            label: label.clone(),
            command: command(ix, action),
            access,
            icon: menu_glyph(action),
            checked: menu_checked(action),
            danger: false,
            line_before: line_before(rows, ix),
            shortcut: shortcut(action),
            children: Vec::new(),
        })
        .collect()
}

/// Whether the menu `rows` has "Remove from favorites", as a favorite's does.
fn removes_favorite(rows: &[SidebarRow]) -> bool {
    rows.iter().any(|(label, action)| {
        matches!(
            action,
            SidebarAction::TogglePin(_) | SidebarAction::TogglePinFile(_)
        ) && *label == *t!("sidebar.remove_favorite")
    })
}

/// What row `ix` of a place's menu is to the file list's menus.
fn row_command(ix: usize, action: &SidebarAction) -> MenuCommand {
    list_command(action).unwrap_or_else(|| MenuCommand::Side(ix, place_entry(action)))
}

/// The open menu of a place, which the file list's menu draws (`open_folder_menu`).
pub(in crate::workspace) struct OpenPlaceMenu {
    /// The pane that draws it.
    view: Entity<Explorer>,
    /// What its rows do.
    actions: Vec<(MenuCommand, SidebarAction)>,
}

/// Whether a row opens a submenu (it has a chevron).
pub(super) const fn opens_submenu(action: &SidebarAction) -> bool {
    match action {
        SidebarAction::GroupsFor(_) => true,
        SidebarAction::Layout(layout) => layout.opens_list(),
        _ => false,
    }
}

impl Workspace {
    /// The row of the open menu whose submenu is open, and whether that opened to the left.
    pub(super) fn open_sub_menu_row(&self, cx: &gpui::App) -> Option<(usize, bool)> {
        let sub = self.sub_menu.as_ref()?;
        Some((sub.from, sub.view.read(cx).side_menu_opens_left()))
    }

    /// Whether the open submenu has the keyboard.
    pub(super) fn sub_menu_has_keys(&self, window: &Window, cx: &gpui::App) -> bool {
        self.sub_menu
            .as_ref()
            .is_some_and(|sub| sub.view.read(cx).side_menu_has_keys(window))
    }

    /// The pointer moved over row `ix` of the open menu: after a short wait its submenu opens, or
    /// another row's closes, as in the file list's menu.
    pub(super) fn hover_sub_menu(&mut self, ix: usize, window: &Window, cx: &mut Context<Self>) {
        let open = self.sub_menu.as_ref().map(|sub| {
            sub.entered.set(false);
            sub.from
        });
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        let want = menu
            .items
            .get(ix)
            .is_some_and(|(_, action)| opens_submenu(action))
            .then_some(ix);
        if want == open {
            menu.hover_wait = None;
            return;
        }
        if menu.hover_wait.as_ref().is_some_and(|w| w.row == want) {
            return;
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SUBMENU_DELAY).await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(menu) = this.menu.as_mut() else {
                    return;
                };
                menu.hover_wait = None;
                // On its way into the submenu the pointer crossed this row.
                if this.sub_menu.as_ref().is_some_and(|sub| sub.entered.get()) {
                    return;
                }
                match want {
                    Some(ix) => this.open_sub_menu(ix, false, window, cx),
                    None => this.close_sub_menu(window, cx),
                }
            });
        });
        menu.hover_wait = Some(HoverWait {
            row: want,
            _task: task,
        });
    }

    /// Opens the submenu of row `ix` of the open menu. `by_key`: with the keyboard, on its first
    /// row.
    pub(super) fn open_sub_menu(
        &mut self,
        ix: usize,
        by_key: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !by_key && self.sub_menu.as_ref().is_some_and(|sub| sub.from == ix) {
            return;
        }
        self.close_sub_menu(window, cx);
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        menu.hover_wait = None;
        let (Some((label, action)), Some(parent)) =
            (menu.items.get(ix).cloned(), menu.popup.state())
        else {
            return;
        };
        // The pointer's submenu leaves no row picked by the keys, as in the file list's menu.
        menu.highlighted = by_key.then_some(ix);
        let (serial, position) = (menu.popup.serial(), menu.position);
        let (rows, entered, back) = (Rc::downgrade(&menu.rows), Rc::default(), Rc::default());
        let side = SideMenu {
            serial,
            parent,
            row: Rc::new(move || rows.upgrade()?.borrow().get(&ix).copied()),
            focus: menu.focus.clone(),
            entered: Rc::clone(&entered),
            back: Rc::clone(&back),
        };
        if !opens_submenu(&action) {
            return;
        }
        let listed = self.listed_rows(&action, cx);
        // Each by its place: several may do the same to different things.
        let rows = side_rows(&listed, |ix, _| MenuCommand::Side(ix, None), |_| None);
        let actions = listed.into_iter().map(|(_, action)| action).collect();
        let view = self.active_view().clone();
        view.update(cx, |view, cx| {
            view.open_side_menu(side, label, rows, by_key, position, window, cx);
        });
        self.sub_menu = Some(SubMenu {
            serial,
            from: ix,
            view,
            actions,
            entered,
            back,
        });
        cx.notify();
    }

    /// Closes the open submenu; the menu it belongs to stays.
    pub(in crate::workspace) fn close_sub_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(sub) = self.sub_menu.take() {
            sub.view
                .update(cx, |view, cx| view.close_side_menu(window, cx));
            cx.notify();
        }
    }

    /// Before drawing: a menu that went takes its submenu along, and a submenu that closed by
    /// itself (a row of it ran, a press outside) its menu, unless it went back to it (Left, Esc).
    pub(super) fn sync_sub_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sub) = &self.sub_menu else {
            return;
        };
        let parent = (self.menu.as_ref()).is_some_and(|menu| menu.popup.serial() == sub.serial);
        if !parent {
            self.close_sub_menu(window, cx);
            return;
        }
        if sub.view.read(cx).side_menu_open(sub.serial) {
            return;
        }
        let (from, back) = (sub.from, sub.back.get());
        self.sub_menu = None;
        if back {
            if let Some(menu) = self.menu.as_mut() {
                menu.highlighted = Some(from);
                menu.cues.pressed();
            }
        } else {
            self.menu = None;
        }
    }

    /// What the open submenu keeps in the window: its keys and what a screen reader is told.
    pub(super) fn render_sub_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let view = self.sub_menu.as_ref()?.view.clone();
        view.update(cx, crate::explorer::Explorer::render_side_menu)
    }

    /// Opens `items` at `position`: the menu of a place ([`menu_place`]) as the file list opens
    /// its own (`explorer/menu/side.rs`), so Settings › Context menu, Shift and the pinned
    /// commands do the same in it (#885, #1535, #1538); any other menu as the window's small one.
    /// `by_key`: opened from the keyboard (where Shift is part of Shift+F10, not a request for the
    /// whole menu).
    pub(in crate::workspace) fn open_folder_menu(
        &mut self,
        position: gpui::Point<Pixels>,
        items: Vec<SidebarRow>,
        by_key: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((path, folder)) = menu_place(&items) else {
            self.open_sidebar_menu(position, items, cx);
            if by_key {
                self.show_menu_cues();
            }
            return;
        };
        let keeps = removes_favorite(&items).then_some("pin");
        let mut rows = side_rows(&items, row_command, |action| self.menu_shortcut(action, cx));
        let mut actions: Vec<(MenuCommand, SidebarAction)> = items
            .into_iter()
            .enumerate()
            .map(|(ix, (_, action))| (row_command(ix, &action), action))
            .collect();
        // The rows of its submenus, told apart by the places after the menu's own.
        for (ix, row) in rows.iter_mut().enumerate() {
            if !opens_submenu(&actions[ix].1) {
                continue;
            }
            let listed = self.listed_rows(&actions[ix].1, cx);
            let first = actions.len();
            let command = |ix| MenuCommand::Side(first + ix, None);
            row.children = side_rows(&listed, |ix, _| command(ix), |_| None);
            let picked = listed.into_iter().enumerate();
            actions.extend(picked.map(|(ix, (_, action))| (command(ix), action)));
        }
        self.close_sub_menu(window, cx);
        let place = PlaceMenu {
            path,
            folder,
            rows,
            extended: !by_key && window.modifiers().shift,
            keeps,
            by_key,
            position,
            back: self.keys_before_menu(window, cx),
        };
        self.menu = None;
        let view = self.active_view().clone();
        view.update(cx, |view, cx| view.open_place_menu(place, window, cx));
        self.place_menu = Some(OpenPlaceMenu { view, actions });
        cx.stop_propagation();
        cx.notify();
    }

    /// What the open menu of a place, or of the Recycle Bin page's items, keeps in the window: its
    /// keys and what a screen reader is told. A place's is forgotten once it closed.
    pub(in crate::workspace) fn render_place_menu(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let open = |view: &Entity<Explorer>| view.read(cx).window_menu_open();
        self.place_menu.take_if(|menu| !open(&menu.view));
        let view = match &self.place_menu {
            Some(menu) => menu.view.clone(),
            None => self.recycle_menu_list(cx)?,
        };
        view.update(cx, Explorer::render_window_menu)
    }

    /// A row of the window's was picked in `view`'s menu: of the menu of a place, or of the
    /// submenu of one of the window's small menus.
    pub(in crate::workspace) fn run_side_menu_row(
        &mut self,
        view: &Entity<Explorer>,
        command: MenuCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picked = if let Some(place) = self.place_menu.take_if(|menu| menu.view == *view) {
            // Delete picked with Shift held, as in the list's menu.
            let for_good = command == MenuCommand::DeleteForever;
            let command = if for_good {
                MenuCommand::Delete
            } else {
                command
            };
            let mut rows = place.actions.into_iter();
            let mut picked = rows.find(|(row, _)| *row == command);
            if let Some((_, SidebarAction::DeleteFolder { forever, .. })) = &mut picked {
                *forever = for_good;
            }
            picked.map(|(_, action)| action)
        } else if let MenuCommand::Side(ix, _) = command {
            (self.sub_menu.take()).and_then(|sub| sub.actions.get(ix).cloned())
        } else {
            None
        };
        if let Some(action) = picked {
            self.run_sidebar_action(action, window, cx);
        }
    }

    /// What a row that opens a submenu lists in it: the hidden items of an area, or the default
    /// folders that aren't favorites now, where picking one puts it back; or the groups a favorite
    /// can go to.
    fn listed_rows(&self, action: &SidebarAction, cx: &gpui::App) -> Vec<SidebarRow> {
        let Some(store) = SettingsStore::try_global(cx) else {
            return Vec::new();
        };
        let settings = &store.read(cx).settings;
        let named = |name: String, action| row(std::borrow::Cow::Owned(name), action);
        match action {
            // "Move to group ›" (#1272).
            SidebarAction::GroupsFor(path) => super::groups::group_rows(path, settings),
            SidebarAction::Layout(LayoutAction::Hidden(area)) => {
                let mut rows: Vec<SidebarRow> = crate::layout::hidden_items(*area, settings)
                    .into_iter()
                    .map(|item| row(item.name(), SidebarAction::Layout(LayoutAction::Show(item))))
                    .collect();
                // The places taken off the sidebar one by one (#670), named as the sidebar names
                // them, after its sections.
                if *area == crate::layout::Area::Sidebar {
                    let places = &self.active_view().read(cx).places;
                    rows.extend(settings.hidden_places.iter().map(|path: &PathBuf| {
                        let name = places.iter().find(|p| p.path == *path).map_or_else(
                            || super::display_name(path),
                            |p| crate::place_names::place_label(&settings.place_names, p),
                        );
                        let show = LayoutAction::ShowPlace(path.clone());
                        named(name, SidebarAction::Layout(show))
                    }));
                }
                rows
            }
            // "Add back default folders ›" (#1081).
            SidebarAction::Layout(LayoutAction::DefaultFolders) => {
                crate::quick_access::default_folders_missing(settings, cx)
                    .into_iter()
                    .map(|place| {
                        let name = crate::place_names::place_label(&settings.place_names, &place);
                        named(name, SidebarAction::TogglePin(place.path))
                    })
                    .collect()
            }
            _ => Vec::new(),
        }
    }
}
