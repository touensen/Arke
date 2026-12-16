//! What the app keeps in step from its start: settings that reach outside Arke's windows
//! (startup and Start menu shortcuts, taskbar pins, the jump list, File Explorer's takeover,
//! Win+E, the update route, the language), drives coming and going, folders renamed outside
//! Arke, and file type names.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::App;

use crate::explorer::Services;
use crate::global_search::GlobalSearch;
use crate::open_request::{answer_taken_over, note_open_by, open_fresh};
use crate::{
    explorer, media, paths, platform, remote_shell, settings, theme, update, update_route,
    workspace,
};

/// Drives removed, locked or dismounted from outside Arke: watchers on them were already closed
/// on the notification thread (`platform/src/windows/devnotify.rs`); here every window moves its tabs off the drive.
/// A drive plugged in or pulled out also has every sidebar read its drives again.
pub(crate) fn follow_drive_removals(cx: &mut App, remotes: Arc<arke_remote::Remotes>) {
    let events = platform::sys::watch_drives();
    // Phones already connected (#292); later ones arrive as `Phones` below.
    remote_shell::refresh_phones(Arc::clone(&remotes), cx);
    cx.spawn(async move |cx| {
        while let Ok(event) = events.recv_async().await {
            match event {
                platform::DriveEvent::Leaving(drive) => {
                    cx.update(|cx| workspace::leave_drive_everywhere(&drive, cx));
                }
                platform::DriveEvent::Changed => {
                    // Unix: thumbnails go by mount point, read again. Windows: by drive letter,
                    // each asked again (#1380).
                    #[cfg(not(windows))]
                    cx.update(media::MediaStore::mounts_changed);
                    #[cfg(windows)]
                    cx.update(media::MediaStore::drives_changed);
                    cx.update(workspace::reload_places_everywhere);
                    cx.update(|cx| {
                        if let Some(global) = GlobalSearch::global(cx) {
                            global.read(cx).drives_changed();
                        }
                    });
                }
                platform::DriveEvent::Phones => {
                    let remotes = Arc::clone(&remotes);
                    cx.update(|cx| remote_shell::refresh_phones(remotes, cx));
                }
                platform::DriveEvent::Renamed { from, to } => {
                    cx.update(|cx| workspace::follow_rename_everywhere(&from, &to, cx));
                }
            }
        }
    })
    .detach();
}

/// "Start at Windows sign-in": when on, put a shortcut in the Startup folder pointing at the
/// current exe (rewritten every launch so it follows a moved exe); when off, delete it. Runs in the
/// background, no registry.
pub(crate) fn follow_autostart_setting(
    store: &gpui::Entity<settings::SettingsStore>,
    services: &Services,
    cx: &mut App,
) {
    // Portable mode writes nothing to the system (#345).
    if paths::is_portable() {
        log::info!("portable: no startup shortcut");
        return;
    }
    let shell = Arc::clone(&services.shell);
    let mut applied: Option<bool> = None;
    cx.observe(store, move |store, cx| {
        let store = store.read(cx);
        // Before settings load the values are defaults; don't delete the shortcut based on them.
        if !store.loaded {
            return;
        }
        let wanted = store.settings.autostart;
        if applied == Some(wanted) {
            return;
        }
        // First time seeing "off" and never on before: no need to touch the filesystem.
        let first = applied.is_none();
        applied = Some(wanted);
        if first && !wanted {
            return;
        }
        let shell = Arc::clone(&shell);
        explorer::spawn_thread("autostart", move || {
            if let Err(err) = shell.set_autostart(wanted) {
                log::warn!("autostart shortcut not updated: {err}");
            }
        });
    })
    .detach();
}

