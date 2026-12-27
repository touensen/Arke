// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The folders the user bookmarked in their file manager: GTK's bookmarks file
//! (`$XDG_CONFIG_HOME/gtk-3.0/bookmarks`, the sidebar of GNOME Files, Nemo, Caja and Thunar; the
//! old `~/.gtk-bookmarks` when there is none). Read only, as Windows' Quick Access is.

use std::path::{Path, PathBuf};

use super::uri::path_of_uri;

/// The bookmarked folders in the order of the file, the local ones only (a share or a
/// `sftp://` place isn't a path). `config` is `$XDG_CONFIG_HOME`, `home` the home folder.
/// `Some` of an empty list when nothing is bookmarked; `None` when a bookmarks file exists and
/// can't be read.
pub fn pinned(config: &Path, home: &Path) -> Option<Vec<PathBuf>> {
    for file in [
        config.join("gtk-3.0").join("bookmarks"),
        home.join(".gtk-bookmarks"),
    ] {
        match std::fs::read(&file) {
            Ok(bytes) => return Some(parse(&String::from_utf8_lossy(&bytes))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    Some(Vec::new())
}

/// The local paths of the bookmarks file's lines: `file:///path`, then an optional label after a
/// space. Blank lines, other schemes and repeats are left out.
pub(super) fn parse(text: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for line in text.lines() {
        // The URI ends at the first space: a label may follow, a path's own spaces are `%20`.
        let uri = line.split_whitespace().next().unwrap_or_default();
        if let Some(path) = path_of_uri(uri)
            && !out.contains(&path)
        {
            out.push(path);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{parse, pinned};

    #[test]
    fn bookmark_lines_give_local_paths_in_order() {
        let text = "file:///home/me/Projects\n\
                    file:///home/me/My%20Music Tunes\n\
                    \n\
                    sftp://host/srv Server\n\
                    smb://nas/share\n\
                    file:///home/me/Projects Again\n\
                    file:///mnt/%E6%96%87%E4%BB%B6\n";
        assert_eq!(
            parse(text),
            [
                PathBuf::from("/home/me/Projects"),
                PathBuf::from("/home/me/My Music"),
                PathBuf::from("/mnt/文件"),
            ]
        );
    }

    #[test]
    fn the_file_is_found_under_config_then_in_the_old_place() {
        let dir = tempfile::tempdir().unwrap();
        let (config, home) = (dir.path().join("cfg"), dir.path().join("home"));
        std::fs::create_dir_all(config.join("gtk-3.0")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        assert_eq!(pinned(&config, &home), Some(Vec::new()));
        std::fs::write(home.join(".gtk-bookmarks"), "file:///old\n").unwrap();
        assert_eq!(pinned(&config, &home), Some(vec![Path::new("/old").into()]));
        std::fs::write(config.join("gtk-3.0/bookmarks"), "file:///new Label\n").unwrap();
        assert_eq!(pinned(&config, &home), Some(vec![Path::new("/new").into()]));
    }
}
