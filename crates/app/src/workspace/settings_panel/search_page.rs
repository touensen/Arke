// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Settings › Search: the whole-PC search and where the search box starts, the index, which drives,
//! folders and network locations it covers, and the ranking. Everything after the first group
//! only matters while the whole-PC search is on (`registry.rs` dims it otherwise).

use std::borrow::Cow;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use arke_core::index_service::{HOT_FOLDER_THRESHOLD, HOT_FOLDERS_MAX, IndexStatus, RootStatus};
use gpui::{AnyElement, App, ClickEvent, Context, SharedString, div, prelude::*};
use rust_i18n::t;

use super::exclude_box::exclude;
use super::rows::{
    card, card_min_h, choice, needs, readable, row, row_control, row_desc, row_icon, row_path_text,
    set, sub_row_with, switch, text_button, two_controls,
};
use super::{Page, SettingsPanel};
use crate::assets::Icon;
use crate::settings::Settings;
use crate::theme;

/// What a button does to the settings when clicked.
type ChangeSettings = Box<dyn Fn(&mut Settings)>;

pub(super) fn global_search(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Search,
        t!("settings.global_search"),
        Some(t!("settings.global_search_desc")),
        switch("global-search", p.s.global_search, |st| {
            st.global_search = !st.global_search;
        }),
    )
}

/// Where an empty search box starts: Ctrl+F, a click into it, its magnifier (#513, #896).
pub(super) fn search_default(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    use crate::explorer::scope::Scope;
    sub_row_with(
        t!("settings.search_default"),
        Some(t!("settings.search_default_desc")),
        choice(
            "search-default",
            &[
                (Scope::Here, Scope::Here.label()),
                (Scope::Subfolders, Scope::Subfolders.label()),
                (Scope::Computer, Scope::Computer.label()),
            ],
            p.s.search_default,
            |st, v| st.search_default = v,
            p.ui,
        ),
    )
}

pub(super) fn skip_build(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::Subfolders,
        t!("settings.skip_build_dirs"),
        Some(t!("settings.skip_build_dirs_desc")),
        switch("search-skip-build", p.s.search_skip_build_dirs, |st| {
            st.search_skip_build_dirs = !st.search_skip_build_dirs;
        }),
    )
}

/// How often the index status is read again while its page is open. Reading it takes two small
/// locks and no disk access.
pub(super) const INDEX_STATUS_REFRESH: Duration = Duration::from_secs(2);

/// What the index is doing and how big it is (#884), read-only: whether it is built, the items
/// and last change per drive, and the folders that changed the most in the last hour, each with
/// a way to leave it out of the search. It always shows, drawn from what the index service
/// already holds (`IndexService::root_status`, `hot_folders`): no disk access.
pub(super) fn index_status(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let title = SharedString::from(t!("settings.index_status").into_owned());
    if !p.s.global_search {
        return card(
            Icon::Search,
            title,
            Some(t!("settings.index_status_off")),
            div().into_any_element(),
        );
    }
    let status =
        crate::global_search::GlobalSearch::global(cx).map_or_default(|g| g.read(cx).status);
    let service = crate::global_search::GlobalSearch::local_service(cx);
    let roots = service
        .as_ref()
        .map_or_default(|service| service.root_status());
    // Each drive's busiest, without those a default exclusion covers.
    let hot = service.as_ref().map_or_default(|service| {
        service.hot_folders_per_root(HOT_FOLDER_THRESHOLD, HOT_FOLDERS_MAX)
    });
    let now = SystemTime::now();
    let last = roots.iter().filter_map(|r| r.changed_at).max();
    let mut rows = vec![card(
        Icon::Search,
        title,
        Some(Cow::Owned(summary(status, last, now))),
        div().into_any_element(),
    )];
    for root in &roots {
        rows.push(row(
            Icon::Drive,
            SharedString::from(root.root.display().to_string()),
            Some(row_desc(Cow::Owned(root_line(root, now)))),
            div().into_any_element(),
        ));
    }
    let mut shown = p.panel.hot_shown.borrow_mut();
    let newer = keep_shown(&mut shown, &hot);
    let hot = hot_entries(shown.clone(), &p.s.search_excluded);
    drop(shown);
    if hot.is_empty() {
        return lines(rows);
    }
    rows.push(hot_heading(newer, cx));
    let (open, excluded): (Vec<HotEntry>, Vec<HotEntry>) =
        hot.into_iter().partition(|entry| !entry.excluded);
    let checked = p.panel.hot_checked.borrow().clone();
    let picked: Vec<PathBuf> = open
        .iter()
        .filter(|entry| checked.contains(&entry.folder))
        .map(|entry| entry.folder.clone())
        .collect();
    for (ix, entry) in open.into_iter().enumerate() {
        let on = checked.contains(&entry.folder);
        rows.push(hot_row(ix, entry, on, cx));
    }
    if !picked.is_empty() {
        rows.push(exclude_picked(picked, cx));
    }
    // The ones excluded since, apart, each with its way back.
    if !excluded.is_empty() {
        rows.push(sub_heading(t!("settings.search_network_excluded")));
        for (ix, entry) in excluded.into_iter().enumerate() {
            rows.push(hot_excluded_row(ix, entry));
        }
    }
    lines(rows)
}