/// "Add to the Start menu": when on, write the Start menu shortcut at every start (so it follows a
/// moved exe) and whenever it is turned on; when turned off, delete it. Background thread, no
/// registry.
pub(crate) fn follow_start_menu_setting(
    store: &gpui::Entity<settings::SettingsStore>,
    services: &Services,
    cx: &mut App,
) {
    // The installer made its own shortcut and removes it with Arke; the setting is hidden then.
    if update::installed_by_setup() {
        return;
    }
    // Portable mode writes nothing to the system (#345).
    if paths::is_portable() {
        log::info!("portable: no Start menu shortcut");
        return;
    }
    let shell = Arc::clone(&services.shell);
    let mut applied: Option<bool> = None;
    let mut apply = move |store: &settings::SettingsStore| {
        if !store.loaded {
            return;
        }
        let wanted = store.settings.start_menu;
        if applied == Some(wanted) {
            return;
        }
        let first = applied.is_none();
        applied = Some(wanted);
        if first && !wanted {
            return;
        }
        let shell = Arc::clone(&shell);
        explorer::spawn_thread("start-menu", move || {
            if let Err(err) = shell.set_start_menu(wanted) {
                log::warn!("Start menu shortcut not updated: {err}");
            }
        });
    };
    apply(store.read(cx));
    cx.observe(store, move |store, cx| apply(store.read(cx)))
        .detach();
}

/// Pins made before Arke had its taskbar ID (#589): once per ID, Arke's pinned shortcuts get it
/// (`platform/src/windows/app_id.rs`), so they keep sharing the taskbar button of its windows.
/// The ID they got is remembered in the settings (per machine); another ID (a portable copy moved
/// elsewhere) does it again. A run that couldn't start (COM) tries again at the next start; a
/// shortcut that can't be written is logged and not tried again. Background thread.
pub(crate) fn follow_pin_identity(
    store: &gpui::Entity<settings::SettingsStore>,
    services: &Services,
    cx: &mut App,
) {
    let Some(id) = services.shell.taskbar_app_id() else {
        return;
    };
    let shell = Arc::clone(&services.shell);
    let (tx, rx) = flume::bounded::<String>(1);
    let mut pending = Some(tx);
    let mut apply = move |store: &settings::SettingsStore| {
        if !store.loaded {
            return;
        }
        let Some(tx) = pending.take() else {
            return;
        };
        if store.settings.taskbar_pins_id.as_deref() == Some(id.as_str()) {
            return;
        }
        let shell = Arc::clone(&shell);
        let id = id.clone();
        explorer::spawn_thread("taskbar-pins", move || {
            match shell.update_pinned_shortcuts() {
                Ok(_) => {
                    let _ = tx.send(id);
                }
                Err(err) => log::warn!("taskbar pins not given Arke's ID: {err}"),
            }
        });
    };
    apply(store.read(cx));
    cx.observe(store, move |store, cx| apply(store.read(cx)))
        .detach();
    let store = store.downgrade();
    cx.spawn(async move |cx| {
        let Ok(id) = rx.recv_async().await else {
            return;
        };
        cx.update(|cx| {
            if let Some(store) = store.upgrade() {
                store.update(cx, |s, cx| s.update(|st| st.taskbar_pins_id = Some(id), cx));
            }
        });
    })
    .detach();
}

/// "Open folders in Arke": while the setting is on (and Arke stays in the background), watch for new
/// File Explorer windows and show their folders here instead (`platform/src/windows/takeover.rs`). Turning the
/// setting off stops the watcher at once.
pub(crate) fn follow_takeover_setting(
    store: &gpui::Entity<settings::SettingsStore>,
    services: &Services,
    cx: &mut App,
) {
    let (tx, rx) = flume::unbounded::<platform::takeover::OpenRequest>();
    let services = services.clone();
    cx.spawn(async move |cx| {
        while let Ok(request) = rx.recv_async().await {
            cx.update(|cx| answer_taken_over(cx, &services, request));
        }
    })
    .detach();
    let watcher: std::rc::Rc<std::cell::RefCell<Option<platform::takeover::Watcher>>> =
        std::rc::Rc::default();
    let apply = move |store: &settings::SettingsStore| {
        // Before settings load the values are defaults.
        if !store.loaded {
            return;
        }
        // Not in portable mode: it is the folder registration's half (#345).
        let wanted = store.settings.open_folders_in_arke
            && store.settings.keep_running
            && !paths::is_portable();
        platform::tray::set_takeover(wanted);
        let mut watcher = watcher.borrow_mut();
        if wanted && watcher.is_none() {
            log::info!("takeover: starting");
            *watcher = platform::takeover::Watcher::start(tx.clone());
        } else if !wanted {
            *watcher = None;
        }
    };
    // Settings may already be loaded; the observer only hears later changes.
    apply(store.read(cx));
    cx.observe(store, move |store, cx| apply(store.read(cx)))
        .detach();
}

