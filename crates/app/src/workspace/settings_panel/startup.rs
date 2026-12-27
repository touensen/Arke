// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The rows about how Arke starts and runs: starting with Windows, the tray and staying in the
//! background (General), where a new window opens and the single window (Tabs and windows), and
//! opening folders in place of File Explorer, Win+E and the Start menu (Integration). A portable
//! copy writes nothing outside its folder, so what would is dimmed there (#345).

use std::borrow::Cow;
use std::path::Path;

use gpui::{AnyElement, App, ClickEvent, Context, div, prelude::*};
use rust_i18n::t;

use super::rows::{Ui, card, choice_with, needs, set, sub_row, sub_row_with, switch, text_button};
use super::{Browse, Page, SettingsEvent, SettingsPanel};
use crate::assets::Icon;
use crate::settings::{Settings, StartLocation};

/// The locale keys of the start at login row and the application menu row: each system's own
/// words ("Windows sign-in" and "Start menu" are not what Linux calls them).
pub(in crate::workspace) const AUTOSTART_TITLE: &str = if cfg!(windows) {
    "settings.autostart"
} else {
    "settings.autostart_linux"
};
pub(in crate::workspace) const START_MENU_TITLE: &str = if cfg!(windows) {
    "settings.start_menu"
} else {
    "settings.start_menu_linux"
};

/// `row`, dimmed in a portable copy.
fn unless_portable(row: AnyElement) -> AnyElement {
    needs(!crate::paths::is_portable(), row)
}

pub(super) fn autostart(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    unless_portable(card(
        Icon::Bolt,
        t!(AUTOSTART_TITLE),
        Some(t!("settings.autostart_desc")),
        switch("autostart", p.s.autostart, |st| {
            st.autostart = !st.autostart;
        }),
    ))
}

pub(super) fn tray_icon(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Tray,
        t!("settings.tray"),
        // A desktop with no place for the icon says so, instead of a switch that shows nothing.
        (p.s.tray_icon && !crate::platform::tray::available()).then(|| t!("settings.tray_missing")),
        switch("tray-icon", p.s.tray_icon, |st| {
            st.tray_icon = !st.tray_icon;
        }),
    )
}

pub(super) fn keep_running(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    // Run as administrator or another account alone, this copy never stays in the background
    // (#1118): said, so the switch doesn't seem to do nothing.
    let alone = cx.has_global::<crate::explorer::AdminAlone>();
    card(
        Icon::Power,
        t!("settings.keep_running"),
        // Said before it happens, while it would (#34).
        Some(if alone {
            t!("settings.keep_running_alone")
        } else if p.s.folders_open_in_arke() {
            t!("settings.keep_running_takeover")
        } else {
            t!("settings.keep_running_desc")
        }),
        // The integration switches show off while this is off, and keep what they were: they are
        // on again, as chosen, when it is back on (#2233).
        switch("keep-running", p.s.keep_running, |st| {
            st.keep_running = !st.keep_running;
        }),
    )
}

/// Where a new window opens. Home is left out while it is off (`home`): the user folder opens
/// instead ([`start_shown`]).
pub(super) fn start_options(home: bool) -> Vec<(StartLocation, Cow<'static, str>)> {
    let mut options = vec![
        (StartLocation::Home, t!("settings.start_home")),
        (StartLocation::LastFolder, t!("settings.start_last")),
        (StartLocation::LastSession, t!("settings.start_session")),
        (StartLocation::Folder, t!("settings.chosen_folder")),
    ];
    if home {
        options.insert(0, (StartLocation::HomePage, t!("home.title")));
    }
    options
}

/// The one of [`start_options`] in use. What was chosen stays stored, for when Home is back on.
pub(super) fn start_shown(s: &Settings) -> StartLocation {
    match s.start_location {
        StartLocation::HomePage if !s.home_on() => StartLocation::Home,
        start => start,
    }
}

pub(super) fn start_location(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::WindowStart,
        t!("settings.start"),
        None,
        choice_with(
            "start",
            &start_options(p.s.home_on()),
            start_shown(p.s),
            unless_folder(
                (StartLocation::Folder, p.s.start_folder.is_some()),
                Browse::StartFolder,
                |st, v| st.start_location = v,
                p.ui,
            ),
            None,
            p.ui,
        ),
    )
}

/// Picking an option of a dropdown whose `folder` is "a folder of your choice": it applies like
/// any other once a folder was chosen before (`known`), else it asks for one first, and changes
/// nothing when none is chosen ([`Browse`] sets both).
pub(super) fn unless_folder<T: Copy + PartialEq + 'static>(
    (folder, known): (T, bool),
    ask: Browse,
    apply: impl Fn(&mut Settings, T) + Clone + 'static,
    ui: &Ui,
) -> impl Fn(T, &mut App) + Clone + 'static {
    let view = ui.view.clone();
    move |value, cx| {
        if value == folder && !known {
            // Picked with the keyboard, the page is being updated right now.
            let view = view.clone();
            cx.defer(move |cx| {
                let _ = view.update(cx, |_, cx| cx.emit(SettingsEvent::Browse(ask)));
            });
            return;
        }
        let apply = apply.clone();
        set(cx, move |st| apply(st, value));
    }
}

