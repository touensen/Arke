// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Opening a menu and what it holds: the menu of the items or the folder, as set in Settings ›
//! Context menu, and the path bar's, the column header's and the drop menu.

use std::path::PathBuf;
use std::time::Duration;

use arke_core::archive::{archive_kind, folder_name_for};
use arke_core::path::shown_name;
use arke_remote::mtp::Access;
use gpui::{App, Context, MouseDownEvent, Pixels, Point, Window, point};
use rust_i18n::t;

use super::access::{Cues, add_rows, own_access};
use super::archive::{is_archive, zip_stem_for_targets};
use super::new_types::{NewList, new_rows};
use super::tags::add_tags_row;
use super::{
    ContextMenu, EarlyMenu, KEYED, Label, MenuCommand, MenuEntry, MenuItem, OpenContextMenu,
    OpenExtendedContextMenu, OpenWithApp, ShellMenuEvent, action, checked_item, checked_item_if,
    decorate, glyph_for, item, item_if, lab, lab_with, open_with_list, placeholder, text_row,
};
use crate::assets::Icon;
use crate::explorer::drop_policy::{Choice, Offers, Transfer};
use crate::explorer::enter::{as_folder, is_shortcut_file};
use crate::explorer::{Explorer, PendingDrop, ViewMode};
use crate::settings::SettingsStore;

/// An early menu older than this isn't shown: the press was let go somewhere unheard of.
const EARLY_MENU_FOR: Duration = Duration::from_secs(3);

impl Explorer {
    /// Right-click on an item: if it isn't selected, select only it (like Explorer), then open the
    /// menu.
    pub(crate) fn on_row_right_down(
        &mut self,
        ix: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        // Lets go of the tag the pointer carries, and nothing else.
        if self.renaming.is_some() || self.stop_sticking(cx) {
            return;
        }
        window.focus(&self.list_focus, cx);
        // This press decides what the menu is for; a pending point-to-select must not (#935).
        self.press.hover_pick = None;
        if self.search.mode {
            self.search_right_press(ix);
        } else if let Some(view) = self.view()
            && let Some(entry) = view.get(ix)
        {
            if !self.selection.contains(&entry.name) {
                self.selection.select_only(&view, ix);
            }
            self.cursor = Some(ix);
        }
        // The menu opens on release (`right_press_released`), so the press can still become a
        // right-button drag. It is made now, so what it reads from Windows is under way (#278).
        self.note_right_press(event.position, cx);
        if !self.search.mode {
            self.make_early_menu(event.modifiers.shift, cx);
        }
    }

