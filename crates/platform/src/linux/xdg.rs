// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The XDG base directories other programs' data is read from: where shared-mime-info,
//! applications and icon themes put their files, most important first.

use std::path::PathBuf;

/// `$XDG_DATA_HOME` (`~/.local/share`), then each of `$XDG_DATA_DIRS` (`/usr/local/share`,
/// `/usr/share`).
pub fn data_dirs() -> Vec<PathBuf> {
    dirs(
        "XDG_DATA_HOME",
        ".local/share",
        "XDG_DATA_DIRS",
        "/usr/local/share:/usr/share",
    )
}

/// `$XDG_DATA_HOME` (`~/.local/share`) alone: the user's own data, `None` without a home.
pub fn data_home() -> Option<PathBuf> {
    home_dir("XDG_DATA_HOME", ".local/share")
}

/// `$XDG_CONFIG_HOME` (`~/.config`) alone: the user's own settings, `None` without a home.
pub fn config_home() -> Option<PathBuf> {
    home_dir("XDG_CONFIG_HOME", ".config")
}

/// `$XDG_CONFIG_HOME` (`~/.config`), then each of `$XDG_CONFIG_DIRS` (`/etc/xdg`).
pub fn config_dirs() -> Vec<PathBuf> {
    dirs("XDG_CONFIG_HOME", ".config", "XDG_CONFIG_DIRS", "/etc/xdg")
}

/// The desktops the session is, lowercase, from `$XDG_CURRENT_DESKTOP` (`ubuntu:GNOME` gives
/// `ubuntu`, `gnome`).
pub fn current_desktops() -> Vec<String> {
    std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .filter(|d| !d.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// `$home_var` when it is absolute, else `$HOME/home_rel`.
fn home_dir(home_var: &str, home_rel: &str) -> Option<PathBuf> {
    std::env::var_os(home_var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
            Some(PathBuf::from(home).join(home_rel))
        })
}

fn dirs(home_var: &str, home_rel: &str, list_var: &str, list_default: &str) -> Vec<PathBuf> {
    let absolute = |p: &PathBuf| p.is_absolute();
    let home = home_dir(home_var, home_rel);
    let list = std::env::var(list_var)
        .ok()
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| list_default.to_owned());
    let mut out: Vec<PathBuf> = home.into_iter().collect();
    for dir in list.split(':').map(PathBuf::from).filter(absolute) {
        if !out.contains(&dir) {
            out.push(dir);
        }
    }
    out
}
