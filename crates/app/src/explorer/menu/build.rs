//! Opening a menu and what it holds: the menu of the items or the folder, as set in Settings ›
//! Context menu, and the path bar's, the column header's and the drop menu.

use std::path::PathBuf;
use std::time::Duration;

use arke_core::archive::{archive_kind, folder_name_for};
use gpui::{App, Context, MouseDownEvent, Pixels, Point, Window, point};
use rust_i18n::t;

use super::access::{Cues, add_rows, own_access};
use super::archive::{is_archive, zip_stem_for_targets};
use super::new_types::{NewList, new_rows};
use super::{
    ContextMenu, EarlyMenu, Label, MenuCommand, MenuEntry, MenuItem, OpenContextMenu,
    OpenExtendedContextMenu, OpenWithApp, ShellMenuEvent, action, checked_item, decorate,
    glyph_for, item, item_if, lab, lab_with, open_with_list, placeholder,
};
use crate::assets::Icon;
use crate::explorer::drop_policy::{Choice, Offers, Transfer};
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
        if self.renaming.is_some() {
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
        if self.renaming.is_some() || self.model.is_none() {
            return;
        }
        self.press.hover_pick = None;
        if !self.search.mode {
            self.selection.clear();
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
    pub(super) fn make_early_menu(&mut self, shift: bool, cx: &mut Context<Self>) {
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
                let st = &SettingsStore::global(cx).read(cx).settings;
                if crate::global_search::is_network_path(path) {
                    Some(crate::global_search::is_searched(st, path))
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
        let entries = as_set(entries, extended, cx);
        let on_server = targets.first().map_or_else(
            || self.on_remote(),
            |(p, _)| arke_core::remote::is_remote(p),
        );
        let mut entries = if on_server {
            remote_menu(entries)
        } else {
            self.without_empty_more_options(entries, &targets)
        };
        // Opened from the pane row's "⋯" with Sort folded into it (#474): its choices come along.
        // The background menu has them anyway.
        // The background menu has "Sort by" anyway, and while searching there is no Sort.
        let from_more = std::mem::take(&mut self.row_fold.menu_from_more);
        let row = self.row_fold.row.filter(|_| from_more);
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
        let mut menu = ContextMenu::new(position, entries, cx.focus_handle(), targets);
        // Shift held, as File Explorer: the Windows menu includes commands registered to show
        // only then (#272).
        menu.extended = extended;
        // A server's "New" has Arke's own rows only, and keeps them.
        menu.new_list = new_list.filter(|_| !on_server);
        self.add_windows_menu(&mut menu, cx);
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
            // Not asked for after all (nothing to ask about): no rows held.
            menu.refresh_inline();
        }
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
        // Asked once, as the menu opens.
        if crate::platform::sys::keyboard_cues_always() {
            menu.cues.pressed();
        }
        menu.at = crate::popup::to_screen(window, menu.position);
        menu.watch = crate::popup::close_with_window(window, cx, Self::close_menu);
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
                    Some("Ctrl+Shift+6"),
                    C::ViewDetails,
                    mode == ViewMode::Details,
                ),
                checked_item(
                    lab("view_list", t!("view.list")),
                    Some("Ctrl+Shift+5"),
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
                    Some("Ctrl+Shift+9"),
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
                Some("Ctrl+Shift+S"),
                C::ToggleSync,
                self.pane.synced,
            ));
        }
        items.push(checked_item(
            lab("compare", t!("compare.compare_tip")),
            Some("Ctrl+Shift+D"),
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
            checked_item(
                t!("menu.folders_own_group"),
                None,
                C::FoldersOwnGroup,
                grouping.folders_own,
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
                    Some("Ctrl+V"),
                    C::Paste,
                ),
                item_if(
                    undo.is_some(),
                    lab(
                        if undo.is_some() { "undo_op" } else { "undo" },
                        undo.unwrap_or_else(|| t!("menu.undo").into_owned()),
                    ),
                    Some("Ctrl+Z"),
                    C::Undo,
                ),
                MenuEntry::Separator,
                // Icon size, grouping and the other view switches are in the view options flyout.
                self.view_submenu(),
            ];
            // Search results keep their own order (relevance, or their headers).
            if !self.search.mode {
                entries.push(self.sort_submenu());
            }
            entries.extend([
                item(lab("refresh", t!("menu.refresh")), Some("F5"), C::Refresh),
                MenuEntry::Separator,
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
                item(
                    lab("props", t!("menu.properties")),
                    Some("Alt+Enter"),
                    C::Properties,
                ),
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
                entries.insert(at, item(lab("redo_op", label), Some("Ctrl+Y"), C::Redo));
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
        if all_folders {
            entries.push(item(
                lab("open_tab", t!("menu.open_in_new_tab")),
                Some("Ctrl+Enter"),
                C::OpenInNewTab,
            ));
        }
        if single && *is_dir {
            entries.push(MenuEntry::Separator);
            if new_in {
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
            entries.push(item(
                t!("menu.copy_to_other_pane"),
                Some("Alt+C"),
                C::CopyToPeer,
            ));
            entries.push(item(
                t!("menu.move_to_other_pane"),
                Some("Alt+M"),
                C::MoveToPeer,
            ));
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
            entries.push(item(t!("menu.paste"), None, C::Paste));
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
            if single {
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
        entries.push(item(
            lab("shelf", t!("menu.add_to_shelf")),
            Some("Ctrl+Shift+A"),
            C::AddToShelf,
        ));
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
        // A folder's "New folder…" is a button here too, a click away (#190); the keyboard has it
        // in "New".
        let new_folder = new_in.then(|| {
            action(
                lab("new_folder", t!("menu.new_folder")),
                C::NewFolderIn,
                true,
            )
        });
        entries.extend([
            item(
                lab("reveal", super::reveal_in_file_manager_label()),
                None,
                C::RevealInExplorer,
            ),
            item(
                lab("props", t!("menu.properties")),
                Some("Alt+Enter"),
                C::Properties,
            ),
            MenuEntry::Separator,
            more_options(),
            MenuEntry::Separator,
            MenuEntry::Actions(
                new_folder
                    .into_iter()
                    .chain([
                        action(lab("cut", t!("menu.cut")), C::Cut, true),
                        action(lab("copy", t!("menu.copy")), C::Copy, true),
                        // Works on multiple items too: renames all selected to "name (1)",
                        // "name (2)", ...
                        action(
                            lab("rename", t!("menu.rename")),
                            C::Rename,
                            !self.search.mode,
                        ),
                        action(lab("delete", t!("menu.delete")), C::Delete, true),
                    ])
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
                Some("Ctrl+Shift+C"),
                C::CopyPath,
            ),
            item(
                lab("edit_address", t!("menu.edit_address")),
                Some("Ctrl+L"),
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
        let menu = ContextMenu::new(position, entries, focus, vec![(here, true)]);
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
        let menu = ContextMenu::new(position, entries, focus, Vec::new());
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
        let menu = ContextMenu::new(position, entries, focus, Vec::new());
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
        let menu = ContextMenu::new(position, entries, focus, Vec::new());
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
        let name = drop.dest.as_deref().map_or_default(|dest| {
            dest.file_name().map_or_else(
                || dest.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            )
        });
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
        let mut menu = ContextMenu::new(position, entries, focus, Vec::new());
        if matches!(offers, Offers::Transfers(_)) {
            self.request_drop_parts(&mut menu, &drop);
        }
        self.show_menu(menu, window, cx);
        self.pending_drop = Some(drop);
    }
}

/// Which "Context menu" setting toggles this entry (`workspace/menuprefs.rs`). Basic entries have
/// none and can't be hidden.
fn pref_key(entry: &MenuEntry) -> Option<&'static str> {
    use MenuCommand as C;
    match entry {
        MenuEntry::Item(item) => match item.command {
            C::OpenInNewTab => Some("new_tab"),
            C::OpenInNewWindow => Some("new_window"),
            C::TogglePin => Some("pin"),
            C::OpenTerminal => Some("terminal"),
            C::Compress | C::ExtractToFolder | C::ExtractHere => Some("archive"),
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
            C::AddToShelf => Some("shelf"),
            C::MoveToNewFolder => Some("move_new_folder"),
            _ => None,
        },
        MenuEntry::Submenu { shell: true, .. } => Some("more_options"),
        // "New" is a basic entry: always shown.
        MenuEntry::Submenu { key, .. } => (*key).filter(|k| *k != "new"),
        MenuEntry::Actions(_) | MenuEntry::Separator => None,
    }
}

/// Where an entry goes in the order set in Settings › Context menu (`menu_order.rs`): its key
/// there, or staying with the entry before it.
fn order_slot(entry: &MenuEntry) -> crate::menu_order::Slot {
    use crate::menu_order::Slot;
    match entry {
        MenuEntry::Separator => Slot::Separator,
        MenuEntry::Actions(_) => Slot::Last,
        MenuEntry::Submenu { shell: true, .. } => Slot::Key("more_options"),
        MenuEntry::Submenu { key: Some(key), .. } => Slot::Key(key),
        MenuEntry::Item(item) if item.command == MenuCommand::Open => Slot::Key("open"),
        entry => pref_key(entry).map_or(Slot::Follow, Slot::Key),
    }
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
            | C::NewOfType(_)
            | C::OpenFileLocation
            | C::ToggleSearchNetwork
    )
}

/// The menu for items on a server: without local-only commands and "Show more options" (the
/// Windows menu needs local files). Arke's own submenus lose theirs too ("New" › "Shortcut").
pub(crate) fn remote_menu(entries: Vec<MenuEntry>) -> Vec<MenuEntry> {
    let kept = entries
        .into_iter()
        .filter_map(|mut entry| {
            match &mut entry {
                MenuEntry::Item(item) if local_only(&item.command) => return None,
                // A file's "Open with": its apps are this PC's.
                MenuEntry::Submenu { shell: true, .. }
                | MenuEntry::Submenu {
                    key: Some(super::open_with::OPEN_WITH),
                    ..
                } => return None,
                MenuEntry::Submenu { children, .. } => {
                    *children = remote_menu(std::mem::take(children));
                }
                MenuEntry::Item(_) | MenuEntry::Actions(_) | MenuEntry::Separator => {}
            }
            Some(entry)
        })
        .collect();
    hide_entries(kept, &[])
}

/// `entries` as Settings › Context menu has them: in the order dragged to there (#263; as built
/// while it is the built-in one), without the rows turned off. `extended`: Shift asks for the
/// whole menu (#885), as File Explorer shows more with it, so what the settings turned off comes
/// back, "More options" included.
pub(super) fn as_set(entries: Vec<MenuEntry>, extended: bool, cx: &mut App) -> Vec<MenuEntry> {
    let store = SettingsStore::global(cx);
    let settings = &store.read(cx).settings;
    let entries = match crate::menu_order::ranks(&settings.menu_order) {
        Some(ranks) => {
            crate::menu_order::arrange(entries, ranks, order_slot, || MenuEntry::Separator)
        }
        None => entries,
    };
    let hidden: &[String] = if extended { &[] } else { &settings.menu_hidden };
    hide_entries(entries, hidden)
}

/// Removes entries disabled in settings, then tidies separators (none at the ends, no repeats).
fn hide_entries(entries: Vec<MenuEntry>, hidden: &[String]) -> Vec<MenuEntry> {
    let mut out: Vec<MenuEntry> = Vec::with_capacity(entries.len());
    for entry in entries {
        if pref_key(&entry).is_some_and(|key| hidden.iter().any(|h| h == key)) {
            continue;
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

/// Items for cloud folders: "Always keep on this device" (checked when all are, click again to
/// undo) and "Free up space", placed before the "Copy as path" section near the top like Windows
/// 11.
fn add_cloud_items(entries: &mut Vec<MenuEntry>, kept: bool) {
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
    entries.splice(at..at, [keep, free, MenuEntry::Separator]);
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

fn pin_label(pinned: bool) -> Label {
    if pinned {
        lab("fav_remove", t!("sidebar.remove_favorite"))
    } else {
        lab("fav_add", t!("sidebar.add_favorite"))
    }
}

/// [`pin_label`] for a file (#348): the same words, with letters clear of a file's own rows
/// (setting a picture as the background, extracting an archive).
fn file_pin_label(pinned: bool) -> Label {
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
