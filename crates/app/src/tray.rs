//! The resident Arke's notification area icon and its menu.

use std::time::Instant;

use gpui::App;

use crate::app_windows::{bring_to_front, last_window, open_explorer};
use crate::explorer::Services;
use crate::open_request::note_open_by;
use crate::{platform, settings, update, update_quiet, workspace};

/// Resident mode: a notification area icon so Arke is reachable with all windows closed (left click
/// opens a window, the menu can quit). `ARKE_NO_TRAY` skips it (temporary processes for automated
/// tests and screenshots).
pub(crate) fn install_tray(
    cx: &mut App,
    services: &Services,
    store: &gpui::Entity<settings::SettingsStore>,
) {
    if std::env::var_os("ARKE_NO_TRAY").is_some() {
        return;
    }
    let Some(commands) = platform::tray::install() else {
        return;
    };
    // The setting can turn it off: add or remove when settings load or change. This runs on every
    // settings save (folder changes included), so do nothing and log nothing if the state is
    // unchanged.
    let last = std::cell::Cell::new(None);
    let show = move |on: bool| {
        if last.replace(Some(on)) == Some(on) {
            return;
        }
        if !platform::tray::set_visible(on) {
            log::warn!("cannot add notification area icon");
        } else if on {
            log::info!("notification area icon added");
        }
    };
    show(store.read(cx).settings.tray_icon);
    cx.observe(store, move |store, cx| {
        show(store.read(cx).settings.tray_icon);
    })
    .detach();
    let services = services.clone();
    cx.spawn(async move |cx| {
        while let Ok(command) = commands.recv_async().await {
            cx.update(|cx| match command {
                platform::tray::TrayCommand::Open => {
                    platform::tray::apply_activation_token(cx);
                    // Brings back the window used last (restored if minimized); a new window only
                    // when none is open, so repeated or double clicks don't pile up windows.
                    if let Some(window) = last_window(cx) {
                        let _ = window.update(cx, |_, window, _| bring_to_front(window, None));
                        cx.activate(true);
                    } else {
                        note_open_by("notification area icon", "clicked with no window open");
                        if open_explorer(cx, &services, None, None, Instant::now()) {
                            cx.activate(true);
                        }
                    }
                }
                platform::tray::TrayCommand::ToggleTakeover => {
                    settings::SettingsStore::global(cx).update(cx, |store, cx| {
                        store.update(
                            |st| {
                                st.open_folders_in_arke = !st.open_folders_in_arke;
                                if st.open_folders_in_arke {
                                    st.keep_running = true;
                                }
                            },
                            cx,
                        );
                    });
                }
                platform::tray::TrayCommand::Quit => {
                    // The icon goes as Arke quits (below), which may wait for a copy.
                    update_quiet::quit(update_quiet::QuitReason::User, cx);
                }
                platform::tray::TrayCommand::Update => {
                    platform::tray::apply_activation_token(cx);
                    // The window used last (or a new one) shows the update's notes, with Download.
                    let window = last_window(cx).or_else(|| {
                        open_explorer(cx, &services, None, None, Instant::now())
                            .then(|| last_window(cx))
                            .flatten()
                    });
                    if let (Some(window), update::UpdateState::Available(release)) =
                        (window, update::UpdateState::get(cx))
                    {
                        let _ = window.update(cx, |ws, window, cx| {
                            bring_to_front(window, None);
                            ws.open_whats_new(
                                workspace::whats_new_page::Mode::Available(release),
                                window,
                                cx,
                            );
                        });
                        cx.activate(true);
                    }
                }
            });
        }
    })
    .detach();
    // Quitting from elsewhere (arke --quit, last window closed) also removes the icon, so no ghost
    // icon lingers until hovered.
    cx.on_app_quit(|_| async { platform::tray::remove() })
        .detach();
    // The menu offers an update that was found (and not yet installed).
    cx.observe_global::<update::UpdateState>(|cx| {
        platform::tray::set_update(match update::UpdateState::get(cx) {
            update::UpdateState::Available(r) if !update_quiet::hidden(cx) => Some(r.version),
            _ => None,
        });
    })
    .detach();
}