/// The busiest folders as the page shows them (`shown`) and as they are `now`. The list stays as
/// it was first shown while the page is open, so rows don't move under the pointer or the
/// checkboxes; only an empty one takes what there is now. Whether `now` lists other folders (or
/// in another order): the page offers to show those.
fn keep_shown(shown: &mut Vec<(PathBuf, u32)>, now: &[(PathBuf, u32)]) -> bool {
    if shown.is_empty() {
        shown.extend_from_slice(now);
        return false;
    }
    !shown.iter().map(|(f, _)| f).eq(now.iter().map(|(f, _)| f))
}

/// The first line: built or not, how many items, and when the index last changed.
fn summary(status: IndexStatus, last: Option<SystemTime>, now: SystemTime) -> String {
    let sep = t!("ops.separator");
    let mut parts: Vec<String> = Vec::new();
    match (status.count, status.scanning) {
        (None, None) => parts.push(t!("settings.index_status_starting").into_owned()),
        (None, Some(found)) => parts.push(
            t!(
                "search.index_building",
                count = arke_core::format::format_count(found)
            )
            .into_owned(),
        ),
        (Some(count), scanning) => {
            parts.push(tn!("settings.index_status_items", count).into_owned());
            if scanning.is_some() {
                parts.push(t!("settings.index_status_updating").into_owned());
            }
        }
    }
    parts.extend(last.and_then(|at| changed_text(at, now)));
    parts.join(sep.as_ref())
}

/// One drive: its items and when the index last changed under it.
fn root_line(root: &RootStatus, now: SystemTime) -> String {
    let sep = t!("ops.separator");
    let items = root.items.map_or_else(
        || t!("settings.index_status_counting").into_owned(),
        |n| tn!("settings.index_status_items", n).into_owned(),
    );
    std::iter::once(items)
        .chain(root.changed_at.and_then(|at| changed_text(at, now)))
        .collect::<Vec<_>>()
        .join(sep.as_ref())
}

/// "Last change: 2 minutes ago"; nothing for a week or more, or for a clock that went back.
fn changed_text(at: SystemTime, now: SystemTime) -> Option<String> {
    use crate::home::Ago;
    let when = match crate::home::ago(now, at) {
        Ago::JustNow => t!("home.just_now").into_owned(),
        Ago::Minutes(n) => tn!("home.minutes_ago", n).into_owned(),
        Ago::Hours(n) => tn!("home.hours_ago", n).into_owned(),
        Ago::Yesterday => t!("home.yesterday").into_owned(),
        Ago::Days(n) => tn!("home.days_ago", n).into_owned(),
        Ago::Date => return None,
    };
    Some(t!("settings.index_status_changed", when = when).into_owned())
}

/// A folder in the busiest list.
#[derive(Debug, PartialEq, Eq)]
struct HotEntry {
    folder: PathBuf,
    changes: u32,
    /// Already on the exclusion list: shown as such, with a way back, so the button under the
    /// pointer (or the keyboard) stays put when it is pressed.
    excluded: bool,
}

