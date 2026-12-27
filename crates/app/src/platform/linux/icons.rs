// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! File types' icons, names and thumbnailers, and apps' and menu commands' icons, from the
//! desktop: its icon theme (`arke_platform::linux::icons`) and shared-mime-info
//! (`arke_platform::linux::mime`). Icons come at the physical size they are drawn at, brought down
//! to it when the theme's nearest is larger, as on Windows.

use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

use arke_core::thumbs::Thumbnail;
use arke_platform::linux::icons::{self, Icons};
use arke_platform::linux::mime::{self, MimeDb};

use crate::shell::{KnownFolder, SystemIcon};

/// Icon names that are only a blank page, which Arke's own icon for the type says as well: as
/// Windows' blank document, the theme's is left out for them.
const BLANK: [&str; 3] = [
    "application-x-generic",
    "application-octet-stream",
    "unknown",
];

/// Physical side the icons of "More options" are drawn at. The menu doesn't say it, so "Open
/// with" tells it ([`open_with_icon`]): the same rows' size on the window's scale. Until then
/// twice the 16 px row icon, which a scale of 1 halves exactly.
static MENU_ICON_PX: AtomicU32 = AtomicU32::new(32);

/// `icon` brought down to `px` on its longest side when larger (0 leaves it).
fn fitted(icon: Thumbnail, px: u32) -> Option<Thumbnail> {
    crate::media::fit_icon(icon, px)
}

/// The type a file named with extension `ext` is, by the name alone.
fn type_of_ext(db: &MimeDb, ext: &str) -> Option<String> {
    if ext.is_empty() {
        return None;
    }
    let mime = db.type_of_name(&format!("x.{ext}"))?;
    Some(db.canonical(mime).to_owned())
}

/// The theme's icon for files of type `ext` (lowercase, no dot), at `px` physical pixels (0:
/// the largest); `None` for a type shared-mime-info doesn't know or the theme draws only as a
/// blank page: Arke's own icon stays, as on Windows for a type nothing registered.
pub(crate) fn type_icon(ext: &str, px: u32) -> Option<Thumbnail> {
    debug_assert!(!arke_core::fs::is_ui_thread());
    let db = MimeDb::system();
    let names = db.icon_names(&type_of_ext(db, ext)?);
    let (i, path) = Icons::system().find(&names, px)?;
    if BLANK.contains(&names[i].as_str()) {
        return None;
    }
    fitted(icons::render(&path, px)?, px)
}

/// The icon theme's own icon for `of`, `px` wide (#500): for a type it draws as a blank page, that
/// page. From names alone; nothing on the disk but the theme is read.
pub(crate) fn system_icon(of: &SystemIcon, px: u32) -> Option<Thumbnail> {
    debug_assert!(!arke_core::fs::is_ui_thread());
    let themed = |names: &[&str]| {
        let (_, icon) = Icons::system().icon(names, px)?;
        fitted(icon, px)
    };
    match of {
        SystemIcon::Folder => themed(&["folder"]),
        SystemIcon::Known(folder) => themed(&[
            match folder {
                KnownFolder::Profile => "user-home",
                KnownFolder::Desktop => "user-desktop",
                KnownFolder::Downloads => "folder-download",
                KnownFolder::Documents => "folder-documents",
                KnownFolder::Pictures => "folder-pictures",
                KnownFolder::Music => "folder-music",
                KnownFolder::Videos => "folder-videos",
            },
            "folder",
        ]),
        SystemIcon::Type(ext) => type_icon(ext, px).or_else(|| themed(&BLANK)),
        SystemIcon::Drive(_) => themed(&["drive-harddisk"]),
    }
}

