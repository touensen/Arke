// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke: a file explorer for Windows that never hangs.
//!
//! Usage:
//!   arke [path]
//!   arke --new-window [path]    a window of its own even when Settings › "Single window" is on
//!   arke <path> --bench startup|scroll|scroll-grid [--bench-out file]
//!   arke --bench index [--bench-out file]   build the search index headless, report time and
//!                                           memory (see `bench_index.rs`)
//!   arke [folder] --bench list [--bench-out file]   list and sort 100,000 items headless
//!                                           (see `bench_list.rs`)
//!   arke --check-listing <folder> [--out file]   (Windows) compare how Arke lists every folder
//!                                           below it with how std does (see `check_listing.rs`)
//!   arke --no-resident [path]   don't use or become the resident process
//!   arke --quit                 quit the resident process
//!   arke --api <json>           an integration API request; prints the JSON reply (see `api.rs`
//!                               and `docs/integration.md`)
//!   arke --home                 what Win+E runs while "Open folders in Arke" is on: opens a window
//!                               like starting Arke (Settings › "New windows open to")
//!   arke --search <text>        a new window searching the whole computer for <text>
//!   arke --restore-explorer     undo the folder handler registration and turn the setting off
//!   arke --uninstall [--keep-settings] [--quiet] [--dry-run]
//!                               remove Arke from this PC (see `uninstall.rs`)
//!   arke --shell-host           (internal) hidden context menu process, see `shell_host.rs`
//!   arke --thumb-host           (internal) hidden video thumbnail process, see `thumb_host.rs`
//!   arke --video-host           (internal) hidden process playing Quick Look's videos, see `video_host.rs`
//!   arke --phone-host           (internal) hidden process reaching phones and other portable
//!                               devices, see `phone_host.rs`
//!   arke --overlay-host         (internal) hidden process asking a program for its marks on files,
//!                               see `platform/windows/overlay_host.rs`
//!   arke --pick-file            (internal) one file dialog for Settings, see `platform/src/windows/picker.rs`
//!   arke --admin-helper         (internal, Linux, started by pkexec as root) runs one operation as
//!                               administrator, see `platform/linux/admin.rs`
//!   arke --polkit-policy        (Linux) prints the polkit action the packages install for it
//!   arke -Embedding             (internal) COM starts Arke for the folder verbs, see
//!                               `platform/windows/folder_com.rs`
//!   arke --com-check            (internal) whether COM reaches that class
//!   arke --register-elevated "<exe>" / --unregister-elevated "<exe>"
//!                               (internal, run as administrator) that class for programs running
//!                               as administrator, see `platform/windows/machine_class.rs`
//!
//! With `ARKE_OLD_LISTING=1` in the environment folders are listed the way they were before 0.14
//! (`arke_core::fs::old_listing`), for a PC where the new way goes wrong.
//!
//! By default the first Arke stays in the background after its last window closes, so later
//! launches only open a window without reinitializing the GPU. See `instance.rs`.

// Tests may unwrap and panic.
#![cfg_attr(
    test,
    expect(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::unwrap_in_result,
        clippy::panic,
        reason = "a failing test should stop right there"
    )
)]
// The files of a page get their dates (`web/page.rs`); the web build has a nightly toolchain.
#![cfg_attr(target_family = "wasm", feature(fs_set_times))]

// First, so the `t!` and `tn!` macros are visible in every module below.
#[macro_use]
mod texts;
#[macro_use]
mod plural;

// The design system and widgets live in arke-ui; they keep their paths here (`crate::theme`).
use arke_ui::{
    a11y, chrome, components, file_art, keynav, motion, popup, reorder, scrollbar, slider,
    splitter, text_input, theme,
};

