// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Running what was picked in a menu, and the commands only a menu has: copying paths, opening
//! a terminal or Windows' "Open with", revealing in File Explorer.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use arke_core::archive_path::in_archive;
use arke_core::path::{shown, shown_text};
use arke_core::site::{Site, off_disk, site_of};
use gpui::{Context, Window};

use super::archive::is_archive;
use super::side::RunBy;
use super::{MenuCommand, open_with_list};
use crate::explorer::ops::{
    CutFiles, DeleteFiles, DeletePermanently, NewFolder, PasteFiles, PasteShortcut, RenameFile,
};
use crate::explorer::preview::PreviewPane;
use crate::explorer::{
    AppEvent, ColumnList as _, Explorer, ExplorerEvent, Refresh, ViewDetails, spawn_thread,
};
use crate::settings::SettingsStore;
use crate::shell::{PIN_TO_START_VERB, SHARE_VERB, Shell, ShellError};

impl Explorer {
    #[expect(
        clippy::too_many_lines,
        reason = "One arm per command; splitting it up would scatter them"
    )]
    pub(crate) fn run_menu_command(
        &mut self,
        command: MenuCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use MenuCommand as C;
        if self.run_tag_row(command, cx) {
            return;
        }
        if let C::PinPending(ix) = command {
            // Its source is still being read: it runs as soon as it is in (`run_pending_pin`).
            if let Some(menu) = self.context_menu.open.as_mut() {
                menu.pending = menu.coming.get(ix).cloned();
                menu.forget_picked();
            }
            cx.notify();
            return;
        }
        if let C::Recalled(ix) = command {
            // The same: it runs once it is read, or now if it was since it was drawn.
            if let Some(menu) = self.context_menu.open.as_mut() {
                menu.pick_waiting(ix);
            }
            self.run_picked(cx);
            cx.notify();
            return;
        }
        let keep = match command {
            MenuCommand::Shell(_) => self
                .context_menu
                .open
                .as_ref()
                .and_then(|m| m.shell_session),
            MenuCommand::ShellPart { session, .. } => Some(session),
            _ => None,
        };
        // With a Windows command to run, the others are released once it has run: an extension
        // that crashes as it is released would take the command's process with it (#949).
        let others = if keep.is_some() {
            self.take_shell_menus_but(keep)
        } else {
            self.release_shell_menu();
            Vec::new()
        };
        let Some(menu) = self.context_menu.open.take() else {
            return;
        };
        self.give_back_keys(&menu, window, cx);
        if let RunBy::Page(run) = &menu.run_by {
            // Not now: the page may look at this list (`page_menu_open`).
            let run = Rc::clone(run);
            window.defer(cx, move |window, cx| run(command, window, cx));
            cx.notify();
            return;
        }
        // The menu of a place outside the list: the window runs Arke's rows, as they aren't about
        // what is selected here, and Windows' run as below.
        if menu.run_by.is_outside() && keep.is_none() {
            match command {
                // The user's own run the same everywhere.
                C::Custom(key) => self.run_custom(key, &menu.targets, cx),
                _ => Self::run_side_row(command, cx),
            }
            cx.notify();
            return;
        }
        let is_verb = |known: &str| {
            menu.verb_of(command)
                .is_some_and(|verb| verb.eq_ignore_ascii_case(known))
        };
        let (shares, starts) = (is_verb(SHARE_VERB), is_verb(PIN_TO_START_VERB));
        let targets = menu.targets;
        let pending_drop = self.pending_drop.take();
        match command {
            C::DropMove | C::DropCopy => {
                if let Some(drop) = pending_drop
                    && let Some(dest) = drop.dest
                {
                    match drop.virtual_files {
                        Some(files) => self.drop_virtual_files(files, dest, cx),
                        // Held files are Arke's own copies: moved in either way.
                        None => self.transfer_paths(
                            drop.sources,
                            dest,
                            command == C::DropMove || drop.held,
                            cx,
                        ),
                    }
                }
            }
            C::DropShortcut => {
                if let Some(drop) = pending_drop
                    && let Some(dest) = drop.dest
                {
                    self.create_shortcuts(drop.sources, dest, cx);
                }
            }
            C::DropRecycle | C::DropDelete => {
                if let Some(drop) = pending_drop {
                    self.delete_dropped(drop.sources, command == C::DropRecycle, window, cx);
                }
            }
            C::Open => self.open_targets(&targets, cx),
            C::OpenAsFolder => {
                let archives: Vec<PathBuf> = targets.into_iter().map(|(path, _)| path).collect();
                self.open_as_folder(&archives, cx);
            }
            C::OpenInNewTab => {
                if Self::open_folders_in_tabs(&targets, cx) {
                    // Several folders, each in a tab of its own.
                } else if let Some((path, is_dir)) = targets.first().cloned() {
                    let activate = crate::explorer::MENU_NEW_TAB_IN_FRONT;
                    if is_dir {
                        cx.emit(ExplorerEvent::OpenInNewTab { path, activate });
                    } else {
                        // A shortcut to a folder (#875): resolved as a double click does.
                        self.open_archives_in(
                            &[path],
                            crate::explorer::enter::EnterIn::Tab { activate },
                        );
                    }
                }
            }
            C::OpenInSplit => {
                if let Some((path, true)) = targets.first().cloned() {
                    cx.emit(ExplorerEvent::OpenInSplit { path });
                }
            }
            C::ExtractAll => self.extract_all(cx),
            C::ExtractToFolder | C::ExtractHere => {
                // Several selected: each in turn, in the order of the selection (#407).
                for (path, dir) in &targets {
                    if !dir && is_archive(path) {
                        self.extract_archive(path.clone(), command == C::ExtractHere, None, cx);
                    }
                }
            }
            C::ExtractToPeer => self.extract_to_peer(&targets, cx),
            C::CompressToPeer => self.compress_to_peer(&targets, cx),
            C::Cut => self.cut_files(&CutFiles, window, cx),
            // The files' menu copies files, whatever text the preview has selected.
            C::Copy => self.put_on_clipboard(false, cx),
            C::CopyText => {
                self.preview.read(cx).copy_text();
            }
            C::SelectAllText => {
                self.preview.update(cx, PreviewPane::select_all_text);
            }
            // From a folder's menu: into that folder; from the background's: into this one.
            C::Paste | C::PasteInto => match targets.first() {
                Some((folder, true)) => self.paste_into(folder.clone(), cx),
                _ => self.paste_files(&PasteFiles, window, cx),
            },
            C::PasteShortcut => self.paste_shortcut(&PasteShortcut, window, cx),
            C::Rename => self.rename_file(&RenameFile, window, cx),
            C::Delete => self.delete_files(&DeleteFiles, window, cx),
            C::DeleteForever => self.delete_permanently(&DeletePermanently, window, cx),
            C::NewFolder => self.new_folder(&NewFolder, window, cx),
            C::NewTextFile => self.new_text_file(cx),
            C::NewShortcut => self.new_shortcut(menu.new_list.as_ref(), cx),
            C::NewOfType(ix) => self.new_of_type(menu.new_list.as_ref(), ix, cx),
            C::NewFolderIn | C::NewFileIn => {
                if let Some((path, true)) = targets.first() {
                    let kind = if command == C::NewFolderIn {
                        crate::explorer::ops::NewItem::Folder
                    } else {
                        crate::explorer::ops::NewItem::File
                    };
                    self.new_item_in(kind, path, cx);
                }
            }
            C::SearchInFolder => {
                if let Some((path, true)) = targets.first().cloned() {
                    self.search_in_folder(path, window, cx);
                }
            }
            C::Undo => self.undo_file_op(&crate::explorer::UndoFileOp, window, cx),
            C::Redo => self.redo_file_op(&crate::explorer::RedoFileOp, window, cx),
            C::Refresh => self.refresh(&Refresh, window, cx),
            C::ViewDetails => self.view_details(&ViewDetails, window, cx),
            C::ViewList => self.view_list(&crate::explorer::ViewList, window, cx),
            C::ViewIcons => self.show_icons(cx),
            C::ViewColumns => self.view_columns(&crate::explorer::ViewColumns, window, cx),
            C::ViewPhotos => self.view_photos(&crate::explorer::ViewPhotos, window, cx),
            C::SortBy(column) => self.pick_sort_column(column, cx),
            C::SortDirection(ascending) => self.pick_sort_direction(ascending, cx),
            C::FolderOrder(order) => self.pick_folder_order(order, cx),
            C::GroupOff => self.pick_group_off(cx),
            C::GroupBy(by) => self.pick_group_by(by, cx),
            C::FoldersOwnGroup => self.toggle_folders_own_group(cx),
            C::CollapseAllGroups => self.collapse_all_groups(cx),
            C::ExpandAllGroups => self.expand_all_groups(cx),
            C::CopyPath => self.copy_paths(&targets, cx),
            C::CopyRelativePath => self.copy_relative_paths(&targets),
            C::CopyAddress => self.copy_address(&targets),
            C::EditAddress => self.start_edit_path(window, cx),
            C::ClearHistory => crate::session_state::clear_recent_folders(cx),
            C::RevealInExplorer => self.reveal_in_explorer(&targets),
            C::KeepOnDevice | C::FreeUpSpace => {
                let pin = match (command, self.cloud_state(&targets)) {
                    (C::FreeUpSpace, _) => crate::shell::CloudPin::Free,
                    (_, Some(true)) => crate::shell::CloudPin::Default,
                    _ => crate::shell::CloudPin::Keep,
                };
                let paths: Vec<PathBuf> = targets.iter().map(|(p, _)| p.clone()).collect();
                let shell = Arc::clone(&self.services.shell);
                let tx = self.events_tx.clone();
                spawn_thread("cloud-pin", move || {
                    if let Err(e) = shell.set_cloud_pin(&paths, pin) {
                        let _ = tx.send(AppEvent::Notice(Err(t!(
                            "error.cloud_pin_failed",
                            error = e
                        )
                        .into_owned())));
                    }
                    // Done or not, some may have changed: their marks are read again.
                    let _ = tx.send(AppEvent::CloudPinned(paths));
                });
            }
            C::OpenTerminal => self.open_terminal(&targets),
            C::Compress => self.start_compress(&targets, cx),
            C::MoveToNewFolder => self.move_into_new_folder(cx),
            C::CopyToPeer | C::MoveToPeer => self.transfer_to_peer(command == C::MoveToPeer, cx),
            C::OpenInNewWindow => {
                // Several folders: as many windows as "Open in new tab" opens tabs.
                for (path, _) in targets
                    .into_iter()
                    .filter(|(_, is_dir)| *is_dir)
                    .take(crate::explorer::search_select::MAX_LOCATION_TABS)
                {
                    crate::instance::open_new_window(Some(path));
                }
            }
            C::OpenWith(ix) => {
                let app = open_with_list(&SettingsStore::global(cx).read(cx).settings)
                    .into_iter()
                    .nth(ix)
                    .map(|a| a.exe);
                match (targets.first().cloned(), app) {
                    (Some((path, _)), Some(app)) if in_archive(&path) => {
                        self.open_packed_with(path, app, cx);
                    }
                    (Some((path, _)), Some(app)) => {
                        crate::explorer::spawn_thread("open-with", move || {
                            let arg = arke_platform::terminal::argument(&app, path.clone().into());
                            if let Err(err) = std::process::Command::new(&app).arg(arg).spawn() {
                                log::warn!(
                                    "failed to use {} to open {}: {err}",
                                    app.display(),
                                    path.display()
                                );
                            }
                        });
                    }
                    _ => {}
                }
            }
            // An app Windows offers for the file's type, from its "Open with" submenu (#821).
            C::OpenWithType(ix) => {
                if let (Some((path, false)), Some(app)) =
                    (targets.first().cloned(), menu.type_apps.get(ix))
                {
                    self.open_with_type_app(path, app.id.clone(), Self::owner_from(window));
                }
            }
            C::Properties => {
                let mut targets = targets;
                // The background menu: the folder shown.
                if targets.is_empty()
                    && let Some(path) = self.current_path()
                {
                    targets.push((path.to_path_buf(), true));
                }
                self.open_properties(targets, cx);
            }
            // Windows' "Choose another app" dialog, with "Always", as Explorer opens it.
            C::ChooseApp => {
                if let Some((path, false)) = targets.first().cloned() {
                    self.choose_app(path, window, cx);
                }
            }
            C::ToggleSearchNetwork => {
                if let Some((path, true)) = targets.first().cloned() {
                    if crate::global_search::is_network_path(&path) {
                        crate::global_search::toggle_network(path, cx);
                    } else {
                        crate::global_search::toggle_local_exclusion(path, cx);
                    }
                }
            }
            C::AddToShelf => self.add_paths_to_shelf(targets.clone(), cx),
            C::TakeOffShelf => self.take_selected_off_shelf(cx),
            C::OpenFileLocation => {
                if let Some((path, false)) = targets.first().cloned() {
                    let shell = Arc::clone(&self.services.shell);
                    let tx = self.events_tx.clone();
                    spawn_thread("shortcut-target", move || {
                        let event = match shell.shortcut_target(&path) {
                            Some((target, _)) => AppEvent::RevealPath(target),
                            None => {
                                AppEvent::Notice(Err(t!("error.shortcut_no_target").into_owned()))
                            }
                        };
                        let _ = tx.send(event);
                    });
                }
            }
            C::OpenHitLocation => self.open_selected_hit_location(cx),
            C::OpenHitLocationInNewTab => self.open_selected_hit_locations_in_tabs(cx),
            C::GoToLinkTarget => {
                if let Some((path, _)) = targets.first().cloned() {
                    let fs = Arc::clone(&self.services.fs);
                    let tx = self.events_tx.clone();
                    spawn_thread("link-target", move || {
                        let event = match fs.read_link(&path) {
                            Ok(target) => AppEvent::RevealPath(target),
                            Err(error) => {
                                AppEvent::Notice(Err(
                                    t!("error.link_no_target", error = error).into_owned()
                                ))
                            }
                        };
                        let _ = tx.send(event);
                    });
                }
            }
            // The folder's own columns while it remembers its view (#1020); otherwise the
            // app-wide ones, the same switches as Settings.
            C::ToggleColumn(col) => {
                if let Some(columns) = self.own_columns_mut() {
                    columns.set_shown(col, !columns.shown(col));
                    self.remember_columns(cx);
                    cx.notify();
                } else {
                    SettingsStore::global(cx).update(cx, |store, cx| {
                        store.update(
                            |st| {
                                if let Some(on) = col.setting(st) {
                                    *on = !*on;
                                }
                            },
                            cx,
                        );
                    });
                }
            }
            C::FitColumn(col) => {
                self.autofit_column(col, window, cx);
            }
            C::FitColumns => {
                self.fit_all_columns(window, cx);
            }
            C::ResetColumnOrder => {
                if let Some(columns) = self.own_columns_mut() {
                    columns.set_order(crate::prefs::Col::MOVABLE);
                    self.remember_columns(cx);
                    cx.notify();
                } else {
                    SettingsStore::global(cx).update(cx, |store, cx| {
                        store.update(|st| st.column_order.clear(), cx);
                    });
                }
            }
            C::ImportSettings => {
                if let Some((path, false)) = targets.first().cloned() {
                    cx.emit(ExplorerEvent::ImportSettings(path));
                }
            }
            // The same as the buttons in the pane row.
            C::ToggleSync => cx.emit(ExplorerEvent::ToggleSync),
            C::ToggleCompare => cx.emit(ExplorerEvent::ToggleCompare),
            C::SetBackground => {
                if let Some((path, false)) = targets.first().cloned() {
                    crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
                        store.update(|s| s.background_image = Some(path), cx);
                    });
                }
            }
            C::Side(..) => Self::run_side_row(command, cx),
            C::Custom(key) => self.run_custom(key, &targets, cx),
            // Disabled rows like "Loading..."; never executed.
            C::TurnTags(on) => self.turn_tags(on, cx),
            C::DropCancel
            | C::MoreOptions
            | C::PinPending(_)
            | C::Recalled(_)
            | C::ToggleTag(_)
            | C::MakeTag => {}
            C::Shell(_) | C::ShellPart { .. } if shares => {
                self.release_menus(keep.into_iter().chain(others));
                self.share_files(&targets, cx);
            }
            C::Shell(_) | C::ShellPart { .. } if starts => {
                self.release_menus(keep.into_iter().chain(others));
                self.add_to_start(&targets);
            }
            C::Shell(id) => {
                if let Some(session) = menu.shell_session {
                    let at = (targets.as_slice(), menu.position);
                    self.invoke_shell_menu(session, id, others, at, window);
                }
            }
            C::ShellPart { session, id } => {
                let at = (targets.as_slice(), menu.position);
                self.invoke_shell_menu(session, id, others, at, window);
            }
            C::TogglePin => self.toggle_favorite(&targets, cx),
        }
        cx.notify();
    }

    pub(in crate::explorer) fn open_targets(
        &mut self,
        targets: &[(PathBuf, bool)],
        cx: &mut Context<Self>,
    ) {
        if let [(path, true)] = targets {
            self.navigate(path.clone(), arke_core::NavKind::New, cx);
            return;
        }
        // Multiple selection: open all files at once (#747). Only one folder could be entered,
        // so folders are ignored.
        let files = targets
            .iter()
            .filter(|(_, is_dir)| !is_dir)
            .map(|(path, _)| path.clone())
            .collect();
        self.open_files(files, cx);
    }

    /// "Copy path": one path per line, written as Settings › Context menu says (#408 #391): in
    /// quotes, as Explorer's "Copy as path" does, unless it was changed.
    pub(crate) fn copy_paths(&self, targets: &[(PathBuf, bool)], cx: &gpui::App) {
        let style =
            SettingsStore::try_global(cx).map_or_default(|s| s.read(cx).settings.copy_path_style);
        let text = if targets.is_empty() {
            self.current_path()
                .map_or_default(|p| style.format(&shown_text(p)))
        } else {
            targets
                .iter()
                .map(|(p, _)| style.format(&shown_text(p)))
                .collect::<Vec<_>>()
                .join("\r\n")
        };
        let count = targets.len().max(1);
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("copy-path", move || {
            let result = shell
                .set_clipboard_text(&text)
                .map(|()| tn!("notice.paths_copied", count).into_owned())
                .map_err(|e| e.to_string());
            let _ = tx.send(AppEvent::Notice(result));
        });
    }

    /// "Copy relative path" in the Details tree: each item's path below the folder shown
    /// (`src\ui\view.rs`), one per line and unquoted, like VS Code. Servers get `/`.
    fn copy_relative_paths(&self, targets: &[(PathBuf, bool)]) {
        let Some(here) = self.current_path() else {
            return;
        };
        // What is in an archive is copied the way its full path is, as a path through the archive.
        let server = matches!(site_of(here), Site::Server(_));
        let here = shown(here);
        let lines: Vec<String> = targets
            .iter()
            .filter_map(|(path, _)| {
                let path = shown(path);
                let rel = path.strip_prefix(&here).ok()?.display().to_string();
                Some(if server { rel.replace('\\', "/") } else { rel })
            })
            .collect();
        if lines.is_empty() {
            return;
        }
        let count = lines.len();
        let text = lines.join("\r\n");
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("copy-relative-path", move || {
            let result = shell
                .set_clipboard_text(&text)
                .map(|()| tn!("notice.paths_copied", count).into_owned())
                .map_err(|e| e.to_string());
            let _ = tx.send(AppEvent::Notice(result));
        });
    }

    /// Path bar "Copy address": plain path without quotes; network locations as `\\server\share\…`.
    fn copy_address(&self, targets: &[(PathBuf, bool)]) {
        let Some(path) = targets
            .first()
            .map(|(p, _)| p.clone())
            .or_else(|| self.current_path().map(std::path::Path::to_path_buf))
        else {
            return;
        };
        let text = shown_text(&path);
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("copy-address", move || {
            let result = shell
                .set_clipboard_text(&text)
                .map(|()| t!("notice.address_copied").into_owned())
                .map_err(|e| e.to_string());
            let _ = tx.send(AppEvent::Notice(result));
        });
    }

    /// Ctrl+Shift+C: same as the menu's "Copy as path" (quoted, one per line; current folder if
    /// nothing is selected).
    pub(in crate::explorer) fn copy_as_path(
        &mut self,
        _: &crate::explorer::CopyAsPath,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets = self.menu_targets();
        self.copy_paths(&targets, cx);
        cx.notify();
    }

    /// Creates a shortcut in `dest` for each of `sources` in the background. The watcher updates
    /// the list.
    pub(crate) fn create_shortcuts(
        &mut self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.create_shortcuts_to(move |_| Ok(sources), dest, cx);
    }

    /// Whether "Paste shortcut" has something to do in the folder `dest`: files with paths of
    /// their own on the clipboard, and a folder on a disk (a format check only).
    pub(crate) fn can_paste_shortcut(&self, dest: &Path) -> bool {
        !off_disk(dest) && self.services.shell.clipboard_has_paths()
    }

    /// "Paste shortcut": a shortcut in the folder shown to each file on the clipboard, copied or
    /// cut, which leaves the files where they are, as in File Explorer (#2462).
    pub(in crate::explorer) fn paste_shortcut(
        &mut self,
        _: &PasteShortcut,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dest) = self.current_path().map(PathBuf::from) else {
            return;
        };
        if !self.can_paste_shortcut(&dest) {
            return;
        }
        self.create_shortcuts_to(
            |shell| {
                let files = shell.clipboard_files()?;
                Ok(files.map_or_else(Vec::new, |(files, _)| files.paths))
            },
            dest,
            cx,
        );
    }

    /// Creates a shortcut in `dest` for each path `sources` gives, which is asked in the
    /// background too.
    fn create_shortcuts_to(
        &self,
        sources: impl FnOnce(&dyn Shell) -> Result<Vec<PathBuf>, ShellError> + Send + 'static,
        dest: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        crate::explorer::spawn_thread("create-shortcuts", move || {
            let made = sources(&*shell).and_then(|sources| shell.create_shortcuts(&sources, &dest));
            let event = match made {
                Ok(items) if items.is_empty() => return,
                Ok(items) => {
                    let verb = "menu.new_shortcut";
                    AppEvent::Made { verb, items }
                }
                Err(err) => {
                    let why = t!("dnd.shortcut_failed", error = err);
                    AppEvent::Notice(Err(why.into_owned()))
                }
            };
            let _ = tx.send(event);
        });
        cx.notify();
    }

    /// Opens a terminal in the selected folder, or the current one if nothing is selected.
    pub(crate) fn open_terminal(&self, targets: &[(PathBuf, bool)]) {
        let dir = match targets.first() {
            Some((p, true)) => p.clone(),
            Some((_, false)) => return,
            None => match self.current_path() {
                Some(p) => p.to_path_buf(),
                None => return,
            },
        };
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("terminal", move || {
            if let Err(e) = shell.open_terminal(&dir) {
                let _ = tx.send(AppEvent::Notice(Err(t!(
                    "error.terminal_failed",
                    error = e
                )
                .into_owned())));
            }
        });
    }

    /// Windows' own "Open with" dialog for `path`, owned by this window.
    pub(crate) fn choose_app(&self, path: PathBuf, window: &Window, cx: &mut gpui::App) {
        let owner = Self::owner_from(window);
        if in_archive(&path) {
            self.choose_app_for_packed(path, owner, cx);
            return;
        }
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        crate::explorer::spawn_thread("choose-app", move || {
            if let Err(err) = shell.choose_app(&path, owner) {
                let name = path
                    .file_name()
                    .map_or_default(|n| n.to_string_lossy().into_owned());
                let _ = tx.send(crate::explorer::AppEvent::Notice(Err(t!(
                    "error.open_failed",
                    name = name,
                    error = err
                )
                .into_owned())));
            } else {
                crate::explorer::packed::say_copies_stay_copies(&path, &tx);
            }
        });
    }

    fn reveal_in_explorer(&self, targets: &[(PathBuf, bool)]) {
        let (path, select) = match targets.first() {
            Some((p, _)) => (p.clone(), true),
            None => match self.current_path() {
                Some(p) => (p.to_path_buf(), false),
                None => return,
            },
        };
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("reveal", move || {
            if let Err(e) = shell.reveal_in_explorer(&path, select) {
                let _ = tx.send(AppEvent::Notice(Err(
                    t!("error.reveal_failed", error = e).into_owned()
                )));
            }
        });
    }

    /// Arke's own Properties window for `targets` (full path, whether it is a folder). None for
    /// items on a server, whose menu has no Properties either: the window would walk their folders
    /// and read their pictures, which means downloading them. Of items in an archive it shows what
    /// the archive says (`properties/archived.rs`).
    pub(crate) fn open_properties(&self, targets: Vec<(PathBuf, bool)>, cx: &mut Context<Self>) {
        let outside = |path: &PathBuf| off_disk(path) && !in_archive(path);
        if targets.iter().any(|(path, _)| outside(path)) {
            return;
        }
        let services = self.services.clone();
        // Opened once the menu or key press that asked for it is done with this window.
        cx.defer(move |cx| {
            crate::properties::open(services, targets, cx);
        });
    }
}
