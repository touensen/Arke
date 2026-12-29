// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Where a tab is: going to a folder (or a page), pinned tabs, discs and retries after a
//! failure, back and forward through history, up, refresh and reload.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use arke_core::{History, ListOptions, Location, NavKind, NavPage, Selection};
use gpui::{App, Context, ScrollStrategy, SharedString, Window};

use super::search_select::Fresh;
use super::{
    AppEvent, ErrorAction, Explorer, ExplorerEvent, GoBack, GoForward, GoUp, HISTORY_MENU_MAX,
    PageClosed, PendingNav, Printers, Refresh, ToggleExtensions, ToggleHidden, same_folder,
    spawn_thread,
};
use crate::settings::SettingsStore;

/// Delay before showing "loading" for a pending listing, so fast folders don't flash blank.
const LOADING_DELAY: Duration = Duration::from_millis(150);

/// How long a pinned tab waits to learn whether a path typed in it is a file before opening it
/// in a new tab anyway.
const LOCKED_PROBE_WAIT: Duration = Duration::from_millis(500);

/// A pane that wants the list of places (the sidebar's drives and folders).
pub(crate) struct PlacesTarget {
    shell: Arc<dyn crate::shell::Shell>,
    tx: flume::Sender<AppEvent>,
}

/// Reads the places once, on a thread of its own, and gives the same list to every pane in
/// `targets`: a drive coming or going used to be read again by each pane of each tab of each
/// window, each asking every drive for its volume, space and cloud root.
pub(crate) fn reload_places_of(targets: Vec<PlacesTarget>) {
    let Some(first) = targets.first() else {
        return;
    };
    let shell = Arc::clone(&first.shell);
    spawn_thread("places", move || {
        let places = shell.load_places();
        for target in targets {
            let _ = target.tx.send(AppEvent::Places(places.clone()));
        }
    });
}

impl Explorer {
    /// Path to show right now: the target while navigating, so feedback is immediate. `None` while
    /// the pane lists the shelf, which is in no folder.
    pub(crate) fn display_path(&self) -> Option<&Path> {
        self.kept_path().filter(|_| !self.shows_shelf())
    }

    /// The folder the pane is on, or would be without the shelf's list over it: what its tab is
    /// kept by (the session, a closed tab, a tab moved to another window).
    pub(crate) fn kept_path(&self) -> Option<&Path> {
        self.pending
            .as_ref()
            .map(|p| p.path.as_path())
            .or_else(|| self.model.as_ref().map(|m| m.path.as_path()))
            .or_else(|| self.failed.as_ref().map(|f| f.path.as_path()))
    }

    /// This pane shows where the folder shortcut `shortcut` leads, having gone through it.
    pub(crate) fn reached_through(&self, shortcut: &Path) -> bool {
        let Some(here) = self.display_path() else {
            return false;
        };
        self.shortcut_origins
            .iter()
            .any(|(from, to)| same_folder(from, shortcut) && same_folder(to, here))
    }

    /// The folder listed, which is where a paste, a new folder or a drop goes. `None` while the
    /// pane lists the shelf.
    pub(crate) fn current_path(&self) -> Option<&Path> {
        self.model
            .as_ref()
            .filter(|_| !self.shows_shelf())
            .map(|m| m.path.as_path())
    }

    /// Relists if this folder is shown (after another pane changed it on a server).
    pub(crate) fn reload_if_showing(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.current_path() == Some(path) {
            self.reload(cx);
        }
    }

    /// The folder shown isn't one on this PC's file system: it is on a server or a phone, or in
    /// an archive.
    pub(crate) fn off_disk(&self) -> bool {
        self.display_path().is_some_and(arke_core::site::off_disk)
    }

    /// Whether `path` is in an archive that can't be changed: says why on the pane then. For what
    /// would otherwise ask or start something first.
    pub(super) fn refused_in_archive(&mut self, path: &Path, cx: &mut Context<Self>) -> bool {
        let Some(reason) = self.fixed_archive(path) else {
            return false;
        };
        self.error = Some(reason.to_string());
        cx.notify();
        true
    }

    /// Tab title: the folder's ([`Self::folder_title`]), or "Search results in …" while search
    /// results show in its place, as File Explorer names a search tab (#562).
    pub(crate) fn tab_title(&self) -> SharedString {
        match self.search_place() {
            Some(place) => t!("search.results_in", place = place).into_owned().into(),
            None => self.folder_title(),
        }
    }

    /// The folder's name for its tab: the folder name (`C:\` for drive roots, the share name for
    /// `\server\share`), the name given to a mapped drive or network place, or a known folder's
    /// own name wherever it was moved to (#1820). The shelf's list is named after the shelf.
    pub(crate) fn folder_title(&self) -> SharedString {
        if self.shows_shelf() {
            return t!("shelf.title").into_owned().into();
        }
        match self.display_path() {
            Some(p) => self
                .place_name(p)
                .unwrap_or_else(|| tab_title_for(p))
                .into(),
            None => "Arke".into(),
        }
    }