/// The busiest folders as rows: a folder inside an excluded one is left out (excluding that one
/// already covers it), one that is excluded itself stays with its way back.
fn hot_entries(hot: Vec<(PathBuf, u32)>, excluded: &[PathBuf]) -> Vec<HotEntry> {
    hot.into_iter()
        .filter_map(|(folder, changes)| {
            let itself = excluded.iter().any(|e| arke_core::path::same(e, &folder));
            let inside = excluded
                .iter()
                .any(|e| arke_core::path::is_within(&folder, e));
            (itself || !inside).then_some(HotEntry {
                folder,
                changes,
                excluded: itself,
            })
        })
        .collect()
}

/// Over the busiest folders: what the list is, what leaving one out does, and (`newer`) that the
/// counts moved on since it was shown, with a way to show them.
fn hot_heading(newer: bool, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let refresh = newer.then(|| {
        div()
            .flex()
            .items_center()
            .gap(theme::s_8())
            .child(row_desc(t!("settings.index_hot_newer")))
            .child(text_button(
                "index-hot-refresh",
                t!("settings.index_hot_refresh"),
                cx.listener(|this: &mut SettingsPanel, _: &ClickEvent, _, cx| {
                    this.hot_shown.borrow_mut().clear();
                    this.hot_checked.borrow_mut().clear();
                    cx.notify();
                }),
            ))
    });
    div()
        .px(theme::s_16())
        .pt(theme::s_12())
        .pb(theme::s_4())
        .flex()
        .flex_col()
        .gap(theme::s_2())
        .child(
            div()
                .text_size(theme::fs_13())
                .font_weight(theme::FW_STRONG)
                .child(readable(t!("settings.index_hot").into_owned())),
        )
        .child(row_desc(t!(
            "settings.index_hot_desc",
            count = HOT_FOLDER_THRESHOLD.to_string()
        )))
        .children(refresh)
        .into_any_element()
}

/// A smaller heading inside a list (the busiest folders excluded since).
fn sub_heading(text: Cow<'static, str>) -> AnyElement {
    div()
        .px(theme::s_16())
        .pt(theme::s_12())
        .pb(theme::s_4())
        .text_size(theme::fs_12())
        .font_weight(theme::FW_STRONG)
        .text_color(theme::text_muted())
        .child(readable(text.into_owned()))
        .into_any_element()
}

/// A busy folder: a box to pick it with others, its changes, and the button that leaves it out
/// of the search.
fn hot_row(ix: usize, entry: HotEntry, on: bool, cx: &mut Context<SettingsPanel>) -> AnyElement {
    use crate::a11y::A11yExt as _;
    use crate::explorer::checks::{Check, check_box};
    let HotEntry {
        folder, changes, ..
    } = entry;
    let target = folder.clone();
    let picked = folder.clone();
    let check = div()
        .id(("index-hot-check", ix))
        .a11y(gpui::Role::CheckBox, t!("a11y.select_item"))
        .aria_toggled(crate::a11y::toggled(on))
        .flex_none()
        .cursor_pointer()
        .child(check_box(if on { Check::On } else { Check::Off }, true))
        .on_click(
            cx.listener(move |this: &mut SettingsPanel, _: &ClickEvent, _, cx| {
                let mut checked = this.hot_checked.borrow_mut();
                if let Some(at) = checked.iter().position(|f| *f == picked) {
                    checked.remove(at);
                } else {
                    checked.push(picked.clone());
                }
                drop(checked);
                cx.notify();
            }),
        );
    let count = tn!(
        "settings.index_hot_changes",
        usize::try_from(changes).unwrap_or(usize::MAX)
    )
    .into_owned();
    div()
        .flex()
        .items_center()
        .pl(theme::s_16())
        .child(check)
        .child(div().flex_1().min_w_0().child(network_row(
            ("index-hot-exclude", ix),
            Icon::Folder,
            &folder,
            Some(count),
            false,
            t!("settings.index_hot_exclude").into_owned(),
            move |st| exclude(st, &target),
        )))
        .into_any_element()
}