    /// Right-click on empty space: clear the selection and show the folder menu.
    pub(crate) fn on_list_right_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.renaming.is_some() || self.stop_sticking(cx) || self.model.is_none() {
            return;
        }
        self.press.hover_pick = None;
        if !self.search.mode {
            self.selection.clear();
            self.drop_level_pick();
        }
        self.open_context_menu(event.position, window, cx);
        // The list is focusable. Without this GPUI hands focus back to the list afterwards and the
        // menu
        // never sees Esc or arrow keys.
        window.prevent_default();
    }

    /// Shift+F10 or the Menu key: opens the menu from the keyboard, a third of the way down the
    /// list. Shift+F10's Shift is part of the key, so the menu is the plain one, as in File
    /// Explorer (M-3).
    pub(in crate::explorer) fn open_context_menu_action(
        &mut self,
        _: &OpenContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_menu_from_keyboard(false, window, cx);
    }

    /// Shift+Menu: the extended menu from the keyboard, as a right click with Shift held.
    pub(in crate::explorer) fn open_extended_context_menu_action(
        &mut self,
        _: &OpenExtendedContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_menu_from_keyboard(true, window, cx);
    }

    fn open_menu_from_keyboard(
        &mut self,
        extended: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let size = window.viewport_size();
        let at = point(size.width / 2., size.height / 3.);
        self.open_context_menu_with(at, extended, window, cx);
        // Opened from the keyboard: the access keys are underlined from the start.
        if let Some(menu) = self.context_menu.open.as_mut() {
            menu.cues = Cues::opened(true, menu.cues.shown());
        }
    }

    /// For targets in cloud folders like OneDrive: whether all are "Always keep on this device".
    /// `None` if any isn't in a cloud folder, for search results, or on a Windows without the
    /// Cloud Files API (`cldapi.dll`).
    pub(super) fn cloud_state(&self, targets: &[(PathBuf, bool)]) -> Option<bool> {
        if self.search.mode
            || targets.is_empty()
            || !crate::platform::sys::cloud_files_available()
            || !targets.iter().all(|(p, _)| self.in_cloud(p))
        {
            return None;
        }
        if let Some((_, picked)) = self.level_pick() {
            return Some(picked.is_cloud_pinned());
        }
        let view = self.view()?;
        Some(
            view.iter()
                .filter(|e| self.selection.contains(&e.name))
                .all(arke_core::Entry::is_cloud_pinned),
        )
    }

    pub(in crate::explorer) fn menu_targets(&self) -> Vec<(PathBuf, bool)> {
        if self.search.mode {
            return self.selected_hit_items();
        }
        if let Some(picked) = self.level_pick_item() {
            return vec![picked];
        }
        let (Some(model), Some(view)) = (self.model.as_ref(), self.view()) else {
            return Vec::new();
        };
        view.iter()
            .filter(|e| self.selection.contains(&e.name))
            .map(|e| (model.path.join(&*e.name), e.is_dir_like()))
            .collect()
    }

    /// Opens the menu at `position`; with Shift held, the extended one (Windows' Shift-only
    /// commands under "More options", #272).
    pub(crate) fn open_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let extended = window.modifiers().shift;
        self.open_context_menu_with(position, extended, window, cx);
    }

    fn open_context_menu_with(
        &mut self,
        position: Point<Pixels>,
        extended: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets = self.menu_targets();
        // Beside its items the shelf's list has no folder to offer anything for.
        if targets.is_empty() && self.shows_shelf() {
            return;
        }
        let (mut menu, early_events) = match self.context_menu.early.take() {
            Some(early)
                if early.menu.targets == targets
                    && early.menu.extended == extended
                    && early.made.elapsed() < EARLY_MENU_FOR =>
            {
                (early.menu, early.events)
            }
            other => {
                if let Some(early) = other {
                    self.drop_early_menu(early);
                }
                (self.make_context_menu(position, extended, cx), Vec::new())
            }
        };
        menu.position = position;
        window.focus(&menu.focus, cx);
        self.release_shell_menu();
        self.show_menu(menu, window, cx);
        // What came back while the button was down.
        for event in early_events {
            self.handle_shell_menu_event(event, cx);
        }
    }

    /// A right press on items: makes their menu now, reading the Windows menu while the button
    /// is down, to show on release (`open_context_menu`). Replaces one made before.
    pub(in crate::explorer) fn make_early_menu(&mut self, shift: bool, cx: &mut Context<Self>) {
        if let Some(early) = self.context_menu.early.take() {
            self.drop_early_menu(early);
        }
        if !self.services.shell.shell_menu_prefetch() {
            return;
        }
        let menu = self.make_context_menu(Point::default(), shift, cx);
        if menu.shell_request.is_some() {
            self.context_menu.early = Some(EarlyMenu {
                menu,
                events: Vec::new(),
                made: std::time::Instant::now(),
            });
        }
    }

    /// The right press became a drag, or went away: its early menu isn't shown, and the Windows
    /// menus read for it are let go.
    pub(in crate::explorer) fn cancel_early_menu(&mut self) {
        if let Some(early) = self.context_menu.early.take() {
            self.drop_early_menu(early);
        }
    }

    fn drop_early_menu(&self, early: EarlyMenu) {
        let shell = &self.services.shell;
        for event in early.events {
            match event {
                ShellMenuEvent::Whole {
                    result: Ok(menu), ..
                }
                | ShellMenuEvent::Part {
                    result: Ok((menu, _)),
                    ..
                }
                | ShellMenuEvent::Packaged {
                    result: Ok((menu, _)),
                    ..
                } => shell.release_shell_menu(menu.session),
                _ => {}
            }
        }
    }

    /// What comes back for an early menu (`make_early_menu`) waits for it to show.
    pub(super) fn keep_for_early_menu(&mut self, event: ShellMenuEvent) -> Option<ShellMenuEvent> {
        match self.context_menu.early.as_mut() {
            Some(early) if early.wants(&event) => {
                early.events.push(event);
                None
            }
            _ => Some(event),
        }
    }

    /// The menu for the selected items (or the folder background), with its Windows menu and
    /// pinned commands' sources asked for.
    fn make_context_menu(
        &mut self,
        position: Point<Pixels>,
        extended: bool,
        cx: &mut Context<Self>,
    ) -> ContextMenu {
        // The menu's timeline starts here: what it takes to make it counts too (#1945).
        let asked = std::time::Instant::now();
        let targets = self.menu_targets();
        let pinned = {
            let store = SettingsStore::global(cx);
            let settings = &store.read(cx).settings;
            match targets.first() {
                Some((path, _)) => settings.is_pinned(path, &self.places),
                None => self
                    .current_path()
                    .is_some_and(|p| settings.is_pinned(p, &self.places)),
            }
        };
        // Background menu: "Undo <operation>" names the operation it would undo.
        let undo = crate::explorer::UndoHistory::last(cx)
            .map(|e| t!("menu.undo_op", op = t!(e.verb)).into_owned());
        let redo = crate::explorer::RedoStack::last(cx)
            .map(|e| t!("menu.redo_op", op = t!(e.verb)).into_owned());
        let apps = open_with_list(&SettingsStore::global(cx).read(cx).settings);
        let cloud = self.cloud_state(&targets);
        // A single folder can be added to or removed from whole-PC search (network: add, local:
        // exclude).
        let net_search = match targets.as_slice() {
            [(path, true)] => {
                let store = SettingsStore::global(cx).read(cx);
                let st = &store.settings;
                if crate::global_search::is_network_path(path) {
                    let shares = store.state.get().net_places.clone();
                    Some(crate::global_search::is_searched(st, &shares, path))
                } else {
                    crate::global_search::local_search_state(st, path)
                }
            }
            _ => None,
        };
        // A folder's "New" lists the file types read last (#735), never waiting for a read.
        let new_list = targets.is_empty().then(|| self.new_list(cx));
        let mut entries = self.build_menu(
            &targets,
            pinned,
            (undo, redo),
            &apps,
            net_search,
            new_list.as_ref(),
        );
        if let Some(kept) = cloud {
            add_cloud_items(&mut entries, kept);
        }
        let tags = add_tags_row(&mut entries, &targets, cx);
        add_custom_rows(&mut entries, self.custom_rows(&targets, cx), KEYED);
        let entries = as_set(entries, extended, None, cx);
        let place = targets
            .first()
            .map_or_else(|| self.display_path(), |(p, _)| Some(p.as_path()));
        let off_disk = place.is_some_and(arke_core::site::off_disk);
        let mut entries = if place.is_some_and(arke_core::archive_path::in_archive) {
            let fixed = place.is_some_and(|place| self.fixed_archive(place).is_some());
            archive_menu(entries, fixed)
        } else if off_disk {
            let remotes = &self.services.remotes;
            let allows = place.and_then(|place| crate::remote_shell::device_allows(remotes, place));
            phone_menu(remote_menu(entries), allows)
        } else {
            self.without_empty_more_options(entries, &targets)
        };
        // Opened from the pane row's "⋯" with Sort folded into it (#474): its choices come along.
        // The background menu has them anyway.
        // The background menu has "Sort by" anyway, and while searching there is no Sort.
        let from_more = std::mem::take(&mut self.row_fold.menu_from_more);
        let row = self.row_fold.row.filter(|_| from_more);
        // "New folder" folded in with a selection (#2385): the selection's menu has none.
        if row.is_some_and(|row| self.new_folder_folded(&row)) && !targets.is_empty() {
            let new_folder = item(
                lab("new_folder", t!("ctx.new_folder")),
                KEYED,
                MenuCommand::NewFolder,
            );
            add_rows(&mut entries, vec![MenuEntry::Separator, new_folder]);
        }
        if row.is_some_and(|row| row.sort_folded()) && !self.search.mode && !targets.is_empty() {
            add_rows(
                &mut entries,
                vec![MenuEntry::Separator, self.sort_submenu()],
            );
        }
        // With synchronized browsing and compare folded into it: they come along, checked while
        // on, as the buttons show them (#474).
        if row.is_some_and(|row| row.toggles_folded()) && self.pane.pair_toggles {
            add_rows(&mut entries, self.dual_toggle_items());
        }
        let mut menu = ContextMenu::new(position, entries, cx.focus_handle(), targets, Some(&**cx));
        menu.timeline.made = asked;
        menu.mark("Arke's rows built");
        // Shift held, as File Explorer: the Windows menu includes commands registered to show
        // only then (#272).
        menu.extended = extended;
        // A server's "New" and a zip's have Arke's own rows only, and keep them.
        menu.new_list = new_list.filter(|_| !off_disk);
        menu.tags = tags;
        self.add_windows_menu(&mut menu, cx);
        menu.mark("made");
        menu
    }

    /// Asks for the Windows menu of `menu`'s items, where it has "More options", and for its
    /// pinned commands' sources: every menu of a folder or a file goes through here, the ones
    /// outside the file list too (`side.rs`).
    pub(super) fn add_windows_menu(&self, menu: &mut ContextMenu, cx: &mut Context<Self>) {
        menu.shell_slot = menu
            .entries
            .iter()
            .position(|e| matches!(e, MenuEntry::Submenu { shell: true, .. }));
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let plan = crate::menu_layout::plan(
            &settings.menu_layout,
            &crate::custom_commands::keys(&settings.commands),
            &settings.menu_pinned,
        );
        // Known as the menu opens, so the names under the icons never go while it is open (#2350).
        menu.icons_only = plan.as_ref().is_some_and(|plan| {
            let hidden = &settings.menu_hidden;
            !plan.names_buttons(if menu.extended { &[] } else { hidden })
        });
        // The pinned commands go where the layout puts them among Arke's rows (#1431).
        if menu.shell_slot.is_some() {
            // With Shift held what was turned off is there, as Arke's rows are (`as_set`).
            if !menu.extended {
                let hidden = &settings.menu_hidden;
                let names = (hidden.iter()).filter_map(|key| crate::menu_layout::item_of(key));
                menu.hidden_items = names.map(str::to_owned).collect();
                // What is in a submenu that is turned off is, too.
                let pins = plan.iter().flat_map(|plan| {
                    let is_off = |place| {
                        let submenu = plan.submenu_at(place);
                        submenu.is_some_and(|s| hidden.iter().any(|key| key == s.key))
                    };
                    plan.pins().iter().filter(move |(_, place)| is_off(*place))
                });
                (menu.hidden_items).extend(pins.map(|(key, _)| key.clone()));
            }
            menu.pin_rows = super::submenus::PinRows::new(plan);
            menu.pin_verbs.clone_from(&settings.menu_pin_verbs);
        }
        // The items of "More options" in the main menu, asked for as the menu opens whatever the
        // prefetch setting says: there is no submenu to open them from. Empty rows hold their
        // place until they are read. With Shift held it is always so, as File Explorer shows its
        // whole menu at once (#885).
        let expand = menu.shell_slot.is_some()
            && (menu.extended || {
                let settings = &SettingsStore::global(cx).read(cx).settings;
                settings.expand_more_options
            });
        if expand {
            let settings = &SettingsStore::global(cx).read(cx).settings;
            let rows = settings
                .more_options_rows
                .get(menu.target_kind())
                .map_or(0, |n| usize::try_from(*n).unwrap_or(0));
            let tip = !settings.pin_hint_seen;
            menu.expand(rows, tip);
        }
        if menu.shell_slot.is_some() && (expand || self.services.shell.shell_menu_prefetch()) {
            self.request_shell_menu(menu);
            if let Some(request) = menu.shell_request {
                self.request_menu_parts(menu, request, cx);
            }
            if menu.expanded && menu.recalled() {
                // The items as they were the last time, without the ones pinned to the top.
                let settings = &SettingsStore::global(cx).read(cx).settings;
                menu.sync_pinned(&settings.menu_pinned);
            }
            // Not asked for after all (nothing to ask about): no rows held.
            menu.refresh_inline();
        }
        // The buttons of pinned commands are there from the start, read or not, so that the icon
        // row doesn't move (#2350).
        let settings = &SettingsStore::global(cx).read(cx).settings;
        menu.absent = super::parts::absent_pins(settings);
        menu.sync_pin_buttons(&settings.menu_pinned);
    }

    /// `entries` without "More options" when the system can have nothing for it: on Linux, when
    /// no other file manager's actions that apply to `targets` (or the folder) are installed.
    pub(super) fn without_empty_more_options(
        &self,
        mut entries: Vec<MenuEntry>,
        targets: &[(PathBuf, bool)],
    ) -> Vec<MenuEntry> {
        let background = targets.is_empty();
        let asked: Vec<(PathBuf, bool)> = if background {
            self.current_path()
                .map(|p| (p.to_path_buf(), true))
                .into_iter()
                .collect()
        } else {
            targets.to_vec()
        };
        if self.services.shell.has_shell_menu(&asked, background) {
            return entries;
        }
        entries.retain(|e| !matches!(e, MenuEntry::Submenu { shell: true, .. }));
        hide_entries(entries, &[])
    }

    /// Shows `menu`, opened in `window`: its levels open in windows of their own owned by it
    /// (`render_context_menu`). Like a Windows menu, it closes when `window` stops being the active
    /// window (a click in another program, on the taskbar, Alt+Tab) or moves.
    pub(super) fn show_menu(
        &mut self,
        mut menu: ContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        menu.owner = Some(window.window_handle());
        menu.mark(super::SHOWN);
        // Asked once, as the menu opens.
        if crate::platform::sys::keyboard_cues_always() {
            menu.cues.pressed();
        }
        menu.at = crate::popup::to_screen(window, menu.position);
        menu.watch = crate::popup::close_with_window(window, cx, Self::close_menu);
        menu.watch.push(Self::hold_menu_keys(cx));
        self.context_menu.open = Some(menu);
        // Icons of the apps added in Settings come in after the menu is shown.
        self.request_added_app_icons(cx);
        cx.notify();
    }

    /// Background menu "View" submenu: the layouts, the current one checked, as in Explorer's and
    /// Files' menus.
    fn view_submenu(&self) -> MenuEntry {
        use MenuCommand as C;
        let mode = self.view_mode;
        let label = t!("menu.view");
        let access = own_access("view", &label, None);
        MenuEntry::Submenu {
            label: label.into(),
            access,
            enabled: true,
            icon: None,
            glyph: None,
            children: vec![
                checked_item(
                    lab("view_details", t!("menu.view_details")),
                    KEYED,
                    C::ViewDetails,
                    mode == ViewMode::Details,
                ),
                checked_item(
                    lab("view_list", t!("view.list")),
                    KEYED,
                    C::ViewList,
                    mode == ViewMode::List,
                ),
                checked_item(
                    lab("view_icons", t!("view.icons")),
                    None,
                    C::ViewIcons,
                    mode == ViewMode::Icons,
                ),
                checked_item(
                    lab("view_columns", t!("settings.view_columns")),
                    None,
                    C::ViewColumns,
                    mode == ViewMode::Columns,
                ),
                checked_item(
                    lab("view_photos", t!("view.photos")),
                    KEYED,
                    C::ViewPhotos,
                    mode == ViewMode::Photos,
                ),
            ],
            shell: false,
            lazy: None,
            key: Some("view"),
            pin: None,
        }
    }

    /// Split view's synchronized browsing and compare as menu rows, checked while on, after a
    /// separator. A pinned tab has no synchronized browsing.
    fn dual_toggle_items(&self) -> Vec<MenuEntry> {
        use MenuCommand as C;
        let mut items = vec![MenuEntry::Separator];
        if self.pane.syncable {
            items.push(checked_item(
                lab("sync", t!("compare.sync_tip")),
                KEYED,
                C::ToggleSync,
                self.pane.synced,
            ));
        }
        items.push(checked_item(
            lab("compare", t!("compare.compare_tip")),
            KEYED,
            C::ToggleCompare,
            self.pane.comparing,
        ));
        decorate(&mut items);
        items
    }

    /// "New": a folder and a file, as in Windows' own New submenu, instead of two rows of their
    /// own (#190). Its rows keep their shortcuts and the keyboard goes in with Right.
    fn new_submenu(mut children: Vec<MenuEntry>) -> MenuEntry {
        decorate(&mut children);
        let label = t!("menu.new");
        let access = own_access("new", &label, None);
        MenuEntry::Submenu {
            label: label.into(),
            access,
            enabled: true,
            icon: None,
            glyph: Some(Icon::Plus),
            children,
            shell: false,
            lazy: None,
            key: Some("new"),
            pin: None,
        }
    }

    /// Background menu "Sort by": the Sort button's choices (#179), so Icons and Columns, which
    /// have no headers, can be sorted from here too.
    fn sort_submenu(&self) -> MenuEntry {
        use MenuCommand as C;
        let sort = self.sort;
        let mut children: Vec<MenuEntry> = self
            .sort_columns()
            .into_iter()
            .map(|column| {
                checked_item(
                    crate::explorer::sortopts::column_label(column),
                    None,
                    C::SortBy(column),
                    sort.column == column,
                )
            })
            .collect();
        children.extend([
            MenuEntry::Separator,
            checked_item(
                lab("asc", t!("settings.ascending")),
                None,
                C::SortDirection(true),
                sort.ascending,
            ),
            checked_item(
                lab("desc", t!("settings.descending")),
                None,
                C::SortDirection(false),
                !sort.ascending,
            ),
            MenuEntry::Separator,
        ]);
        // Where folders go, for this folder (#309).
        let order = self.folder_order();
        children.extend(crate::explorer::sortopts::folder_orders().into_iter().map(
            |(value, label)| checked_item(label, None, C::FolderOrder(value), order == value),
        ));
        children.extend([MenuEntry::Separator, self.group_submenu()]);
        let label = t!("settings.sort_by");
        let access = own_access("sort_by", &label, None);
        MenuEntry::Submenu {
            label: label.into(),
            access,
            enabled: true,
            icon: None,
            glyph: Some(Icon::Sort),
            children,
            shell: false,
            lazy: None,
            // No entry of its own in Settings › Context menu: it is shown or hidden with View,
            // whose switch covers "Sort by" (#1372).
            key: Some("view"),
            pin: None,
        }
    }

    /// "Group by" (#402), under "Sort by" and on a group's header: not grouped, by the sort's
    /// column, or by another; and folders as a group of their own (#995). For this folder.
    fn group_submenu(&self) -> MenuEntry {
        use MenuCommand as C;
        let grouping = self.group_choice();
        let mut children = vec![
            checked_item(t!("menu.group_none"), None, C::GroupOff, !grouping.on),
            checked_item(
                t!("menu.group_same_as_sort"),
                None,
                C::GroupBy(None),
                grouping.on && grouping.by.is_none(),
            ),
            MenuEntry::Separator,
        ];
        children.extend(self.sort_columns().into_iter().map(|column| {
            checked_item(
                crate::explorer::sortopts::column_label(column),
                None,
                C::GroupBy(Some(column)),
                grouping.on && grouping.by == Some(column),
            )
        }));
        children.extend([
            MenuEntry::Separator,
            // Greyed out where it changes nothing, as in the Sort panel and in Settings.
            checked_item_if(
                t!("menu.folders_own_group"),
                C::FoldersOwnGroup,
                grouping.folders_own,
                grouping.folders_own_counts(&self.sort),
            ),
        ]);
        MenuEntry::Submenu {
            label: t!("menu.group_by").into(),
            access: None,
            enabled: true,
            icon: None,
            glyph: None,
            children,
            shell: false,
            lazy: None,
            key: None,
            pin: None,
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "One section per menu kind (background, single, multi), listed top to bottom as on screen"
    )]
    fn build_menu(
        &self,
        targets: &[(PathBuf, bool)],
        pinned: bool,
        (undo, redo): (Option<String>, Option<String>),
        apps: &[OpenWithApp],
        net_search: Option<bool>,
        new_list: Option<&NewList>,
    ) -> Vec<MenuEntry> {
        use MenuCommand as C;
        if targets.is_empty() {
            // Folder, Shortcut and the file types programs register, as in File Explorer (#735).
            let none = NewList::default();
            let new = new_rows(new_list.unwrap_or(&none));
            let mut entries = vec![
                Self::new_submenu(new),
                item_if(
                    self.can_paste_here(),
                    lab("paste", t!("menu.paste")),
                    KEYED,
                    C::Paste,
                ),
            ];
            // Only while there is something to make shortcuts to: greyed out it would be in the
            // way the rest of the time.
            if self
                .current_path()
                .is_some_and(|dest| self.can_paste_shortcut(dest))
            {
                entries.push(item(
                    lab("paste_shortcut", t!("menu.paste_shortcut")),
                    KEYED,
                    C::PasteShortcut,
                ));
            }
            entries.extend([
                item_if(
                    undo.is_some(),
                    lab(
                        if undo.is_some() { "undo_op" } else { "undo" },
                        undo.unwrap_or_else(|| t!("menu.undo").into_owned()),
                    ),
                    KEYED,
                    C::Undo,
                ),
                MenuEntry::Separator,
                // Icon size, grouping and the other view switches are in the view options flyout.
                self.view_submenu(),
            ]);
            // Search results keep their own order (relevance, or their headers).
            if !self.search.mode {
                entries.push(self.sort_submenu());
            }
            entries.extend([
                item(lab("refresh", t!("menu.refresh")), KEYED, C::Refresh),
                MenuEntry::Separator,
            ]);
            // In an archive: all of it, beside the archive, as File Explorer's "Extract all".
            if let Some(archive) = self.archive_to_extract() {
                let folder = menu_name(&folder_name_for(&shown_name(&archive)));
                let label = t!("menu.extract_to", name = folder);
                entries.push(item(label, None, C::ExtractAll));
                entries.push(MenuEntry::Separator);
            }
            entries.extend([
                item(lab("copy_path", t!("menu.copy_path")), None, C::CopyPath),
                item(
                    lab("open_explorer", super::open_in_file_manager_label()),
                    None,
                    C::RevealInExplorer,
                ),
                item(
                    lab("terminal", t!("menu.open_terminal")),
                    None,
                    C::OpenTerminal,
                ),
                MenuEntry::Separator,
                item(pin_label(pinned), None, C::TogglePin),
                // The folder's own, as Alt+Enter with nothing selected; Windows' would open
                // Explorer's dialog from "Show more options" otherwise.
                item(lab("props", t!("menu.properties")), KEYED, C::Properties),
                MenuEntry::Separator,
                // Windows background menu: New (file types), Open in Terminal, third-party items.
                more_options(),
            ]);
            // Redo, right under Undo, only when there is something to redo.
            if let Some(label) = redo {
                let at = entries
                    .iter()
                    .position(|e| matches!(e, MenuEntry::Separator))
                    .unwrap_or(entries.len());
                entries.insert(at, item(lab("redo_op", label), KEYED, C::Redo));
            }
            return entries;
        }
        let single = targets.len() == 1;
        let (path, is_dir) = &targets[0];
        // Inside this folder, as at the top of VS Code's explorer menu. A server's shares are
        // only listed, so nothing can be made in `\\server` itself.
        let new_in = single && *is_dir && arke_core::net::bare_server(path).is_none();
        // One folder or several, without a file among them: what opens each on its own.
        let all_folders = targets.iter().all(|(_, dir)| *dir);
        let mut entries = vec![item(lab("open", t!("menu.open")), Some("Enter"), C::Open)];
        // Open may hand them to a program; this always goes in.
        if targets
            .iter()
            .all(|(path, dir)| !dir && as_folder(path).is_some())
        {
            entries.push(item(t!("menu.open_as_folder"), None, C::OpenAsFolder));
        }
        // A shortcut may lead to a folder; whether it does is read when it is picked, not while
        // the menu opens (#875).
        let folder_shortcut = single && !*is_dir && !self.search.mode && is_shortcut_file(path);
        if all_folders || folder_shortcut {
            entries.push(item(
                lab("open_tab", t!("menu.open_in_new_tab")),
                KEYED,
                C::OpenInNewTab,
            ));
        }
        if single && *is_dir {
            entries.push(MenuEntry::Separator);
            if new_in {
                // One click away here too (#190), above "New", which the keyboard has it in.
                entries.push(item(
                    lab("new_folder", t!("menu.new_folder")),
                    None,
                    C::NewFolderIn,
                ));
                entries.push(Self::new_submenu(vec![
                    item(
                        lab("new_file_in", t!("menu.new_file_in")),
                        None,
                        C::NewFileIn,
                    ),
                    item(
                        lab("new_folder_in", t!("menu.new_folder_in")),
                        None,
                        C::NewFolderIn,
                    ),
                ]));
            }
            entries.push(item(
                lab("search_folder", t!("menu.search_in_folder")),
                None,
                C::SearchInFolder,
            ));
            entries.push(MenuEntry::Separator);
            entries.push(item(pin_label(pinned), None, C::TogglePin));
            // Network folders can be added to whole-PC search on their own, so large shares needn't
            // be indexed whole.
            if let Some(searched) = net_search {
                entries.push(item(
                    if searched {
                        t!("sidebar.unsearch_network")
                    } else {
                        t!("sidebar.search_network")
                    },
                    None,
                    C::ToggleSearchNetwork,
                ));
            }
            entries.push(item(
                lab("terminal", t!("menu.open_terminal")),
                None,
                C::OpenTerminal,
            ));
        }
        let name = path
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        if single && !*is_dir && archive_kind(&name).is_some() {
            entries.push(MenuEntry::Separator);
            let folder = menu_name(&folder_name_for(&name));
            entries.push(item(
                lab_with("extract_to", t!("menu.extract_to", name = folder), &folder),
                None,
                C::ExtractToFolder,
            ));
            entries.push(item(
                lab("extract_here", t!("menu.extract_here")),
                None,
                C::ExtractHere,
            ));
        } else if !single && targets.iter().all(|(path, dir)| !dir && is_archive(path)) {
            // Several archives: each into a folder of its own, one after another (#407).
            entries.push(MenuEntry::Separator);
            entries.push(item(
                lab("extract_each", t!("menu.extract_each")),
                None,
                C::ExtractToFolder,
            ));
            entries.push(item(
                lab("extract_here", t!("menu.extract_here")),
                None,
                C::ExtractHere,
            ));
        }
        if single && !*is_dir && is_backdrop_image(&name) {
            entries.push(MenuEntry::Separator);
            entries.push(item(
                lab("set_bg", t!("menu.set_background")),
                None,
                C::SetBackground,
            ));
        }
        // Settings backup. Whether it's really an Arke backup is checked in the background on
        // import.
        if single && !*is_dir && name.to_lowercase().ends_with(".json") {
            entries.push(MenuEntry::Separator);
            entries.push(item(
                lab("import", t!("menu.import_settings")),
                None,
                C::ImportSettings,
            ));
        }
        // Search results may span folders, so compress is only offered in the normal list.
        if !self.search.mode {
            entries.push(MenuEntry::Separator);
            let zip = menu_name(&format!(
                "{}.zip",
                zip_stem_for_targets(self.current_path(), targets)
            ));
            entries.push(item(
                lab_with("compress", t!("menu.compress", name = zip), &zip),
                None,
                C::Compress,
            ));
            entries.push(item(
                lab("move_new", t!("menu.move_to_new_folder")),
                None,
                C::MoveToNewFolder,
            ));
        }
        // Split view: Alt+C / Alt+M are hard to find from the keyboard alone.
        if self.pane.peer.is_some() {
            entries.push(MenuEntry::Separator);
            entries.push(item(t!("menu.copy_to_other_pane"), KEYED, C::CopyToPeer));
            entries.push(item(t!("menu.move_to_other_pane"), KEYED, C::MoveToPeer));
        }
        // An archive's contents, or a new one, straight into the other pane's folder (#1501).
        if self.peer_on_disk().is_some() {
            if targets.iter().all(|(path, dir)| !dir && is_archive(path)) {
                entries.push(item(
                    t!("menu.extract_to_other_pane"),
                    None,
                    C::ExtractToPeer,
                ));
            }
            if !self.search.mode {
                entries.push(item(
                    t!("menu.compress_to_other_pane"),
                    None,
                    C::CompressToPeer,
                ));
            }
        }
        entries.push(MenuEntry::Separator);
        if all_folders {
            entries.push(item(
                lab("new_window", t!("menu.open_new_window")),
                None,
                C::OpenInNewWindow,
            ));
        }
        if single && *is_dir {
            entries.push(item(t!("menu.open_in_split"), None, C::OpenInSplit));
        }
        // Into this folder, when the clipboard has something to paste (a format check only). It
        // has no key of its own on the right: Ctrl+V pastes into the folder shown (#1087).
        if new_in && self.can_paste_here() {
            entries.push(item(t!("menu.paste"), None, C::PasteInto));
        }
        // Apps the user added, single selection only: a folder's as rows of their own, a file's
        // in its "Open with" submenu (#821).
        if single && *is_dir {
            for (ix, app) in apps.iter().enumerate() {
                entries.push(item(
                    t!("menu.open_with", name = app.name.as_str()),
                    None,
                    C::OpenWith(ix),
                ));
            }
        }
        // Symlinks and junctions (files or folders): where they point.
        if single && self.target_is_link(path) {
            entries.push(item(
                lab("link", t!("menu.go_to_link_target")),
                None,
                C::GoToLinkTarget,
            ));
        }
        // A search result: the folder it is in, here (one hit) or in new tabs (#487, #695). It
        // stands for "Open file location" of shortcuts too, as in File Explorer's results.
        if self.search.mode {
            // Every folder opens beside the shelf's list, so there one row says it.
            if single && !self.shows_shelf() {
                entries.push(item(
                    t!("menu.open_file_location"),
                    None,
                    C::OpenHitLocation,
                ));
            }
            entries.push(item(
                t!("menu.open_file_location_new_tab"),
                None,
                C::OpenHitLocationInNewTab,
            ));
        }
        // Single file: "Open with", a submenu as in File Explorer (#821); shortcuts also get
        // "Open file location".
        if single && !*is_dir {
            if !self.search.mode && name.to_lowercase().ends_with(".lnk") {
                entries.push(item(
                    lab("file_location", t!("menu.open_file_location")),
                    None,
                    C::OpenFileLocation,
                ));
            }
            entries.push(super::open_with::open_with_submenu(apps));
            // A file can be a favorite too (#348), a row of the sidebar's list that opens it.
            entries.push(item(file_pin_label(pinned), None, C::TogglePin));
        }
        let on_shelf = self.shows_shelf();
        entries.push(if on_shelf {
            item(lab("shelf", t!("shelf.remove")), KEYED, C::TakeOffShelf)
        } else {
            item(lab("shelf", t!("menu.add_to_shelf")), KEYED, C::AddToShelf)
        });
        entries.push(item(
            lab("copy_path", t!("menu.copy_path")),
            None,
            C::CopyPath,
        ));
        // The tree names nested rows by their path below the folder shown.
        if self.tree_active() {
            entries.push(item(
                lab("copy_rel", t!("menu.copy_relative_path")),
                None,
                C::CopyRelativePath,
            ));
        }
        entries.extend([
            item(
                lab("reveal", super::reveal_in_file_manager_label()),
                None,
                C::RevealInExplorer,
            ),
            item(lab("props", t!("menu.properties")), KEYED, C::Properties),
            MenuEntry::Separator,
            more_options(),
            MenuEntry::Separator,
            MenuEntry::Actions(
                [
                    action(lab("cut", t!("menu.cut")), C::Cut, true),
                    action(lab("copy", t!("menu.copy")), C::Copy, true),
                    // Works on multiple items too: renames all selected to "name (1)",
                    // "name (2)", ...
                    action(lab("rename", t!("menu.rename")), C::Rename, true),
                ]
                .into_iter()
                // The shelf's list deletes nothing: Delete takes items off it.
                .chain(
                    (!on_shelf).then(|| action(lab("delete", t!("menu.delete")), C::Delete, true)),
                )
                .collect(),
            ),
        ]);
        entries
    }

    /// Right-click on the path bar: copy address, copy as path, edit address, clear history (like
    /// Explorer's address bar).
    pub(crate) fn open_path_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use MenuCommand as C;
        let Some(here) = self.current_path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let entries = vec![
            item(
                lab("copy_address", t!("menu.copy_address")),
                None,
                C::CopyAddress,
            ),
            item(
                lab("copy_as_path", t!("menu.copy_as_path")),
                KEYED,
                C::CopyPath,
            ),
            item(
                lab("edit_address", t!("menu.edit_address")),
                KEYED,
                C::EditAddress,
            ),
            MenuEntry::Separator,
            item(
                lab("clear_history", t!("menu.clear_history")),
                None,
                C::ClearHistory,
            ),
        ];
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.release_shell_menu();
        let menu = ContextMenu::new(position, entries, focus, vec![(here, true)], Some(&**cx));
        self.show_menu(menu, window, cx);
    }

    /// Right-click on the preview's text (#273): Copy (while some is selected) and Select all, as
    /// in a document viewer. Nothing in it edits.
    pub(crate) fn open_preview_text_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use MenuCommand as C;
        let selected = self.preview.read(cx).has_text_selection();
        let entries = vec![
            item_if(
                selected,
                lab("copy", t!("menu.copy")),
                Some("Ctrl+C"),
                C::CopyText,
            ),
            item(
                lab("select_all", t!("menu.select_all")),
                None,
                C::SelectAllText,
            ),
        ];
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.release_shell_menu();
        let menu = ContextMenu::new(position, entries, focus, Vec::new(), Some(&**cx));
        self.show_menu(menu, window, cx);
    }

    /// Whether the menu target `path` is a symlink or junction (from the listing, no I/O).
    fn target_is_link(&self, path: &std::path::Path) -> bool {
        if self.search.mode {
            return self
                .selected_hits()
                .iter()
                .any(|(at, hit)| at == path && hit.entry.is_link());
        }
        if let Some((_, picked)) = self.level_pick() {
            return picked.is_link();
        }
        let (Some(model), Some(name)) = (self.model.as_ref(), path.file_name()) else {
            return false;
        };
        model
            .index_of(&name.to_string_lossy())
            .and_then(|ix| model.entries.get(ix))
            .is_some_and(arke_core::Entry::is_link)
    }

    /// Right-click on the Details header: as File Explorer, sizing the column clicked or all of
    /// them to fit first (#1398), then every optional column with a check mark when shown (the
    /// folder's own columns, or the same switches as Settings), and putting the order back.
    pub(crate) fn open_header_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::prefs::Col;
        // Past the last column there is none to size: the item stays, greyed, as in Explorer.
        let clicked = self.header_column_at(position.x);
        let mut entries = vec![
            item_if(
                clicked.is_some(),
                lab("fit_col", t!("menu.fit_column")),
                None,
                MenuCommand::FitColumn(clicked.unwrap_or(Col::Name)),
            ),
            item(
                lab("fit_cols", t!("menu.fit_columns")),
                None,
                MenuCommand::FitColumns,
            ),
            MenuEntry::Separator,
        ];
        entries.extend(
            Col::ALL
                .into_iter()
                .filter(|col| Col::MOVABLE.contains(col))
                .map(|col| {
                    MenuEntry::Item(MenuItem {
                        checked: self.col_shown(col),
                        ..action(col.label(), MenuCommand::ToggleColumn(col), true)
                    })
                }),
        );
        entries.push(MenuEntry::Separator);
        entries.push(item_if(
            self.col_order() != Col::MOVABLE,
            lab("reset_cols", t!("menu.reset_column_order")),
            None,
            MenuCommand::ResetColumnOrder,
        ));
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.release_shell_menu();
        let menu = ContextMenu::new(position, entries, focus, Vec::new(), Some(&**cx));
        self.show_menu(menu, window, cx);
    }

    /// Right-click on a group's header: collapse or expand every group at once (#489), and what
    /// the list is grouped by.
    pub(crate) fn open_group_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use MenuCommand as C;
        let entries = vec![
            item_if(
                self.any_group_expanded(),
                t!("menu.collapse_all_groups"),
                None,
                C::CollapseAllGroups,
            ),
            item_if(
                self.any_group_collapsed(),
                t!("menu.expand_all_groups"),
                None,
                C::ExpandAllGroups,
            ),
            MenuEntry::Separator,
            self.group_submenu(),
        ];
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.release_shell_menu();
        let menu = ContextMenu::new(position, entries, focus, Vec::new(), Some(&**cx));
        self.show_menu(menu, window, cx);
    }

    /// The drop menu (Alt, or a right drag): asks at the cursor what to do with `drop`, offering
    /// what the drop policy said (`offers`), with `default`, what the drop does with no key held,
    /// first.
    pub(crate) fn open_drop_menu(
        &mut self,
        drop: PendingDrop,
        default: Choice,
        offers: Offers,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use MenuCommand as C;
        // Into the folder the items are in already, the policy offers a copy or shortcuts (#667).
        if drop.virtual_files.is_none()
            && let Some(dest) = &drop.dest
            && !crate::explorer::dnd::useful_drop(&drop.sources, dest)
            && !crate::explorer::dnd::already_in(&drop.sources, dest)
        {
            return;
        }
        let name = drop
            .dest
            .as_deref()
            .map_or_default(arke_core::path::shown_name);
        let entry = |choice: Choice| match choice {
            Choice::Transfer(Transfer::Move) => item(
                lab_with("drop_move", t!("dnd.menu_move", dest = name), &name),
                None,
                C::DropMove,
            ),
            Choice::Transfer(Transfer::Copy) => item(
                lab_with("drop_copy", t!("dnd.menu_copy", dest = name), &name),
                None,
                C::DropCopy,
            ),
            Choice::Transfer(Transfer::Link) => item(
                lab("drop_shortcut", t!("dnd.menu_shortcut")),
                None,
                C::DropShortcut,
            ),
            Choice::Recycle => item(lab("drop_recycle", t!("op.recycle")), None, C::DropRecycle),
            Choice::DeletePermanently => {
                item(lab("drop_delete", t!("recycle.purge")), None, C::DropDelete)
            }
        };
        let choices = [
            Choice::Transfer(Transfer::Move),
            Choice::Transfer(Transfer::Copy),
            Choice::Transfer(Transfer::Link),
            Choice::Recycle,
            Choice::DeletePermanently,
        ];
        let mut entries = vec![entry(default)];
        entries.extend(
            choices
                .into_iter()
                .filter(|c| *c != default && offers.has(*c))
                .map(entry),
        );
        entries.push(MenuEntry::Separator);
        entries.push(item(
            lab("drop_cancel", t!("dnd.menu_cancel")),
            Some("Esc"),
            C::DropCancel,
        ));
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.release_shell_menu();
        let mut menu = ContextMenu::new(position, entries, focus, Vec::new(), Some(&**cx));
        if matches!(offers, Offers::Transfers(_)) {
            self.request_drop_parts(&mut menu, &drop);
        }
        self.show_menu(menu, window, cx);
        self.pending_drop = Some(drop);
    }
}

