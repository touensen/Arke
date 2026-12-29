// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What other programs ask Arke to show: folders taken over from File Explorer, a second
//! `arke.exe`, "Show in folder", the global hotkey and `--search`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arke_core::takeover::{REPEAT_LIMIT, REPEAT_WINDOW, Repeat, Repeats, Target, target_key};
use gpui::App;

use crate::app_windows::{
    Asked, bring_to_front, home_folder, last_window, last_window_here, open_explorer_window,
    open_in_front, windows_last_used_first,
};
use crate::bench::Bench;
use crate::cli::Args;
use crate::explorer::Services;
use crate::instance::{OpenRequest, Page, Request};
use crate::workspace::Workspace;
use crate::{explorer, instance, platform, settings};

pub(crate) fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// How long a launch waits to learn whether what it was given is an archive.
const ARCHIVE_PROBE_WAIT: Duration = Duration::from_secs(1);

/// What `arke.exe <path>` opens: an archive, or a path through one, as the place in it. Arke was
/// asked to open it ("Open with", a type that opens with Arke, #1063), so what else opens the type
/// doesn't matter. Any other path comes back as it is, and so does one on a share that doesn't
/// answer in time: the tab finds out what it is. Only a name an archive could have is looked at.
pub(crate) fn into_archive(path: PathBuf) -> PathBuf {
    let named_so = path
        .iter()
        .any(|name| arke_core::archive::archive_kind(&name.to_string_lossy()).is_some());
    if !named_so || arke_core::site::off_disk(&path) {
        return path;
    }
    let (tx, rx) = flume::bounded(1);
    let asked = path.clone();
    explorer::spawn_thread("archive-probe", move || {
        let _ = tx.send(explorer::enter::place_through(&asked));
    });
    rx.recv_timeout(ARCHIVE_PROBE_WAIT)
        .ok()
        .flatten()
        .unwrap_or(path)
}

/// Convert another process's launch time to an `Instant` here, so measurements start at launch.
fn instant_from_unix_ms(launched_unix_ms: u64) -> Instant {
    let ago = Duration::from_millis(unix_ms_now().saturating_sub(launched_unix_ms));
    let now = Instant::now();
    now.checked_sub(ago).unwrap_or(now)
}

/// The log line for a window or tab that came from outside Arke: `from` says how it reached this
/// process, the rest what it asked for. What started the other program (the taskbar, a shortcut)
/// isn't known to Arke, so a launch is described by what it carried.
fn open_line(
    from: &str,
    path: Option<&Path>,
    page: Option<Page>,
    new_window: bool,
    from_handler: bool,
) -> String {
    let what = match (page, path) {
        (Some(Page::Home), _) => "Home".to_owned(),
        (Some(Page::RecycleBin), _) => "the Recycle Bin".to_owned(),
        (None, Some(path)) => path.display().to_string(),
        (None, None) => "no folder".to_owned(),
    };
    let hint = match (from_handler, path.is_some() || page.is_some()) {
        (true, _) => "a program or the shell opened a folder",
        (false, true) => "command line, shortcut, jump list or file association",
        (false, false) => "taskbar, Start menu or shortcut",
    };
    let window = if new_window { ", new window" } else { "" };
    format!("open from {from} ({hint}): {what}{window}")
}

/// Logs a window or tab that came from outside Arke: a launch or another `arke.exe` handing over
/// (`handle_open`), the Win+E hook, File Explorer's folders taken over, the notification area
/// icon. Tabs opened inside Arke are not logged.
fn note_open(
    from: &str,
    path: Option<&Path>,
    page: Option<Page>,
    new_window: bool,
    from_handler: bool,
) {
    log::info!("{}", open_line(from, path, page, new_window, from_handler));
}

/// [`note_open`] for the request another `arke.exe` handed over.
pub(crate) fn note_handed_over(open: &OpenRequest) {
    let from = if open.from_handler {
        "the folder handler"
    } else {
        "second arke.exe"
    };
    note_open(
        from,
        open.path.as_deref(),
        open.page,
        open.new_window,
        open.from_handler,
    );
}

/// [`note_open`] for this process's own launch, before its first window.
pub(crate) fn note_launch(path: Option<&Path>, page: Option<Page>, new_window: bool) {
    note_open("first launch", path, page, new_window, false);
}