mod api;
mod api_host;
mod app_windows;
mod archive_password;
mod ask;
mod assets;
mod bench;
mod bench_index;
mod bench_list;
mod brand;
mod build_info;
mod caption;
#[cfg(windows)]
mod check_listing;
mod child_hosts;
mod cli;
#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "cloud sync roots are registered with Windows")
)]
mod cloud_places;
mod commands;
mod crashlog;
mod custom_commands;
#[cfg(feature = "demo-devices")]
mod demo_phone;
mod disk_turns;
mod drive_check;
mod drive_looks;
mod droppable;
mod explorer;
mod external;
mod file_icons;
mod finish_first;
mod folder_icon;
mod folder_views;
mod follow_settings;
mod frame_probe;
mod fresh_redraw;
mod global_hotkey;
mod global_search;
mod home;
#[cfg(windows)]
mod host_pipe;
mod instance;
mod json_store;
mod key_reorder;
mod known_places;
mod layout;
#[cfg(windows)]
mod legacy_tools;
mod localized;
mod low_memory;
mod media;
mod media_budget;
mod menu_entries;
mod menu_layout;
mod menu_names;
mod menu_order;
mod menu_pin_looks;
mod menu_rows;
mod net_dialog;
mod net_space;
mod onboarding;
mod op_center;
mod op_news;
mod op_queue;
mod open_request;
mod page_filter;
mod palette;
#[cfg(windows)]
mod phone_host;
// Where Arke keeps its files; part of the platform layer (`platform/src/paths.rs`)
use platform::paths;
mod pick_file;
mod place_names;
mod platform;
mod prefs;
mod press_guard;
mod properties;
mod quick_access;
mod recent_watch;
mod recycle_bin;
mod redraw;
mod remote_shell;
mod resident;
mod resident_service;
mod resource_growth;
mod saved_workspaces;
mod search_history;
mod session;
mod session_state;
mod settings;
mod shelf;
mod shell;
#[cfg(windows)]
mod shell_host;
mod spring;
mod startup_wait;
mod system_look;
mod tags;
#[cfg(windows)]
mod thumb_host;
mod touch_hold;
mod tray;
mod type_facts;
mod ui_stall;
#[cfg(windows)]
mod uninstall;
mod update;
mod update_quiet;
mod update_route;
mod update_sig;
mod video_host;
#[cfg(target_family = "wasm")]
pub mod web;
mod whats_new;
mod window_place;
mod workspace;
mod workspace_icon;

#[cfg(test)]
mod tests;

// UI string tables (locales/*.yml), from `texts.rs`; falls back to English. The folder named here
// doesn't exist, so the macro builds in no tables of its own.
rust_i18n::i18n!(
    "locales-in-texts-rs",
    fallback = "en",
    backend = texts::Packed
);

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arke_core::RealFs;
use gpui::{App, QuitMode};
use gpui_platform::application;

use crate::api_host::{run_api_cli, start_api};
use crate::app_windows::open_explorer;
use crate::assets::Assets;
use crate::bench::Bench;
use crate::child_hosts::{
    prewarm_shell_host, run_overlay_host, run_phone_host, run_shell_host, run_thumb_host,
    run_video_host,
};
use crate::cli::{Args, BenchArg, edit_label, parse_args, text_args};
use crate::explorer::Services;
use crate::follow_settings::{
    follow_autostart_setting, follow_drive_removals, follow_jump_list, follow_language_setting,
    follow_menu_learning, follow_pin_identity, follow_start_menu_setting, follow_takeover_setting,
    follow_update_route, follow_win_e_hook, start_type_names,
};
use crate::instance::{OpenRequest, Page, Request};
use crate::open_request::{
    bring_forward_to_search, note_launch, open_target, search_computer, shell_window, unix_ms_now,
};
use crate::platform::SystemShell;
use crate::resident_service::{HandOff, hand_off, quit_with_last_window, start_resident_service};
use crate::tray::install_tray;
use crate::window_place::use_mica;
use arke_core::takeover::Target;

/// Single binary: `arke --indexd <command>` is the background service (arke-indexd) and opens no
/// window.
#[cfg(any(windows, target_os = "linux"))]
pub(crate) const INDEXD_ARG: &str = "--indexd";