/// Which "Context menu" setting toggles this entry (`workspace/menuprefs.rs`). Basic entries have
/// none and can't be hidden.
const fn command_pref(command: MenuCommand) -> Option<&'static str> {
    use MenuCommand as C;
    match command {
        C::OpenInNewTab => Some("new_tab"),
        C::OpenInNewWindow => Some("new_window"),
        C::TogglePin => Some("pin"),
        C::ToggleSearchNetwork => Some("search_network"),
        C::OpenAsFolder => Some("open_as_folder"),
        C::OpenInSplit => Some("open_split"),
        C::NewFolderIn => Some("new_folder"),
        // The empty space's and a folder's are two actions built in other places, so two
        // entries; Redo is the same row as Undo.
        C::Paste => Some("paste"),
        C::PasteInto => Some("paste_into"),
        C::PasteShortcut => Some("paste_shortcut"),
        C::Undo | C::Redo => Some("undo"),
        // The rows only a place's menu has (`workspace/sidebar/menu.rs`).
        C::Side(_, key) => key,
        C::OpenTerminal => Some("terminal"),
        C::ExtractToFolder | C::ExtractHere | C::ExtractAll => Some("extract"),
        C::Compress => Some("archive"),
        C::CopyToPeer | C::MoveToPeer | C::ExtractToPeer | C::CompressToPeer => Some("panes"),
        C::GoToLinkTarget
        | C::OpenFileLocation
        | C::OpenHitLocation
        | C::OpenHitLocationInNewTab => Some("target"),
        C::OpenWith(_) | C::OpenWithType(_) | C::ChooseApp => Some("open_with"),
        C::CopyPath => Some("copy_path"),
        C::CopyRelativePath => Some("relative_path"),
        C::SearchInFolder => Some("search_folder"),
        C::RevealInExplorer => Some("reveal"),
        C::Properties => Some("properties"),
        C::SetBackground => Some("set_background"),
        C::ImportSettings => Some("import_settings"),
        C::ViewDetails
        | C::ViewList
        | C::ViewIcons
        | C::ViewColumns
        | C::ViewPhotos
        | C::SortBy(_)
        | C::SortDirection(_)
        | C::FolderOrder(_)
        | C::GroupOff
        | C::GroupBy(_)
        | C::FoldersOwnGroup
        | C::Refresh => Some("view"),
        C::KeepOnDevice | C::FreeUpSpace => Some("cloud"),
        C::AddToShelf | C::TakeOffShelf => Some("shelf"),
        C::MoveToNewFolder => Some("move_new_folder"),
        C::Custom(key) => Some(key),
        _ => None,
    }
}