/// The line under such a dropdown: the folder, and Browse to choose another.
pub(super) fn folder_row(
    id: &'static str,
    folder: Option<&Path>,
    ask: Browse,
    cx: &Context<SettingsPanel>,
) -> AnyElement {
    sub_row_with(
        t!("settings.folder_to_open"),
        folder.map(|f| Cow::Owned(arke_core::path::shown_text(f))),
        text_button(
            id,
            t!("settings.browse"),
            cx.listener(move |_, _: &ClickEvent, _, cx| cx.emit(SettingsEvent::Browse(ask))),
        ),
    )
}

pub(super) fn start_folder(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    folder_row(
        "start-folder",
        p.s.start_folder.as_deref(),
        Browse::StartFolder,
        cx,
    )
}

pub(super) fn single_window(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Window,
        t!("settings.single_window"),
        Some(t!("settings.single_window_desc")),
        switch("single-window", p.s.single_window, |st| {
            st.single_window = !st.single_window;
        }),
    )
}

/// "Open folders in Arke". While it is on but programs running as administrator still open File
/// Explorer (the approval to register Arke for them was declined, or the setting was on before
/// Arke asked), a line under it says so, with "Fix" to ask again (#451, #629).
pub(super) fn takeover(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    // Off, with its choice kept, while Arke doesn't stay in the background (#2233): it can't
    // answer then, so nothing is registered, and the lines below have nothing to say. Turned on
    // there it keeps Arke running too, and says so first (#2542).
    // A portable copy never opens folders in Arke, whatever its settings file says (one copied
    // from a copy that wasn't portable may say on): shown off, so the dimmed switch never looks
    // on with no way to turn it off.
    let portable = crate::paths::is_portable();
    let active = p.s.folders_open_in_arke() && !portable;
    let row = card(
        Icon::Folder,
        t!("settings.takeover"),
        Some(if p.s.keep_running {
            t!("settings.takeover_desc")
        } else {
            t!("settings.also_keeps_running")
        }),
        switch("takeover", active, |st| {
            st.open_folders(!st.folders_open_in_arke());
        }),
    );
    unless_portable(icon_line(
        admin_line(row, active, cx),
        active && p.panel.direct_launch,
    ))
}

/// `row` with the line about the taskbar's File Explorer icon under it, where Windows sends that
/// icon straight to File Explorer so the setting can't take it over (#1281). Text only: Windows
/// lets a program pin itself to the taskbar only by the user's own hand.
fn icon_line(row: AnyElement, shown: bool) -> AnyElement {
    if !shown {
        return row;
    }
    div()
        .flex()
        .flex_col()
        .child(row)
        .child(
            div()
                .debug_selector(|| "takeover-icon-note".to_owned())
                .child(sub_row(
                    t!("settings.takeover_icon"),
                    div().into_any_element(),
                )),
        )
        .into_any_element()
}

/// `row` with the line about programs running as administrator under it, while it applies.
fn admin_line(row: AnyElement, on: bool, cx: &App) -> AnyElement {
    let status = crate::platform::takeover::admin_programs_status(cx);
    if !status.shows_line(on) {
        return row;
    }
    let fix = crate::components::Button::new(
        "takeover-admin-fix",
        t!("settings.takeover_admin_fix").to_string(),
    )
    .uac_shield()
    .in_row()
    .key_stop()
    .disabled(status.busy)
    .on_click(|_, _, cx| crate::platform::takeover::fix_admin_programs(cx))
    .into_any_element();
    div()
        .flex()
        .flex_col()
        .child(row)
        .child(sub_row(t!("settings.takeover_admin"), fix))
        .into_any_element()
}

/// Win+E too: a line of "Open folders in Arke", which it turns on.
pub(super) fn win_e(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    unless_portable(sub_row_with(
        t!("settings.win_e"),
        Some(if p.s.keep_running {
            t!("settings.win_e_desc")
        } else {
            t!("settings.also_keeps_running")
        }),
        // Off while Arke doesn't open folders, whatever was chosen before: it does nothing then
        // (#34). The choice is kept for when folders open in Arke again.
        switch(
            "win-e",
            p.s.win_e_opens_arke_now() && !crate::paths::is_portable(),
            |st| {
                let on = !st.win_e_opens_arke_now();
                st.win_e_opens_arke = on;
                // Only means something while Arke opens folders.
                if on {
                    st.open_folders(true);
                }
            },
        ),
    ))
}

/// The Start menu shortcut; not shown for an installed copy, whose installer made one.
pub(super) fn start_menu(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    unless_portable(card(
        Icon::WindowStart,
        t!(START_MENU_TITLE),
        None,
        switch("start-menu", p.s.start_menu, |st| {
            st.start_menu = !st.start_menu;
            st.start_menu_offered = true;
        }),
    ))
}
