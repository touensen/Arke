// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! A set of items that knows whether it shares any with another: the same item, or one that is
//! inside the other's.
//!
//! [`key_within`] says what is inside what. Asking it for every item of one job against every
//! item of another takes seconds when both have thousands, so the set keeps the folders its items
//! are in beside the items: two sets then share an item when an item of one is an item, or one of
//! those folders, of the other.

use std::collections::HashSet;
use std::path::Path;

use crate::archive_path::ArchivePath;
use crate::path::{key, key_within};

/// Items by their key ([`key`]), each once. Empty paths are left out: nothing is within them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathSet {
    items: HashSet<String>,
    /// The key of every folder and archive some item is within, itself aside.
    above: HashSet<String>,
}

impl PathSet {
    /// Adds the item at `path`.
    pub fn insert(&mut self, path: &Path) {
        let key = key(path);
        if key.is_empty() || self.items.contains(&key) {
            return;
        }
        self.add_above(&key);
        self.items.insert(key);
    }

    /// Adds the folders and archives `item` is within. Items of one folder have the same ones, so
    /// it stops at the first that is there already: those above that one were added with it.
    fn add_above(&mut self, item: &str) {
        let folders = item
            .rmatch_indices(['/', '\\'])
            // A root keeps its separator, any other folder is written without one.
            .flat_map(|(at, _)| [&item[..=at], &item[..at]])
            .filter(|folder| folder.len() < item.len());
        for folder in folders {
            if self.above.contains(folder) {
                break;
            }
            if key_within(item, folder) {
                self.above.insert(folder.to_owned());
            }
        }
        if let Some(place) = ArchivePath::from_path(Path::new(item)) {
            let archive = key(&place.archive());
            self.add_above(&archive);
            self.above.insert(archive);
        }
    }

    /// Whether an item of one is an item of the other, or inside or around one.
    #[must_use]
    pub fn meets(&self, other: &Self) -> bool {
        !(self.items.is_disjoint(&other.items)
            && self.items.is_disjoint(&other.above)
            && self.above.is_disjoint(&other.items))
    }

    /// Whether some item is at `place` or inside it.
    #[must_use]
    pub fn any_within(&self, place: &Path) -> bool {
        let place = key(place);
        self.items.contains(&place) || self.above.contains(&place)
    }

    /// The keys of the items, in no order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.items.iter().map(String::as_str)
    }
}

impl<'a> Extend<&'a Path> for PathSet {
    fn extend<T: IntoIterator<Item = &'a Path>>(&mut self, paths: T) {
        for path in paths {
            self.insert(path);
        }
    }
}

impl<'a> FromIterator<&'a Path> for PathSet {
    fn from_iter<T: IntoIterator<Item = &'a Path>>(paths: T) -> Self {
        let mut set = Self::default();
        set.extend(paths);
        set
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Paths of every kind, near and far from one another.
    const PATHS: &[&str] = &[
        "",
        "/",
        "/a",
        "/a/b",
        "/a/b/c.txt",
        "/ab",
        "/a/b.zip",
        r"C:\",
        r"c:\a",
        r"C:\a\b",
        r"C:\a\b\c.txt",
        r"C:\ab",
        r"C:\a\b.zip",
        r"D:\a",
        r"\\nas",
        r"\\nas\share",
        r"\\nas\share\a",
        r"\\nas\share2",
        "sftp://nas",
        "sftp://nas/",
        "sftp://nas/a",
        "sftp://nas/a/b.zip",
        "sftp://nas/ab",
        "sftp://nas2/a",
        "sftp://nas/A/b",
    ];

    /// [`PATHS`], and places in the archives among them, one in an archive in an archive too.
    fn paths() -> Vec<std::path::PathBuf> {
        let mut paths: Vec<_> = PATHS.iter().map(Into::into).collect();
        for archive in ["/a/b.zip", r"C:\a\b.zip", "sftp://nas/a/b.zip"] {
            for inner in ["", "docs", "docs/x.txt", "docs/in.zip"] {
                let Some(place) = ArchivePath::new(Path::new(archive), inner) else {
                    continue;
                };
                let place = place.to_path();
                if inner == "docs/in.zip" {
                    paths.extend(ArchivePath::new(&place, "deep/y.txt").map(|p| p.to_path()));
                }
                paths.push(place);
            }
        }
        paths
    }

    /// Whether two items are the same or one is in the other, asked for the two of them.
    fn touch(a: &Path, b: &Path) -> bool {
        let (a, b) = (key(a), key(b));
        key_within(&a, &b) || key_within(&b, &a)
    }

    #[test]
    fn sets_meet_as_their_items_do() {
        let paths = paths();
        assert!(
            paths
                .iter()
                .any(|p| ArchivePath::from_path(p).is_some_and(|p| p.is_root())),
            "places in archives are among them"
        );
        let one = |path: &Path| PathSet::from_iter([path]);
        for a in &paths {
            for b in &paths {
                let (a, b) = (a.as_path(), b.as_path());
                assert_eq!(one(a).meets(&one(b)), touch(a, b), "{a:?} and {b:?}");
                assert_eq!(
                    one(a).any_within(b),
                    key_within(&key(a), &key(b)),
                    "{a:?} in {b:?}"
                );
            }
        }
        // Sets of two, which share the folders above them, whichever came first.
        for a in &paths {
            for b in &paths {
                let two = PathSet::from_iter([a.as_path(), b.as_path()]);
                for c in &paths {
                    let any = touch(a, c) || touch(b, c);
                    assert_eq!(two.meets(&one(c)), any, "{a:?}, {b:?} and {c:?}");
                    assert_eq!(one(c).meets(&two), any, "{c:?} and {a:?}, {b:?}");
                }
            }
        }
    }

    #[test]
    fn an_item_is_held_once() {
        let set = PathSet::from_iter(["/b/2", "/a/1", "/b/2"].map(Path::new));
        let mut keys: Vec<&str> = set.keys().collect();
        keys.sort_unstable();
        assert_eq!(keys, ["/a/1", "/b/2"].map(|path| key(Path::new(path))));
        assert_eq!(set, PathSet::from_iter(["/a/1", "/b/2"].map(Path::new)));
    }
}