/// Runs Arke with this process's command line: what `arke.exe` does (its `main` only calls
/// this). Returns the process's exit code.
pub fn run() -> std::process::ExitCode {
    text_input::set_edit_labels(edit_label);
    let args = text_args();
    // Started by the system's permission prompt (Linux's `pkexec`), the program is only the
    // helper that runs an operation as administrator, before anything else is read or started.
    #[cfg(not(windows))]
    if let Some(code) = platform::sys::admin_helper(&args) {
        return code;
    }
    if args.get(1).map(String::as_str) == Some(cli::VERSION_ARG) {
        return cli::print_version();
    }
    #[cfg(any(windows, target_os = "linux"))]
    if args.get(1).map(String::as_str) == Some(INDEXD_ARG) {
        return arke_indexd::cli::run(args[2..].to_vec(), Some(INDEXD_ARG));
    }
    // Before app_main: no log file (it would hold %LOCALAPPDATA%\Arke open), residency or window.
    #[cfg(windows)]
    if args.get(1).map(String::as_str) == Some(uninstall::ARG) {
        rust_i18n::set_locale(&platform::sys::ui_locale());
        return uninstall::run_cli(&args[2..]);
    }
    #[cfg(windows)]
    if args.get(1).map(String::as_str) == Some(check_listing::ARG) {
        return check_listing::run(std::env::args_os().skip(2));
    }
    // `arke.exe --api <json>`: asks the running Arke, prints its reply and exits (`api.rs`).
    // `--api -` reads the request from stdin: Windows PowerShell 5.1 drops the quotes inside an
    // argument it passes to a program, so piping the JSON is the way that works everywhere.
    if args.get(1).map(String::as_str) == Some(api::ARG) {
        let json = match args.get(2).map(String::as_str) {
            Some("-") => {
                let mut bytes = Vec::new();
                if let Err(err) = std::io::Read::read_to_end(&mut std::io::stdin(), &mut bytes) {
                    log::warn!("reading the API request from stdin failed: {err}");
                }
                api::stdin_text(&bytes)
            }
            other => {
                let raw = platform::sys::raw_command_line();
                api::command_line_request(other.unwrap_or_default(), &raw)
            }
        };
        return run_api_cli(json.trim());
    }
    // The platform's own one-shot helpers (on Windows a Browse button's file dialog, and whether
    // the shell reaches Arke's folder-open COM class).
    if let Some(code) = platform::sys::run_helper(&args) {
        return code;
    }
    let mut args = parse_args();
    // As the folder handler the shell hands over every folder, virtual ones included: what Arke
    // can't show goes to Explorer right away, before anything is initialized.
    // Not a place Arke wrote itself for a new window of its own (`instance::PLACE_ARG`).
    let asked = args.path.as_deref().filter(|_| !args.own_place);
    if let Some(target) = asked.and_then(Path::to_str) {
        // A Linux desktop hands its file manager GIO's URIs too (`trash:///`, `sftp://`).
        #[cfg(target_os = "linux")]
        let route = arke_core::takeover::route_desktop_uri(target)
            .unwrap_or_else(|| arke_core::takeover::route_argument(target));
        #[cfg(not(target_os = "linux"))]
        let route = arke_core::takeover::route_argument(target);
        match route {
            arke_core::takeover::Route::Explorer(target) => {
                hand_to_explorer(&target);
                return std::process::ExitCode::SUCCESS;
            }
            // Home, This PC and Quick access are where File Explorer starts from Start or the
            // taskbar: File Explorer started on purpose stays File Explorer unless Win+E is meant to
            // open Arke too.
            arke_core::takeover::Route::Arke(Target::Home) if !settings::home_opens_arke() => {
                hand_to_explorer(target);
                return std::process::ExitCode::SUCCESS;
            }
            // Win+E, Start or the taskbar meant "open the file explorer": start like Arke itself
            // does, where Settings › "New windows open to" says (last tabs included) (#73).
            arke_core::takeover::Route::Arke(Target::Home) => {
                args.path = None;
            }
            arke_core::takeover::Route::Arke(Target::RecycleBin) => {
                args.path = None;
                args.page = Some(Page::RecycleBin);
            }
            // A server's URI from the desktop, in Arke's own spelling (`route_desktop_uri`), or a
            // place in an archive.
            arke_core::takeover::Route::Arke(Target::Folder(folder))
                if arke_core::site::off_disk(&folder) =>
            {
                args.path = Some(folder);
            }
            arke_core::takeover::Route::Arke(Target::Folder(_)) => {}
        }
    }
    // Nothing else starts: no log file, tray, window or resident process.
    if args.restore_explorer {
        return if platform::takeover::restore_cli() {
            std::process::ExitCode::SUCCESS
        } else {
            std::process::ExitCode::FAILURE
        };
    }
    // Before anything in app_main: no log file, residency handoff, tray or window.
    if args.bench == Some(BenchArg::Index) {
        return bench_index::run(args.bench_out.as_deref());
    }
    if args.bench == Some(BenchArg::List) {
        return bench_list::run(args.path.as_deref(), args.bench_out.as_deref());
    }
    app_main(args);
    std::process::ExitCode::SUCCESS
}