/// Logs a window or tab Arke opens for something other than a folder, from `source`: the Win+E
/// hook, the notification area icon, a search handed over.
pub(crate) fn note_open_by(source: &str, what: &str) {
    log::info!("open from {source}: {what}");
}

/// What the resident Arke was asked to show lately through the folder verb or a second `arke.exe`:
/// to stop a loop with the shell (#913). Requests of "Open folders in Arke" aren't counted
/// ([`answer_taken_over`]).
#[derive(Default)]
struct RecentRequests(Repeats);

impl gpui::Global for RecentRequests {}

/// Whether to act on a request for `target` from the folder verb or a second `arke.exe`
/// ([`handle_open`]). One that came more than a few times within a few seconds is left alone, and
/// logged once: Arke and the shell would otherwise hand it to each other for ever, opening a
/// window each time (the email's `.7z`, #913).
fn act_on(cx: &mut App, target: &Target) -> bool {
    let key = target_key(target);
    let now = unix_ms_now();
    let verdict = cx.default_global::<RecentRequests>().0.note(&key, now);
    match verdict {
        Repeat::Go => true,
        Repeat::Stop { first } => {
            if first {
                log::warn!("open request: {}", stopped_text(&key));
            }
            false
        }
    }
}

/// The log line for a target [`act_on`] or [`hand_back`] stopped.
pub(crate) fn stopped_text(target: &str) -> String {
    format!(
        "{target} came back more than {REPEAT_LIMIT} times within {} s: left alone from now on, \
         as Arke and the shell would only hand it back and forth",
        REPEAT_WINDOW.as_secs()
    )
}

/// The file in `%LOCALAPPDATA%\Arke` that counts what the folder verb hands to File Explorer: the
/// `arke.exe` the verb starts each time lives too briefly to count it itself.
const HAND_BACKS_FILE: &str = "hand-backs.txt";

/// Whether to hand `target`, which Arke doesn't show (a phone, Control Panel, ...), to File
/// Explorer (#913). Not when it came back more than a few times within a few seconds: File
/// Explorer handing it straight back through the folder verb would go round for ever.
/// `Stop { first: true }` is the refusal to log. Shared by the folder verb's short-lived processes
/// and the resident Arke through a small file; without one, each counts alone. Reads and writes
/// that file: not for the UI thread.
pub(crate) fn hand_back(target: &str) -> Repeat {
    let Some(dir) = crate::paths::local_dir() else {
        return Repeat::Go;
    };
    let file = dir.join(HAND_BACKS_FILE);
    let mut repeats = std::fs::read_to_string(&file)
        .map_or_else(|_| Repeats::default(), |text| Repeats::from_text(&text));
    let verdict = repeats.note(target, unix_ms_now());
    // Ignored: without the file each process counts alone, and nothing else changes.
    let _ = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&file, repeats.to_text()));
    verdict
}

/// `path` was asked for, in Arke or by another program: a server that shares only printers is given
/// to `hand`, which opens File Explorer on it (#2142, #2758). Anything else, and a server that
/// doesn't say, stays Arke's. Asks the server: not for the UI thread.
pub(crate) fn hand_over_print_server(
    probe: &dyn arke_core::net::NetProbe,
    path: &Path,
    hand: impl FnOnce(&str),
) {
    if arke_core::net::printers_only(probe, path)
        && let Some(server) = path.to_str()
    {
        log::info!("{server} shares only printers, opening it in File Explorer");
        hand(server);
    }
}

