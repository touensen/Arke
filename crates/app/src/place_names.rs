// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Custom names for mapped network drives, network places and saved remote locations, and the
//! names given to favorites (#259).
//!
//! Kept in Arke's settings only: Windows' own drive label, its registry and `MountPoints2` are never
//! touched. An empty name (or the default one) removes the entry and brings the default name back.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf, Prefix};

use gpui::{AnyElement, Entity, MouseButton, div, prelude::*};

use crate::settings::{Settings, SettingsStore};
use crate::shell::{Place, PlaceKind};
use crate::text_input::TextInput;
use crate::theme;

/// Longest custom name, in characters.
const NAME_MAX: usize = 64;

/// Whether `share` is already listed as one of the network `places` (a Windows network location
/// shortcut resolved to the same folder), so the Network list must not show it a second time.
/// A mapped drive letter is a different place from its `\server\share` and does not count.
pub(crate) fn listed_among(places: &[Place], share: &Path) -> bool {
    let key = arke_core::path::key(share);
    places.iter().any(|p| {
        matches!(p.kind, PlaceKind::Drive { remote: true, .. })
            && arke_core::path::key(&p.path) == key
    })
}

/// Custom names by [`key`].
pub(crate) type Names = BTreeMap<String, String>;

/// The key custom names are saved under, in both `Settings::place_names` and
/// `Settings::favorite_names`; every lookup and write into those maps goes through it.
///
/// [`arke_core::path::key`], except that a drive root drops its separator: `z:`, not `z:\`. That
/// is the form versions before settings version 2 write and look up, so a renamed drive keeps its
/// name when Arke is downgraded (from a nightly or RC back to stable). Within these maps `z:`
/// always means the root: a place is never "the current folder on a drive". Older keys in other
/// spellings (`\\?\`, mixed case) are brought to this form by `Settings::migrate_to_2`.
pub(crate) fn key(path: &Path) -> String {
    let mut key = arke_core::path::key(path);
    if is_drive_root_key(&key) {
        key.pop();
    }
    key
}

/// Whether `key` (from [`arke_core::path::key`]) is a drive root, `z:\`. Windows only.
fn is_drive_root_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    cfg!(windows)
        && bytes.len() == 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && bytes[2] == b'\\'
}

/// The letter of a drive root (`Z:\`), `None` for anything else.
pub(crate) fn drive_letter(path: &Path) -> Option<char> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return None;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return None;
    };
    match (parts.next(), parts.next()) {
        (None | Some(Component::RootDir), None) => Some(char::from(letter.to_ascii_uppercase())),
        _ => None,
    }
}

/// Whether `path`, listed with the mapped drives, is one of Windows' network locations: a shortcut
/// to a share or a folder, with no letter to disconnect (#3074). A share the system mounted in a
/// folder (Linux) is none.
pub(crate) fn is_network_location(path: &Path) -> bool {
    let starts_with = path.components().next();
    matches!(starts_with, Some(Component::Prefix(_))) && drive_letter(path).is_none()
}

/// What to show for `path` when it is a place with a name of its own: the name given to it, for a
/// drive root with the letter after it, like File Explorer shows a drive; a phone's name.
pub(crate) fn shown_name(names: &Names, path: &Path) -> Option<String> {
    if let Some(phone) = crate::remote_shell::phone_name(path) {
        return Some(phone);
    }
    if names.is_empty() {
        return None;
    }
    let custom = names.get(&key(path))?;
    Some(match drive_letter(path) {
        Some(letter) => format!("{custom} ({letter}:)"),
        None => custom.clone(),
    })
}

/// What a folder is called where no custom names are at hand: a phone by its name, any other as
/// [`arke_core::path::shown_name`] has it.
pub(crate) fn folder_name(path: &Path) -> String {
    crate::remote_shell::phone_name(path).unwrap_or_else(|| arke_core::path::shown_name(path))
}

/// A share's default name: `\\nas\docs` -> "docs (nas)".
pub(crate) fn share_label(share: &Path) -> String {
    let s = share.to_string_lossy();
    let mut parts = s.trim_start_matches('\\').splitn(2, '\\');
    match (parts.next(), parts.next()) {
        (Some(server), Some(name)) => {
            t!("sidebar.share_label", share = name, server = server).into_owned()
        }
        _ => s.into_owned(),
    }
}

/// The shares opened before (`opened`, the session's), with what each is called: all of them but
/// those already among the `places`. Stored newest first (for eviction) but listed by name, so they
/// don't jump around as shares are visited.
pub(crate) fn opened_shares(
    names: &Names,
    opened: &[PathBuf],
    places: &[Place],
) -> Vec<(PathBuf, String)> {
    let mut shares: Vec<&PathBuf> = opened.iter().filter(|s| !listed_among(places, s)).collect();
    shares.sort_by_cached_key(|s| arke_core::sort::NameKey::new(&s.to_string_lossy()));
    shares
        .into_iter()
        .map(|share| {
            let label = shown_name(names, share).unwrap_or_else(|| share_label(share));
            (share.clone(), label)
        })
        .collect()
}

