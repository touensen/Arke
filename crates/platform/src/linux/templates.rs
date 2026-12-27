// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! "New" in a folder's menu on Linux: the files in the user's Templates folder
//! (`XDG_TEMPLATES_DIR`), each a type of new file, as GNOME Files, Nemo and Dolphin list them.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::shell_new::{NewFill, NewType, NewTypes};

use super::user_dirs::{UserDir, user_dir};

/// Where the templates are: `XDG_TEMPLATES_DIR`, `None` when it is turned off (set to the home
/// folder).
pub fn templates_dir(home: &Path, config: &Path) -> Option<PathBuf> {
    user_dir(UserDir::Templates, home, config)
}

/// The file types under "New": one for each file in `dir`, named by its stem, with its
/// extension, by name. Folders and hidden files are left out, and so is what can't be read.
/// There is no shortcut type: Linux makes links with its own command.
pub fn types(dir: Option<&Path>) -> NewTypes {
    let mut types: Vec<NewType> = dir
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            // `metadata` follows a link: a template may be one.
            if !std::fs::metadata(&path).is_ok_and(|m| m.is_file()) {
                return None;
            }
            template_type(&path)
        })
        .collect();
    types.sort_by_cached_key(|t| (t.label.to_lowercase(), t.ext.clone()));
    NewTypes {
        types,
        shortcut: None,
    }
}

/// The type a template file stands for; `None` for a hidden file.
fn template_type(path: &Path) -> Option<NewType> {
    let name = path.file_name()?.to_string_lossy();
    if name.starts_with('.') {
        return None;
    }
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    let ext = path
        .extension()
        .map_or_default(|e| format!(".{}", e.to_string_lossy().to_lowercase()));
    Some(NewType {
        ext,
        label: stem.clone(),
        item_name: Some(stem),
        fill: NewFill::Template(path.to_path_buf()),
        rename: true,
        icon: None,
    })
}

/// Gives the file just made at `path` what its type starts with: the template's content (its
/// bytes, not its permissions, which may forbid writing), or the given bytes. A command has no
/// meaning here.
pub fn fill(path: &Path, fill: &NewFill) -> std::io::Result<()> {
    let bytes = match fill {
        NewFill::Empty => return Ok(()),
        NewFill::Command(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "a command can't fill a new file here",
            ));
        }
        NewFill::Data(bytes) => bytes.clone(),
        NewFill::Template(template) => std::fs::read(template)?,
    };
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path)?;
    out.write_all(&bytes)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::{fill, types};
    use crate::shell_new::NewFill;

    #[test]
    fn each_template_file_is_a_type_by_its_stem_and_extension() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Spreadsheet.ODS"), "s").unwrap();
        std::fs::write(dir.path().join("Notes.txt"), "n").unwrap();
        std::fs::write(dir.path().join("Makefile"), "m").unwrap();
        std::fs::write(dir.path().join(".hidden.txt"), "h").unwrap();
        std::fs::create_dir(dir.path().join("Folder.d")).unwrap();
        let found = types(Some(dir.path()));
        let listed: Vec<(&str, &str)> = found
            .types
            .iter()
            .map(|t| (t.label.as_str(), t.ext.as_str()))
            .collect();
        assert_eq!(
            listed,
            [("Makefile", ""), ("Notes", ".txt"), ("Spreadsheet", ".ods")]
        );
        assert_eq!(
            found.types[1].fill,
            NewFill::Template(dir.path().join("Notes.txt"))
        );
        assert_eq!(found.types[1].item_name.as_deref(), Some("Notes"));
        assert!(found.shortcut.is_none());
        assert!(types(None).types.is_empty());
        assert!(types(Some(&dir.path().join("missing"))).types.is_empty());
    }

    #[test]
    fn filling_copies_the_template_content_over_the_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let template = dir.path().join("t.txt");
        std::fs::write(&template, "hello").unwrap();
        // A template that can't be written to still fills a file.
        std::fs::set_permissions(&template, std::fs::Permissions::from_mode(0o444)).unwrap();
        let new = dir.path().join("new.txt");
        std::fs::write(&new, "").unwrap();
        fill(&new, &NewFill::Template(template)).unwrap();
        assert_eq!(std::fs::read_to_string(&new).unwrap(), "hello");
        fill(&new, &NewFill::Empty).unwrap();
        assert_eq!(std::fs::read_to_string(&new).unwrap(), "hello");
        fill(&new, &NewFill::Data(b"abc".to_vec())).unwrap();
        assert_eq!(std::fs::read_to_string(&new).unwrap(), "abc");
        assert!(fill(&new, &NewFill::Command("x".into())).is_err());
    }
}
