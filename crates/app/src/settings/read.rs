// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Reading [`Settings`] from its file, setting by setting.
//!
//! `#[derive(Deserialize)]` would do the same, but puts the reading of every setting into one
//! function: with this many settings that was 0.7 MB of the exe, and as much again in what cleans
//! up half-read settings. Here each type is read by one function that all settings of that type
//! share.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use super::{HANDLED_KEYS, Settings, SidebarSection, lenient_field};
use crate::custom_commands::CustomCommand;
use crate::session_state::OLD_KEYS;

/// A settings file being read: what it holds and hasn't been read yet.
struct File {
    keys: Map<String, Value>,
    /// The keys whose value isn't one the setting can have (a file edited by hand, or a later
    /// version's). Only those settings are at their defaults.
    unread: Vec<String>,
    /// See [`Settings::kept`].
    kept: BTreeMap<String, Vec<(usize, Value)>>,
}

impl File {
    fn put<T>(&mut self, key: &str, slot: &mut T, read: serde_json::Result<T>) {
        match read {
            Ok(value) => *slot = value,
            Err(err) => {
                log::warn!("settings: {key} can't be read, using the default ({err})");
                self.unread.push(key.to_owned());
            }
        }
    }
}

/// Puts `key`'s value into `slot`, which keeps its default when the file doesn't have the key or
/// its value can't be read.
#[inline(never)]
fn plain<T: DeserializeOwned>(file: &mut File, key: &str, slot: &mut T) {
    if let Some(value) = file.keys.remove(key) {
        file.put(key, slot, T::deserialize(value));
    }
}

/// Hands each entry of the list `key` to `take`, which says whether it can be read: one that can't
/// (a later version's, a slip in an edit by hand) doesn't lose the others, and is kept with its
/// place, to be written back ([`Settings::kept`]). Returns whether the file has the list.
#[inline(never)]
fn entries(file: &mut File, key: &str, take: &mut dyn FnMut(&Value) -> bool) -> bool {
    let list = match file.keys.remove(key) {
        None => return false,
        Some(Value::Array(list)) => list,
        Some(other) => {
            log::warn!("settings: {key} is {other}, not a list; using the default");
            file.unread.push(key.to_owned());
            return false;
        }
    };
    let mut kept = Vec::new();
    for (at, entry) in list.into_iter().enumerate() {
        if !take(&entry) {
            kept.push((at, entry));
        }
    }
    if !kept.is_empty() {
        log::warn!(
            "settings: {} of the entries of {key} can't be read; they stay in the file",
            kept.len()
        );
        file.kept.insert(key.to_owned(), kept);
    }
    true
}

/// [`plain`] for a list, entry by entry ([`entries`]).
#[inline(never)]
fn list<T: DeserializeOwned>(file: &mut File, key: &str, slot: &mut Vec<T>) {
    let mut read = Vec::new();
    if entries(file, key, &mut |entry| {
        T::deserialize(entry).map(|value| read.push(value)).is_ok()
    }) {
        *slot = read;
    }
}

/// [`list`] for one that can also be unset (`null`), which isn't the same as empty.
#[inline(never)]
fn unset_or_list<T: DeserializeOwned>(file: &mut File, key: &str, slot: &mut Option<Vec<T>>) {
    if file.keys.get(key).is_some_and(Value::is_null) {
        file.keys.remove(key);
        *slot = None;
        return;
    }
    let mut read = Vec::new();
    if entries(file, key, &mut |entry| {
        T::deserialize(entry).map(|value| read.push(value)).is_ok()
    }) {
        *slot = Some(read);
    }
}

/// The sidebar sections in the list `key`, each once.
fn sections(file: &mut File, key: &str, slot: &mut Vec<SidebarSection>) {
    let mut read = Vec::new();
    if entries(file, key, &mut |entry| {
        SidebarSection::deserialize(entry)
            .map(|section| {
                if !read.contains(&section) {
                    read.push(section);
                }
            })
            .is_ok()
    }) {
        *slot = read;
    }
}

/// The custom commands in the list `key`.
fn own_commands(file: &mut File, key: &str, slot: &mut Vec<CustomCommand>) {
    let mut read = Vec::new();
    if entries(file, key, &mut |entry| {
        crate::custom_commands::read(entry, &mut read)
    }) {
        *slot = read;
    }
}

/// [`plain`] for a setting a later version may add values to ([`lenient_field`]).
#[inline(never)]
fn lenient<T: DeserializeOwned + Default>(file: &mut File, key: &str, slot: &mut T) {
    if let Some(value) = file.keys.remove(key) {
        file.put(key, slot, lenient_field(value, key));
    }
}

impl<'de> Deserialize<'de> for Settings {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(from_keys(Map::deserialize(deserializer)?).0)
    }
}

/// The settings in `json`, and the keys of the ones that can't be read.
pub(super) fn from_slice(json: &[u8]) -> serde_json::Result<(Settings, Vec<String>)> {
    serde_json::from_slice(json).map(from_keys)
}