/// The folder handler's `arke.exe` hands what Arke doesn't show to File Explorer, unless it keeps
/// coming back ([`open_request::hand_back`], #913): then nothing more is started, and that is
/// logged once.
fn hand_to_explorer(target: &str) {
    match open_request::hand_back(target) {
        arke_core::takeover::Repeat::Go => {
            platform::sys::open_in_explorer(target);
        }
        arke_core::takeover::Repeat::Stop { first } => {
            if first {
                crashlog::init();
                log::warn!("folder handler: {}", open_request::stopped_text(target));
                crashlog::flush(Duration::from_millis(200));
            }
        }
    }
}

/// Once the resident Arke has `path` to show: a print server goes to File Explorer too (#2142),
/// as from Arke's COM class (`folder_com.rs`). Asked on a thread of its own, as this one is
/// marked as the UI thread.
#[cfg(windows)]
fn hand_over_print_server(path: &Path) {
    std::thread::scope(|scope| {
        let ask = || {
            let probe = platform::sys::SystemNetProbe;
            open_request::hand_over_print_server(&probe, path, hand_to_explorer);
        };
        // Ignored: had it failed, Arke's window would still be there with the server.
        let _ = scope.spawn(ask).join();
    });
}

#[expect(
    clippy::too_many_lines,
    reason = "Startup order (args, handoff to the resident process, window, settings-driven pieces) reads best top to bottom in one place"
)]
fn app_main(mut args: Args) {
    if run_shell_host()
        || run_thumb_host()
        || run_video_host()
        || run_phone_host()
        || run_overlay_host()
    {
        return;
    }
    // Shift+click on Arke's taskbar button starts another copy with nothing to open: the Arke
    // running opens a new window for it, as File Explorer does, not a tab (#1833). Read first,
    // while the key may still be held.
    let shift_started = args.path.is_none()
        && args.page.is_none()
        && args.search.is_none()
        && platform::sys::shift_down();
    // Launched by the old version (auto-update): wait for it to exit before taking over residency.
    update::wait_for_previous(&text_args());
    let started_at = Instant::now();
    // A launch in the background opens no window; any it opens later is no cold start.
    if !args.background {
        explorer::mark_process_start(started_at);
    }
    let launched_unix_ms = unix_ms_now();
    crashlog::init();
    // Before any window or the jump list: they go by Arke's AppUserModelID, and a window pinned to
    // the taskbar starts a plain Arke, not this process's command line (#589).
    platform::sys::take_taskbar_identity();
    platform::sys::refresh_ui_settings();
    rust_i18n::set_locale(&platform::sys::ui_locale());
    theme::set_mica_available(use_mica());
    // On Linux this reads the package's marker file once; the settings page asks while it draws.
    let _ = update::package_manager();
    // From here any filesystem call on this thread trips a debug assertion.
    arke_core::fs::mark_ui_thread();
    arke_core::archive::set_free_space(platform::sys::free_space);
    #[cfg(windows)]
    arke_core::fs::set_windows_share_check(platform::sys::is_windows_share);

    // Relative paths resolve against the launching process's cwd, so make them absolute before
    // handing off. std::path::absolute is string handling only (GetFullPathNameW) and never touches
    // the filesystem. A server's URL or a place in an archive is no path for it: it would be made
    // a folder of the cwd.
    if let Some(path) = &args.path
        && !arke_core::site::off_disk(path)
        && let Ok(abs) = std::path::absolute(path)
    {
        args.path = Some(abs);
    }
    args.path = args.path.take().map(open_request::into_archive);

    // `arke --quit` (the installer before it replaces the exe): returns once the resident Arke is
    // gone, so its files are free.
    if args.quit {
        // Only this copy: the installer and uninstaller of one copy must not close another.
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        match instance::quit_resident_of(&exe, Duration::from_secs(10)) {
            instance::Quit::Gone => log::info!("--quit: resident Arke gone"),
            instance::Quit::StillRunning => log::info!("--quit: resident Arke still running"),
            instance::Quit::OtherCopy(other) => log::info!(
                "--quit: the resident Arke is another copy ({}), left running",
                other.display()
            ),
        }
        return;
    }
    // Opening a window would end the program without a word (#2352). Before this copy becomes the
    // resident one, which others would wait for while the message is up.
    #[cfg(windows)]
    if platform::sys::too_old_for_windows() {
        log::error!("this Windows is too old for Arke's windows");
        if !args.background && !args.embedding {
            uninstall::message_box(&t!("start.too_old"), false, true);
        }
        crashlog::flush(Duration::from_millis(200));
        return;
    }
    // Started by Inno Setup with Windows' RedirectionGuard on (#406): start again through the
    // desktop shell without it, and exit. Here, after the one-shot commands the installer waits for
    // (`--quit` above, `--uninstall` in main), with the log open for why, and before this copy
    // opens a window or takes over residency, which the new copy does instead. Not when COM started
    // this copy (`-Embedding`): COM waits for this process to register its class, so a copy
    // started elsewhere would leave the caller waiting.
    if !args.embedding && platform::sys::restart_unguarded(settings::redirection_guard_by_policy) {
        crashlog::flush(Duration::from_millis(200));
        return;
    }
    // Started by the installer (#414): the same, so what it opens doesn't stay tied to Setup.
    if !args.embedding && platform::sys::restart_outside_setup(args.from_setup) {
        crashlog::flush(Duration::from_millis(200));
        return;
    }
    // Started as administrator while the shell isn't (a program running elevated opened a folder,
    // #451): hand over to the resident Arke as usual, but never become it. With none running, start
    // again as the user through the desktop shell before anything else
    // (`platform/src/windows/elevation.rs`). Not when COM started this copy, for the same reason as
    // above (and COM doesn't start it elevated: its class is per user).
    let admin = if args.embedding {
        platform::sys::ElevationPlan::Normal
    } else {
        platform::sys::elevation_plan()
    };
    let elevated = admin != platform::sys::ElevationPlan::Normal;
    let relaunch_tried = elevated && !instance::resident_exists();
    if relaunch_tried && platform::sys::start_unelevated(admin) {
        crashlog::flush(Duration::from_millis(200));
        return;
    }
    let linger = shell_window(&args);
    let listener = if args.background || args.embedding {
        // Background launch: if a resident process exists we're not needed; otherwise become
        // resident without a window. Started by COM, the folders come through the class.
        // Elevated, there is nothing to do (see above).
        match instance::listen() {
            Some(_) if elevated => return,
            Some(listener) => Some(listener),
            None if args.embedding => {
                platform::takeover::forward_until_idle();
                return;
            }
            None => return,
        }
    } else if args.resident || args.quit {
        let request = if args.quit {
            Request::Quit
        } else if let Some(text) = &args.search {
            Request::Search(text.clone())
        } else {
            Request::Open(OpenRequest {
                path: args.path.clone(),
                bench: args.window_bench(),
                bench_out: args.bench_out.clone(),
                launched_unix_ms,
                page: args.page,
                new_window: args.new_window || shift_started,
                from_handler: false,
            })
        };
        match hand_off(&request) {
            HandOff::Done => {
                #[cfg(windows)]
                if let Some(server) = args.path.as_deref() {
                    hand_over_print_server(server);
                }
                // A "Show in folder" caller may still be selecting: stay until the stand-in
                // shell window is done.
                if let Some(linger) = linger {
                    linger.wait();
                }
                return;
            }
            // The resident Arke went away or doesn't answer: the copy started as the user deals
            // with it; failing that, a window here without residency.
            outcome if elevated => {
                // Closes the pipe first, so the new copy can become the resident Arke.
                drop(outcome);
                if !relaunch_tried && platform::sys::start_unelevated(admin) {
                    crashlog::flush(Duration::from_millis(200));
                    return;
                }
                None
            }
            HandOff::BecomeResident(listener) => Some(listener),
            HandOff::Standalone => None,
        }
    } else {
        None
    };
    if args.quit {
        log::info!("no resident Arke running");
        return;
    }

    let background = args.background || args.embedding;
    let bench = args
        .window_bench()
        .map(|mode| Bench::new(mode, args.bench_out));
    let start_path = args.path;
    let start_page = args.page;
    let start_new_window = args.new_window;
    let start_search = args.search;
    let resident = listener.is_some();
    // From here on this process opens the window itself: its folder is listed while the rest of
    // the start goes on, most of which is making the graphics device. A benchmark measures the
    // pane's own listing.
    let ahead = start_path
        .as_deref()
        .filter(|_| !background && bench.is_none())
        .and_then(explorer::ahead::ColdStart::begin);
    // The folder verbs may call the resident Arke over COM (#340).
    if resident && bench.is_none() && platform::takeover::registration_allowed() {
        let _ = platform::takeover::serve();
    }
    log::info!(
        "{}",
        if resident {
            "resident mode"
        } else {
            "standalone mode"
        }
    );
    if arke_core::fs::old_listing() {
        log::info!("ARKE_OLD_LISTING is set: folders are listed as before 0.14");
    }
    // Logs where the UI thread is held up for more than half a second (`ui_stall.rs`).
    ui_stall::start();

    // gpui on Windows quits when the last window closes; Arke decides itself: it may stay in the
    // background, and finishes file operations first (`finish_first.rs`).
    let app = application()
        .with_assets(Assets)
        .with_quit_mode(QuitMode::Explicit);
    app.run(move |cx: &mut App| {
        #[cfg(target_family = "wasm")]
        web::load_fonts(cx);
        if elevated && !resident {
            cx.set_global(explorer::AdminAlone);
        }
        start_type_names(cx);
        platform::sys::sync_ui_settings(cx);
        // Dialogs follow Windows' "move the pointer to the default button" setting.
        components::set_snap_to_default(
            cx,
            components::SnapToDefault {
                enabled: platform::sys::snap_to_default_button,
                move_to: platform::sys::move_cursor_to,
            },
        );
        frame_probe::init();
        // Settings load in the background; benchmarks neither read nor write, so test folders don't
        // land in Recent.
        let store = settings::SettingsStore::init(
            if bench.is_some() {
                None
            } else {
                settings::default_path()
            },
            cx,
        );
        // Keys, with the shortcuts changed in Settings
        commands::init(&store, cx);
        // Per-folder views, next to the settings file; benchmarks keep them in memory only
        folder_views::FolderViewStore::init(
            if bench.is_some() {
                None
            } else {
                folder_views::default_path()
            },
            cx,
        );
        // What the user opens, for ranking "This PC" results; benchmarks keep it in memory only
        search_history::SearchHistory::init(
            if bench.is_some() {
                None
            } else {
                search_history::default_path()
            },
            cx,
        );
        // Saved workspaces, next to the settings file too
        saved_workspaces::WorkspaceStore::init(
            if bench.is_some() {
                None
            } else {
                saved_workspaces::default_path()
            },
            cx,
        );
        // The shelf, next to the settings file; benchmarks keep it in memory only
        shelf::ShelfStore::init(
            if bench.is_some() {
                None
            } else {
                shelf::default_path()
            },
            cx,
        );
        follow_language_setting(&store, cx);
        follow_update_route(&store, cx);
        let remotes = remote_shell::start(&store, cx);
        let system: Arc<dyn shell::Shell> = Arc::new(SystemShell);
        let archives = remote_shell::start_archives(Arc::clone(&system), &remotes, cx);
        let files = arke_remote::RoutingFs::new(Arc::new(RealFs), Arc::clone(&remotes));
        let shell = remote_shell::RemoteShell::new(system, Arc::clone(&remotes));
        let listed = Arc::clone(&archives);
        let services = Services {
            fs: Arc::new(files.with_archives(listed)),
            shell: Arc::new(shell.with_archives(archives)),
            remotes,
        };
        // What is tagged, next to the settings file; benchmarks keep it in memory only
        if bench.is_some() {
            tags::TagStore::init(None, None, cx);
        } else {
            let disk = (Arc::clone(&services.fs), Arc::clone(&services.shell));
            tags::TagStore::init(tags::default_path(), Some(disk), cx);
        }
        // The integration API (`api.rs`): `WM_COPYDATA` to any window, and the resident pipe.
        let api_queue = start_api(cx, &services);
        if bench.is_none() {
            follow_drive_removals(cx, &services);
            recycle_bin::follow_bin_held(Arc::clone(&services.shell), Arc::clone(&services.fs), cx);
        }
        if resident && bench.is_none() {
            install_tray(cx, &services, &store);
            follow_autostart_setting(&store, &services, cx);
            follow_takeover_setting(&store, &services, cx);
            follow_win_e_hook(&store, &services, cx);
        }
        // The key that brings Arke forward from any program (#293); none is set by default.
        if bench.is_none() {
            let services = services.clone();
            global_hotkey::follow(
                &store,
                std::rc::Rc::new(global_hotkey::SystemBackend),
                move |cx| bring_forward_to_search(cx, &services),
                cx,
            );
        }
        // The shell registration follows the setting in every process that is running, resident
        // or not; only the resident Arke decides whether the folder verbs call it.
        if bench.is_none() {
            platform::takeover::follow_registration(&store, resident, cx);
        }
        if bench.is_none() {
            follow_jump_list(&store, cx);
            follow_menu_learning(&store, cx);
            follow_start_menu_setting(&store, &services, cx);
            follow_pin_identity(&store, &services, cx);
        }
        // Global search: index only when enabled; not during benchmarks.
        if bench.is_none() {
            global_search::GlobalSearch::init(
                Arc::clone(&services.fs),
                Arc::clone(&services.shell),
                global_search::Roots::LocalDrives,
                global_search::default_cache_path(),
                cx,
            );
        }
        // Auto-update: delete the old binary left from last time; check a bit after startup so it
        // doesn't compete, then every hour while Arke keeps running (it can stay in the
        // notification area for days). `auto_check` skips a tick that comes too soon after a check.
        // A download that is waiting (from before Windows restarted) waits again; with
        // automatic updates on it goes in when Arke quits (`update_quiet.rs`).
        if bench.is_none() {
            let cleaned = ask::on_thread("update-cleanup", move || {
                let pending = update::clean_up_old();
                if pending.is_some() {
                    update_quiet::probe_install_folder();
                }
                pending
            });
            update_quiet::mark_resident(resident, background);
            // After `follow_registration`, which watches where the program goes.
            if resident {
                platform::takeover::take_name_back();
            }
            cx.on_app_quit(|cx| {
                // Before the update goes in, which uses up why Arke quits.
                platform::takeover::give_back_on_quit(update_quiet::quit_reason(), cx);
                update_quiet::on_quit(cx);
                platform::sys::before_quit();
                // The process ends right after: the last lines (why it quit) go in the file first.
                crashlog::flush(Duration::from_millis(200));
                async {}
            })
            .detach();
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(15))
                    .await;
                if let Some(Some(file)) = cleaned.await {
                    cx.update(|cx| update_quiet::restore(file, cx));
                }
                // Hourly (`update::CHECK_EVERY_SECS` says why): nothing tells this PC that a
                // release came out, so there is no event to wait for instead.
                loop {
                    cx.update(update::auto_check);
                    cx.background_executor()
                        .timer(Duration::from_secs(3600))
                        .await;
                }
            })
            .detach();
        }
        let benchmarking = bench.is_some();
        finish_first::init(services.clone(), cx);
        quit_with_last_window(resident, cx);
        if !background && bench.is_none() {
            note_launch(start_path.as_deref(), start_page, start_new_window);
        }
        if let Some(ahead) = &ahead {
            ahead.hand_to(cx);
        }
        let first_window_opened = if background {
            true
        } else if let Some(page) = start_page {
            open_target(cx, &services, page.target(), &[], None)
        } else {
            open_explorer(cx, &services, start_path, bench, started_at)
        };
        explorer::ahead::end(cx);
        if !first_window_opened && !resident {
            cx.quit();
            return;
        }
        if let Some(text) = start_search.filter(|_| first_window_opened) {
            search_computer(cx, text);
        }
        if let Some(listener) = listener {
            start_resident_service(cx, listener, services, api_queue);
            resident::watch(cx);
            if background {
                resident::enter(cx);
            }
        }
        if !benchmarking {
            // After the first window: gives caches back when the system is short of memory.
            low_memory::watch(cx);
            prewarm_shell_host();
            // What the system drive's Recycle Bin holds, for the first delete (#379).
            platform::sys::warm_up_recycle_bin();
            // How pinned Windows commands looked, for the first menu (#278), and what the menus
            // had.
            let settings = &settings::SettingsStore::global(cx).read(cx).settings;
            let own = custom_commands::keys(&settings.commands).into_iter();
            let mut pinned = settings.menu_pinned.clone();
            pinned.extend(own.map(str::to_owned));
            let _ = std::thread::Builder::new()
                .name("menu-icons-load".into())
                .spawn(move || {
                    menu_pin_looks::load(&pinned);
                    menu_rows::load();
                });
        }
        if !background {
            cx.activate(true);
        }
    });
}