/// Answers one request of "Open folders in Arke" ([`open_taken_over`]). A folder taken without
/// looking ([`platform::takeover::OpenRequest::unchecked`]) is looked at off the
/// UI thread first ([`open_unchecked`]) and answered once that is done; requests after it don't
/// wait for it.
///
/// Every request is answered, however often the same folder comes: [`act_on`]'s count is for the
/// folder verb, where Arke handing something to the shell can bring it straight back (#913).
/// Nothing goes round here. Arke shows the folder (File Explorer's launcher was ended, or its
/// window closes), or it is given back once, marked so that neither the early path nor the
/// watcher takes it again (`given_back` and `note_reveal` in the platform's takeover). Counted,
/// a few quick clicks on a link to a folder were answered "not opened" from the fifth on, and
/// each of those went to File Explorer, its window in front of Arke's (#1335).
pub(crate) fn answer_taken_over(
    cx: &mut App,
    services: &Services,
    request: platform::takeover::OpenRequest,
) {
    // The watcher stopped waiting before this came through (Arke was busy) and showed File
    // Explorer's window again: opened now, the folder would show twice, and File Explorer's
    // window would stay once Arke's closes (#1336). Never set on the early path, whose launcher
    // was ended: Arke is the only one left to show its folder, however late.
    if request.explorer_kept.load(Ordering::SeqCst) {
        log::info!(
            "takeover: File Explorer kept its window on {:?} (Arke answered too late), not \
             opening it here as well",
            request.target
        );
        return;
    }
    note_open_by(
        if request.early {
            "File Explorer takeover (its launcher ended early)"
        } else {
            "File Explorer takeover (its window replaced)"
        },
        &format!("{:?}", request.target),
    );
    if !request.unchecked {
        let opened = open_taken_over(cx, services, &request);
        let _ = request.reply.send(opened);
        return;
    }
    let services = services.clone();
    cx.spawn(async move |cx| {
        let opened = open_unchecked(cx, &services, &request).await;
        let _ = request.reply.send(opened);
    })
    .detach();
}

/// [`open_taken_over`] for a folder nobody looked at, on the network (#285) or on a drive Arke
/// can't see: it is looked at on a thread of its own, since a server may take seconds to answer.
/// Opens nothing and answers `false` when it is not a folder (missing, a file, the server
/// unreachable, credentials needed, a drive kept from other programs): File Explorer
/// then gets it back and shows its own prompt or error. Also opens nothing once nobody waits for
/// the answer: the takeover thread gave it back to File Explorer already.
async fn open_unchecked(
    cx: &mut gpui::AsyncApp,
    services: &Services,
    request: &platform::takeover::OpenRequest,
) -> bool {
    let Target::Folder(folder) = &request.target else {
        return cx.update(|cx| open_taken_over(cx, services, request));
    };
    let started = Instant::now();
    let (fs, path) = (Arc::clone(&services.fs), folder.clone());
    let checked = crate::ask::on_thread("takeover-check", move || {
        fs.stat(&path).map(|entry| entry.is_dir_like())
    });
    let why = match checked.await {
        Some(Ok(true)) => None,
        Some(Ok(false)) => Some("not a folder".to_owned()),
        Some(Err(err)) => Some(err.to_string()),
        None => Some("the check did not finish".to_owned()),
    };
    let ms = started.elapsed().as_millis();
    if let Some(why) = why {
        log::info!(
            "takeover: unchecked folder {} given back to File Explorer after {ms} ms: {why}",
            folder.display()
        );
        return false;
    }
    if request.reply.is_disconnected() {
        log::info!(
            "takeover: unchecked folder {} found after {ms} ms, too late: File Explorer has it",
            folder.display()
        );
        return false;
    }
    log::debug!(
        "takeover: unchecked folder {} found after {ms} ms",
        folder.display()
    );
    cx.update(|cx| open_taken_over(cx, services, request))
}

/// Opens a window showing what an Explorer window showed. Answers whether Arke has a window.
///
/// The early path (#285) ends File Explorer's launcher before it opens a window, and the tab it
/// opens here is marked (`Workspace::mark_early`). If that launcher had handed the folder over
/// already, the window comes anyway and arrives here from the watcher like any other: while the
/// marked tab still shows that folder, it comes forward with the window's selection instead of a
/// second tab or window. The same happens for any other window on it then; nothing is closed
/// without Arke showing it.
pub(crate) fn open_taken_over(
    cx: &mut App,
    services: &Services,
    request: &platform::takeover::OpenRequest,
) -> bool {
    let explorer_thread = Some(request.explorer_thread);
    if !request.early && merge_into_early_tab(cx, &request.target, &request.select, explorer_thread)
    {
        return true;
    }
    let Some(window) = open_target_in(
        cx,
        services,
        request.target.clone(),
        &request.select,
        explorer_thread,
        None,
    ) else {
        return false;
    };
    if request.early {
        let _ = window.update(cx, |workspace, _, cx| {
            workspace.mark_early(&request.target, cx);
        });
    }
    true
}

