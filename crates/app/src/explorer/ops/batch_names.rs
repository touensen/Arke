// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The names a rename of several items gives them, as File Explorer names them (#1173): all the
//! typed name when no two share an extension, since they can't clash; else every one numbered,
//! from 1 within each extension. Extensions are told apart as the file system does, ignoring
//! case; folders and files without one are together, as their names would clash.
//!
//! Nothing is asked about names that are taken: a number something else in the folder has is
//! passed over, and where nothing is numbered, the item whose name is taken gets the first free
//! number ("new (2).jpg") while the others keep the plain name. The items are renamed one after
//! another in this order, so:
//!
//! - an item's own name is free for it: one that already has a number passed over keeps it, and
//!   naming the same items the same way again changes nothing;
//! - the name of an item of the same rename is taken until that item has been renamed.
//!
//! The names are first worked out from the list. It leaves out hidden items, and may be behind,
//! so they are checked on the operation's own thread before anything is renamed, and worked out
//! again from the folder itself when one turns out to be taken.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::Fs;
use arke_core::site::off_disk;
use arke_core::tree;

/// An item of a rename of several.
struct Item {
    /// Its name in the list: with the folders it is in, for one in an expanded folder.
    row: Arc<str>,
    path: PathBuf,
    /// The folder it is in, in [`BatchRename::folders`].
    folder: usize,
    /// The extension it keeps, with the dot; empty for a folder and for a file without one.
    ext: String,
    is_dir: bool,
}

impl Item {
    fn own_name(&self) -> &str {
        tree::leaf(&self.row)
    }
}

/// A rename of several items to one name.
pub(super) struct BatchRename {
    /// The typed name, without an extension.
    stem: String,
    /// In the order shown.
    items: Vec<Item>,
    /// The folders the items are in: several when some are in folders expanded in the list.
    folders: Vec<PathBuf>,
}

impl BatchRename {
    /// Renames items of the folder `dir` to `stem`: each its name in the list, the extension it
    /// keeps (with the dot) and whether it is a folder.
    pub(super) fn new(
        dir: &Path,
        stem: String,
        items: impl IntoIterator<Item = (Arc<str>, String, bool)>,
    ) -> Self {
        let mut folders: Vec<PathBuf> = Vec::new();
        let mut known: HashMap<String, usize> = HashMap::new();
        let items = items
            .into_iter()
            .map(|(row, ext, is_dir)| {
                let path = dir.join(&*row);
                let parent = tree::parent(&row).unwrap_or_default();
                let folder = known.get(parent).copied().unwrap_or_else(|| {
                    // The path's own: a search hit's row at the top of a drive says "C:" only.
                    folders.push(path.parent().unwrap_or(dir).to_path_buf());
                    known.insert(parent.to_owned(), folders.len() - 1);
                    folders.len() - 1
                });
                Item {
                    row,
                    path,
                    folder,
                    ext,
                    is_dir,
                }
            })
            .collect();
        Self {
            stem,
            items,
            folders,
        }
    }