/// Defines `from_keys`. Taking [`Settings`] apart names every field, so one left out of the lists
/// below doesn't compile.
macro_rules! settings {
    (
        plain: $($plain:ident)*;
        lenient: $($lenient:ident)*;
        lists: $($list:ident)*;
        unset_or_lists: $($unset_or_list:ident)*;
        sections: $($sections:ident)*;
        commands: $($commands:ident)*;
    ) => {
        /// The settings in `keys`: the defaults, with what the file holds on top. Also the keys
        /// whose value can't be read.
        fn from_keys(keys: Map<String, Value>) -> (Settings, Vec<String>) {
            let mut file = File { keys, unread: Vec::new(), kept: BTreeMap::new() };
            let mut settings = Settings::default();
            let Settings {
                version,
                other,
                kept,
                $($plain,)* $($lenient,)* $($list,)* $($unset_or_list,)* $($sections,)*
                $($commands,)*
            } = &mut settings;
            // New settings are of this version, and so is a file whose number can't be read; a file
            // without one is from before versions.
            if !file.keys.contains_key("version") {
                *version = 0;
            }
            plain(&mut file, "version", version);
            $(plain(&mut file, stringify!($plain), $plain);)*
            $(lenient(&mut file, stringify!($lenient), $lenient);)*
            $(list(&mut file, stringify!($list), $list);)*
            $(unset_or_list(&mut file, stringify!($unset_or_list), $unset_or_list);)*
            $(sections(&mut file, stringify!($sections), $sections);)*
            $(own_commands(&mut file, stringify!($commands), $commands);)*
            let File { mut keys, unread, kept: left } = file;
            *kept = left;
            // What is left has no setting here. `HANDLED_KEYS`: migrations read those from the
            // raw file, or this version writes them itself, so keeping them would write them
            // twice or bring an old switch back. `OLD_KEYS`: the session an older version kept
            // here, which lives in its own file now (`session_state.rs`). Dropped here, so every
            // way of reading settings (the file, a backup, a plain `serde_json` read) leaves them
            // out.
            keys.retain(|key, _| {
                !HANDLED_KEYS.contains(&key.as_str()) && !OLD_KEYS.contains(&key.as_str())
            });
            *other = keys;
            (settings, unread)
        }
    };
}

settings! {
    plain:
        recycle_pinned one_tab_per_folder
        double_click_closes_tab preview_pane
        external_preview external_preview_switch global_search search_skip_build_dirs
        search_history remember_folders remember_commands home_recent_files
        search_network_auto
        dav_redirects place_names favorite_names favorite_icons sidebar_collapsed
        sidebar_peek sidebar_peek_edge sidebar_follow
        layout_tip_seen font font_weight text_size background_image background_opacity ui_scale sidebar_width
        sidebar_split show_hidden show_extensions show_thumbnails network_thumbnails status_marks
        tags_on tag_names
        sort_descending default_icon_size remember_folder_views keep_running open_folders_in_arke
        win_e_opens_arke single_window swipe_nav fast_recycle fast_copy confirm_recycle
        warn_extension_change queue_same_drive verify_copies external_copy double_click_up
        folder_sizes hide_dotfiles show_protected single_click point_to_select archives_as_folders show_checkboxes
        status_chip group_rows group_folders_own details_tree full_dates show_modified show_created column_widths
        preview_width preview_room preview_split preview_info_hidden look_width look_height video_volume
        video_muted column_view_widths
        show_type show_size show_extension show_attributes show_link_target show_dimensions
        show_length show_bitrate decimal_sizes kb_sizes tray_icon
        menu_pin_owners menu_pin_verbs
        menu_pin_types menu_pin_seen pin_hint_seen expand_more_options more_options_rows mft_list
        shortcuts update_auto update_checked update_dismissed update_route
        redirection_guard_by_policy taskbar_pins_id whats_new_auto whats_new_seen
        whats_new_previewed autostart start_menu start_menu_offered
        onboarding_done onboarding_offered start_folder start_workspace new_tab_folder;
    lenient:
        tab_layout tab_strip_place new_tab last_tab density search_default theme dark_shade file_icons accent
        tint material copy_path_style start_location sort_by folders default_view nav_scope
        language drag_default update_channel_choice group_by;
    lists:
        pinned favorite_groups favorite_files search_network search_network_excluded
        search_skipped_drives search_excluded search_defaults_added_back net_places_removed
        remote_places insecure_http hidden_places place_order tags column_order
        sidebar_order pane_bar_order pane_bar_hidden nav_hidden nav_sidebar_top nav_pane_bar
        home_hidden home_folded
        menu_hidden menu_order menu_layout menu_pinned recent_commands open_with_extra;
    unset_or_lists:
        favorites quick_access_seen sidebar_foot;
    sections:
        collapsed_sections hidden_sections;
    commands:
        commands;
}