/// [`command_pref`] of a whole entry.
fn pref_key(entry: &MenuEntry) -> Option<&'static str> {
    match entry {
        MenuEntry::Item(item) => command_pref(item.command),
        MenuEntry::Submenu { shell: true, .. } => Some("more_options"),
        // "New" is a basic entry: always shown.
        MenuEntry::Submenu { key, .. } => (*key).filter(|k| *k != "new"),
        MenuEntry::Actions(_) | MenuEntry::Separator => None,
    }
}

/// Where an entry goes in the layout set in Settings › Context menu (`menu_layout.rs`): its key
/// there, or staying with the entry before it.
pub(super) fn order_slot(entry: &MenuEntry) -> crate::menu_layout::Slot {
    use crate::menu_layout::Slot;
    match entry {
        MenuEntry::Separator => Slot::Line,
        MenuEntry::Actions(_) => Slot::Last,
        MenuEntry::Submenu { shell: true, .. } => Slot::Entry("more_options"),
        MenuEntry::Submenu { key: Some(key), .. } => Slot::Entry(key),
        MenuEntry::Item(item) => command_entry(item.command).map_or(Slot::Follow, Slot::Entry),
        MenuEntry::Submenu { key: None, .. } => Slot::Follow,
    }
}

/// The layout's key of the row, or the icon row's button, of `command`.
pub(super) const fn command_entry(command: MenuCommand) -> Option<&'static str> {
    match command {
        MenuCommand::Open => Some("open"),
        MenuCommand::Cut => Some("cut"),
        MenuCommand::Copy => Some("copy"),
        MenuCommand::Rename => Some("rename"),
        MenuCommand::Delete => Some("delete"),
        _ => command_pref(command),
    }
}