/// The button that excludes the folders ticked in the busiest list, all at once.
fn exclude_picked(picked: Vec<PathBuf>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let label = t!(
        "settings.index_hot_exclude_checked",
        count = picked.len().to_string()
    );
    div()
        .px(theme::s_16())
        .py(theme::s_8())
        .flex()
        .justify_end()
        .child(text_button(
            "index-hot-exclude-checked",
            label,
            cx.listener(move |this: &mut SettingsPanel, _: &ClickEvent, _, cx| {
                this.hot_checked.borrow_mut().clear();
                let picked = picked.clone();
                set(cx, move |st| {
                    for folder in &picked {
                        exclude(st, folder);
                    }
                });
                cx.notify();
            }),
        ))
        .into_any_element()
}

/// A busy folder excluded since the list was shown, with its way back.
fn hot_excluded_row(ix: usize, entry: HotEntry) -> AnyElement {
    let target = entry.folder.clone();
    network_row(
        ("index-hot-readd", ix),
        Icon::Folder,
        &entry.folder,
        Some(t!("settings.search_network_excluded").into_owned()),
        true,
        t!("settings.search_network_readd").into_owned(),
        move |st| {
            st.search_excluded
                .retain(|p| !arke_core::path::same(p, &target));
        },
    )
}

/// The background service, which a portable copy can't install (#345).
pub(super) fn service(_: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    needs(
        !crate::paths::is_portable(),
        card(
            Icon::Bolt,
            t!("settings.service"),
            Some(service_desc(cx)),
            service_control(cx),
        ),
    )
}

/// A switch per local disk, the box that finds a folder to leave out (`exclude_box.rs`) with what
/// it found, and the folders left out, which can be put back.
pub(super) fn drives(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    let mut rows = drive_rows(p.s, crate::platform::sys::fixed_drive_roots());
    let finder = &p.panel.exclude_box;
    rows.push(finder.row(p.window, cx));
    rows.extend(finder.found().iter().enumerate().map(|(ix, folder)| {
        let target = folder.clone();
        // Its name, as it was looked for, and where it is: a long path wraps otherwise.
        let name = folder.file_name().unwrap_or(folder.as_os_str());
        let place = folder.parent().map(|parent| parent.display().to_string());
        network_row(
            ("search-exclude-found", ix),
            Icon::Folder,
            std::path::Path::new(name),
            place,
            false,
            t!("settings.index_hot_exclude").into_owned(),
            move |st| exclude(st, &target),
        )
    }));
    rows.extend(excluded_rows(p.s));
    rows.extend(default_rows(p, cx));
    lines(rows)
}

/// "System default exclusions (N)", folded away until asked for: then each rule, with what it
/// leaves out and a way to add it back (or exclude it again). Only where there are any (Windows,
/// with its system folders known).
fn default_rows(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> Vec<AnyElement> {
    let rules = arke_core::index::DefaultExclusions::all(&crate::global_search::known_folders());
    if rules.is_empty() {
        return Vec::new();
    }
    let open = p.panel.defaults_open.get();
    let toggle = text_button(
        "search-defaults-toggle",
        if open {
            t!("settings.search_defaults_hide")
        } else {
            t!("settings.search_defaults_show")
        },
        cx.listener(move |this: &mut SettingsPanel, _: &ClickEvent, _, cx| {
            this.defaults_open.set(!open);
            cx.notify();
        }),
    );
    let mut rows = vec![card(
        Icon::Folder,
        t!("settings.search_defaults", count = rules.len().to_string()),
        Some(t!("settings.search_defaults_desc")),
        toggle,
    )];
    if !open {
        return rows;
    }
    let sep = t!("ops.separator");
    for (ix, rule) in rules.into_iter().enumerate() {
        let added_back =
            p.s.search_defaults_added_back
                .iter()
                .any(|id| id == rule.id);
        let places = rule
            .places
            .iter()
            .map(|place| place.display().to_string())
            .collect::<Vec<_>>()
            .join(sep.as_ref());
        // A rule by name: the names, then where.
        let desc = if rule.names.is_empty() {
            places
        } else {
            format!("{}{sep}{places}", rule.names.join(", "))
        };
        let id = rule.id;
        let (action, apply): (String, ChangeSettings) = if added_back {
            (
                t!("settings.index_hot_exclude").into_owned(),
                Box::new(move |st: &mut Settings| {
                    st.search_defaults_added_back.retain(|other| other != id);
                }),
            )
        } else {
            (
                t!("settings.search_network_readd").into_owned(),
                Box::new(move |st: &mut Settings| {
                    if !st
                        .search_defaults_added_back
                        .iter()
                        .any(|other| other == id)
                    {
                        st.search_defaults_added_back.push(id.to_owned());
                    }
                }),
            )
        };
        rows.push(network_row(
            ("search-default-rule", ix),
            Icon::Folder,
            std::path::Path::new(default_rule_name(id).as_ref()),
            Some(desc),
            added_back,
            action,
            move |st| apply(st),
        ));
    }
    rows
}

/// What a default exclusion rule is called, by its id ([`arke_core::index::DefaultRule::id`]).
fn default_rule_name(id: &str) -> Cow<'static, str> {
    match id {
        "temp" => t!("settings.search_default_temp"),
        "cache" => t!("settings.search_default_cache"),
        "browser" => t!("settings.search_default_browser"),
        "prefetch" => t!("settings.search_default_prefetch"),
        "updates" => t!("settings.search_default_updates"),
        "appcompat" => t!("settings.search_default_appcompat"),
        "winsxs" => t!("settings.search_default_winsxs"),
        "containers" => t!("settings.search_default_containers"),
        "arke" => t!("settings.search_default_arke"),
        other => Cow::Owned(other.to_owned()),
    }
}

