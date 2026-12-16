//! Running what was picked in a menu, and the commands only a menu has: copying paths, opening
//! a terminal or Windows' "Open with", revealing in File Explorer.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{Context, Window};
use rust_i18n::t;

use super::archive::is_archive;
use super::{MenuCommand, open_with_list};
use crate::explorer::ops::{
    CutFiles, DeleteFiles, DeletePermanently, NewFolder, PasteFiles, RenameFile,
};
use crate::explorer::preview::PreviewPane;
use crate::explorer::{AppEvent, Explorer, ExplorerEvent, Refresh, ViewDetails, spawn_thread};
use crate::settings::SettingsStore;
use crate::shell::SHARE_VERB;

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
        if let C::PinPending(ix) = command {
            // Its source is still being read: it runs as soon as it is in (`run_pending_pin`).
            if let Some(menu) = self.context_menu.open.as_mut() {
                menu.pending = menu.coming.get(ix).cloned();
            }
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
        // The menu of a place outside the list: the window runs Arke's rows, as they aren't about
        // what is selected here, and Windows' run as below.
        if menu.by_window && keep.is_none() {
            Self::run_side_row(command, cx);
            cx.notify();
            return;
        }
        let shares = menu
            .verb_of(command)
            .is_some_and(|verb| verb.eq_ignore_ascii_case(SHARE_VERB));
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
            C::OpenInNewTab => {
                if !Self::open_folders_in_tabs(&targets, cx)
                    && let Some((path, true)) = targets.first().cloned()
                {
                    cx.emit(ExplorerEvent::OpenInNewTab {
                        path,
                        activate: true,
                    });
                }
            }
            C::OpenInSplit => {
                if let Some((path, true)) = targets.first().cloned() {
                    cx.emit(ExplorerEvent::OpenInSplit { path });
                }
            }
            C::ExtractToFolder | C::ExtractHere => {
                // Several selected: each in turn, in the order of the selection (#407).
                for (path, dir) in &targets {
                    if !dir && is_archive(path) {
                        self.extract_archive(path.clone(), command == C::ExtractHere, None, cx);
                    }
                }
            }
            C::Cut => self.cut_files(&CutFiles, window, cx),
            // The files' menu copies files, whatever text the preview has selected.
            C::Copy => self.put_on_clipboard(false, cx),
            C::CopyText => {
                self.preview.read(cx).copy_text();
            }
            C::SelectAllText => self.preview.update(cx, PreviewPane::select_all_text),
            // From a folder's menu: into that folder; from the background's: into this one.
            C::Paste => match targets.first() {
                Some((folder, true)) => self.paste_into(folder.clone(), cx),
                _ => self.paste_files(&PasteFiles, window, cx),
            },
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
            C::ClearHistory => {
                crate::settings::SettingsStore::global(cx)
                    .update(cx, |s, cx| s.update(|st| st.recent.clear(), cx));
            }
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
                if let (Some((path, _)), Some(app)) = (targets.first().cloned(), app) {
                    crate::explorer::spawn_thread("open-with", move || {
                        if let Err(err) = std::process::Command::new(&app).arg(&path).spawn() {
                            log::warn!(
                                "failed to use {} to open {}: {err}",
                                app.display(),
                                path.display()
                            );
                        }
                    });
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
                    self.choose_app(path, window);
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
            C::Side(_) => Self::run_side_row(command, cx),
            // Disabled rows like "Loading..."; never executed.
            C::DropCancel | C::MoreOptions | C::PinPending(_) => {}
            C::Shell(_) | C::ShellPart { .. } if shares => {
                self.share_files(&targets, keep.into_iter().chain(others), cx);
            }
            C::Shell(id) => {
                if let Some(session) = menu.shell_session {
                    self.invoke_shell_menu(session, id, others, menu.position, window);
                }
            }
            C::ShellPart { session, id } => {
                self.invoke_shell_menu(session, id, others, menu.position, window);
            }
            C::TogglePin => self.toggle_favorite(&targets, cx),
        }
        cx.notify();
    }

    fn open_targets(&mut self, targets: &[(PathBuf, bool)], cx: &mut Context<Self>) {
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
                .map_or_default(|p| style.format(&p.display().to_string()))
        } else {
            targets
                .iter()
                .map(|(p, _)| style.format(&p.display().to_string()))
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
        let remote = arke_core::remote::is_remote(here);
        let lines: Vec<String> = targets
            .iter()
            .filter_map(|(path, _)| path.strip_prefix(here).ok())
            .map(|rel| {
                let rel = rel.display().to_string();
                if remote { rel.replace('\\', "/") } else { rel }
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
        let text = path.display().to_string();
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
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        crate::explorer::spawn_thread("create-shortcuts", move || {
            let event = match shell.create_shortcuts(&sources, &dest) {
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
    pub(crate) fn choose_app(&self, path: PathBuf, window: &Window) {
        let shell = Arc::clone(&self.services.shell);
        let owner = Self::owner_from(window);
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

    /// Arke's own Properties window for `targets` (full path, whether it is a folder).
    pub(crate) fn open_properties(&self, targets: Vec<(PathBuf, bool)>, cx: &mut Context<Self>) {
        let services = self.services.clone();
        // Opened once the menu or key press that asked for it is done with this window.
        cx.defer(move |cx| {
            crate::properties::open(services, targets, cx);
        });
    }
}