    /// The items' names where `listed` (names in the list, as in [`Item::row`]) is all there is.
    pub(super) fn names_among<'a>(&self, listed: impl Iterator<Item = &'a str>) -> Vec<String> {
        let folder_of: HashMap<&str, usize> = self
            .items
            .iter()
            .map(|item| (tree::parent(&item.row).unwrap_or_default(), item.folder))
            .collect();
        let mut taken = vec![HashSet::new(); self.folders.len()];
        for row in listed {
            if let Some(&folder) = folder_of.get(tree::parent(row).unwrap_or_default()) {
                taken[folder].insert(tree::leaf(row).to_lowercase());
            }
        }
        self.names(taken)
    }

    /// The items' names worked out from the folders themselves, when something the list doesn't
    /// show has one of the names given in `renames`; `None` when nothing has, or when a folder
    /// can't be listed (what is taken there is then refused as it is renamed). Looks at the new
    /// names only, so a rename that is fine as it is doesn't wait for a big folder to be listed.
    /// Background thread.
    pub(super) fn names_around_unlisted(
        &self,
        fs: &dyn Fs,
        renames: &[(PathBuf, String)],
    ) -> Option<Vec<String>> {
        // Not on a server, a phone or in an archive, where each look is a request of its own.
        if self.folders.iter().any(|folder| off_disk(folder)) {
            return None;
        }
        // An item's own name counts as gone: whether it is by then was worked out already.
        let own: HashSet<(&Path, String)> = self
            .items
            .iter()
            .map(|item| {
                let folder = self.folders[item.folder].as_path();
                (folder, item.own_name().to_lowercase())
            })
            .collect();
        let clash = renames.iter().any(|(path, name)| {
            let folder = path.parent().unwrap_or_else(|| Path::new(""));
            !own.contains(&(folder, name.to_lowercase()))
                && fs.stat(&path.with_file_name(name)).is_ok()
        });
        if !clash {
            return None;
        }
        let taken = self
            .folders
            .iter()
            .map(|folder| {
                fs.read_dir(folder)
                    .ok()?
                    .map(|entry| entry.ok().map(|e| e.name.to_lowercase()))
                    .collect()
            })
            .collect::<Option<Vec<HashSet<String>>>>()?;
        Some(self.names(taken))
    }

    /// The items' names, in order, where each folder holds the names `taken` (lowercase), the
    /// items' own among them.
    fn names(&self, mut taken: Vec<HashSet<String>>) -> Vec<String> {
        let mut alike: HashMap<String, usize> = HashMap::new();
        for item in &self.items {
            *alike.entry(item.ext.to_lowercase()).or_default() += 1;
        }
        let numbered = alike.values().any(|&count| count > 1);
        // The number each extension goes on from: every one before it is given or taken, so none
        // is looked at twice.
        let mut next: HashMap<String, usize> = HashMap::new();
        self.items
            .iter()
            .map(|item| {
                let taken = &mut taken[item.folder];
                taken.remove(&item.own_name().to_lowercase());
                let name = if numbered {
                    let next = next.entry(item.ext.to_lowercase()).or_insert(1);
                    match self.number_of(item).filter(|own| *own < *next) {
                        Some(own) => self.numbered(own, &item.ext),
                        None => loop {
                            let name = self.numbered(*next, &item.ext);
                            *next += 1;
                            if !taken.contains(&name.to_lowercase()) {
                                break name;
                            }
                        },
                    }
                } else {
                    let plain = format!("{}{}", self.stem, item.ext);
                    crate::remote_shell::free_name(&plain, item.is_dir, taken)
                };
                taken.insert(name.to_lowercase());
                name
            })
            .collect()
    }

    fn numbered(&self, number: usize, ext: &str) -> String {
        format!("{} ({number}){ext}", self.stem)
    }

    /// The number the item has now, if it is named as this rename numbers items.
    fn number_of(&self, item: &Item) -> Option<usize> {
        let own = item.own_name().to_lowercase();
        let number: usize = own
            .strip_prefix(&self.stem.to_lowercase())?
            .strip_prefix(" (")?
            .strip_suffix(&item.ext.to_lowercase())?
            .strip_suffix(')')?
            .parse()
            .ok()?;
        // "(01)" and "(+1)" read as 1 too.
        (self.numbered(number, &item.ext).to_lowercase() == own).then_some(number)
    }

    /// What to rename for the items to have `names`: not the ones that have theirs already.
    pub(super) fn renames(&self, names: &[String]) -> Vec<(PathBuf, String)> {
        self.items
            .iter()
            .zip(names)
            .filter(|(item, name)| item.own_name() != name.as_str())
            .map(|(item, name)| (item.path.clone(), name.clone()))
            .collect()
    }

    /// The items in the list once they have `names`: each stays in its folder.
    pub(super) fn rows(&self, names: &[String]) -> Vec<Arc<str>> {
        self.items
            .iter()
            .zip(names)
            .map(|(item, name)| tree::join(tree::parent(&item.row), name))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_core::fake::FakeFs;
    use arke_core::{Entry, EntryKind};

    /// `items` of one folder, by name: one ending in "/" is a folder.
    fn batch(stem: &str, items: &[&str]) -> BatchRename {
        let items = items.iter().map(|item| {
            let name = item.trim_end_matches('/');
            let is_dir = name.len() < item.len();
            let ext = (!is_dir)
                .then(|| Path::new(name).extension())
                .flatten()
                .map_or_default(|e| format!(".{}", e.to_string_lossy()));
            (Arc::<str>::from(name), ext, is_dir)
        });
        BatchRename::new(Path::new("folder"), stem.to_owned(), items)
    }

    /// The names `items` get in a folder that also holds `others`.
    fn named(stem: &str, items: &[&str], others: &[&str]) -> Vec<String> {
        let batch = batch(stem, items);
        let own = items.iter().map(|item| item.trim_end_matches('/'));
        batch.names_among(own.chain(others.iter().copied()))
    }

    /// Checked against File Explorer on Windows 11 (#1173): a.txt, b.docx and c.png renamed to
    /// "x" become x.txt, x.docx and x.png; a.txt, b.docx, c.txt and d.png become x (1).txt,
    /// x (1).docx, x (2).txt and x (1).png.
    #[test]
    fn several_items_are_named_as_file_explorer_names_them() {
        assert_eq!(
            named("x", &["a.txt", "b.docx", "c.png"], &[]),
            ["x.txt", "x.docx", "x.png"]
        );
        assert_eq!(
            named("x", &["a.txt", "b.docx", "c.txt", "d.png"], &[]),
            ["x (1).txt", "x (1).docx", "x (2).txt", "x (1).png"]
        );
        // The same extension in another case, and a folder with a file without one, would clash.
        assert_eq!(
            named("x", &["a.TXT", "b.txt"], &[]),
            ["x (1).TXT", "x (2).txt"]
        );
        assert_eq!(named("x", &["a/", "b"], &[]), ["x (1)", "x (2)"]);
        assert_eq!(named("x", &["a/", "b.jpg"], &[]), ["x", "x.jpg"]);
    }

    /// Checked against File Explorer (#2150): numbers something else has are passed over.
    #[test]
    fn taken_numbers_are_passed_over() {
        assert_eq!(
            named("new", &["a.dat", "b.dat"], &["NEW (1).dat", "new (1).txt"]),
            ["new (2).dat", "new (3).dat"]
        );
        assert_eq!(
            named(
                "new",
                &["a.dat", "b.dat", "c.txt"],
                &["new (2).dat", "new.txt"]
            ),
            ["new (1).dat", "new (3).dat", "new (1).txt"]
        );
    }

    /// Where nothing is numbered, only the item whose name is taken gets a number.
    #[test]
    fn a_taken_plain_name_gets_the_first_free_number() {
        assert_eq!(
            named(
                "new",
                &["a.jpg", "b.png", "c/"],
                &["new.jpg", "new (2).jpg"]
            ),
            ["new (3).jpg", "new.png", "new"]
        );
    }

    /// What the items themselves are called: their own names are free for them, and another's is
    /// taken until it has been renamed.
    #[test]
    fn the_items_own_names_are_theirs_to_keep() {
        // Named the same way again, in whatever order: nothing changes.
        let again = ["new (3).dat", "new (1).dat", "new (2).dat"];
        let same = batch("new", &again);
        let names = same.names_among(again.into_iter());
        assert_eq!(names, again);
        assert!(same.renames(&names).is_empty());
        // "new (1).dat" is still there when "a.dat" is renamed.
        assert_eq!(
            named("new", &["a.dat", "new (1).dat", "b.dat"], &[]),
            ["new (2).dat", "new (1).dat", "new (3).dat"]
        );
        // A gap is filled, and only the case typed changes.
        assert_eq!(
            named("New", &["a.dat", "new (7).dat", "new (01).dat"], &[]),
            ["New (1).dat", "New (2).dat", "New (3).dat"]
        );
    }

    /// Items in folders expanded in the list are numbered with the others, and only what is in
    /// their own folder is in their way.
    #[test]
    fn each_folder_has_its_own_taken_names() {
        let sub = |name: &str| tree::join(Some("sub"), name);
        let batch = BatchRename::new(
            Path::new("folder"),
            "new".to_owned(),
            [
                (Arc::from("a.dat"), ".dat".to_owned(), false),
                (sub("b.dat"), ".dat".to_owned(), false),
            ],
        );
        let taken = sub("new (2).dat");
        let names = batch.names_among(["a.dat", "sub", &*sub("b.dat"), &*taken].into_iter());
        assert_eq!(names, ["new (1).dat", "new (3).dat"]);
        assert_eq!(
            batch.rows(&names),
            [Arc::from("new (1).dat"), sub("new (3).dat")]
        );
        let folder = Path::new("folder");
        assert_eq!(
            batch.renames(&names),
            [
                (folder.join("a.dat"), "new (1).dat".to_owned()),
                (folder.join("sub").join("b.dat"), "new (3).dat".to_owned())
            ]
        );
    }

    /// An item the list leaves out (a hidden one) has a name too: the folder itself is listed
    /// then, and only then.
    #[test]
    fn a_name_the_list_doesnt_show_is_passed_over() {
        let fs = FakeFs::new();
        let entry = |name: &str| Entry::new(name, EntryKind::File, 1, None, 0);
        let folder = std::env::temp_dir().join("arke-batch-names");
        fs.insert_dir(
            &folder,
            vec![entry("a.dat"), entry("b.dat"), entry("new (2).dat")],
        );
        let items =
            ["a.dat", "b.dat"].map(|name| (Arc::<str>::from(name), ".dat".to_owned(), false));
        let batch = |stem: &str| BatchRename::new(&folder, stem.to_owned(), items.clone());
        let listed = ["a.dat", "b.dat"];

        let new = batch("new");
        let names = new.names_among(listed.into_iter());
        assert_eq!(names, ["new (1).dat", "new (2).dat"]);
        assert_eq!(
            new.names_around_unlisted(&*fs, &new.renames(&names))
                .unwrap(),
            ["new (1).dat", "new (3).dat"]
        );
        assert_eq!(fs.listings_of(&folder), 1);

        let other = batch("other");
        let names = other.names_among(listed.into_iter());
        let renames = other.renames(&names);
        assert_eq!(other.names_around_unlisted(&*fs, &renames), None);
        assert_eq!(fs.listings_of(&folder), 1, "nothing in the way: not listed");
    }
}
