// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Where the current user's known folders (Desktop, Downloads...) are, as the shell says
//! (`SHGetKnownFolderPath`, which already answers with the folder's new place after it was moved
//! with its Location tab), and the one map every name and icon of such a folder goes through (#1820).
//!
//! It is made from the sidebar's places ([`crate::shell::Shell::load_places`]) whenever they are
//! loaded, never while a listing is drawn: a lookup is a name compare against a handful of items.

use std::path::Path;
use std::sync::Arc;

use crate::shell::{KnownFolder, Place, PlaceKind};

/// The names Windows gives the folders it makes in the user folder, which a moved folder leaves
/// behind (`C:\Users\me\Downloads`).
const DEFAULT_NAMES: [(KnownFolder, &str); 6] = [
    (KnownFolder::Desktop, "Desktop"),
    (KnownFolder::Downloads, "Downloads"),
    (KnownFolder::Documents, "Documents"),
    (KnownFolder::Pictures, "Pictures"),
    (KnownFolder::Music, "Music"),
    (KnownFolder::Videos, "Videos"),
];

/// One known folder where it is now.
#[derive(PartialEq, Eq)]
struct Item {
    /// Its path key ([`arke_core::path::key`]).
    key: String,
    /// The key of the folder it is in.
    parent: String,
    /// Its name on disk, which a moved folder keeps or changes.
    file_name: Arc<str>,
    kind: KnownFolder,
    /// The name shown for it: the sidebar's.
    label: Arc<str>,
}

/// The current user's known folders by where they are now.
#[derive(Default, PartialEq, Eq)]
pub(crate) struct KnownMap {
    items: Vec<Item>,
    /// Keys of the places the folders had by default (in the user folder) that they no longer
    /// have: if a folder is still there, it is an ordinary one now.
    vacated: Vec<String>,
}

impl KnownMap {
    /// The known folders among `places`.
    pub(crate) fn of(places: &[Place]) -> Self {
        let profile = places
            .iter()
            .find(|p| p.kind == PlaceKind::Folder(KnownFolder::Profile))
            .map(|p| p.path.as_path());
        let mut map = Self::default();
        for place in places {
            let PlaceKind::Folder(kind) = place.kind else {
                continue;
            };
            let Some(file_name) = place.path.file_name() else {
                continue;
            };
            let Some(parent) = place.path.parent() else {
                continue;
            };
            let Some(default) = DEFAULT_NAMES
                .iter()
                .find(|(k, _)| *k == kind)
                .map(|(_, name)| name)
            else {
                continue;
            };
            let key = arke_core::path::key(&place.path);
            if let Some(profile) = profile {
                let home = arke_core::path::key(&profile.join(default));
                if home != key {
                    map.vacated.push(home);
                }
            }
            map.items.push(Item {
                key,
                parent: arke_core::path::key(parent),
                file_name: Arc::from(file_name.to_string_lossy().as_ref()),
                kind,
                label: Arc::from(place.label.as_str()),
            });
        }
        map
    }

    /// The known folder `path` is.
    fn item(&self, path: &Path) -> Option<&Item> {
        let name = path.file_name()?.to_string_lossy();
        // The name is compared first: almost no path passes it, and only those get a key made.
        let candidate = |item: &&Item| {
            let own: &str = &item.file_name;
            own.eq_ignore_ascii_case(&name)
                || (!own.is_ascii() && own.to_lowercase() == name.to_lowercase())
        };
        if !self.items.iter().any(|i| candidate(&i)) {
            return None;
        }
        let key = arke_core::path::key(path);
        self.items.iter().find(|i| i.key == key)
    }

    /// Which known folder `path` is, wherever the user put it.
    pub(crate) fn kind_of(&self, path: &Path) -> Option<KnownFolder> {
        self.item(path).map(|i| i.kind)
    }

    /// The name to show for the known folder `path`, as the sidebar names it.
    pub(crate) fn name_of(&self, path: &Path) -> Option<&str> {
        self.item(path).map(|i| &*i.label)
    }