/// The icon of the file at `path`, `px` wide: a desktop entry's own (`Icon=`), an icon file's
/// picture, a folder's (the user's own folders have theirs), else its type's, down to the
/// theme's generic page. Reads the file. Background thread.
pub(crate) fn file_icon(path: &Path, px: u32) -> Option<Thumbnail> {
    debug_assert!(!arke_core::fs::is_ui_thread());
    let theme = Icons::system();
    if path.is_dir() {
        let home = arke_platform::paths::home();
        let config = arke_platform::paths::roaming_root().unwrap_or_else(|| home.join(".config"));
        let (_, icon) = theme.icon(&icons::folder_icon_names(path, &home, &config), px)?;
        return fitted(icon, px);
    }
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    match ext.as_deref() {
        Some("desktop") => {
            if let Some(icon) = desktop_entry_icon(path, px) {
                return Some(icon);
            }
        }
        Some("ico" | "png" | "svg") => {
            if let Some(icon) = icons::render(path, px) {
                return fitted(icon, px);
            }
        }
        _ => {}
    }
    let db = MimeDb::system();
    let mut names = db.icon_names(&db.type_of(path));
    // The page every file has, whatever its media type (`model/...` has no generic icon).
    if !names.iter().any(|n| n == "application-x-generic") {
        names.push("application-x-generic".to_owned());
    }
    let (_, icon) = theme.icon(&names, px)?;
    fitted(icon, px)
}

/// The icon a desktop entry file names, `px` wide.
fn desktop_entry_icon(path: &Path, px: u32) -> Option<Thumbnail> {
    // An entry is a few kilobytes; a big file named `.desktop` isn't one.
    if std::fs::metadata(path).ok()?.len() > 256 * 1024 {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let icon = icons::desktop_file_icon(&text)?;
    fitted(Icons::system().named(&icon, px, false)?, px)
}

/// The picture of the icon file at `path` (PNG, SVG, ICO), `px` wide. Only its first icon:
/// Linux's icon files hold one picture, so any other index finds none.
pub(crate) fn icon_resource(path: &Path, index: i32, px: u32) -> Option<Thumbnail> {
    debug_assert!(!arke_core::fs::is_ui_thread());
    if index != 0 {
        return None;
    }
    fitted(icons::render(path, px)?, px)
}

/// An app's icon in "Open with" (a desktop entry's `Icon=`: a theme icon's name or a file), `px`
/// wide; the theme's colored icon, never its symbolic one. `px` is also kept as the size the icons
/// of "More options" are drawn at, which isn't passed with them ([`MENU_ICON_PX`]).
pub(crate) fn open_with_icon(icon: &str, px: u32) -> Option<Thumbnail> {
    if px > 0 {
        MENU_ICON_PX.store(px, Ordering::Relaxed);
    }
    fitted(Icons::system().named(icon, px, false)?, px)
}

/// A command's icon in "More options" (an action's `Icon=` or `Icon-Name=`), at the menu rows'
/// size; the theme's symbolic icon of that name does when it has no other.
pub(crate) fn action_icon(icon: &str) -> Option<Thumbnail> {
    let px = MENU_ICON_PX.load(Ordering::Relaxed);
    fitted(Icons::system().named(icon, px, true)?, px)
}

/// The icon the theme has for type `ext`, by name, for the app's check whether each file has
/// its own (`%1`): a desktop entry does (its `Icon=`). `None` for a type shared-mime-info doesn't
/// know. Background thread.
pub(crate) fn registered_default_icon(ext: &str) -> Option<String> {
    if ext.eq_ignore_ascii_case("desktop") {
        return Some("%1".to_owned());
    }
    let db = MimeDb::system();
    db.icon_names(&type_of_ext(db, ext)?).into_iter().next()
}

/// What shared-mime-info calls files of type `ext` ("PNG image") in Arke's language; `None` for a
/// type it doesn't know or hasn't translated, so Arke's own name stays. Background thread.
pub(crate) fn registered_type_name(ext: &str) -> Option<String> {
    let db = MimeDb::system();
    mime::comment(&type_of_ext(db, ext)?, &rust_i18n::locale())
}

/// Whether an installed thumbnailer makes pictures of files of type `ext`. Background thread.
pub(crate) fn has_thumbnail_handler(ext: &str) -> bool {
    let db = MimeDb::system();
    type_of_ext(db, ext).is_some_and(|mime| db.has_thumbnailer(&mime))
}
