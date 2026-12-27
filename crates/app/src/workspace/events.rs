// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What a pane asks of its window: its events, signing in to network and remote folders, and a
//! path bar folder's menu.

use std::path::{Path, PathBuf};

use arke_core::NavKind;
use gpui::{Context, Entity, Window};

use super::sides::Spot;
use super::{Workspace, sidebar};
use crate::explorer::{Explorer, ExplorerEvent};
use crate::net_dialog::NetDialogKind;
use crate::settings::SettingsStore;

/// Where to reopen `asked` after signing in at `signed_in`: the same folder, but with the user
/// that signed in when it is on the same server and typed without that user (an address like
/// `http://host/` has no password saved under it, so asking again would never end).
pub(crate) fn reopen_path_after_sign_in(asked: PathBuf, signed_in: &Path) -> PathBuf {
    use arke_core::remote::RemoteUrl;
    let (Some(url), Some(done)) = (
        RemoteUrl::from_path(&asked),
        RemoteUrl::from_path(signed_in),
    ) else {
        return asked;
    };
    if url.scheme != done.scheme
        || url.host != done.host
        || url.port != done.port
        || url.user == done.user
    {
        return asked;
    }
    RemoteUrl {
        user: done.user,
        ..url
    }
    .to_path()
}

impl Workspace {
    /// A remote folder needs a login: asks for it, with the key file saved for that server.
    fn remote_login(
        &mut self,
        path: &Path,
        view: &Entity<Explorer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key_file = arke_core::remote::RemoteUrl::from_path(path).and_then(|url| {
            SettingsStore::global(cx)
                .read(cx)
                .settings
                .remote_places
                .iter()
                .filter_map(|p| Some((arke_core::remote::RemoteUrl::from_path(&p.url)?, p)))
                .find(|(saved, _)| saved.same_origin(&url))
                .and_then(|(_, p)| p.key_file.clone())
        });
        self.open_net_dialog(
            NetDialogKind::RemoteLogin {
                url: path.to_path_buf(),
                key_file,
            },
            Some((view.clone(), path.to_path_buf())),
            window,
            cx,
        );
    }

    /// Right-click on a folder of a path bar: the sidebar's menu for it (#257). A drive or share
    /// root is the place itself, with its own rows.
    fn show_folder_menu(
        &mut self,
        path: &Path,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let depth = usize::from(path.parent().is_some());
        let items = self.folder_menu(path, sidebar::MenuFor::PathBar { depth }, cx);
        self.open_folder_menu(position, items, false, window, cx);
    }