    /// The known folders in the folder `dir`: their names on disk and the names to show for them
    /// (only those that differ).
    pub(crate) fn names_in(&self, dir: &Path) -> Vec<(Arc<str>, Arc<str>)> {
        if self.items.is_empty() {
            return Vec::new();
        }
        let key = arke_core::path::key(dir);
        self.items
            .iter()
            .filter(|i| i.parent == key && *i.file_name != *i.label)
            .map(|i| (Arc::clone(&i.file_name), Arc::clone(&i.label)))
            .collect()
    }

    /// Each known folder's path key and kind.
    pub(crate) fn folders(&self) -> impl Iterator<Item = (&str, KnownFolder)> {
        self.items.iter().map(|i| (i.key.as_str(), i.kind))
    }

    /// Whether `path` is where a known folder was by default, and is not any more: an ordinary
    /// folder now, whatever its `desktop.ini` says.
    pub(crate) fn is_vacated(&self, path: &Path) -> bool {
        !self.vacated.is_empty() && self.vacated.contains(&arke_core::path::key(path))
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::KnownMap;
    use crate::shell::{KnownFolder, Place, PlaceKind};

    fn place(label: &str, path: &str, kind: KnownFolder) -> Place {
        Place {
            label: label.into(),
            path: PathBuf::from(path),
            kind: PlaceKind::Folder(kind),
        }
    }

    /// Downloads and Desktop moved to D:, the rest where Windows made them.
    fn moved() -> KnownMap {
        KnownMap::of(&[
            place("me", r"C:\Users\me", KnownFolder::Profile),
            place("Desktop", r"D:\Personal\Desktop", KnownFolder::Desktop),
            place("下載", r"D:\Personal\Downloads", KnownFolder::Downloads),
            place(
                "Documents",
                r"C:\Users\me\Documents",
                KnownFolder::Documents,
            ),
        ])
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_moved_folder_is_known_where_it_is_now() {
        let map = moved();
        let at = Path::new(r"D:\Personal\Downloads");
        assert_eq!(map.kind_of(at), Some(KnownFolder::Downloads));
        assert_eq!(map.name_of(at), Some("下載"));
        // Case and a trailing separator don't matter.
        assert_eq!(
            map.kind_of(Path::new(r"d:\personal\DOWNLOADS\")),
            Some(KnownFolder::Downloads)
        );
        assert_eq!(
            map.kind_of(Path::new(r"C:\Users\me\Documents")),
            Some(KnownFolder::Documents)
        );
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn the_old_default_place_is_an_ordinary_folder() {
        let map = moved();
        let old = Path::new(r"C:\Users\me\Downloads");
        assert_eq!(map.kind_of(old), None);
        assert_eq!(map.name_of(old), None);
        assert!(map.is_vacated(old));
        assert!(map.is_vacated(Path::new(r"c:\users\me\desktop")));
        // Documents never moved, and a same named folder elsewhere is nothing special.
        assert!(!map.is_vacated(Path::new(r"C:\Users\me\Documents")));
        assert_eq!(map.kind_of(Path::new(r"E:\Downloads")), None);
        assert!(!map.is_vacated(Path::new(r"E:\Downloads")));
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn names_are_asked_by_the_folder_they_are_in() {
        let map = moved();
        let names = map.names_in(Path::new(r"D:\Personal"));
        // Desktop's label is its own name: nothing to change.
        assert_eq!(names.len(), 1);
        assert_eq!(&*names[0].0, "Downloads");
        assert_eq!(&*names[0].1, "下載");
        assert!(map.names_in(Path::new(r"C:\Users\me")).is_empty());
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn nothing_moved_leaves_nothing_vacated() {
        let map = KnownMap::of(&[
            place("me", r"C:\Users\me", KnownFolder::Profile),
            place(
                "Downloads",
                r"C:\Users\me\Downloads",
                KnownFolder::Downloads,
            ),
        ]);
        assert!(!map.is_vacated(Path::new(r"C:\Users\me\Downloads")));
        assert_eq!(
            map.kind_of(Path::new(r"C:\Users\me\Downloads")),
            Some(KnownFolder::Downloads)
        );
        assert_eq!(map.folders().count(), 1);
    }
}