/// What the sidebar lists under Network besides the `places` (the mapped drives), in its order: the
/// shares opened before, then the saved SFTP, FTP and WebDAV locations. None is contacted until it
/// is opened. The collapsed sidebar has the same (`rail.rs`, #2884).
pub(crate) fn network_locations(store: &SettingsStore, places: &[Place]) -> Vec<(PathBuf, String)> {
    let names = &store.settings.place_names;
    let mut out = opened_shares(names, &store.state.get().net_places, places);
    out.extend(store.settings.remote_places.iter().map(|p| {
        let label = shown_name(names, &p.url).unwrap_or_else(|| remote_label(&p.url));
        (p.url.clone(), label)
    }));
    out
}

/// A saved remote location's default name: the folder and its server, or just the server.
pub(crate) fn remote_label(url: &Path) -> String {
    let Some(url) = arke_core::remote::RemoteUrl::from_path(url) else {
        return url.display().to_string();
    };
    match url.name() {
        Some(name) => t!(
            "sidebar.share_label",
            share = name,
            server = url.host_port()
        )
        .into_owned(),
        None => url.host_port(),
    }
}

/// The start of a place's name, for where there is no room for all of it: its first two letters, as
/// they are read (one with its accent is one).
pub(crate) fn short_name(label: &str) -> String {
    use unicode_segmentation::UnicodeSegmentation as _;
    label
        .graphemes(true)
        .filter(|g| !g.trim().is_empty())
        .take(2)
        .collect()
}

/// A place's label with its custom name applied (mapped drives only; the rest keep theirs).
pub(crate) fn place_label(names: &Names, place: &Place) -> String {
    match place.kind {
        PlaceKind::Drive { remote: true, .. } => {
            shown_name(names, &place.path).unwrap_or_else(|| place.label.clone())
        }
        _ => place.label.clone(),
    }
}

/// A mapped drive's own name without its letter (`Backup (Z:)` -> `Backup`).
pub(crate) fn drive_default_name(place: &Place) -> String {
    drive_letter(&place.path)
        .and_then(|letter| place.label.strip_suffix(&format!(" ({letter}:)")))
        .unwrap_or(&place.label)
        .to_owned()
}

/// Where the ` (C:)` Windows ends a drive's name with starts, if `label` ends with one.
pub(crate) fn letter_suffix(label: &str) -> Option<usize> {
    let at = label.len().checked_sub(5).filter(|&at| at > 0)?;
    match label.as_bytes().get(at..)? {
        [b' ', b'(', letter, b':', b')'] if letter.is_ascii_alphabetic() => Some(at),
        _ => None,
    }
}

/// A drive's name on one line that keeps its letter: a long name is cut before ` (C:)`, so two
/// drives of the same long name (German "Lokaler Datenträger") still tell apart. Other names are
/// cut at the end as usual.
pub(crate) fn drive_name(label: String) -> gpui::Div {
    let Some(at) = letter_suffix(&label) else {
        return div().min_w_0().truncate().child(label);
    };
    // A no-break space: a plain one at the start of its own text box may not take up room.
    let letter = format!("\u{a0}{}", &label[at + 1..]);
    let mut name = label;
    name.truncate(at);
    div()
        .min_w_0()
        .flex()
        .child(div().min_w_0().truncate().child(name))
        .child(div().flex_none().child(letter))
}