    /// The name a place has of its own: one given to a mapped drive or network place, or a
    /// known folder's (Desktop, Downloads...), where the user keeps it, or the name its
    /// `desktop.ini` gives it, as the list showed it. Every place that names a folder (tab,
    /// window title, path bar, columns) asks here (#1820, #2125).
    pub(crate) fn place_name(&self, path: &Path) -> Option<String> {
        crate::place_names::shown_name(&self.display.place_names, path)
            .or_else(|| self.known.name_of(path).map(str::to_owned))
            .or_else(|| self.localized.of(path).map(str::to_owned))
    }

    /// What a folder is called: [`Self::place_name`], else as [`crate::place_names::folder_name`].
    pub(crate) fn path_label(&self, path: &Path) -> String {
        self.place_name(path)
            .unwrap_or_else(|| crate::place_names::folder_name(path))
    }

    /// Sends a navigation request and returns immediately. The switch happens when the first result
    /// arrives.
    pub(crate) fn navigate(&mut self, path: PathBuf, kind: NavKind, cx: &mut Context<Self>) {
        self.navigate_selecting(path, kind, None, cx);
    }

    pub(crate) fn navigate_selecting(
        &mut self,
        path: PathBuf,
        kind: NavKind,
        select: Option<Arc<str>>,
        cx: &mut Context<Self>,
    ) {
        self.navigate_selecting_all(path, kind, select.into_iter().collect(), cx);
    }

    /// Like [`Self::navigate`], selecting every name in `select` once the folder is listed.
    pub(crate) fn navigate_selecting_all(
        &mut self,
        path: PathBuf,
        kind: NavKind,
        select: Vec<Arc<str>>,
        cx: &mut Context<Self>,
    ) {
        // Remote URLs and places in archives in one spelling (`Path::join` adds backslashes), so
        // history and the sidebar compare them right.
        let path = arke_core::site::canonical(path);
        // A saved search (`*.search-ms`) has no folder to list: the shell runs it, whatever opened
        // it (a row, the path bar, a favorite).
        if kind != NavKind::Refresh && arke_core::path::is_saved_search(&path) {
            self.open_file_elsewhere(path, cx);
            return;
        }
        // A pinned tab keeps its folder (QTTabBar's locked tabs): somewhere else opens beside it.
        if kind != NavKind::Refresh && self.locked_elsewhere(&path) {
            cx.emit(ExplorerEvent::LockedNav { path, select });
            return;
        }
        self.go_to(path, kind, select, cx);
    }

    /// The pane keeps its folder and `path` is another one, or it lists the shelf, which every
    /// folder is outside of.
    pub(super) fn locked_elsewhere(&self, path: &Path) -> bool {
        self.shows_shelf()
            || (self.keeps_folder()
                && self
                    .display_path()
                    .is_some_and(|here| !same_folder(here, path)))
    }

    /// The pane is pinned and has a folder to keep. One whose folder can't be shown (renamed,
    /// deleted, a drive or server gone: the error page) can be pointed somewhere else in place.
    pub(crate) const fn keeps_folder(&self) -> bool {
        self.locked && !(self.failed.is_some() || (self.model.is_none() && self.pending.is_none()))
    }