/// A File Explorer window on `target` while a tab the early path opened still shows it (see
/// [`open_taken_over`]): that tab comes forward, in whichever window it is, with `select` selected,
/// and its mark is used up. With several, the newest mark wins: two quick launches of the same
/// folder each get their own tab, and the window the second couldn't keep away goes to the
/// second's. False when there is no such tab (closed, gone elsewhere, or used already).
fn merge_into_early_tab(
    cx: &mut App,
    target: &Target,
    select: &[String],
    explorer_thread: Option<u32>,
) -> bool {
    let select: Vec<Arc<str>> = select.iter().map(|n| Arc::from(n.as_str())).collect();
    let newest = {
        let app: &App = cx;
        app.windows()
            .into_iter()
            .filter_map(|w| w.downcast::<Workspace>())
            .filter_map(|w| Some((w, w.read(app).ok()?.early_mark(target, app)?)))
            .max_by_key(|&(_, mark)| mark)
    };
    let Some((handle, _)) = newest else {
        return false;
    };
    let merged = handle.update(cx, |workspace, window, cx| {
        let merged = workspace.merge_early(target, select, window, cx);
        if merged {
            bring_to_front(window, explorer_thread);
        }
        merged
    });
    if !matches!(merged, Ok(true)) {
        return false;
    }
    log::info!("takeover: shown in the tab opened early for {target:?}");
    cx.activate(true);
    true
}

/// Shows a folder, Home or the Recycle Bin (with `select` selected) and brings it to the front: in
/// single window mode as a tab in the window used last (`tab_host`), otherwise in a new window.
/// `explorer_thread` is the thread of the Explorer window being replaced, if any.
pub(crate) fn open_target(
    cx: &mut App,
    services: &Services,
    target: Target,
    select: &[String],
    explorer_thread: Option<u32>,
) -> bool {
    open_target_timed(cx, services, target, select, explorer_thread, None)
}

/// [`open_target`]; a window it opens for a request that arrived at `received` is timed from then
/// in the log.
fn open_target_timed(
    cx: &mut App,
    services: &Services,
    target: Target,
    select: &[String],
    explorer_thread: Option<u32>,
    received: Option<Instant>,
) -> bool {
    open_target_in(cx, services, target, select, explorer_thread, received).is_some()
}

/// [`open_target_timed`], giving the window `target` now shows in (its active tab).
fn open_target_in(
    cx: &mut App,
    services: &Services,
    target: Target,
    select: &[String],
    explorer_thread: Option<u32>,
    received: Option<Instant>,
) -> Option<gpui::WindowHandle<Workspace>> {
    let select: Vec<Arc<str>> = select.iter().map(|n| Arc::from(n.as_str())).collect();
    if let Some(host) = tab_host(cx)
        && show_in_tab(cx, host, target.clone(), select.clone(), explorer_thread)
    {
        return Some(host);
    }
    // Win+E (File Explorer's Home) with no window open: Arke starting, as "New windows open to"
    // says (the last session, say).
    let asked =
        (target != Target::Home || last_window(cx).is_some()).then_some(Asked { target, select });
    let window = open_explorer_window(cx, services, asked, None, Instant::now(), received)?;
    let shown = window.update(cx, |_, window, _| {
        bring_to_front(window, explorer_thread);
    });
    if shown.is_ok() {
        cx.activate(true);
    }
    shown.is_ok().then_some(window)
}

/// The window a folder from another program, Win+E or Arke started again open in as a tab: the
/// one used last, else the newest, on the virtual desktop in use ([`last_window_here`]). `None`
/// (open a window) when no window is open there or single window mode is off.
fn tab_host(cx: &mut App) -> Option<gpui::WindowHandle<Workspace>> {
    if !settings::SettingsStore::global(cx)
        .read(cx)
        .settings
        .single_window
    {
        return None;
    }
    last_window_here(cx)
}