pub(super) fn network_auto(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    card(
        Icon::NetDrive,
        t!("settings.search_network_auto"),
        None,
        switch("search-net-auto", p.s.search_network_auto, |st| {
            st.search_network_auto = !st.search_network_auto;
        }),
    )
}

/// Each network location searched or taken out, with its state. Locations are added from the
/// sidebar's network menu.
pub(super) fn network_places(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    lines(network_search_rows(p.s, cx))
}

pub(super) fn history(p: &Page<'_>, cx: &mut Context<SettingsPanel>) -> AnyElement {
    search_history_card(p.s, cx)
}

/// "Remember folders": the path bar's list, the palette and the jump list (#977). A line of the
/// history card, so each kind of history has its switch where the first one is.
pub(super) fn remember_folders(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    sub_row_with(
        t!("settings.remember_folders"),
        Some(t!("settings.remember_folders_desc")),
        switch("remember-folders", p.s.remember_folders, |st| {
            st.remember_folders = !st.remember_folders;
        }),
    )
}

/// "Remember commands": the ones the palette lists first (#977).
pub(super) fn remember_commands(p: &Page<'_>, _: &mut Context<SettingsPanel>) -> AnyElement {
    sub_row_with(
        t!("settings.remember_commands"),
        Some(t!("settings.remember_commands_desc")),
        switch("remember-commands", p.s.remember_commands, |st| {
            st.remember_commands = !st.remember_commands;
        }),
    )
}

/// Rows of one group drawn as one, with the group's hairlines between them.
fn lines(rows: Vec<AnyElement>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .children(rows.into_iter().enumerate().map(|(ix, row)| {
            div()
                .when(ix > 0, |d| d.border_t_1().border_color(theme::line()))
                .child(row)
        }))
        .into_any_element()
}

/// "Rank by what you open": the switch, and a way to forget the history (only while there is
/// one, so pressing it visibly does something).
fn search_history_card(s: &Settings, cx: &mut App) -> AnyElement {
    let remembered = crate::search_history::SearchHistory::global(cx)
        .read(cx)
        .len();
    let clear = if remembered > 0 {
        text_button(
            "clear-search-history",
            t!("settings.search_history_clear"),
            |_: &ClickEvent, _, cx: &mut App| {
                let store = crate::search_history::SearchHistory::global(cx);
                store.update(cx, crate::search_history::SearchHistory::clear);
            },
        )
    } else {
        div()
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(readable(t!("settings.search_history_none").into_owned()))
            .into_any_element()
    };
    card(
        Icon::Sort,
        t!("settings.search_history"),
        Some(t!("settings.search_history_desc")),
        two_controls(
            clear,
            theme::s_12(),
            switch("search-history", s.search_history, |st| {
                st.search_history = !st.search_history;
            }),
        ),
    )
}