/// "Win+E opens Arke too" on PCs where Windows sends Win+E straight to File Explorer instead of
/// asking the registration (`platform/src/windows/e_hook.rs`, #34): while the setting is on and Arke stays in the
/// background, a keyboard hook takes Win+E there. Everywhere else the registration does the job and
/// no hook runs. Windows can switch that path on or off when Explorer restarts, so it is looked at
/// again every half minute (one registry read, off the UI thread).
pub(crate) fn follow_win_e_hook(
    store: &gpui::Entity<settings::SettingsStore>,
    services: &Services,
    cx: &mut App,
) {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    // `ARKE_WIN_E_HOOK` acts as if Windows sent Win+E straight to File Explorer, so the hook can be
    // checked end to end on a PC without that (live checks also set `ARKE_NO_FOLDER_HANDLER`).
    let forced = std::env::var_os("ARKE_WIN_E_HOOK").is_some();
    if !forced && !platform::takeover::registration_allowed() {
        return;
    }
    let (tx, rx) = flume::bounded::<()>(4);
    let services = services.clone();
    cx.spawn(async move |cx| {
        while rx.recv_async().await.is_ok() {
            // Logged here rather than in the hook, which must answer Windows at once. Only this
            // key is ever logged.
            note_open_by("Win+E hook", "took Win+E");
            // Like starting Arke: where Settings › "New windows open to" says, last tabs
            // included (#73); in single window mode, a tab there.
            cx.update(|cx| open_fresh(cx, &services, Instant::now()));
        }
    })
    .detach();
    let hook: Rc<RefCell<Option<platform::takeover::KeyHook>>> = Rc::default();
    // `None` until first read, so the first answer is logged as well as each change: a report
    // then says which way Win+E was meant to go even where the hook never ran (#1384).
    let direct_launch = Rc::new(Cell::new(None::<bool>));
    let apply = {
        let direct_launch = Rc::clone(&direct_launch);
        move |store: &settings::SettingsStore| {
            // Before settings load the values are defaults.
            if !store.loaded {
                return;
            }
            let s = &store.settings;
            let on = s.open_folders_in_arke && s.win_e_opens_arke && s.keep_running;
            // The platform logs a File Explorer at Home or This PC with no hook running only
            // while Win+E is to open Arke.
            platform::takeover::set_key_wanted(on);
            let wanted = on && direct_launch.get() == Some(true);
            let mut hook = hook.borrow_mut();
            if wanted && hook.is_none() {
                *hook = platform::takeover::KeyHook::start(tx.clone());
            } else if !wanted && hook.is_some() {
                *hook = None;
            }
        }
    };
    let apply = Rc::new(apply);
    {
        let apply = Rc::clone(&apply);
        cx.observe(store, move |store, cx| apply(store.read(cx)))
            .detach();
    }
    let store = store.downgrade();
    cx.spawn(async move |cx| {
        loop {
            let before = direct_launch.get();
            let (active, details) = cx
                .background_executor()
                .spawn(async move {
                    let active = forced || platform::takeover::key_skips_handler();
                    // What the check read, only when its answer changes: a few registry reads.
                    let details = (before != Some(active))
                        .then(platform::takeover::key_skips_handler_details);
                    (active, details)
                })
                .await;
            direct_launch.set(Some(active));
            if let Some(details) = details {
                log::info!(
                    "Win+E: Windows direct launch {} ({details})",
                    if active { "on" } else { "off" }
                );
            }
            let Some(store) = store.upgrade() else {
                return;
            };
            cx.update(|cx| apply(store.read(cx)));
            cx.background_executor()
                .timer(Duration::from_secs(30))
                .await;
        }
    })
    .detach();
}