/// Shows `target` as a tab in `host` and brings it to the front; `false` if the window is gone.
fn show_in_tab(
    cx: &mut App,
    host: gpui::WindowHandle<Workspace>,
    target: Target,
    select: Vec<Arc<str>>,
    explorer_thread: Option<u32>,
) -> bool {
    let shown = host.update(cx, |workspace, window, cx| {
        workspace.open_external(target, select, window, cx);
        bring_to_front(window, explorer_thread);
    });
    if shown.is_ok() {
        cx.activate(true);
    }
    shown.is_ok()
}

/// Arke asked to open with no folder (Win+E, Arke started again): in single window mode a tab in
/// the window used last, on what "New windows open to" says ([`fresh_tab`]); otherwise a window
/// started like Arke itself.
pub(crate) fn open_fresh(cx: &mut App, services: &Services, received: Instant) -> bool {
    if let Some(host) = tab_host(cx) {
        let target = {
            let store = settings::SettingsStore::global(cx).read(cx);
            let start = store.settings.start_location;
            let folder = store
                .settings
                .start_path(start, store.state.get().recent.first());
            fresh_tab(start, folder, home_folder())
        };
        if show_in_tab(cx, host, target, Vec::new(), None) {
            return true;
        }
    }
    open_in_front(cx, services, None, None, received, received)
}

/// What a tab opened with no folder shows, after "New windows open to": the last tabs are open
/// already, so that one shows Home, as a second window does (#178). `folder`: the one the setting
/// names (`Settings::start_path`).
fn fresh_tab(start: settings::StartLocation, folder: Option<PathBuf>, home: PathBuf) -> Target {
    use settings::StartLocation;
    match start {
        StartLocation::HomePage | StartLocation::LastSession => Target::Home,
        StartLocation::Home | StartLocation::LastFolder | StartLocation::Folder => {
            Target::Folder(folder.unwrap_or(home))
        }
    }
}

/// A request from another `arke.exe` (or the shell through it) to open something.
pub(crate) fn handle_open(
    cx: &mut App,
    services: &Services,
    open: OpenRequest,
    received: Instant,
) -> bool {
    let started_at = instant_from_unix_ms(open.launched_unix_ms);
    let bench = open.bench.map(|mode| Bench::new(mode, open.bench_out));
    // The sender was just started by the user or the shell and passed on its foreground right
    // (instance.rs), which `bring_to_front` makes use of.
    // The folder handler asks for a window of its own when the shell ran `opennewwindow`, and
    // Windows runs that for a plain open on some machines: single window mode has the last word
    // there, at the cost of File Explorer's "Open in new window" giving a tab too (#2300). Arke's
    // own "Open in new window" and `--new-window` don't come from the handler.
    let new_window = open.new_window && !(open.from_handler && tab_host(cx).is_some());
    if let Some(page) = open.page {
        // A request that keeps coming back opens nothing more; it counts as handled, or the
        // sender would open a window itself.
        !act_on(cx, &page.target()) || open_target(cx, services, page.target(), &[], None)
    } else if bench.is_some() || new_window {
        open_in_front(cx, services, open.path, bench, started_at, received)
    } else if let Some(path) = open.path {
        // A folder handed over by the shell or another program (#11), or a file it was asked to
        // open with Arke: that shows in its folder (`Explorer::arrived_at_file`).
        let target = Target::Folder(path);
        !act_on(cx, &target) || open_target_timed(cx, services, target, &[], None, Some(received))
    } else {
        open_fresh(cx, services, received)
    }
}

/// `arke.exe --search <text>` reaching the resident Arke: a window of its own that searches the
/// whole computer, brought to the front.
pub(crate) fn handle_search(
    cx: &mut App,
    services: &Services,
    text: String,
    received: Instant,
) -> bool {
    let Some(handle) =
        open_explorer_window(cx, services, None, None, Instant::now(), Some(received))
    else {
        return false;
    };
    let _ = handle.update(cx, |workspace, window, cx| {
        bring_to_front(window, None);
        workspace.search_computer(text, window, cx);
    });
    cx.activate(true);
    true
}