/// "Live updates" button: installs or removes the background service (UAC prompt); shows text only while waiting.
/// Same action as the lightning button in the search scope bar, placed here so it is easier to find.
fn service_control(cx: &App) -> AnyElement {
    let (installed, outdated, busy) = crate::global_search::GlobalSearch::global(cx)
        .map_or_default(|g| {
            let g = g.read(cx);
            (
                g.service_installed == Some(true),
                g.service_outdated.is_some(),
                g.service_busy,
            )
        });
    // NixOS: the description says how to turn it on.
    if crate::global_search::service_from_config() {
        return div()
            .text_size(theme::fs_12())
            .text_color(theme::text_muted())
            .child(readable(t!("settings.service_by_config").into_owned()))
            .into_any_element();
    }
    if busy {
        return div()
            .text_size(theme::fs_12())
            .text_color(theme::text_muted())
            .child(readable(t!("search.service_busy").into_owned()))
            .into_any_element();
    }
    let toggle = text_button(
        "search-service",
        if installed {
            t!("settings.service_remove")
        } else {
            t!("settings.service_install")
        },
        move |_: &ClickEvent, _, cx: &mut App| {
            if let Some(global) = crate::global_search::GlobalSearch::global(cx) {
                global.update(cx, |g, cx| g.set_service(!installed, cx));
            }
        },
    );
    if !(installed && outdated) {
        return toggle;
    }
    // Installing again copies this Arke's program over the service's and keeps its settings.
    let update = text_button(
        "search-service-update",
        t!("settings.service_update"),
        |_: &ClickEvent, _, cx: &mut App| {
            if let Some(global) = crate::global_search::GlobalSearch::global(cx) {
                global.update(cx, |g, cx| g.set_service(true, cx));
            }
        },
    );
    two_controls(update, theme::s_8(), toggle)
}

/// The service row's description: what it does, that it's from another version of Arke, or (on
/// NixOS, until it's on) how the system's configuration turns it on.
fn service_desc(cx: &App) -> Cow<'static, str> {
    let (installed, outdated) =
        crate::global_search::GlobalSearch::global(cx).map_or_default(|g| {
            let g = g.read(cx);
            (
                g.service_installed == Some(true),
                g.service_outdated.is_some(),
            )
        });
    let from_config = crate::global_search::service_from_config();
    if from_config && !installed {
        t!("settings.service_from_config")
    } else if installed && outdated && !from_config {
        t!("settings.service_outdated")
    } else {
        t!("settings.service_desc")
    }
}

/// Above this many indexed items, suggest adding only frequently used subfolders.
const LARGE_NETWORK_INDEX: usize = 1_000_000;

/// Each searched or excluded network location with its status, or a line saying there are none.
/// Locations are added from the sidebar network context menu.
fn network_search_rows(s: &crate::settings::Settings, cx: &App) -> Vec<AnyElement> {
    let global = crate::global_search::GlobalSearch::global(cx);
    let drives = crate::platform::sys::network_drive_roots();
    // The shares opened lately are the session's (`session_state.rs`).
    let shares = crate::settings::SettingsStore::try_global(cx).map_or_else(Vec::new, |store| {
        store.read(cx).state.get().net_places.clone()
    });
    let searched = s.searched_network(&drives, &shares, crate::global_search::network_target);
    let state_of = |root: &PathBuf| -> Option<String> {
        let g = global.as_ref()?.read(cx);
        let n = g.net.iter().find(|n| n.root == *root)?;
        let count = n
            .status
            .count
            .map(|c| tn!("search.index_network_items", c).into_owned());
        Some(match (n.awake, count) {
            (false, Some(count)) => {
                format!(
                    "{count}{}{}",
                    t!("ops.separator"),
                    t!("search.index_network_dormant")
                )
            }
            (false, None) => t!("search.index_network_waiting").into_owned(),
            (true, None) => t!("search.index_network_building").into_owned(),
            (true, Some(count)) if n.offline => {
                format!("{count}{}", t!("search.index_network_unreachable"))
            }
            (true, Some(count)) => count,
        })
        .map(|text| {
            // Very large share: suggest excluding it and adding only common subfolders.
            if n.status.count.is_some_and(|c| c >= LARGE_NETWORK_INDEX) {
                format!(
                    "{text}{}{}",
                    t!("ops.separator"),
                    t!("search.index_network_large")
                )
            } else {
                text
            }
        })
    };
    let mut rows: Vec<AnyElement> = Vec::new();
    for (ix, root) in searched.iter().enumerate() {
        let target = root.clone();
        rows.push(network_row(
            ("search-net-remove", ix),
            Icon::NetDrive,
            root,
            state_of(root),
            false,
            t!("settings.search_network_skip").into_owned(),
            move |st| {
                st.search_network.retain(|p| *p != target);
                // Auto-added locations go on the exclusion list, otherwise they come back next time.
                if st.search_network_auto && !st.search_network_excluded.contains(&target) {
                    st.search_network_excluded.push(target.clone());
                }
            },
        ));
    }
    for (ix, root) in s.search_network_excluded.iter().enumerate() {
        let target = root.clone();
        rows.push(network_row(
            ("search-net-readd", ix),
            Icon::NetDrive,
            root,
            Some(t!("settings.search_network_excluded").into_owned()),
            true,
            t!("settings.search_network_readd").into_owned(),
            move |st| {
                st.search_network_excluded.retain(|p| *p != target);
                if !st.search_network_auto && !st.search_network.contains(&target) {
                    st.search_network.push(target.clone());
                }
            },
        ));
    }
    if rows.is_empty() {
        rows.push(row(
            Icon::NetDrive,
            SharedString::from(t!("settings.search_network_empty").into_owned()),
            None,
            div().into_any_element(),
        ));
    }
    rows
}