    /// A path typed in a pinned tab's path bar opens beside it. A file isn't a folder to open a
    /// tab on: it opens, and its folder shows it selected, in this tab when that is the pinned
    /// folder. Whether it is a file is asked off the UI thread; a slow answer (a sleeping server)
    /// leaves it to the new tab, which handles files itself.
    pub(super) fn locked_nav(
        &mut self,
        path: PathBuf,
        select: Vec<Arc<str>>,
        cx: &mut Context<Self>,
    ) {
        let path = arke_core::site::canonical(path);
        if arke_core::site::off_disk(&path) || path.file_name().is_none() {
            cx.emit(ExplorerEvent::LockedNav { path, select });
            return;
        }
        let fs = Arc::clone(&self.services.fs);
        let shell = Arc::clone(&self.services.shell);
        let probe = path.clone();
        let probed = crate::ask::on_thread("locked-nav-probe", move || {
            let (stat_tx, stat_rx) = flume::bounded(1);
            spawn_thread("locked-nav-stat", move || {
                // Written with a separator at its end, an archive is a folder to the new tab.
                let is_file = !arke_core::path::ends_with_separator(&probe)
                    && fs.stat(&probe).is_ok_and(|e| !e.is_dir_like());
                // An archive Arke goes into is a folder to open a tab on.
                let folder = super::enter::as_folder(&probe)
                    .filter(|_| is_file && super::enter::opens_here(&*shell, &probe));
                let _ = stat_tx.send((is_file, folder));
            });
            stat_rx.recv_timeout(LOCKED_PROBE_WAIT).unwrap_or_default()
        });
        cx.spawn(async move |this, cx| {
            let (is_file, folder) = probed.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| match folder {
                Some(path) => cx.emit(ExplorerEvent::LockedNav { path, select }),
                None => this.finish_locked_nav(path, select, is_file, cx),
            });
        })
        .detach();
    }

    fn finish_locked_nav(
        &mut self,
        path: PathBuf,
        select: Vec<Arc<str>>,
        is_file: bool,
        cx: &mut Context<Self>,
    ) {
        let file = is_file
            .then(|| Some((arke_core::path::parent(&path)?, path.file_name()?)))
            .flatten();
        let Some((parent, name)) = file else {
            cx.emit(ExplorerEvent::LockedNav { path, select });
            return;
        };
        let name: Arc<str> = name.to_string_lossy().into();
        self.open_file(path.clone(), cx);
        if self
            .display_path()
            .is_some_and(|here| same_folder(here, &parent))
        {
            self.select_in_folder(&parent, vec![name], cx);
        } else {
            cx.emit(ExplorerEvent::LockedNav {
                path: parent,
                select: vec![name],
            });
        }
    }

    /// [`Self::navigate`] even in a pinned tab: for moves the tab can't refuse, such as leaving a
    /// drive that is being ejected.
    pub(crate) fn navigate_unlocked(
        &mut self,
        path: PathBuf,
        kind: NavKind,
        cx: &mut Context<Self>,
    ) {
        let path = arke_core::site::canonical(path);
        self.go_to(path, kind, Vec::new(), cx);
    }

    pub(super) fn go_to(
        &mut self,
        path: PathBuf,
        kind: NavKind,
        select: Vec<Arc<str>>,
        cx: &mut Context<Self>,
    ) {
        // A network location was opened, so the NAS is awake and global search can refresh its
        // index.
        crate::global_search::GlobalSearch::wake(&path, cx);
        // Before the request: the listing is sorted the way the target folder is shown.
        let folder_view = self.folder_view_on_navigate(&path, kind, cx);
        let generation = self.dir_service.navigate(
            path.clone(),
            ListOptions {
                sort: self.list_sort(),
                show_hidden: self.display.show_hidden,
                watch: true,
                follow_shortcut: !self.shortcut_targets.iter().any(|t| same_folder(t, &path)),
            },
        );
        self.retry_token += 1;
        // Sent again while it is being listed (hidden items switched), it is the same request.
        let again =
            (self.pending.as_ref()).is_some_and(|p| p.kind == kind && same_folder(&p.path, &path));
        if kind == NavKind::New && !again {
            self.printers = Printers::HandOver;
        } else if kind != NavKind::New {
            self.printers = Printers::Stay;
        }
        if kind != NavKind::Refresh {
            // The folder this pane couldn't open yet, tried again (Retry, or its server is back):
            // the search waiting for it stays, and so does one across the PC, whatever is under it.
            let keeps_search = (self.search.kept.is_some() || self.search.global)
                && self.model.is_none()
                && self.display_path().is_some_and(|p| same_folder(p, &path));
            // Navigated away via the sidebar or a path bar dropdown: drop the path input.
            self.path_bar.editing = false;
            self.clear_suggestions();
            self.error = None;
            self.failed = None;
            self.blank_disc = None;
            self.error_action = None;
            self.notice.text = None;
            self.renaming = None;
            self.awaited.forget();
            // Filter and search belong to the old folder, and so does a folder comparison. The
            // shelf's list gives way too, to a move the tab can't refuse.
            self.search.shelf = None;
            if !keeps_search {
                self.reset_filter(cx);
            }
            self.compare = None;
            self.drop_level_pick();
            self.reset_collapsed_groups();

            // So does Quick Look: left open, it would pop up again over the new folder.
            self.close_quick_look(cx);
        }
        self.probe_disc(&path, cx);
        self.watch_held_up(generation, path.clone(), cx);
        self.pending = Some(PendingNav {
            generation,
            path,
            kind,
            select,
            folder_view,
            fresh: false,
        });
        self.typing.reset();
        self.loading_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOADING_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.generation == generation && p.kind != NavKind::Refresh)
                {
                    this.show_loading = true;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// Opening a drive's root: asks, off the UI thread, whether it is an optical drive with a blank
    /// disc. Listing one takes many seconds and finds nothing, so the list shows a note for it as
    /// soon as the answer is in (#470). Other folders cost nothing, and other drives a thread
    /// that returns after one drive-type query; the listing itself never waits for it.
    fn probe_disc(&mut self, path: &Path, cx: &mut Context<Self>) {
        if path.parent().is_some() || arke_core::site::off_disk(path) {
            return;
        }
        let shell = Arc::clone(&self.services.shell);
        let root = path.to_path_buf();
        let asked = root.clone();
        let media = crate::ask::on_thread("disc-probe", move || shell.disc_media(&asked));
        cx.spawn(async move |this, cx| {
            let media = media.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                // An answer about a drive left meanwhile says nothing of the one shown now, and
                // the drive's page counts as showing it: listing the disc may have failed first.
                if this.display_path() != Some(root.as_path()) {
                    return;
                }
                let blank = media == crate::shell::DiscMedia::Blank;
                if this.blank_disc.is_some() != blank {
                    this.blank_disc = blank.then_some(root);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// [`Self::disc_in_file_explorer`] for the blank disc shown.
    pub(crate) fn burn_in_file_explorer(&self) {
        if let Some(root) = self.blank_disc.clone() {
            self.disc_in_file_explorer(root);
        }
    }

    /// Open the disc drive `root` in File Explorer, which burns through its own staging area. The
    /// drive stays with File Explorer while it burns: the windows it opens on it on the way aren't
    /// taken back (#470).
    pub(super) fn disc_in_file_explorer(&self, root: PathBuf) {
        let shell = Arc::clone(&self.services.shell);
        spawn_thread("burn-in-explorer", move || {
            shell.hand_drive_to_explorer(&root);
            if let Err(e) = shell.reveal_in_explorer(&root, false) {
                log::info!("open {} in File Explorer: {e}", root.display());
            }
        });
    }

    /// The folder asked for is listed: a server without a folder to show may share printers, and
    /// then File Explorer opens on it (#2758), as for a server opened from another program
    /// ([`crate::open_request::hand_over_print_server`]). Only then is the server asked again, off
    /// the UI thread; one with folders is not.
    pub(super) fn hand_over_printers(&mut self) {
        if std::mem::replace(&mut self.printers, Printers::Stay) == Printers::Stay {
            return;
        }
        let Some(model) = &self.model else { return };
        // `print$`, with the drivers, is there with hidden items shown.
        if !super::view::cells::lists_shares(Some(&model.path))
            || model.entries.iter().any(|e| !e.name.ends_with('$'))
        {
            return;
        }
        let Some(probe) = self.services.shell.net_probe() else {
            return;
        };
        let path = model.path.clone();
        self.ask_shell("print-server", move |shell| {
            let mut handed = Ok(());
            crate::open_request::hand_over_print_server(&*probe, &path, |_| {
                handed = shell
                    .reveal_in_explorer(&path, false)
                    .map_err(|e| t!("error.reveal_failed", error = e).into_owned());
            });
            handed
        });
    }

    /// Error banner button: retry, or log in with credentials and then open.
    pub(crate) fn run_error_action(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(action) = self.error_action.take() else {
            return;
        };
        let shown = self.error.take();
        match action {
            ErrorAction::Retry(path)
            | ErrorAction::BrokenDrive(path)
            | ErrorAction::UnlistedDisc(path) => self.retry(path, cx),
            ErrorAction::RetryOp(op) => self.retry_op(*op, cx),
            ErrorAction::OpenDefault(path) => self.open_file(path, cx),
            ErrorAction::ArchivePassword(path) => self.give_password(path),
            ErrorAction::Login(path) => {
                // Arke's own dialog (opened by Workspace) asks for credentials and reopens this tab
                // on success. The message and button stay as they are, to be used again after a
                // cancel or failure. Not rewritten: a new message is read out (an alert) just as
                // the dialog takes the keyboard, and the dialog's own reading was lost under it
                // (#795).
                let _ = window;
                self.error = shown;
                self.error_action = Some(ErrorAction::Login(path.clone()));
                cx.emit(ExplorerEvent::NetLogin(path));
            }
            ErrorAction::Unlock(path) => {
                // Kept, as for a login: the dialog may be closed without unlocking.
                self.error = shown;
                self.error_action = Some(ErrorAction::Unlock(path.clone()));
                self.unlock_drive(path);
            }
            ErrorAction::GetAccess { path, asking } => {
                // Kept, as for Unlock: the prompt may be answered no. Pressed again while it is
                // up, nothing more is asked.
                self.error = shown;
                self.error_action = Some(ErrorAction::GetAccess {
                    path: path.clone(),
                    asking: true,
                });
                if !asking {
                    self.get_access(path);
                }
            }
        }
        cx.notify();
    }

    /// Shows Windows' own unlock dialog for the BitLocker drive at `root` and, once it can be
    /// listed, opens it (#623). Shown by the system: nothing of it is drawn here.
    fn unlock_drive(&self, root: PathBuf) {
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("unlock-drive", move || match shell.unlock_drive(&root) {
            Ok(true) => {
                let _ = tx.send(AppEvent::DriveUnlocked(root));
            }
            // Closed without unlocking, or still open: Unlock stays there to be pressed again.
            Ok(false) => {}
            Err(e) => {
                let _ = tx.send(AppEvent::Notice(Err(e.to_string())));
            }
        });
    }

    /// Opens again (refreshes if it's the same location, without adding a history entry).
    fn retry(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.error = None;
        self.error_action = None;
        let kind = if self.current_path() == Some(path.as_path()) {
            NavKind::Refresh
        } else {
            NavKind::New
        };
        self.navigate(path, kind, cx);
    }

    /// While the server is unreachable, probe in the background with backoff (5, 10, 20, 30 s, up
    /// to
    /// 10 min). Reopens automatically if the server is back and the user hasn't navigated away.
    /// Only probes; doesn't relist or repeat the error.
    pub(super) fn schedule_auto_retry(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        // SFTP and WebDAV servers aren't probed, nor the server an archive is on; Retry is one
        // click.
        if arke_core::site::off_disk(&path) {
            return;
        }
        let Some(probe) = self.services.shell.net_probe() else {
            return;
        };
        let token = self.retry_token;
        cx.spawn(async move |this, cx| {
            let started = std::time::Instant::now();
            let mut delay = Duration::from_secs(5);
            while started.elapsed() < Duration::from_mins(10) {
                cx.background_executor().timer(delay).await;
                delay = (delay * 2).min(Duration::from_secs(30));
                let waiting = this
                    .update(cx, |this, _| {
                        this.retry_token == token
                            && this.error_action == Some(ErrorAction::Retry(path.clone()))
                    })
                    .unwrap_or(false);
                if !waiting {
                    return;
                }
                let probe = Arc::clone(&probe);
                let target = path.clone();
                let up = crate::ask::on_thread("net-retry-probe", move || {
                    probe
                        .unc(&target)
                        .and_then(|unc| arke_core::net::server_of(&unc))
                        .is_some_and(|server| {
                            // A server the probe misjudged (#1161) is tried again as it is.
                            !arke_core::net::probe_trusted(&server)
                                || probe.reach(&server) == arke_core::net::Reach::Up
                        })
                });
                if up.await.unwrap_or(false) {
                    let _ = this.update(cx, |this, cx| {
                        if this.retry_token == token
                            && this.error_action == Some(ErrorAction::Retry(path.clone()))
                        {
                            log::info!("server is back, reopening {}", path.display());
                            this.retry(path.clone(), cx);
                            // Minutes later, no window of another program comes up on its own.
                            this.printers = Printers::Stay;
                        }
                    });
                    return;
                }
            }
        })
        .detach();
    }

    /// On returning to Arke, recheck network folders since SMB change notifications are sometimes
    /// missed. No-op for local folders.
    pub(crate) fn recheck_network(&self) {
        self.dir_service.recheck();
    }

    /// Whether the path is inside a cloud-synced folder such as OneDrive: a sync root listed in the
    /// sidebar, or one found by asking the Cloud Files API about a folder opened in this tab.
    pub(crate) fn in_cloud(&self, path: &Path) -> bool {
        self.places
            .iter()
            .any(|p| matches!(p.kind, crate::shell::PlaceKind::Cloud) && path.starts_with(&p.path))
            || self.cloud.detected(path)
    }

    /// Refreshes sidebar disk capacity (after delete or copy, on returning to Arke, after emptying
    /// the recycle bin): the local drives with capacity bars (fixed and removable), and the
    /// network drives on threads of their own with a time limit (`net_space.rs`).
    pub(crate) fn refresh_disk_space(&self) {
        self.refresh_network_space();
        let roots: Vec<PathBuf> = self
            .places
            .iter()
            .filter(|p| {
                matches!(
                    p.kind,
                    crate::shell::PlaceKind::Drive {
                        remote: false,
                        space: Some(_)
                    }
                )
            })
            .map(|p| p.path.clone())
            .collect();
        if roots.is_empty() {
            return;
        }
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("disk-space", move || {
            let _ = tx.send(AppEvent::DiskSpace(shell.disk_spaces(&roots)));
        });
    }

    /// Reads the network drives' free space for their usage bars (#939, #863), on a background
    /// thread that waits at most [`crate::net_space::WAIT`] for them: a server that doesn't
    /// answer leaves its drive without a bar and holds up nothing else. Whether each is within
    /// reach shows by the same question, whenever its answer comes (#3029).
    pub(crate) fn refresh_network_space(&self) {
        let roots = crate::net_space::network_drives(&self.places);
        if roots.is_empty() {
            return;
        }
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        let reached = tx.clone();
        let read: crate::net_space::ReadSpace = Arc::new(move |root: &std::path::Path| {
            // It has none to tell until it is connected, and the list is read again then.
            if shell.is_drive_unconnected(root) {
                return None;
            }
            let space = shell
                .disk_spaces(std::slice::from_ref(&root.to_path_buf()))
                .into_iter()
                .next()
                .map(|(_, space)| space);
            let _ = reached.send(AppEvent::DriveReached {
                root: root.to_path_buf(),
                reached: space.is_some() || !shell.is_connection_lost(root),
            });
            space
        });
        spawn_thread("net-space-wait", move || {
            let spaces = crate::net_space::read_all(&roots, &read, crate::net_space::WAIT);
            if !spaces.is_empty() {
                let _ = tx.send(AppEvent::DiskSpace(spaces));
            }
        });
    }

    /// Where a read of the places is delivered for this pane, see [`reload_places_of`].
    pub(crate) fn places_target(&self) -> PlacesTarget {
        PlacesTarget {
            shell: Arc::clone(&self.services.shell),
            tx: self.events_tx.clone(),
        }
    }

    /// State for the sidebar nav buttons: (can go back, can go forward, can refresh).
    pub(crate) const fn nav_state(&self) -> (bool, bool, bool) {
        (self.can_go(true), self.can_go(false), self.model.is_some())
    }

    /// Whether this pane's own history can go back (or forward). Never in a pinned tab: its
    /// folder stays, and back from a tab opened out of it returns to it across tabs.
    pub(crate) const fn can_go(&self, back: bool) -> bool {
        !self.locked
            && if back {
                self.history.can_go_back()
            } else {
                self.history.can_go_forward()
            }
    }

    pub(crate) fn go_back(&mut self, _: &GoBack, _: &mut Window, cx: &mut Context<Self>) {
        if !self.locked {
            self.step_history(NavKind::Back, cx);
        }
    }

    /// Folders were renamed (here, or in another program): a pane showing one, or something under
    /// it, follows to the new path, and so do its Back and Forward entries.
    /// A folder that was deleted sends another notice ([`Self::relist_if_gone`]).
    pub(crate) fn follow_renames(
        &mut self,
        renames: &crate::workspace::Renames,
        cx: &mut Context<Self>,
    ) {
        self.history.rebase(|folder| renames.rebased(folder));
        let Some(new) = self.display_path().and_then(|shown| renames.rebased(shown)) else {
            return;
        };
        // A listing under way goes on to the new path as it was asked for; a folder shown (or
        // its error page) is refreshed there, which leaves the history as it is.
        let (kind, select) = self
            .pending
            .as_ref()
            .map_or((NavKind::Refresh, Vec::new()), |p| {
                (p.kind, p.select.clone())
            });
        // The "path not found" of the old name no longer applies.
        self.error = None;
        self.go_to(arke_core::site::canonical(new), kind, select, cx);
    }

    /// An operation, here or in another program, took `gone` away (deleted, or moved elsewhere): if this pane shows one of them
    /// or a folder inside one, it lists its folder again, which finds it gone and goes up to the
    /// nearest folder still there (`Self::ask_if_gone`). Its own watcher can't say: on Windows it
    /// stops with an error when the folder it watches is deleted.
    pub(crate) fn relist_if_gone(&mut self, gone: &[PathBuf], cx: &mut Context<Self>) {
        let inside = self
            .current_path()
            .is_some_and(|here| gone.iter().any(|g| arke_core::path::is_within(here, g)));
        if inside && self.pending.is_none() {
            self.reload(cx);
        }
    }

    /// The drive this pane was on is gone: opens `home` with nothing of the old folder left, no
    /// way back to it in the history.
    pub(crate) fn leave_removed_drive(&mut self, home: PathBuf, cx: &mut Context<Self>) {
        self.navigate_unlocked(home, NavKind::New, cx);
        if let Some(pending) = self.pending.as_mut() {
            pending.fresh = true;
        }
    }

    pub(crate) fn go_forward(&mut self, _: &GoForward, _: &mut Window, cx: &mut Context<Self>) {
        if !self.locked {
            self.step_history(NavKind::Forward, cx);
        }
    }

    /// The location a Back, Forward or Jump goes to, if the history has it.
    fn history_target(&self, kind: NavKind) -> Option<&Location> {
        match kind {
            NavKind::Back => self.history.back_target(),
            NavKind::Forward => self.history.forward_target(),
            NavKind::Jump { back: true, steps } => self.history.back_at(steps),
            NavKind::Jump { back: false, steps } => self.history.forward_at(steps),
            NavKind::New | NavKind::Refresh => None,
        }
    }

    /// Goes to the location `kind` names (Back, Forward or a Jump). A folder is navigated to
    /// and enters the history once it is listed; a page opens over the pane at once, and so does
    /// the folder under the page that is shown again (nothing to list). Returns whether it went.
    fn step_history(&mut self, kind: NavKind, cx: &mut Context<Self>) -> bool {
        let Some(target) = self.history_target(kind).cloned() else {
            return false;
        };
        match target {
            Location::Folder(path) => {
                // The folder under the page is already shown, or still opening for the first
                // time (a tab restored on Home): nothing to list, the page just goes.
                let settled = self.model.is_none()
                    || self
                        .pending
                        .as_ref()
                        .is_none_or(|p| p.kind == NavKind::Refresh);
                let under = settled
                    && self.page.is_some()
                    && self.display_path().is_some_and(|p| same_folder(p, &path));
                if under {
                    let from = self.page.take().map(Location::Page);
                    self.history.commit(kind, from, &Location::Folder(path));
                    cx.emit(ExplorerEvent::PageHidden { kind });
                    cx.notify();
                } else {
                    self.navigate(path, kind, cx);
                }
            }
            Location::Page(page) => {
                let from = self.here();
                self.history.commit(kind, from, &Location::Page(page));
                self.page = Some(page);
                cx.emit(ExplorerEvent::PageShown { page, kind });
                cx.notify();
            }
        }
        true
    }

    /// Where the pane is for the history: the page over it, else its folder (`None` before the
    /// first folder is listed).
    pub(super) fn here(&self) -> Option<Location> {
        self.current_path().map(|path| {
            self.page
                .map_or_else(|| Location::Folder(path.to_path_buf()), Location::Page)
        })
    }

    /// The workspace opened `page` over this pane. The folder (or page) it covers goes into the
    /// history like any location left behind; `start` says the page is where the tab starts, so
    /// there is nothing before it. Returns whether the history recorded a step.
    pub(crate) fn enter_page(&mut self, page: NavPage, start: bool) -> bool {
        if self.page == Some(page) {
            return false;
        }
        // The folder still opening counts: a tab restored on Home has not listed it yet.
        let from = self.display_path().map(|path| {
            self.page
                .map_or_else(|| Location::Folder(path.to_path_buf()), Location::Page)
        });
        self.page = Some(page);
        if start {
            self.history = History::default();
            return false;
        }
        let stepped = from.is_some();
        self.history
            .commit(NavKind::New, from, &Location::Page(page));
        stepped
    }

    /// The workspace shows no page over this pane now, though the pane is on one: it was closed
    /// (the Home button again, Esc, another page), so the folder under it is where the pane is.
    /// When that folder is what Back would open, closing the page is Back (Forward opens the page
    /// again); otherwise it is a step to the folder, as if opened from the page. Waits while a
    /// folder is opening, which takes the place of the page.
    pub(crate) fn page_closed(&mut self) -> PageClosed {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.kind != NavKind::Refresh)
        {
            return PageClosed::Nothing;
        }
        let Some(path) = self.current_path().map(Path::to_path_buf) else {
            return PageClosed::Nothing;
        };
        let Some(page) = self.page.take() else {
            return PageClosed::Nothing;
        };
        let folder = Location::Folder(path);
        let kind = if self.history.back_target() == Some(&folder) {
            NavKind::Back
        } else {
            NavKind::New
        };
        self.history
            .commit(kind, Some(Location::Page(page)), &folder);
        if kind == NavKind::Back {
            PageClosed::Undone
        } else {
            PageClosed::Stepped
        }
    }

    /// Puts the pane on `page` without touching the history (a tab moved here with its history
    /// and its Home page).
    pub(crate) const fn set_page(&mut self, page: Option<NavPage>) {
        self.page = page;
    }

    /// `page` can't be shown any more: a pane on it is on the folder under it, and no step of the
    /// history leads to it.
    pub(crate) fn forget_page(&mut self, page: NavPage) {
        if self.page == Some(page) {
            self.page = None;
        }
        let here = self.current_path().map(Path::to_path_buf);
        self.history.forget(page, here.as_deref());
    }

    /// The page the pane is on, as far as the history goes.
    pub(crate) const fn page(&self) -> Option<NavPage> {
        self.page
    }

    /// Locations the back (or forward) button's menu lists, the nearest first. None in a pinned
    /// tab, whose buttons are off too.
    pub(crate) fn history_menu(&self, back: bool) -> Vec<Location> {
        self.history_list(back, HISTORY_MENU_MAX)
    }

    /// The location the back (or forward) button goes to: the top row of its menu.
    pub(crate) fn history_next(&self, back: bool) -> Option<Location> {
        self.history_list(back, 1).into_iter().next()
    }

    /// The first `limit` locations of [`Self::history_menu`].
    fn history_list(&self, back: bool, limit: usize) -> Vec<Location> {
        if self.locked {
            return Vec::new();
        }
        let entries: Box<dyn Iterator<Item = &Location>> = if back {
            Box::new(self.history.back_entries())
        } else {
            Box::new(self.history.forward_entries())
        };
        entries.take(limit).cloned().collect()
    }

    /// How far down the back (or forward) history `target` is now: `steps` if it is still there,
    /// else the nearest place it moved to (the history changed while a menu listing it was
    /// open), or `None` if it is no longer on that side.
    pub(crate) fn history_steps_to(
        &self,
        back: bool,
        steps: usize,
        target: &Location,
    ) -> Option<usize> {
        let at = |steps| {
            if back {
                self.history.back_at(steps)
            } else {
                self.history.forward_at(steps)
            }
        };
        if at(steps) == Some(target) {
            return Some(steps);
        }
        let mut entries: Box<dyn Iterator<Item = &Location>> = if back {
            Box::new(self.history.back_entries())
        } else {
            Box::new(self.history.forward_entries())
        };
        entries.position(|l| l == target).map(|ix| ix + 1)
    }

    /// Opens the `steps`-th location of the back (or forward) history (1 is what the button
    /// opens), leaving the ones passed over on the other side. Returns whether it started going
    /// there.
    pub(crate) fn go_to_history(
        &mut self,
        back: bool,
        steps: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        !self.locked && steps != 0 && self.step_history(NavKind::Jump { back, steps }, cx)
    }

    pub(crate) fn go_up(&mut self, _: &GoUp, _: &mut Window, cx: &mut Context<Self>) {
        let Some(here) = self.display_path().map(Path::to_path_buf) else {
            return;
        };
        if let Some(parent) = arke_core::path::parent(&here) {
            // From a share root (`\\server\docs`) up to the server: select the share.
            let came_from = arke_core::path::leaf_name(&here).map(Arc::from);
            self.navigate_selecting(parent, NavKind::New, came_from, cx);
        } else if is_drive_root(&here) {
            // A drive's root has no folder above it: Home lists the drives (#878).
            cx.emit(ExplorerEvent::UpToHome(here));
        }
    }

    /// Whether Up has somewhere to go: a parent folder, or Home from a drive's root, unless Home
    /// is off.
    pub(super) fn can_go_up(&self, cx: &App) -> bool {
        self.display_path().is_some_and(|p| {
            arke_core::path::parent(p).is_some()
                || (is_drive_root(p) && crate::workspace::home_on(cx))
        })
    }

    /// Whether the folder shown (or opening) is a drive's root, which Up leaves for Home.
    pub(crate) fn at_drive_root(&self) -> bool {
        self.display_path().is_some_and(is_drive_root)
    }

    pub(crate) fn refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        // A page over the pane is what the user sees: it is refreshed too, not only the folder
        // under it (#1881).
        if let Some(page) = self.page {
            cx.emit(ExplorerEvent::RefreshPage(page));
        }
        self.folder_sizes.invalidate();
        self.refresh_asked_sizes(cx);
        crate::media::MediaStore::reread_icons(cx);
        if self.shows_shelf() {
            self.list_shelf(Fresh::Changed, cx);
            self.recheck_shelf(cx);
            return;
        }
        self.revisit_cloud_folder();
        self.reload(cx);
        // Once the listing lands, the list shows it was refreshed (#612).
        self.await_refresh_flash();
        self.levels_relist();
        if self.search.mode {
            // Refresh also rewalks subfolders.
            self.search.root = None;
            self.update_search(cx);
        }
    }

    /// Selects these names when the navigation in flight finishes (a window opened for a folder
    /// with items to show selected).
    pub(crate) fn select_on_arrival(&mut self, names: Vec<Arc<str>>) {
        if let Some(pending) = &mut self.pending {
            pending.select = names;
        }
    }

    /// Selects `names` when this view shows (or is loading) `folder` ("Show in folder" arrives
    /// after the folder was opened). Returns whether it was this view's folder.
    pub(crate) fn select_in_folder(
        &mut self,
        folder: &Path,
        names: Vec<Arc<str>>,
        cx: &mut Context<Self>,
    ) -> bool {
        let same = |a: &Path| arke_core::path::same(a, folder);
        if let Some(pending) = &self.pending {
            if !same(&pending.path) {
                return false;
            }
            self.select_on_arrival(names);
            return true;
        }
        if !self.current_path().is_some_and(same) || names.is_empty() {
            return false;
        }
        let first = Arc::clone(&names[0]);
        self.selection = Selection::default();
        self.selection.select_names(names);
        self.selection.set_cursor_name(Some(first));
        self.cursor = None;
        self.scroll_to_cursor = Some(ScrollStrategy::Center);
        // The folder is already listed, so nothing else will place the cursor: do it now, which
        // also scrolls the item to the middle.
        self.resolve_cursor();
        cx.notify();
        true
    }

    pub(super) fn reload(&mut self, cx: &mut Context<Self>) {
        // The folder under the shelf's list isn't shown.
        if self.shows_shelf() {
            return;
        }
        // Navigation in flight: resend it (e.g. when toggling hidden files) instead of refreshing
        // the old folder.
        if let Some((path, kind, select)) = self
            .pending
            .as_ref()
            .map(|p| (p.path.clone(), p.kind, p.select.clone()))
        {
            self.navigate_selecting_all(path, kind, select, cx);
        } else if let Some(path) = self.current_path().map(Path::to_path_buf) {
            self.navigate(path, NavKind::Refresh, cx);
            self.tree_relist();
        }
    }

    /// Ctrl+H: changes the setting for all tabs (`on_settings_changed` relists).
    pub(super) fn toggle_hidden(
        &mut self,
        _: &ToggleHidden,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let show = !self.display.show_hidden;
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.show_hidden = show, cx));
    }

    /// The "Show or hide file name extensions" command (#880): flips the setting the view
    /// options' "File name extensions" switch flips, for all tabs.
    pub(super) fn toggle_extensions(
        &mut self,
        _: &ToggleExtensions,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let show = !self.display.show_extensions;
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.show_extensions = show, cx);
        });
    }
}