/// `entries` with what `plan` has in the icon row there, in its order, and every other command as a
/// row, which [`crate::menu_layout::arrange`] then puts in its place (#1431, #2350): the buttons
/// a menu is built with that are rows now come out of the icon row, and the rows that are
/// buttons now go into it. An icon row with no button left goes, and a menu built without one
/// has one once something the user put there is in it.
pub(super) fn buttons_as_rows(
    entries: Vec<MenuEntry>,
    plan: &crate::menu_layout::Plan,
    keys: Option<&App>,
) -> Vec<MenuEntry> {
    let place = |item: &MenuItem| plan.icon_at(command_entry(item.command)?);
    let put_there = |item: &MenuItem| {
        let key = command_entry(item.command).filter(|key| plan.icon_at(key).is_some());
        key.is_some_and(|key| !crate::menu_layout::BUTTONS.contains(&key))
    };
    // A menu built with Copy among its rows (a file in the sidebar) keeps it there otherwise.
    let has_icons = entries.iter().any(|entry| match entry {
        MenuEntry::Actions(_) => true,
        MenuEntry::Item(item) => put_there(item),
        _ => false,
    });
    if !has_icons {
        return entries;
    }
    let mut out = Vec::with_capacity(entries.len() + 4);
    let mut icons: Vec<(usize, MenuItem)> = Vec::new();
    for entry in entries {
        match entry {
            // One button for an entry: Redo stays a row below Undo.
            MenuEntry::Item(item) => match place(&item) {
                Some(at) if icons.iter().all(|(taken, _)| *taken != at) => icons.push((at, item)),
                _ => out.push(MenuEntry::Item(item)),
            },
            MenuEntry::Actions(items) => {
                for item in items {
                    if let Some(at) = place(&item) {
                        icons.push((at, item));
                        continue;
                    }
                    // The key it does the same with, as it is now, wherever the button becomes a
                    // row (the menus of places too, which show no other key of the list's).
                    let id = super::command_id(item.command);
                    out.push(MenuEntry::Item(MenuItem {
                        shortcut: keys
                            .zip(id)
                            .and_then(|(cx, id)| crate::commands::key_static(id, cx)),
                        ..item
                    }));
                }
            }
            entry => out.push(entry),
        }
    }
    icons.sort_by_key(|(at, _)| *at);
    if !icons.is_empty() {
        let icons = icons.into_iter().map(|(_, item)| item);
        out.push(MenuEntry::Actions(icons.collect()));
    }
    out
}