/// The global hotkey (#293): the window used last on this virtual desktop comes forward with the
/// cursor in "Search this PC" (what is typed there stays); with no window there (Arke in the
/// background, or its windows on other desktops, #664) a window of its own opens for it.
pub(crate) fn bring_forward_to_search(cx: &mut App, services: &Services) {
    if let Some(host) = last_window_here(cx) {
        let shown = host.update(cx, |workspace, window, cx| {
            bring_to_front(window, None);
            workspace.focus_computer_search(window, cx);
        });
        if shown.is_ok() {
            cx.activate(true);
            return;
        }
    }
    handle_search(cx, services, String::new(), Instant::now());
}

/// Starts a whole computer search for `text` in the window used last.
pub(crate) fn search_computer(cx: &mut App, text: String) {
    if let Some(host) = last_window(cx) {
        let _ = host.update(cx, |workspace, window, cx| {
            workspace.search_computer(text, window, cx);
        });
    }
}

/// "Show in folder" while Arke is the folder handler: a stand-in shell window for the folder that
/// collects what the caller selects (`platform/src/windows/openinfolder.rs`) and forwards it to the running Arke.
pub(crate) fn shell_window(args: &Args) -> Option<platform::takeover::ShowInFolder> {
    let folder = args.path.as_ref().filter(|p| p.is_absolute())?;
    // With `--new-window` too: Windows may run "Open in new window" for "Show in folder" (#3060).
    if args.background
        || args.quit
        || args.page.is_some()
        || args.bench.is_some()
        || std::env::var_os("ARKE_NO_SHELL_WINDOW").is_some()
    {
        return None;
    }
    // What the shell or the calling program passed, to tell "Show in folder" callers apart.
    log::info!(
        "opened with {:?}",
        args_as_paths(
            std::env::args_os().skip(1),
            std::env::current_dir().ok().as_deref()
        )
    );
    platform::takeover::catch_show_in_folder(folder.clone(), |folder, items| {
        let count = items.len();
        let outcome = instance::send(&Request::Select { folder, items }, instance::OPEN_TIMEOUT);
        log::info!("shell window: {count} selected items forwarded: {outcome:?}");
    })
}

/// The command line for the log, a relative path in it written in full from `cwd`, as Arke reads
/// it: the report hides names only in full paths, and a folder name split at a space came through
/// as a bare `2025\private` (#1409). Switches (`-x`, `/select,...`), addresses (`shell:`,
/// `file:`) and full paths stay as they are.
fn args_as_paths(
    args: impl Iterator<Item = std::ffi::OsString>,
    cwd: Option<&Path>,
) -> Vec<std::ffi::OsString> {
    args.map(|arg| {
        let text = arg.to_string_lossy();
        let plain = !text.is_empty() && !text.starts_with(['-', '/']) && !text.contains(':');
        match cwd {
            Some(cwd) if plain && Path::new(&arg).is_relative() => cwd.join(&arg).into_os_string(),
            _ => arg,
        }
    })
    .collect()
}

/// Selects `items` in a window that shows (or is loading) their folder, or opens one. The window
/// used last is asked first: "Show in folder" just opened the folder there, and an older window
/// that shows it too would take the selection and the front from it (#3065).
pub(crate) fn select_items(
    cx: &mut App,
    services: &Services,
    folder: &Path,
    items: &[PathBuf],
) -> bool {
    let full: Vec<String> = items
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let names = arke_core::takeover::selected_names(folder, &full);
    if names.is_empty() {
        return false;
    }
    let shown: Vec<Arc<str>> = names.iter().map(|n| Arc::from(n.as_str())).collect();
    for workspace in windows_last_used_first(cx) {
        let done = workspace.update(cx, |workspace, window, cx| {
            let done = workspace.active_view().update(cx, |view, cx| {
                view.select_in_folder(folder, shown.clone(), cx)
            });
            // Selecting in a folder that is open already must also bring the window forward (a
            // minimized one only came back, behind the caller: #669). `raise` restores first,
            // then activates, and returns at once for a window that is in front.
            if done {
                bring_to_front(window, None);
            }
            done
        });
        if matches!(done, Ok(true)) {
            cx.activate(true);
            log::info!(
                "selected {} items in the window showing {}",
                shown.len(),
                folder.display()
            );
            return true;
        }
    }
    open_target(
        cx,
        services,
        Target::Folder(folder.to_path_buf()),
        &names,
        None,
    )
}