/// Element ids (must be `'static`), one per drive letter.
macro_rules! drive_ids {
    ($prefix:literal) => {
        [
            concat!($prefix, "A"),
            concat!($prefix, "B"),
            concat!($prefix, "C"),
            concat!($prefix, "D"),
            concat!($prefix, "E"),
            concat!($prefix, "F"),
            concat!($prefix, "G"),
            concat!($prefix, "H"),
            concat!($prefix, "I"),
            concat!($prefix, "J"),
            concat!($prefix, "K"),
            concat!($prefix, "L"),
            concat!($prefix, "M"),
            concat!($prefix, "N"),
            concat!($prefix, "O"),
            concat!($prefix, "P"),
            concat!($prefix, "Q"),
            concat!($prefix, "R"),
            concat!($prefix, "S"),
            concat!($prefix, "T"),
            concat!($prefix, "U"),
            concat!($prefix, "V"),
            concat!($prefix, "W"),
            concat!($prefix, "X"),
            concat!($prefix, "Y"),
            concat!($prefix, "Z"),
        ]
    };
}

/// Search scope switches, one per drive letter.
const DRIVE_SWITCH_IDS: [&str; 26] = drive_ids!("search-drive-");

/// The `'static` id for `root`'s drive letter from `ids`.
fn drive_id(ids: &[&'static str; 26], root: &std::path::Path) -> Option<&'static str> {
    let letter = root.to_string_lossy().chars().next()?.to_ascii_uppercase();
    letter
        .is_ascii_uppercase()
        .then(|| ids[(letter as u8 - b'A') as usize])
}

/// Search scope: a switch per local disk.
fn drive_rows(s: &Settings, drives: Vec<PathBuf>) -> Vec<AnyElement> {
    let mut rows: Vec<AnyElement> = Vec::new();
    for root in drives {
        let Some(id) = drive_id(&DRIVE_SWITCH_IDS, &root) else {
            continue;
        };
        let on = !s
            .search_skipped_drives
            .iter()
            .any(|d| arke_core::path::same(d, &root));
        let target = root.clone();
        rows.push(row(
            Icon::Drive,
            SharedString::from(root.display().to_string()),
            None,
            switch(id, on, move |st| {
                let before = st.search_skipped_drives.len();
                st.search_skipped_drives
                    .retain(|d| !arke_core::path::same(d, &target));
                if st.search_skipped_drives.len() == before {
                    st.search_skipped_drives.push(target.clone());
                }
            }),
        ));
    }
    rows
}

/// The folders left out of the search, each with a way back.
fn excluded_rows(s: &Settings) -> impl Iterator<Item = AnyElement> {
    s.search_excluded.iter().enumerate().map(|(ix, folder)| {
        let target = folder.clone();
        network_row(
            ("search-excluded-readd", ix),
            Icon::Folder,
            folder,
            Some(t!("settings.search_network_excluded").into_owned()),
            true,
            t!("settings.search_network_readd").into_owned(),
            move |st| {
                st.search_excluded
                    .retain(|p| !arke_core::path::same(p, &target));
            },
        )
    })
}

/// Location row in the settings row format: icon, path and status, and an action button (stop
/// searching / restore).
fn network_row(
    id: (&'static str, usize),
    icon: Icon,
    root: &std::path::Path,
    state: Option<String>,
    dimmed: bool,
    action: String,
    apply: impl Fn(&mut Settings) + 'static,
) -> AnyElement {
    let apply = std::rc::Rc::new(apply);
    // Like every settings button: a Tab stop, named with its row for a screen reader.
    let button = crate::components::Button::new(id, action)
        .in_row()
        .key_stop()
        .into_div()
        .on_click(move |_: &ClickEvent, _, cx: &mut App| {
            let apply = Rc::clone(&apply);
            set(cx, move |st| apply(st));
        });
    let a11y = crate::a11y::active();
    let title = SharedString::from(root.display().to_string());
    let spoken = state.clone().map(SharedString::from);
    div()
        .min_h(card_min_h())
        .px(theme::s_16())
        .py(theme::s_12())
        .flex()
        .items_center()
        .gap(theme::s_16())
        .when(a11y, |d| {
            d.child(crate::a11y::described_scope(title.clone(), spoken))
        })
        .child(row_icon(
            icon,
            if dimmed {
                theme::text_disabled()
            } else {
                theme::text_muted()
            },
        ))
        .child(
            row_path_text(
                gpui::ElementId::NamedInteger(format!("{}-path", id.0).into(), id.1 as u64),
                title,
                state.map(|text| row_desc(Cow::Owned(text))),
            )
            .when(dimmed, |d| d.text_color(theme::text_muted())),
        )
        .child(row_control(button).flex_none())
        .when(a11y, |d| d.child(crate::a11y::end_label_scope()))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{HotEntry, hot_entries};

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    /// A folder inside an excluded one is left out, an excluded one stays with its way back, and
    /// the order (busiest first) is kept.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn hot_entries_follow_the_exclusions() {
        let hot = vec![
            (p(r"C:\a\cache"), 900),
            (p(r"C:\b\logs"), 500),
            (p(r"C:\b"), 300),
            (p(r"D:\work\tmp"), 250),
        ];
        let excluded = [p(r"C:\b"), p(r"C:\a\cache")];
        let entry = |folder: &str, changes, excluded| HotEntry {
            folder: p(folder),
            changes,
            excluded,
        };
        assert_eq!(
            hot_entries(hot, &excluded),
            [
                entry(r"C:\a\cache", 900, true),
                entry(r"C:\b", 300, true),
                entry(r"D:\work\tmp", 250, false),
            ]
        );
    }

    /// The list doesn't move while it is looked at: what came since is only offered.
    #[test]
    fn busy_folders_stay_as_shown_until_asked() {
        let mut shown = Vec::new();
        let first = vec![(p(r"C:\a"), 900), (p(r"C:\b"), 500)];
        assert!(
            !super::keep_shown(&mut shown, &first),
            "the first look takes them"
        );
        assert_eq!(shown, first);
        // Only the counts moved: nothing to offer.
        assert!(!super::keep_shown(
            &mut shown,
            &[(p(r"C:\a"), 950), (p(r"C:\b"), 600)]
        ));
        // `b` overtook and `c` is new: offered, not shown.
        assert!(super::keep_shown(
            &mut shown,
            &[(p(r"C:\c"), 990), (p(r"C:\b"), 950)]
        ));
        assert_eq!(shown, first);
        // Asked for: the list starts over with what there is.
        shown.clear();
        let latest = [(p(r"C:\c"), 990), (p(r"C:\b"), 950)];
        assert!(!super::keep_shown(&mut shown, &latest));
        assert_eq!(shown, latest);
    }

    #[test]
    fn no_hot_folders_no_entries() {
        assert!(hot_entries(Vec::new(), &[p(r"C:\x")]).is_empty());
    }
}