/// The box a place is renamed in, in the sidebar or on Home: like the one in a file list. Presses
/// stay in it, so the row under it neither opens the place nor takes the focus back.
pub(crate) fn rename_box(input: Entity<TextInput>) -> AnyElement {
    div()
        .debug_selector(|| "place-rename-box".to_owned())
        // A press anywhere else ends the rename and keeps what was typed, also where nothing takes
        // the keyboard (the sidebar's empty space, #1045).
        .on_mouse_down_out({
            let input = input.downgrade();
            move |_, window, cx| {
                let input = input.clone();
                // After the press: what took the keyboard ended the rename already.
                window.defer(cx, move |window, cx| {
                    let _ = input.update(cx, |input, cx| {
                        if gpui::Focusable::focus_handle(input, cx).is_focused(window) {
                            cx.emit(crate::text_input::InputEvent::Confirm);
                        }
                    });
                });
            }
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
        .flex_1()
        .min_w_0()
        .h(theme::s_24())
        .px(theme::s_4())
        .flex()
        .items_center()
        .rounded(theme::r_4())
        .bg(theme::surface())
        .border_1()
        .border_color(theme::signal_line())
        .when(crate::a11y::active(), |d| {
            d.child(crate::a11y::label_scope(
                t!("menu.rename").into_owned().into(),
            ))
        })
        .child(input)
        .when(crate::a11y::active(), |d| {
            d.child(crate::a11y::end_label_scope())
        })
        .into_any_element()
}

impl Settings {
    /// The custom name of a place, without a drive's letter.
    pub(crate) fn place_name(&self, path: &Path) -> Option<&str> {
        self.place_names.get(&key(path)).map(String::as_str)
    }

    /// Gives a place a name. Empty, or the default name, brings the default back.
    pub(crate) fn rename_place(&mut self, path: &Path, name: &str, default: &str) {
        set_name(&mut self.place_names, path, name, default);
    }

    /// The name the user gave a favorite (#259), shown only where the favorite is: its tile or
    /// row in the sidebar. Kept apart from [`Self::place_names`], which also renames the folder in
    /// tab titles and the path bar.
    pub(crate) fn favorite_name(&self, path: &Path) -> Option<&str> {
        self.favorite_names.get(&key(path)).map(String::as_str)
    }

    /// Gives a favorite a name. Empty, or the default name, brings the default back.
    pub(crate) fn rename_favorite(&mut self, path: &Path, name: &str, default: &str) {
        set_name(&mut self.favorite_names, path, name, default);
    }
}

/// A typed name as it is kept: no control characters, trimmed, at most [`NAME_MAX`] characters.
pub(crate) fn clean_name(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(NAME_MAX)
        .collect()
}

/// Stores `name` for `path` in `names`, cleaned up ([`clean_name`]); empty or `default` removes
/// the entry instead.
fn set_name(names: &mut Names, path: &Path, name: &str, default: &str) {
    let name = clean_name(name);
    if name.is_empty() || name == default {
        names.remove(&key(path));
    } else {
        names.insert(key(path), name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_name_is_the_first_two_letters() {
        assert_eq!(short_name("Movies (nas)"), "Mo");
        assert_eq!(short_name("照片 (nas)"), "照片");
        assert_eq!(short_name("X files"), "Xf", "a space says nothing");
        assert_eq!(short_name("e\u{301}te\u{301}"), "e\u{301}t");
        assert_eq!(short_name("Q"), "Q");
        assert_eq!(short_name(""), "");
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
    fn keys_ignore_case_and_trailing_separators() {
        // A drive root is saved as older versions read it.
        assert_eq!(key(Path::new(r"Z:\")), "z:");
        assert_eq!(key(Path::new("Z:/")), "z:");
        assert_eq!(key(Path::new(r"\\?\Z:\")), "z:");
        assert_eq!(key(Path::new(r"\\NAS\Docs\")), r"\\nas\docs");
        assert_eq!(key(Path::new(r"\\?\UNC\nas\Docs")), r"\\nas\docs");
        assert_eq!(key(Path::new(r"Z:\Media\")), r"z:\media");
        assert_eq!(key(Path::new(r"\\nas\docs")), key(Path::new(r"\\NAS\DOCS")));
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn only_drive_roots_have_a_letter() {
        assert_eq!(drive_letter(Path::new(r"z:\")), Some('Z'));
        assert_eq!(drive_letter(Path::new(r"Z:")), Some('Z'));
        assert_eq!(drive_letter(Path::new(r"Z:\a")), None);
        assert_eq!(drive_letter(Path::new(r"\\nas\docs")), None);
    }

    #[test]
    fn a_drive_name_keeps_its_letter_apart() {
        assert_eq!(letter_suffix("Lokaler Datenträger (C:)"), Some(20));
        assert_eq!(letter_suffix(r"docs (\\nas) (Z:)"), Some(12));
        assert_eq!(letter_suffix(" (C:)"), None, "no name before it");
        assert_eq!(letter_suffix("Fotos (2024)"), None);
        assert_eq!(letter_suffix("Fotos"), None);
        assert_eq!(letter_suffix("(C:)"), None);
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn a_custom_name_replaces_the_default_and_empty_restores_it() {
        let mut s = Settings::default();
        let drive = PathBuf::from(r"Z:\");
        s.rename_place(&drive, "  Backup\n ", "docs");
        assert_eq!(s.place_name(&drive), Some("Backup"));
        assert_eq!(
            shown_name(&s.place_names, &drive).as_deref(),
            Some("Backup (Z:)")
        );
        s.rename_place(&drive, "  ", "docs");
        assert_eq!(s.place_name(&drive), None);
        s.rename_place(&drive, "Backup", "docs");
        s.rename_place(&drive, "docs", "docs");
        assert!(
            s.place_names.is_empty(),
            "typing the default name restores it"
        );
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
    fn a_favorite_name_is_kept_apart_from_place_names() {
        let mut s = Settings::default();
        let folder = PathBuf::from(r"C:\Work\Reports");
        s.rename_favorite(&folder, " Q4 ", "Reports");
        assert_eq!(s.favorite_name(Path::new(r"c:\work\reports\")), Some("Q4"));
        assert!(
            s.place_names.is_empty(),
            "tab titles and the path bar keep the folder's name"
        );
        s.rename_favorite(&folder, "Reports", "Reports");
        assert!(s.favorite_names.is_empty(), "the default name restores it");
        s.rename_favorite(&folder, "Q4", "Reports");
        s.rename_favorite(&folder, "", "Reports");
        assert_eq!(s.favorite_name(&folder), None, "an empty name restores it");
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn a_drive_keeps_its_letter_out_of_the_editable_name() {
        let place = Place {
            label: "docs (\\\\nas) (Z:)".into(),
            path: PathBuf::from(r"Z:\"),
            kind: PlaceKind::Drive {
                remote: true,
                space: None,
            },
        };
        assert_eq!(drive_default_name(&place), r"docs (\\nas)");
    }
}