/// Commands that need a file on this PC (Windows shell, other apps, archives, search index).
const fn local_only(command: &MenuCommand) -> bool {
    use MenuCommand as C;
    matches!(
        command,
        C::OpenTerminal
            | C::Compress
            | C::ExtractToFolder
            | C::ExtractHere
            | C::ExtractToPeer
            | C::CompressToPeer
            | C::SetBackground
            | C::ImportSettings
            | C::RevealInExplorer
            | C::OpenInNewWindow
            | C::Properties
            | C::OpenWith(_)
            | C::OpenWithType(_)
            | C::Shell(_)
            | C::KeepOnDevice
            | C::FreeUpSpace
            | C::ChooseApp
            | C::NewShortcut
            | C::PasteShortcut
            | C::NewOfType(_)
            | C::OpenFileLocation
            | C::ToggleSearchNetwork
    )
}

/// The menu for items on a server: without local-only commands and "Show more options" (the
/// Windows menu needs local files). Arke's own submenus lose theirs too ("New" › "Shortcut").
pub(crate) fn remote_menu(entries: Vec<MenuEntry>) -> Vec<MenuEntry> {
    menu_without(entries, local_only)
}

/// Commands that put something into the folder.
const fn puts_in(command: &MenuCommand) -> bool {
    use MenuCommand as C;
    matches!(
        command,
        C::Paste
            | C::PasteInto
            | C::NewFolder
            | C::NewTextFile
            | C::NewFolderIn
            | C::NewFileIn
            | C::MoveToNewFolder
    )
}

