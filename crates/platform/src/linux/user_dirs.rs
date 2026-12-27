// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The user's own folders (desktop, downloads, documents...) as `xdg-user-dirs` names them in
//! `$XDG_CONFIG_HOME/user-dirs.dirs`, in the user's language (`~/桌面`, `~/Downloads`).

use std::path::{Path, PathBuf};

/// One of the user's folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserDir {
    /// `XDG_DESKTOP_DIR`
    Desktop,
    /// `XDG_DOWNLOAD_DIR`
    Download,
    /// `XDG_DOCUMENTS_DIR`
    Documents,
    /// `XDG_PICTURES_DIR`
    Pictures,
    /// `XDG_MUSIC_DIR`
    Music,
    /// `XDG_VIDEOS_DIR`
    Videos,
    /// `XDG_TEMPLATES_DIR`
    Templates,
}

impl UserDir {
    const fn key(self) -> &'static str {
        match self {
            Self::Desktop => "XDG_DESKTOP_DIR",
            Self::Download => "XDG_DOWNLOAD_DIR",
            Self::Documents => "XDG_DOCUMENTS_DIR",
            Self::Pictures => "XDG_PICTURES_DIR",
            Self::Music => "XDG_MUSIC_DIR",
            Self::Videos => "XDG_VIDEOS_DIR",
            Self::Templates => "XDG_TEMPLATES_DIR",
        }
    }

    /// The English name `xdg-user-dirs` gives it where nothing is configured.
    const fn default_name(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop",
            Self::Download => "Downloads",
            Self::Documents => "Documents",
            Self::Pictures => "Pictures",
            Self::Music => "Music",
            Self::Videos => "Videos",
            Self::Templates => "Templates",
        }
    }
}

/// Where `dir` is for the user with home folder `home`: from `user-dirs.dirs` in `config` (the
/// configuration folder), else the English default. `None` when it is turned off (set to the
/// home folder itself, as the spec says).
pub fn user_dir(dir: UserDir, home: &Path, config: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(config.join("user-dirs.dirs")).unwrap_or_default();
    let path = configured(&text, dir.key(), home).unwrap_or_else(|| home.join(dir.default_name()));
    (path != home).then_some(path)
}

/// The value of `key` in a `user-dirs.dirs` file: `KEY="$HOME/Folder"` or an absolute
/// `KEY="/path"`; anything else is ignored, as by `xdg-user-dir`.
fn configured(text: &str, key: &str, home: &Path) -> Option<PathBuf> {
    let value = text
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix(key)?
                .trim_start()
                .strip_prefix('=')
        })
        .next_back()?
        .trim()
        .strip_prefix('"')?
        .strip_suffix('"')?
        .replace("\\\"", "\"")
        .replace("\\\\", "\\");
    if let Some(rest) = value.strip_prefix("$HOME") {
        let rest = rest.trim_start_matches('/');
        return Some(if rest.is_empty() {
            home.to_path_buf()
        } else {
            home.join(rest)
        });
    }
    value.starts_with('/').then(|| PathBuf::from(value))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::configured;

    #[test]
    fn user_dirs_files_are_read_as_xdg_user_dir_reads_them() {
        let home = Path::new("/home/me");
        let text = "# written by xdg-user-dirs-update\n\
                    XDG_DESKTOP_DIR=\"$HOME/桌面\"\n\
                    XDG_DOWNLOAD_DIR=\"/data/downloads\"\n\
                    XDG_MUSIC_DIR=\"$HOME/\"\n\
                    XDG_VIDEOS_DIR=relative\n\
                    XDG_PICTURES_DIR=\"$HOME/My \\\"Pics\\\"\"\n";
        let at = |key| configured(text, key, home);
        assert_eq!(at("XDG_DESKTOP_DIR"), Some(home.join("桌面")));
        assert_eq!(at("XDG_DOWNLOAD_DIR"), Some("/data/downloads".into()));
        // Set to the home folder: the caller turns it off.
        assert_eq!(at("XDG_MUSIC_DIR"), Some(home.to_path_buf()));
        assert_eq!(at("XDG_VIDEOS_DIR"), None);
        assert_eq!(at("XDG_PICTURES_DIR"), Some(home.join("My \"Pics\"")));
        assert_eq!(at("XDG_DOCUMENTS_DIR"), None);
    }
}