    /// A pane arrived at a folder: the timeline, Recent, remembered places.
    fn on_navigated(
        &mut self,
        source: &Entity<Explorer>,
        (tab_ix, pane_ix): (usize, usize),
        path: &Path,
        (stepped, kind): (bool, NavKind),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if stepped {
            self.note_navigation(source.entity_id(), cx);
        }
        // A page that gave way to this folder had the keyboard focus: the list takes it back, or
        // Alt+Left and Alt+Right would find nothing to act on. A step of the history lands here
        // before the page is dropped by a frame, and its focus handle may live on, so drop what
        // this arrival made stale first and move the focus whatever it is on now.
        let stepped_by_history = matches!(
            kind,
            NavKind::Back | NavKind::Forward | NavKind::Jump { .. }
        );
        if stepped_by_history && self.active_view().entity_id() == source.entity_id() {
            self.recycle_follow_navigation(cx);
            self.home_follow_navigation(cx);
            if !self.page_shown() {
                self.focus_active(window, cx);
            }
        } else if kind != NavKind::Refresh
            && window.focused(cx).is_none()
            && self.active_view().entity_id() == source.entity_id()
        {
            self.focus_active(window, cx);
        }
        self.history_landed(source.entity_id(), kind, cx);
        crate::search_history::SearchHistory::record(path, true, cx);
        // The recent folders and the Network list change in memory only, written at the next
        // moment that saves the session (`session_state.rs`); no setting changes.
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.state.remember(path, s.settings.remember_folders);
            s.remember_share(path, cx);
        });
        self.pane_navigated(tab_ix, pane_ix, path, cx);
    }

    /// History stepped onto a page, or off one back to the folder under it.
    fn on_history_page(
        &mut self,
        source: &Entity<Explorer>,
        event: &ExplorerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = match event {
            ExplorerEvent::PageShown { page, kind } => {
                self.show_history_page(source, *page, window, cx);
                *kind
            }
            ExplorerEvent::PageHidden { kind } => {
                self.hide_pages_of(source, window, cx);
                *kind
            }
            _ => return,
        };
        self.history_landed(source.entity_id(), kind, cx);
    }

    /// A remote folder changed (servers send no change notifications): every pane showing it
    /// relists, but `except`: the pane that told us, which has relisted itself.
    pub(crate) fn reload_remote(
        &self,
        path: &Path,
        except: Option<&Entity<Explorer>>,
        cx: &mut Context<Self>,
    ) {
        let views: Vec<_> = self
            .tabs
            .iter()
            .flat_map(|t| t.panes.iter().map(|p| p.view.clone()))
            .filter(|view| except != Some(view))
            .collect();
        for view in views {
            view.update(cx, |v, cx| v.reload_if_showing(path, cx));
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one short arm for each event a pane sends the window"
    )]
    pub(super) fn on_explorer_event(
        &mut self,
        source: &Entity<Explorer>,
        event: &ExplorerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((tab_ix, pane_ix)) = self.locate(source) else {
            return;
        };
        match event {
            ExplorerEvent::OpenInNewTab { path, activate } => {
                self.open_child_tab(tab_ix, path.clone(), *activate, window, cx);
            }
            ExplorerEvent::OpenInSplit { path } => {
                self.open_in_split(tab_ix, pane_ix, path.clone(), window, cx);
            }
            ExplorerEvent::OpenBeside { folders } => {
                self.open_beside(source, folders, window, cx);
            }
            ExplorerEvent::LockedNav { path, select } => {
                self.open_child_tab(tab_ix, path.clone(), true, window, cx);
                if !select.is_empty() {
                    self.active_view()
                        .update(cx, |e, cx| e.select_in_folder(path, select.clone(), cx));
                }
            }
            ExplorerEvent::OpenLocations { folders } => {
                self.open_locations(source, tab_ix, folders, window, cx);
            }
            ExplorerEvent::LockedNewItem { dir, kind } => {
                self.open_child_tab(tab_ix, dir.clone(), true, window, cx);
                let (dir, kind) = (dir.clone(), *kind);
                self.active_view()
                    .update(cx, |e, cx| e.create_on_arrival(kind, dir, cx));
            }
            ExplorerEvent::ToggleSplit => {
                self.toggle_split(
                    Spot {
                        tab: tab_ix,
                        pane: pane_ix,
                    },
                    window,
                    cx,
                );
            }
            ExplorerEvent::Activated => self.activate_pane(tab_ix, pane_ix, window, cx),
            // The question is drawn over the pane that asks: its tab comes forward (#642).
            ExplorerEvent::ConflictAsked if tab_ix != self.active => {
                self.activate_pane(tab_ix, pane_ix, window, cx);
            }
            ExplorerEvent::ConflictAsked => {}
            ExplorerEvent::NetLogin(path) if arke_core::remote::is_remote(path) => {
                self.remote_login(path, source, window, cx);
            }
            ExplorerEvent::ArchivePassword(ask) => self.ask_password(source, ask, window, cx),
            ExplorerEvent::NetLogin(path) => {
                // The pane that asked (`locate` found it at tab_ix, pane_ix) reopens the path.
                let view = Some(source.clone());
                // Log in to the share root (\\server\share), not a folder below it; for an
                // archive, to the share its file is on.
                let file = arke_core::archive_path::holding_file(path);
                let share = arke_core::net::share_root(&file).unwrap_or(file);
                self.open_net_dialog(
                    NetDialogKind::Login { share },
                    view.map(|v| (v, path.clone())),
                    window,
                    cx,
                );
            }
            // Record once per real navigation. Doing this in observe would make two panes trigger each other via settings.
            ExplorerEvent::PageShown { .. } | ExplorerEvent::PageHidden { .. } => {
                self.on_history_page(source, event, window, cx);
            }
            // In a pane not looked at, the folder under the page shows, as when a page closes.
            ExplorerEvent::PageBack(page) => {
                if self.active_view().entity_id() == source.entity_id() && !self.page_shown() {
                    self.show_history_page(source, *page, window, cx);
                }
            }
            // The bin is the page with a listing of its own to read again.
            ExplorerEvent::RefreshPage(page) => {
                if *page == arke_core::NavPage::RecycleBin {
                    self.recycle_reload(source, cx);
                }
            }
            ExplorerEvent::OpenHome => self.open_home(false, window, cx),
            ExplorerEvent::UpToHome(drive) => self.open_home_from_drive(drive, window, cx),
            ExplorerEvent::PathFromHome(path) => self.path_from_home(source, path, window, cx),
            ExplorerEvent::Navigated {
                path,
                stepped,
                kind,
            } => self.on_navigated(
                source,
                (tab_ix, pane_ix),
                path,
                (*stepped, *kind),
                window,
                cx,
            ),
            ExplorerEvent::ToggleSync => self.toggle_sync(cx),
            ExplorerEvent::RenamePlace(path) => self.rename_shown_place(path, window, cx),
            ExplorerEvent::FolderMenu { path, position } => {
                self.show_folder_menu(path, *position, window, cx);
            }
            ExplorerEvent::ToggleCompare => self.toggle_compare(cx),
            ExplorerEvent::SelectDifferences => self.select_differences(cx),
            ExplorerEvent::RemoteChanged(path) => self.reload_remote(path, Some(source), cx),
            ExplorerEvent::FoldersChanged { dir, gone, new } => {
                self.tree_names_changed(dir, gone, new, cx);
            }
            ExplorerEvent::PathsGone(paths) => {
                self.tree_folders_changed(paths, &[], cx);
                self.relist_gone_folders(paths, cx);
            }
            ExplorerEvent::FolderRescanned(dir) => self.tree_folder_rescanned(dir, cx),
            ExplorerEvent::WindowMenu(position) => self.open_window_menu(*position, window, cx),
            ExplorerEvent::LayoutMenu {
                item,
                shown,
                position,
                by_key,
            } => self.open_pane_bar_menu(*item, shown, *position, *by_key, cx),
            ExplorerEvent::HistoryMenu { back, position } => {
                self.open_history_menu(source, *back, *position, cx);
            }
            ExplorerEvent::SideMenu(row) => self.run_side_menu_row(source, *row, window, cx),
            ExplorerEvent::ImportSettings(path) => {
                self.import_settings_from_menu(path.clone(), window, cx);
            }
            ExplorerEvent::FocusOtherPane => {
                if let Some(beside) = self.beside(Spot {
                    tab: tab_ix,
                    pane: pane_ix,
                }) {
                    self.activate_pane(beside.tab, beside.pane, window, cx);
                }
            }
            ExplorerEvent::StepStop(forward) => {
                self.step_stop(*forward, window, cx);
            }
            ExplorerEvent::Arrived { dir, names } => {
                let spot = Spot {
                    tab: tab_ix,
                    pane: pane_ix,
                };
                self.select_arrived_beside(spot, dir, names, cx);
            }
        }
    }

    /// A copy or move from the pane `from` landed in `dir`: if the other side of the split shows
    /// it, select the items there, so Copy to/Move to and drags across show their result.
    fn select_arrived_beside(
        &self,
        from: Spot,
        dir: &Path,
        names: &[std::sync::Arc<str>],
        cx: &mut Context<Self>,
    ) {
        if let Some(beside) = self.beside(from) {
            self.view_at(beside).update(cx, |e, cx| {
                if e.current_path() == Some(dir) {
                    e.select_arrived(names.to_vec(), cx);
                }
            });
        }
    }
}

#[cfg(test)]
mod sign_in_reopen_tests {
    use super::reopen_path_after_sign_in as reopen;
    use std::path::PathBuf;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn fills_in_the_user_that_signed_in() {
        let done = p("http://arke@127.0.0.1:63110");
        assert_eq!(
            reopen(p("http://127.0.0.1:63110/docs/a"), &done),
            p("http://arke@127.0.0.1:63110/docs/a")
        );
        assert_eq!(
            reopen(p("http://127.0.0.1:63110"), &done),
            p("http://arke@127.0.0.1:63110")
        );
        assert_eq!(
            reopen(p("http://other@127.0.0.1:63110/docs"), &done),
            p("http://arke@127.0.0.1:63110/docs")
        );
    }

    #[test]
    fn leaves_everything_else_alone() {
        let done = p("http://arke@127.0.0.1:63110/x");
        for same in [
            "http://arke@127.0.0.1:63110/docs",
            "http://127.0.0.1:63111/docs",
            "https://127.0.0.1:63110/docs",
            "http://example.com:63110/docs",
            r"\\server\share\docs",
            r"C:\docs",
        ] {
            assert_eq!(reopen(p(same), &done), p(same), "{same}");
        }
    }
}
