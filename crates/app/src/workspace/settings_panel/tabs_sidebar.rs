// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Settings › Tabs and windows › Tabs, and Sidebar and Home: where the tabs go and what opening
//! and closing them does, and how the sidebar behaves. Which of its sections show, and in what
//! order, is arranged in the sidebar itself (`layout.rs`, R-10). The Recycle Bin among the
//! favorites is also changed from the sidebar's own menus (#308); this is a second place for the
//! same setting. Home follows the sidebar: it hides the favorites and the network when the
//! sidebar does (#539, #584).

use std::borrow::Cow;

use gpui::{AnyElement, Context};

use super::registry::on_off;
use super::rows::{card, choice, choice_with, needs, sub_row, switch};
use super::startup::{folder_row, unless_folder};
use super::{Browse, Page, SettingsPanel};
use crate::assets::Icon;
use crate::settings::{HomePart, LastTabAction, NewTabAction, PeekAt, SidebarSection, TabLayout};

/// Side or top.
pub(super) fn tab_layout_options() -> [(TabLayout, Cow<'static, str>); 2] {
    [
        (TabLayout::Vertical, t!("settings.tabs_side")),
        (TabLayout::Horizontal, t!("settings.tabs_top")),
    ]
}

pub(super) fn tab_layout(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::TabsSide,
        t!("settings.tabs"),
        None,
        choice(
            "tabs",
            &tab_layout_options(),
            p.s.tab_layout,
            |st, v| st.tab_layout = v,
            p.ui,
        ),
    )
}

/// Under the Tabs card: a double click on a tab closes it, but for a pinned one (#471). Off at
/// first, so a double click only shows the tab, as before.
pub(super) fn tab_double_click(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    sub_row(
        t!("settings.double_click_closes_tab"),
        switch(
            "double-click-closes-tab",
            p.s.double_click_closes_tab,
            |st| {
                st.double_click_closes_tab = !st.double_click_closes_tab;
            },
        ),
    )
}

pub(super) fn one_tab_per_folder(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::TabOpen,
        t!("settings.one_tab_per_folder"),
        None,
        switch("one-tab-per-folder", p.s.one_tab_per_folder, |st| {
            st.one_tab_per_folder = !st.one_tab_per_folder;
        }),
    )
}

/// `name` for a choice that opens Home, or what opens instead while Home is off (`home`).
fn opens_home(home: bool, name: Cow<'static, str>) -> Cow<'static, str> {
    if home {
        name
    } else {
        t!("settings.start_home")
    }
}

/// What Ctrl+T does (#90). `home`: there is a Home.
pub(super) fn new_tab_options(home: bool) -> [(NewTabAction, Cow<'static, str>); 4] {
    [
        (NewTabAction::GoToFolder, t!("settings.new_tab_box")),
        (
            NewTabAction::Home,
            opens_home(home, t!("settings.new_tab_home")),
        ),
        (NewTabAction::CurrentFolder, t!("cmd.new_tab")),
        (NewTabAction::Folder, t!("settings.chosen_folder")),
    ]
}

pub(super) fn new_tab(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::TabNew,
        t!("settings.new_tab"),
        None,
        choice_with(
            "new-tab",
            &new_tab_options(p.s.home_on()),
            p.s.new_tab,
            unless_folder(
                (NewTabAction::Folder, p.s.new_tab_folder.is_some()),
                Browse::NewTabFolder,
                |st, v| st.new_tab = v,
                p.ui,
            ),
            None,
            p.ui,
        ),
    )
}

pub(super) fn new_tab_folder(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    folder_row(
        "new-tab-folder",
        p.s.new_tab_folder.as_deref(),
        Browse::NewTabFolder,
        cx,
    )
}

/// What closing the last tab does (#253, #255). `home`: there is a Home.
pub(super) fn last_tab_options(home: bool) -> [(LastTabAction, Cow<'static, str>); 2] {
    [
        (LastTabAction::CloseWindow, t!("settings.last_tab_close")),
        (
            LastTabAction::Home,
            opens_home(home, t!("settings.last_tab_home")),
        ),
    ]
}

pub(super) fn last_tab(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Close,
        t!("settings.last_tab"),
        None,
        choice(
            "last-tab",
            &last_tab_options(p.s.home_on()),
            p.s.last_tab,
            |st, v| st.last_tab = v,
            p.ui,
        ),
    )
}

/// Where the pointer has to rest for the collapsed sidebar to open, if at all.
pub(super) fn sidebar_peek_options() -> [(PeekAt, Cow<'static, str>); 3] {
    [
        (PeekAt::Off, on_off(false)),
        (PeekAt::Column, t!("settings.sidebar_peek_column")),
        (PeekAt::Edge, t!("settings.sidebar_peek_edge")),
    ]
}

/// Also turned on and off from the right-click menu of the collapsed sidebar; off by default.
pub(super) fn sidebar_peek(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Sidebar,
        t!("settings.sidebar_peek"),
        None,
        choice(
            "sidebar-peek",
            &sidebar_peek_options(),
            p.s.peek_at(),
            crate::settings::Settings::set_peek_at,
            p.ui,
        ),
    )
}

pub(super) fn sidebar_follow(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Subfolders,
        t!("settings.sidebar_follow"),
        None,
        switch("sidebar-follow", p.s.sidebar_follow, |st| {
            st.sidebar_follow = !st.sidebar_follow;
        }),
    )
}

/// Home itself, on or off: the same as hiding it from the sidebar's menu. Under it on the card, a
/// switch for each part it shows (#1551). The recent files (#710 #1021) are one of them; Windows'
/// own "show recently used files" still turns that list off for every program.
pub(super) fn home_shown(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::KfHome,
        t!("home.title"),
        None,
        switch("home-shown", p.s.home_on(), |st| {
            let on = st.home_on();
            st.set_hidden(SidebarSection::Home, on);
        }),
    )
}

/// One part's switch under [`home_shown`]: dimmed while Home is off, which switching the last part
/// off does too. Switching on a part the sidebar hides shows it there again
/// (`Settings::set_home_shows`).
fn home_part(
    part: HomePart,
    id: &'static str,
    title: Cow<'static, str>,
    p: &Page<'_>,
) -> AnyElement {
    let row = sub_row(
        title,
        switch(id, p.s.home_shows(part), move |st| {
            let shown = st.home_shows(part);
            st.set_home_shows(part, !shown);
        }),
    );
    needs(p.s.home_on(), row)
}

pub(super) fn home_favorites(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    home_part(
        HomePart::Favorites,
        "home-favorites",
        t!("sidebar.favorites"),
        p,
    )
}

pub(super) fn home_drives(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    home_part(HomePart::Drives, "home-drives", t!("home.drives"), p)
}

pub(super) fn home_network(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    home_part(HomePart::Network, "home-network", t!("home.network"), p)
}

/// The id is the one the row had as a card of its own: it is the same stored setting.
pub(super) fn home_recent_files(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    home_part(HomePart::Recent, "home-recent-files", t!("home.recent"), p)
}

/// The Recycle Bin at the end of the favorites; its page's pin button and the sidebar's menus
/// change it too (#308).
pub(super) fn recycle_pinned(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Trash,
        t!("settings.recycle_pinned"),
        None,
        switch("recycle-pinned", p.s.recycle_pinned, |st| {
            st.recycle_pinned = !st.recycle_pinned;
        }),
    )
}
