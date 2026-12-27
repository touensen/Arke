// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Shortcuts as Linux has them: symbolic links, which file managers make as "Link to X", and
//! `.desktop` files of `Type=Link` (a link to a place, which a desktop's launchers also hold).

use std::io::Read as _;
use std::path::{Path, PathBuf};

use super::uri::path_of_uri;

/// How far into a `.desktop` file is read: they are a few lines.
const DESKTOP_LIMIT: u64 = 64 * 1024;

/// Where the link to `source` goes in `dest`, named as file managers name it: `label` of the
/// item's name ("Link to X"), and a number after it (`Link to X (2)`) when `taken` says the
/// name is there. Pure.
pub fn link_path(
    source: &Path,
    dest: &Path,
    label: impl Fn(&str) -> String,
    taken: impl Fn(&Path) -> bool,
) -> PathBuf {
    let name = source.file_name().map_or_else(
        // A file system's root has no name.
        || "root".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    let base = label(&name);
    // A `/` in a translation's text would make a folder of it.
    let base = base.replace('/', "-");
    let mut path = dest.join(&base);
    let mut n = 2;
    while taken(&path) {
        path = dest.join(format!("{base} ({n})"));
        n += 1;
    }
    path
}

/// Makes a symbolic link in `dest` to each of `sources` (made absolute against the current
/// folder when they are not), named by [`link_path`], and returns the links made. Stops at the
/// first one that fails. A name taken meanwhile by another program is moved past.
pub fn create_links(
    sources: &[PathBuf],
    dest: &Path,
    label: impl Fn(&str) -> String,
) -> std::io::Result<Vec<PathBuf>> {
    let mut made = Vec::with_capacity(sources.len());
    for source in sources {
        let target = std::path::absolute(source)?;
        // A dangling link counts as taken too, which `exists` would not say.
        let taken = |p: &Path| std::fs::symlink_metadata(p).is_ok();
        let mut path = link_path(source, dest, &label, taken);
        loop {
            match std::os::unix::fs::symlink(&target, &path) {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    // Someone made it since we looked: ask again, from the name after it.
                    let seen = path.clone();
                    path = link_path(source, dest, &label, |p| taken(p) || p == seen);
                }
                Err(e) => return Err(e),
            }
        }
        made.push(path);
    }
    Ok(made)
}

/// What a shortcut points to and whether that is a folder: a symbolic link's target (a relative
/// one is from the link's folder), or the file URL of a `.desktop` file of `Type=Link`. `None`
/// for anything else, a link to something that isn't a local path, and a link whose target is
/// gone (the folder flag needs it).
pub fn shortcut_target(path: &Path) -> Option<(PathBuf, bool)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    let target = if meta.file_type().is_symlink() {
        let to = std::fs::read_link(path).ok()?;
        match path.parent() {
            Some(dir) if to.is_relative() => dir.join(to),
            _ => to,
        }
    } else if meta.is_file()
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("desktop"))
    {
        let mut text = String::new();
        std::fs::File::open(path)
            .ok()?
            .take(DESKTOP_LIMIT)
            .read_to_string(&mut text)
            .ok()?;
        link_url(&text).and_then(|url| path_of_uri(&url))?
    } else {
        return None;
    };
    let is_dir = std::fs::metadata(&target).ok()?.is_dir();
    Some((target, is_dir))
}

/// The `URL` of a `.desktop` file's `[Desktop Entry]` group when its `Type` is `Link`.
pub(super) fn link_url(text: &str) -> Option<String> {
    let (mut in_entry, mut kind, mut url) = (false, None, None);
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            // Only the main group says what the file is; later ones are actions.
            if in_entry {
                break;
            }
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        // Keys with a locale (`Name[de]`) are text for people, never these two.
        match line.split_once('=') {
            Some((key, value)) if key.trim_end() == "Type" => kind = Some(value.trim()),
            Some((key, value)) if key.trim_end() == "URL" => url = Some(value.trim()),
            _ => {}
        }
    }
    (kind == Some("Link"))
        .then_some(url)
        .flatten()
        .filter(|u| !u.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    use super::{create_links, link_path, link_url, shortcut_target};

    fn label(name: &str) -> String {
        format!("Link to {name}")
    }

    #[test]
    fn links_are_named_link_to_and_numbered_when_taken() {
        let none = |_: &Path| false;
        assert_eq!(
            link_path(Path::new("/a/notes.txt"), Path::new("/d"), label, none),
            Path::new("/d/Link to notes.txt")
        );
        let taken: HashSet<PathBuf> = ["/d/Link to x", "/d/Link to x (2)"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        assert_eq!(
            link_path(Path::new("/a/x"), Path::new("/d"), label, |p| taken
                .contains(p)),
            Path::new("/d/Link to x (3)")
        );
        assert_eq!(
            link_path(Path::new("/"), Path::new("/d"), label, none),
            Path::new("/d/Link to root")
        );
    }

    #[test]
    fn links_are_made_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dest) = (dir.path().join("src"), dir.path().join("dest"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dest).unwrap();
        let file = src.join("a.txt");
        std::fs::write(&file, "x").unwrap();
        let sources = [file.clone(), src.clone()];
        let first = create_links(&sources, &dest, label).unwrap();
        assert_eq!(
            first,
            [dest.join("Link to a.txt"), dest.join("Link to src")]
        );
        // The same again: numbered, nothing overwritten.
        let second = create_links(&sources[..1], &dest, label).unwrap();
        assert_eq!(second, [dest.join("Link to a.txt (2)")]);
        assert_eq!(shortcut_target(&first[0]), Some((file, false)));
        assert_eq!(shortcut_target(&first[1]), Some((src, true)));
        // A plain file is no shortcut.
        assert_eq!(shortcut_target(&sources[0]), None);
    }

    #[test]
    fn a_relative_link_is_read_from_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::os::unix::fs::symlink("sub", dir.path().join("to-sub")).unwrap();
        assert_eq!(
            shortcut_target(&dir.path().join("to-sub")),
            Some((dir.path().join("sub"), true))
        );
    }

    #[test]
    fn desktop_files_of_type_link_give_their_url() {
        let link = "[Desktop Entry]\nType=Link\nName=Docs\nName[de]=Dokumente\n\
                    URL=file:///home/me/Documents\nIcon=folder\n";
        assert_eq!(link_url(link).as_deref(), Some("file:///home/me/Documents"));
        let web = "[Desktop Entry]\nType=Link\nURL=https://example.org\n";
        assert_eq!(link_url(web).as_deref(), Some("https://example.org"));
        let app = "[Desktop Entry]\nType=Application\nExec=x\nURL=file:///a\n";
        assert_eq!(link_url(app), None);
        // A key of another group doesn't count.
        let other = "[Desktop Entry]\nType=Link\n[Other]\nURL=file:///a\n";
        assert_eq!(link_url(other), None);
        assert_eq!(link_url(""), None);
    }

    #[test]
    fn a_desktop_link_to_a_folder_is_a_shortcut() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("my docs");
        std::fs::create_dir(&target).unwrap();
        let file = dir.path().join("docs.desktop");
        let uri = super::super::file_manager::file_uri(&target);
        std::fs::write(&file, format!("[Desktop Entry]\nType=Link\nURL={uri}\n")).unwrap();
        assert_eq!(shortcut_target(&file), Some((target, true)));
    }
}
