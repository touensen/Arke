//! Where a tab is: going to a folder (or a page), pinned tabs, discs and retries after a
//! failure, back and forward through history, up, refresh and reload.

use rust_i18n::t;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use arke_core::{History, ListOptions, Location, NavKind, NavPage, Selection};
use gpui::{Context, ScrollStrategy, SharedString, Window};

use super::{
    AppEvent, ErrorAction, Explorer, ExplorerEvent, GoBack, GoForward, GoUp, HISTORY_MENU_MAX,
    PageClosed, PendingNav, Refresh, ToggleExtensions, ToggleHidden, same_folder, spawn_thread,
};
use crate::settings::SettingsStore;

/// Delay before showing "loading" for a pending listing, so fast folders don't flash blank.
const LOADING_DELAY: Duration = Duration::from_millis(150);

/// How long a pinned tab waits to learn whether a path typed in it is a file before opening it
/// in a new tab anyway.
const LOCKED_PROBE_WAIT: Duration = Duration::from_millis(500);

impl Explorer {
    /// Path to show right now: the target while navigating, so feedback is immediate.
    pub(crate) fn display_path(&self) -> Option<&Path> {
        self.pending
            .as_ref()
            .map(|p| p.path.as_path())
            .or_else(|| self.model.as_ref().map(|m| m.path.as_path()))
            .or_else(|| self.failed.as_ref().map(|f| f.path.as_path()))
    }

    pub(crate) fn current_path(&self) -> Option<&Path> {
        self.model.as_ref().map(|m| m.path.as_path())
    }

    /// Relists if this folder is shown (after another pane changed it on a server).
    pub(crate) fn reload_if_showing(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.current_path() == Some(path) {
            self.reload(cx);
        }
    }