/// Commands that take items away from where they are.
const fn takes_away(command: &MenuCommand) -> bool {
    use MenuCommand as C;
    matches!(
        command,
        C::Cut | C::Delete | C::DeleteForever | C::MoveToNewFolder | C::MoveToPeer
    )
}

const fn renames(command: &MenuCommand) -> bool {
    matches!(command, MenuCommand::Rename)
}

/// The menu for items on a phone or other device (`entries` as [`remote_menu`] made it): without
/// the commands for what the device said it doesn't allow there (`allows`; #737), as File
/// Explorer offers none of them. One not asked yet keeps them, refused as they start if need be.
pub(crate) fn phone_menu(entries: Vec<MenuEntry>, allows: Option<Access>) -> Vec<MenuEntry> {
    let Some(allows) = allows else {
        return entries;
    };
    let mut entries = entries;
    if !allows.create {
        entries = menu_without(entries, puts_in);
    }
    if !allows.delete {
        entries = menu_without(entries, takes_away);
    }
    if !allows.rename {
        entries = menu_without(entries, renames);
    }
    entries
}

/// What no archive has.
const fn not_in_archive(command: &MenuCommand) -> bool {
    use MenuCommand as C;
    // Properties shows what the archive says, without asking the system; the others are given a
    // copy on the disk.
    let there = matches!(
        command,
        C::Properties | C::Compress | C::CompressToPeer | C::ChooseApp
    );
    (local_only(command) && !there) || matches!(command, C::GoToLinkTarget)
}

/// What an archive that can't be changed doesn't have, either: the commands that would.
const fn not_in_fixed_archive(command: &MenuCommand) -> bool {
    use MenuCommand as C;
    not_in_archive(command)
        || matches!(
            command,
            C::Cut
                | C::Paste
                | C::PasteInto
                | C::Rename
                | C::Delete
                | C::DeleteForever
                | C::NewFolder
                | C::NewTextFile
                | C::NewFolderIn
                | C::NewFileIn
                | C::MoveToNewFolder
                | C::MoveToPeer
        )
}

/// The menu for items in an archive, which is `fixed` when it can't be changed: [`remote_menu`]
/// without what can't be done there.
pub(super) fn archive_menu(entries: Vec<MenuEntry>, fixed: bool) -> Vec<MenuEntry> {
    let left_out = if fixed {
        not_in_fixed_archive
    } else {
        not_in_archive
    };
    menu_without(entries, left_out)
}

/// `entries` for items Windows doesn't have: without the commands `left_out` names, in submenus
/// and among the icon buttons too, and without the system's own menu. A submenu or a row of
/// buttons nothing is left of goes as well.
fn menu_without(entries: Vec<MenuEntry>, left_out: fn(&MenuCommand) -> bool) -> Vec<MenuEntry> {
    let kept = entries
        .into_iter()
        .filter_map(|mut entry| {
            match &mut entry {
                MenuEntry::Item(item) if left_out(&item.command) => return None,
                MenuEntry::Submenu { shell: true, .. } => return None,
                // A file's "Open with": its apps are this PC's, and come all or none.
                MenuEntry::Submenu {
                    key: Some(super::open_with::OPEN_WITH),
                    ..
                } => {
                    if left_out(&MenuCommand::ChooseApp) {
                        return None;
                    }
                }
                // The tags' is greyed there, and its rows are no commands to leave out.
                MenuEntry::Submenu { children, key, .. } if *key != Some(super::tags::TAGS) => {
                    *children = menu_without(std::mem::take(children), left_out);
                    if children.is_empty() {
                        return None;
                    }
                }
                MenuEntry::Actions(items) => {
                    items.retain(|item| !left_out(&item.command));
                    if items.is_empty() {
                        return None;
                    }
                }
                MenuEntry::Submenu { .. } | MenuEntry::Item(_) | MenuEntry::Separator => {}
            }
            Some(entry)
        })
        .collect();
    hide_entries(kept, &[])
}

/// `entries` as Settings › Context menu has them: in the layout arranged there, with its lines
/// (#263, #1431, #823; as built while it is the built-in one), without the rows turned off.
/// `extended`: Shift asks for the whole menu (#885), as File Explorer shows more with it, so what
/// the settings turned off comes back, "More options" included. `keeps`: an entry this menu has
/// though it is turned off.
pub(super) fn as_set(
    entries: Vec<MenuEntry>,
    extended: bool,
    keeps: Option<&str>,
    cx: &mut App,
) -> Vec<MenuEntry> {
    let store = SettingsStore::global(cx);
    let settings = &store.read(cx).settings;
    let plan = crate::menu_layout::plan(
        &settings.menu_layout,
        &crate::custom_commands::keys(&settings.commands),
        &settings.menu_pinned,
    );
    let entries = match plan {
        Some(plan) => {
            let rows = buttons_as_rows(entries, &plan, Some(&*cx));
            let line = || MenuEntry::Separator;
            crate::menu_layout::arrange(rows, &plan, order_slot, line, super::submenus::folded)
        }
        None => entries,
    };
    let hidden = settings.menu_hidden.iter();
    let hidden: Vec<String> = hidden
        .filter(|key| !extended && Some(key.as_str()) != keeps)
        .cloned()
        .collect();
    part_cloud_items(hide_entries(entries, &hidden))
}

