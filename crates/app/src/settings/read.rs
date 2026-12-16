//! Reading [`Settings`] from its file, setting by setting.
//!
//! `#[derive(Deserialize)]` would do the same, but puts the reading of every setting into one
//! function: with this many settings that was 0.7 MB of the exe, and as much again in what cleans
//! up half-read settings. Here each type is read by one function that all settings of that type
//! share.

use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use super::{HANDLED_KEYS, Settings, known_sections, lenient_field, string_list};

/// Puts `key`'s value into `slot`, which keeps its default when the file doesn't have the key.
#[inline(never)]
fn plain<T: DeserializeOwned>(
    keys: &mut Map<String, Value>,
    key: &str,
    slot: &mut T,
) -> serde_json::Result<()> {
    if let Some(value) = keys.remove(key) {
        *slot = T::deserialize(value)
            .map_err(|err| serde_json::Error::custom(format_args!("{key}: {err}")))?;
    }
    Ok(())
}

/// [`plain`] through `read`, for settings with rules of their own.
#[inline(never)]
fn with<T>(
    keys: &mut Map<String, Value>,
    key: &str,
    slot: &mut T,
    read: fn(Value) -> serde_json::Result<T>,
) -> serde_json::Result<()> {
    if let Some(value) = keys.remove(key) {
        *slot = read(value)?;
    }
    Ok(())
}

/// [`plain`] for a setting a later version may add values to ([`lenient_field`]).
#[inline(never)]
fn lenient<T: DeserializeOwned + Default>(
    keys: &mut Map<String, Value>,
    key: &str,
    slot: &mut T,
) -> serde_json::Result<()> {
    if let Some(value) = keys.remove(key) {
        *slot = lenient_field(value, key)?;
    }
    Ok(())
}

impl<'de> Deserialize<'de> for Settings {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        from_keys(Map::deserialize(deserializer)?).map_err(D::Error::custom)
    }
}

/// Defines `from_keys`. Taking [`Settings`] apart names every field, so one left out of the lists
/// below doesn't compile.
macro_rules! settings {
    (
        plain: $($plain:ident)*;
        lenient: $($lenient:ident)*;
        sections: $($sections:ident)*;
        keys: $($list:ident)*;
    ) => {
        /// The settings in `keys`: the defaults, with what the file holds on top.
        fn from_keys(mut keys: Map<String, Value>) -> serde_json::Result<Settings> {
            let mut settings = Settings::default();
            let Settings {
                version,
                other,
                $($plain,)* $($lenient,)* $($sections,)* $($list,)*
            } = &mut settings;
            // New settings are of this version; a file without one is from before versions.
            *version = 0;
            plain(&mut keys, "version", version)?;
            $(plain(&mut keys, stringify!($plain), $plain)?;)*
            $(lenient(&mut keys, stringify!($lenient), $lenient)?;)*
            $(with(&mut keys, stringify!($sections), $sections, known_sections)?;)*
            $(with(&mut keys, stringify!($list), $list, string_list)?;)*
            // What is left has no setting here. `HANDLED_KEYS`: migrations read those from the
            // raw file, or this version writes them itself, so keeping them would write them
            // twice or bring an old switch back. Dropped here, so every way of reading settings
            // (the file, a backup, a plain `serde_json` read) leaves them out.
            keys.retain(|key, _| !HANDLED_KEYS.contains(&key.as_str()));
            *other = keys;
            Ok(settings)
        }
    };
}

settings! {
    plain:
        pinned favorites quick_access_seen recycle_pinned recent one_tab_per_folder preview_pane
        external_preview external_preview_switch global_search search_skip_build_dirs
        search_history remember_folders remember_commands home_recent_files search_network
        search_network_auto search_network_excluded
        search_skipped_drives search_excluded net_places net_places_removed remote_places
        insecure_http dav_redirects place_names favorite_names favorite_files hidden_places sidebar_collapsed
        sidebar_peek sidebar_follow
        layout_tip_seen font background_image background_opacity ui_scale sidebar_width
        sidebar_split show_hidden show_extensions show_thumbnails network_thumbnails
        sort_descending default_icon_size remember_folder_views keep_running open_folders_in_arke
        win_e_opens_arke single_window swipe_nav fast_recycle fast_copy confirm_recycle
        warn_extension_change queue_same_drive verify_copies external_copy double_click_up
        folder_sizes hide_dotfiles show_protected single_click point_to_select show_checkboxes
        status_chip group_rows details_tree full_dates show_modified show_created column_widths
        preview_width preview_split preview_info_hidden look_width look_height video_volume
        video_muted column_view_widths
        show_type show_size show_extension show_attributes show_link_target show_dimensions
        column_order decimal_sizes kb_sizes tray_icon menu_hidden menu_order menu_pinned menu_pin_owners
        menu_pin_types menu_pin_seen pin_hint_seen expand_more_options more_options_rows mft_list
        shortcuts recent_commands update_auto update_checked update_dismissed update_route
        redirection_guard_by_policy taskbar_pins_id whats_new_auto whats_new_seen
        whats_new_previewed open_with_extra autostart start_menu start_menu_offered
        onboarding_done onboarding_offered session session_windows window properties_window;
    lenient:
        tab_layout tab_strip_place new_tab last_tab density search_default theme dark_shade accent
        tint material copy_path_style start_location sort_by folders default_view nav_scope
        language drag_default update_channel_choice;
    sections:
        collapsed_sections hidden_sections;
    keys:
        sidebar_order pane_bar_order pane_bar_hidden nav_hidden nav_sidebar_top nav_pane_bar;
}