    /// The folder shown is on an SFTP or WebDAV server.
    pub(crate) fn on_remote(&self) -> bool {
        self.display_path()
            .is_some_and(arke_core::remote::is_remote)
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
    /// `\server\share`), or the name given to a mapped drive or network place.
    pub(crate) fn folder_title(&self) -> SharedString {
        match self.display_path() {
            Some(p) => crate::place_names::shown_name(&self.display.place_names, p)
                .unwrap_or_else(|| tab_title_for(p))
                .into(),
            None => "Arke".into(),
        }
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
        // Remote URLs in one spelling (`Path::join` adds backslashes), so history and the
        // sidebar compare them right.
        let path = arke_core::remote::canonical(path);
        // A pinned tab keeps its folder (QTTabBar's locked tabs): somewhere else opens beside it.
        if kind != NavKind::Refresh && self.locked_elsewhere(&path) {
            cx.emit(ExplorerEvent::LockedNav { path, select });
            return;
        }
        self.go_to(path, kind, select, cx);
    }

    /// The pane keeps its folder and `path` is another one.
    pub(super) fn locked_elsewhere(&self, path: &Path) -> bool {
        self.keeps_folder()
            && self
                .display_path()
                .is_some_and(|here| !same_folder(here, path))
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
        let path = arke_core::remote::canonical(path);
        if arke_core::remote::is_remote(&path) || path.file_name().is_none() {
            cx.emit(ExplorerEvent::LockedNav { path, select });
            return;
        }
        let fs = Arc::clone(&self.services.fs);
        let probe = path.clone();
        let (tx, rx) = flume::bounded(1);
        spawn_thread("locked-nav-probe", move || {
            let (stat_tx, stat_rx) = flume::bounded(1);
            spawn_thread("locked-nav-stat", move || {
                let _ = stat_tx.send(fs.stat(&probe).is_ok_and(|e| !e.is_dir_like()));
            });
            let _ = tx.send(stat_rx.recv_timeout(LOCKED_PROBE_WAIT).unwrap_or(false));
        });
        cx.spawn(async move |this, cx| {
            let is_file = rx.recv_async().await.unwrap_or(false);
            let _ = this.update(cx, |this, cx| {
                this.finish_locked_nav(path, select, is_file, cx);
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
        let path = arke_core::remote::canonical(path);
        self.go_to(path, kind, Vec::new(), cx);
    }

    fn go_to(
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
        if kind != NavKind::Refresh {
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
            // Filter and search belong to the old folder, and so does a folder comparison.
            self.reset_filter(cx);
            self.compare = None;
            self.reset_collapsed_groups();

            // So does Quick Look: left open, it would pop up again over the new folder.
            self.close_quick_look(cx);
        }
        self.probe_disc(&path, cx);
        self.pending = Some(PendingNav {
            generation,
            path,
            kind,
            select,
            folder_view,
            fresh: false,
        });
        self.typeahead.reset();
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
        if path.parent().is_some() || arke_core::remote::is_remote(path) {
            return;
        }
        let shell = Arc::clone(&self.services.shell);
        let root = path.to_path_buf();
        let (tx, rx) = flume::bounded(1);
        let asked = root.clone();
        spawn_thread("disc-probe", move || {
            let _ = tx.send(shell.disc_media(&asked));
        });
        cx.spawn(async move |this, cx| {
            let media = rx.recv_async().await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                let target = this.pending.as_ref().map(|p| p.path.as_path());
                let here = target.or_else(|| this.current_path()) == Some(root.as_path());
                let blank = here && media == crate::shell::DiscMedia::Blank;
                if this.blank_disc.is_some() != blank {
                    this.blank_disc = blank.then_some(root);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Open the blank disc's drive in File Explorer, which burns through its own staging area. The
    /// drive stays with File Explorer while it burns: the windows it opens on it on the way aren't
    /// taken back (#470).
    pub(crate) fn burn_in_file_explorer(&self) {
        let Some(root) = self.blank_disc.clone() else {
            return;
        };
        let shell = Arc::clone(&self.services.shell);
        spawn_thread("burn-in-explorer", move || {
            shell.hand_drive_to_explorer(&root);
            if let Err(e) = shell.reveal_in_explorer(&root, false) {
                log::info!("open {} in File Explorer: {e}", root.display());
            }
        });
    }

    /// Error banner button: retry, or log in with credentials and then open.
    pub(crate) fn run_error_action(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(action) = self.error_action.take() else {
            return;
        };
        let shown = self.error.take();
        match action {
            ErrorAction::Retry(path) => self.retry(path, cx),
            ErrorAction::RetryOp(op) => self.retry_op(*op, cx),
            ErrorAction::OpenDefault(path) => self.open_file(path, cx),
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
        // SFTP and WebDAV servers aren't probed; Retry is one click.
        if arke_core::remote::is_remote(&path) {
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
                let (tx, rx) = flume::bounded(1);
                let probe = Arc::clone(&probe);
                let target = path.clone();
                spawn_thread("net-retry-probe", move || {
                    let up = probe
                        .unc(&target)
                        .and_then(|unc| arke_core::net::server_of(&unc))
                        .is_some_and(|server| {
                            // A server the probe misjudged (#1161) is tried again as it is.
                            !arke_core::net::probe_trusted(&server)
                                || probe.reach(&server) == arke_core::net::Reach::Up
                        });
                    let _ = tx.send(up);
                });
                if rx.recv_async().await.unwrap_or(false) {
                    let _ = this.update(cx, |this, cx| {
                        if this.retry_token == token
                            && this.error_action == Some(ErrorAction::Retry(path.clone()))
                        {
                            log::info!("server is back, reopening {}", path.display());
                            this.retry(path.clone(), cx);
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
    /// answer leaves its drive without a bar and holds up nothing else.
    pub(crate) fn refresh_network_space(&self) {
        let roots = crate::net_space::network_drives(&self.places);
        if roots.is_empty() {
            return;
        }
        let shell = Arc::clone(&self.services.shell);
        let read: crate::net_space::ReadSpace = Arc::new(move |root: &std::path::Path| {
            shell
                .disk_spaces(std::slice::from_ref(&root.to_path_buf()))
                .into_iter()
                .next()
                .map(|(_, space)| space)
        });
        let tx = self.events_tx.clone();
        spawn_thread("net-space-wait", move || {
            let spaces = crate::net_space::read_all(&roots, &read, crate::net_space::WAIT);
            if !spaces.is_empty() {
                let _ = tx.send(AppEvent::DiskSpace(spaces));
            }
        });
    }

    /// Asks, on a thread of its own, which of the drives that gave no free space are locked
    /// BitLocker drives, for the lock on their icons ([`crate::locked_drives`], #623). The drive
    /// list itself never waits for it.
    pub(crate) fn refresh_locked_drives(&self) {
        let roots = crate::locked_drives::candidates(&self.places);
        if roots.is_empty() {
            return;
        }
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("locked-drives", move || {
            let mut changed = false;
            for root in roots {
                let locked = shell.is_drive_locked(&root);
                changed |= crate::locked_drives::set(&root, locked);
            }
            if changed {
                let _ = tx.send(AppEvent::LockedDrivesChanged);
            }
        });
    }

    pub(crate) fn reload_places(&self) {
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("places", move || {
            let _ = tx.send(AppEvent::Places(shell.load_places()));
        });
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
    /// A folder that was deleted sends no such notice and keeps today's error page.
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
        self.go_to(arke_core::remote::canonical(new), kind, select, cx);
    }

    /// The drive this pane was on is gone: opens `home` with nothing of the old folder left, no
    /// way back to it in the history.
    /// An operation took `gone` away (deleted, or moved elsewhere): if this pane shows one of them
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

    /// Whether Up has somewhere to go: a parent folder, or Home from a drive's root.
    pub(super) fn can_go_up(&self) -> bool {
        self.display_path()
            .is_some_and(|p| arke_core::path::parent(p).is_some() || is_drive_root(p))
    }

    /// Whether the folder shown (or opening) is a drive's root, which Up leaves for Home.
    pub(crate) fn at_drive_root(&self) -> bool {
        self.display_path().is_some_and(is_drive_root)
    }

    pub(crate) fn refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        self.folder_sizes.invalidate();
        self.refresh_asked_sizes(cx);
        self.revisit_cloud_folder();
        self.reload(cx);
        // Once the listing lands, the list shows it was refreshed (#612).
        self.await_refresh_flash();
        self.parent_relist();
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
/// (`\\wsl.localhost\Ubuntu` -> `Ubuntu`), or the whole path for drive roots.
fn tab_title_for(path: &Path) -> String {
    if let Some(name) = path.file_name() {
        return name.to_string_lossy().into_owned();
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
    }
}