/// Removes entries disabled in settings, in the user's submenus and the icon row too (one with
/// nothing left goes as well), then tidies separators (none at the ends, no repeats).
pub(super) fn hide_entries(entries: Vec<MenuEntry>, hidden: &[String]) -> Vec<MenuEntry> {
    let mut out: Vec<MenuEntry> = Vec::with_capacity(entries.len());
    for mut entry in entries {
        if pref_key(&entry).is_some_and(|key| hidden.iter().any(|h| h == key)) {
            continue;
        }
        let own = entry.own_submenu().is_some();
        match &mut entry {
            MenuEntry::Submenu { children, .. } if own => {
                *children = hide_entries(std::mem::take(children), hidden);
                if children.is_empty() {
                    continue;
                }
            }
            MenuEntry::Actions(items) => {
                items.retain(|item| {
                    let key = command_pref(item.command);
                    key.is_none_or(|key| hidden.iter().all(|h| h != key))
                });
                if items.is_empty() {
                    continue;
                }
            }
            _ => {}
        }
        let separator = matches!(entry, MenuEntry::Separator);
        if separator && out.last().is_none_or(|e| matches!(e, MenuEntry::Separator)) {
            continue;
        }
        out.push(entry);
    }
    while out
        .last()
        .is_some_and(|e| matches!(e, MenuEntry::Separator))
    {
        out.pop();
    }
    out
}

/// The user's own commands `rows` (key and name, `Explorer::custom_rows`) as built: right above
/// "More options", or in a group of their own at the end of a menu without it. Each has the icon
/// its program last had there. `shortcut`: [`KEYED`] where the one it was given does the same, as
/// it does for what is selected in the list.
pub(super) fn add_custom_rows(
    entries: &mut Vec<MenuEntry>,
    rows: Vec<(&'static str, String)>,
    shortcut: Option<&'static str>,
) {
    if rows.is_empty() {
        return;
    }
    let rows = rows.into_iter().map(|(key, name)| {
        let command = MenuCommand::Custom(key);
        let icon = crate::menu_pin_looks::icon(key);
        MenuEntry::Item(MenuItem {
            glyph: glyph_for(command).filter(|_| icon.is_none()),
            icon,
            ..text_row(name.into(), shortcut, command, true)
        })
    });
    let more = entries
        .iter()
        .position(|e| matches!(e, MenuEntry::Submenu { shell: true, .. }));
    if let Some(at) = more {
        entries.splice(at..at, rows);
        return;
    }
    // The icon row stays last, with the line above it.
    let at = match entries.as_slice() {
        [.., MenuEntry::Separator, MenuEntry::Actions(_)] => entries.len() - 2,
        _ => entries.len(),
    };
    entries.splice(at..at, std::iter::once(MenuEntry::Separator).chain(rows));
}

/// Items for cloud folders: "Always keep on this device" (checked when all are, click again to
/// undo) and "Free up space", placed before the "Copy as path" section near the top like Windows
/// 11. The line between the two is theirs ([`part_cloud_items`]): a menu without them has none
/// there, so the layout, which is for both, has none either.
pub(super) fn add_cloud_items(entries: &mut Vec<MenuEntry>, kept: bool) {
    let at = entries
        .iter()
        .position(|e| matches!(e, MenuEntry::Item(i) if i.command == MenuCommand::CopyPath))
        .unwrap_or(entries.len());
    let mut keep = item(
        lab("keep", t!("menu.keep_on_device")),
        None,
        MenuCommand::KeepOnDevice,
    );
    if let MenuEntry::Item(row) = &mut keep {
        row.checked = kept;
        row.glyph = glyph_for(MenuCommand::KeepOnDevice);
    }
    let mut free = item(
        lab("free", t!("menu.free_up_space")),
        None,
        MenuCommand::FreeUpSpace,
    );
    if let MenuEntry::Item(row) = &mut free {
        row.glyph = glyph_for(MenuCommand::FreeUpSpace);
    }
    entries.splice(at..at, [keep, free]);
}

/// `entries` with a line below the items for cloud folders where the paths' rows follow them, as
/// the menu is built.
fn part_cloud_items(mut entries: Vec<MenuEntry>) -> Vec<MenuEntry> {
    let has = |entry: &MenuEntry, key: &[&str]| pref_key(entry).is_some_and(|k| key.contains(&k));
    let at = entries.windows(2).position(|pair| {
        has(&pair[0], &["cloud"])
            && has(
                &pair[1],
                &["copy_path", "relative_path", "reveal", "properties"],
            )
    });
    if let Some(at) = at {
        entries.insert(at + 1, MenuEntry::Separator);
    }
    entries
}

pub(super) fn more_options() -> MenuEntry {
    let label = t!("menu.more_options");
    let access = own_access("more", &label, None);
    MenuEntry::Submenu {
        label: label.into(),
        access,
        enabled: true,
        icon: None,
        glyph: None,
        children: vec![placeholder(t!("menu.loading"))],
        shell: true,
        lazy: None,
        key: None,
        pin: None,
    }
}

/// Zip file stem: a folder's name, or a file's name without extension (`report.docx` becomes
/// `report.zip`).
/// A file name inside a menu label: a long one keeps its start and end (the extension) around an
/// ellipsis, so the menu keeps its usual width (#87).
fn menu_name(name: &str) -> String {
    use unicode_segmentation::UnicodeSegmentation as _;
    const MAX: usize = 28;
    const HEAD: usize = 14;
    const TAIL: usize = 10;
    // By grapheme, so an emoji sequence or a letter with its accents is never split.
    let graphemes: Vec<&str> = name.graphemes(true).collect();
    if graphemes.len() <= MAX {
        return name.to_owned();
    }
    let head = graphemes[..HEAD].concat();
    let tail = graphemes[graphemes.len() - TAIL..].concat();
    format!("{head}…{tail}")
}

pub(super) fn pin_label(pinned: bool) -> Label {
    if pinned {
        lab("fav_remove", t!("sidebar.remove_favorite"))
    } else {
        lab("fav_add", t!("sidebar.add_favorite"))
    }
}

/// [`pin_label`] for a file (#348): the same words, with letters clear of a file's own rows
/// (setting a picture as the background, extracting an archive).
pub(super) fn file_pin_label(pinned: bool) -> Label {
    if pinned {
        lab("fav_file_remove", t!("sidebar.remove_favorite"))
    } else {
        lab("fav_file_add", t!("sidebar.add_favorite"))
    }
}

/// Images usable as a background (formats gpui can draw).
fn is_backdrop_image(name: &str) -> bool {
    std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ["png", "jpg", "jpeg", "bmp", "gif", "webp"]
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        })
}

#[cfg(test)]
mod menu_name_tests {
    use super::menu_name;

    #[test]
    fn long_names_keep_their_start_and_extension() {
        assert_eq!(menu_name("short.zip"), "short.zip");
        let hash = "c4b7b6d1f5e8ce048749e09b4dae08795432903519a7e8c4f1d2b3a4c5d6e7f8.zip";
        assert_eq!(menu_name(hash), "c4b7b6d1f5e8ce…d6e7f8.zip");
        // Characters, not bytes: CJK names shorten without splitting a character.
        let cjk = "這是一個非常非常長的中文檔案名稱用來測試右鍵選單會不會變得很寬.zip";
        let short = menu_name(cjk);
        assert_eq!(short.chars().count(), 25);
        assert!(short.ends_with("變得很寬.zip"));
        // A family emoji (one grapheme of seven characters) stays whole at either end.
        let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466}";
        let emoji = format!("{family}{}{family}.zip", "x".repeat(40));
        let short = menu_name(&emoji);
        assert!(short.starts_with(family), "{short}");
        assert!(short.ends_with(&format!("x{family}.zip")), "{short}");
    }
}