/// Keep the taskbar jump list in sync with pinned and recent folders. One background thread handles
/// only the latest request, so quick folder changes don't queue.
pub(crate) fn follow_jump_list(store: &gpui::Entity<settings::SettingsStore>, cx: &mut App) {
    type Lists = (Vec<std::path::PathBuf>, Vec<std::path::PathBuf>);
    // The jump list lives in the user's profile; portable mode writes nothing there (#345).
    if paths::is_portable() {
        return;
    }
    let (tx, rx) = flume::unbounded::<Lists>();
    explorer::spawn_thread("jump-list", move || {
        while let Ok(mut lists) = rx.recv() {
            while let Ok(newer) = rx.try_recv() {
                lists = newer;
            }
            if let Err(err) = platform::sys::update_jump_list(&lists.0, &lists.1) {
                log::info!("jump list not updated: {err}");
            }
        }
    });
    let mut applied: Option<Lists> = None;
    cx.observe(store, move |store, cx| {
        let store = store.read(cx);
        if !store.loaded {
            return;
        }
        let s = &store.settings;
        let pinned: Vec<_> = s
            .favorites
            .iter()
            .flatten()
            .chain(&s.pinned)
            .cloned()
            .collect();
        let recent: Vec<_> = s.recent.iter().take(12).cloned().collect();
        let lists = (pinned, recent);
        if applied.as_ref() == Some(&lists) {
            return;
        }
        applied = Some(lists.clone());
        let _ = tx.send(lists);
    })
    .detach();
}

/// "Language" setting: switch when loaded or changed and redraw all windows (input placeholders
/// update in new tabs only).
/// Updates go through the download route in Settings (`update_route.rs`).
pub(crate) fn follow_update_route(store: &gpui::Entity<settings::SettingsStore>, cx: &mut App) {
    let apply = |store: &settings::SettingsStore| {
        if store.loaded {
            update_route::set(&store.settings.update_route);
        }
    };
    apply(store.read(cx));
    cx.observe(store, move |store, cx| apply(store.read(cx)))
        .detach();
}

pub(crate) fn follow_language_setting(store: &gpui::Entity<settings::SettingsStore>, cx: &mut App) {
    let mut applied: Option<settings::Language> = None;
    cx.observe(store, move |store, cx| {
        let language = store.read(cx).settings.language;
        if applied == Some(language) {
            return;
        }
        applied = Some(language);
        apply_language(&language.locale(), cx);
    })
    .detach();
    // Also apply what is set now: the observer only hears later changes.
    apply_language(&store.read(cx).settings.language.locale(), cx);
}

/// Starts looking up Windows' names for file types (all of them, when Arke speaks Windows' language); windows
/// repaint (and re-sort by type) when names arrive.
pub(crate) fn start_type_names(cx: &mut App) {
    let (tx, rx) = flume::bounded::<()>(1);
    let notify = tx.clone();
    let notify_handlers = tx.clone();
    arke_core::format::set_windows_language(platform::sys::system_display_locale());
    arke_core::format::start_type_names(platform::sys::registered_type_name, move || {
        let _ = tx.try_send(());
    });
    media::start_icon_probe(platform::sys::registered_default_icon, move || {
        let _ = notify.try_send(());
    });
    media::start_handler_probe(platform::sys::has_thumbnail_handler, move || {
        let _ = notify_handlers.try_send(());
    });
    cx.spawn(async move |cx| {
        while rx.recv_async().await.is_ok() {
            cx.update(App::refresh_windows);
        }
    })
    .detach();
}

/// Switches strings and the text locale to `locale`, repainting if either changed.
fn apply_language(locale: &str, cx: &mut App) {
    // Text is laid out in the UI language's locale, so DirectWrite falls back to fonts of that
    // language: Simplified text gets Simplified glyphs on a Traditional system and vice versa
    // (see `platform::sys::text_locale`).
    let text_locale = platform::sys::text_locale(locale, &platform::sys::user_locale_name());
    let mut changed = cx.text_system().set_locale(text_locale);
    if changed {
        theme::touch();
    }
    if *rust_i18n::locale() != *locale {
        rust_i18n::set_locale(locale);
        arke_core::format::language_changed();
        changed = true;
    }
    if changed {
        cx.refresh_windows();
    }
}