/// Whether `path` is the root of a drive (`C:\`), where `arke_core::path::parent` stops. Share
/// roots and servers (`\\server`) are not: those go up to the server, or nowhere.
fn is_drive_root(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    matches!(
        path.components().next(),
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    ) && path.parent().is_none()
}

/// Tab title for a path: its last component, the share name of a UNC root
/// (`\\wsl.localhost\Ubuntu` -> `Ubuntu`), or the whole path for drive roots. An archive's is the
/// name of its file.
fn tab_title_for(path: &Path) -> String {
    if let Some(name) = arke_core::path::leaf_name(path) {
        return name;
    }
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next()
        && let std::path::Prefix::UNC(_, share) | std::path::Prefix::VerbatimUNC(_, share) =
            prefix.kind()
    {
        return share.to_string_lossy().into_owned();
    }
    path.display().to_string()
}

#[cfg(test)]
mod tab_title_tests {
    use super::tab_title_for;
    use std::path::Path;

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn tab_titles_name_the_folder_share_or_drive() {
        assert_eq!(tab_title_for(Path::new(r"C:\Users\me")), "me");
        assert_eq!(tab_title_for(Path::new(r"C:\")), r"C:\");
        assert_eq!(
            tab_title_for(Path::new(r"\\wsl.localhost\Ubuntu-24.04")),
            "Ubuntu-24.04"
        );
        assert_eq!(tab_title_for(Path::new(r"\\nas\docs\")), "docs");
        assert_eq!(tab_title_for(Path::new(r"\\nas\docs\2026")), "2026");
        let archive = Path::new("archive://C:/docs/new!!/pack.zip!");
        assert_eq!(tab_title_for(archive), "pack.zip");
        assert_eq!(tab_title_for(&archive.join("photos")), "photos");
    }
}