/// Arke's Properties window for `items` (full path, whether it is a folder), asked for by another
/// program, brought to the front.
pub(crate) fn show_properties(
    cx: &mut App,
    services: &Services,
    items: Vec<(PathBuf, bool)>,
) -> bool {
    let Some(handle) = crate::properties::open(services.clone(), items, cx) else {
        return false;
    };
    let _ = handle.update(cx, |_, window, _| bring_to_front(window, None));
    cx.activate(true);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `arke.exe x.zip` goes into the archive, also given a path through it; a folder called like
    /// one and any other file stay what they are (#1063).
    #[test]
    fn an_archive_on_the_command_line_is_gone_into() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::write(at("pack.zip"), b"PK").unwrap();
        std::fs::write(at("a.txt"), b"a").unwrap();
        std::fs::create_dir(at("folder.zip")).unwrap();
        let place = |inner| {
            let place = arke_core::archive_path::ArchivePath::new(&at("pack.zip"), inner);
            place.unwrap().to_path()
        };
        assert_eq!(into_archive(at("pack.zip")), place(""));
        assert_eq!(
            into_archive(at("pack.zip").join("in").join("b")),
            place("in/b")
        );
        // `arke.exe "C:\docs\pack.zip\"`: Windows finds no file by that.
        assert_eq!(into_archive(at("pack.zip").join("")), place(""));
        for same in [at("a.txt"), at("folder.zip"), at("gone.zip"), place("in")] {
            assert_eq!(into_archive(same.clone()), same);
        }
    }

    /// The log names a relative path in full, so the report can hide its names (#1409).
    #[cfg(windows)]
    #[test]
    fn relative_args_are_logged_in_full() {
        let cwd = Path::new(r"C:\Windows\system32");
        let args = [
            r"C:\t\Taxes",
            r"2025\private",
            "/select,C:\\a",
            "-n",
            "shell:Downloads",
        ];
        let logged = args_as_paths(args.iter().map(Into::into), Some(cwd));
        assert_eq!(
            logged,
            [
                r"C:\t\Taxes",
                r"C:\Windows\system32\2025\private",
                "/select,C:\\a",
                "-n",
                "shell:Downloads"
            ]
            .map(std::ffi::OsString::from)
        );
        // No working directory known: as passed.
        assert_eq!(
            args_as_paths([r"2025\private"].iter().map(Into::into), None),
            [std::ffi::OsString::from(r"2025\private")]
        );
    }

    #[test]
    fn the_open_line_says_where_it_came_from() {
        let dir = PathBuf::from(r"C:\work");
        assert_eq!(
            open_line("second arke.exe", None, None, false, false),
            "open from second arke.exe (taskbar, Start menu or shortcut): no folder"
        );
        assert_eq!(
            open_line("first launch", Some(&dir), None, true, false),
            "open from first launch (command line, shortcut, jump list or file association): \
             C:\\work, new window"
        );
        assert_eq!(
            open_line(
                "the folder handler",
                None,
                Some(Page::RecycleBin),
                false,
                true
            ),
            "open from the folder handler (a program or the shell opened a folder): the Recycle Bin"
        );
    }

    /// Win+E or Arke started again with a window open: the tab goes where "New windows open to"
    /// says, Home when that is the last tabs (they are open already).
    #[test]
    fn a_tab_with_no_folder_follows_the_startup_setting() {
        use settings::StartLocation;
        let home = || PathBuf::from(r"C:\Users\me");
        let last = Some(PathBuf::from(r"C:\last"));
        assert_eq!(
            fresh_tab(StartLocation::HomePage, last.clone(), home()),
            Target::Home
        );
        assert_eq!(
            fresh_tab(StartLocation::LastSession, last.clone(), home()),
            Target::Home
        );
        assert_eq!(
            fresh_tab(StartLocation::Home, None, home()),
            Target::Folder(home())
        );
        for start in [StartLocation::LastFolder, StartLocation::Folder] {
            assert_eq!(
                fresh_tab(start, last.clone(), home()),
                Target::Folder(PathBuf::from(r"C:\last"))
            );
            assert_eq!(fresh_tab(start, None, home()), Target::Folder(home()));
        }
    }
}
