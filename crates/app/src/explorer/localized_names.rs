// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The localized names of the folders listed (#370), read in the background once a listing is
//! complete: only folders Windows would read a `desktop.ini` for (`localized::may_have_name`),
//! so most folders cost nothing and the list never waits. The names go onto the listing's
//! entries ([`Entry::shown`]), which then sort, filter and jump by them as File Explorer does.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::Entry;
use gpui::{Context, SharedString};

use super::Explorer;

/// Names read for one listing.
#[derive(Default)]
pub(crate) struct LocalizedNames {
    /// The listing they were read for (folder and generation): a refresh reads them again.
    at: Option<(PathBuf, arke_core::Gen)>,
    /// Folder name to the name shown for it.
    names: HashMap<Arc<str>, Arc<str>>,
    /// The `desktop.ini` names read so far for folders by their place, the listed folder's own
    /// included, so the tab, the window title and the path bar name a folder as the list that
    /// showed it did, also after it was entered (#2125). Only folders that have a name of their
    /// own are here: a handful, looked up by leaf name before any path is made a key.
    folders: Vec<Named>,
    /// The folder whose own `desktop.ini` was read last.
    entered: Option<PathBuf>,
}

/// A folder named by its `desktop.ini`.
struct Named {
    leaf: Arc<str>,
    /// Its path key ([`arke_core::path::key`]).
    key: String,
    shown: Arc<str>,
}

impl LocalizedNames {
    /// What reading the `desktop.ini` of the folder `path` gave (`None`: no name of its own, so any
    /// earlier one is dropped). Whether the names changed.
    fn remember(&mut self, path: &Path, shown: Option<Arc<str>>) -> bool {
        let key = arke_core::path::key(path);
        let at = self.folders.iter().position(|n| n.key == key);
        match (at, shown) {
            (Some(i), Some(shown)) => {
                let changed = self.folders[i].shown != shown;
                self.folders[i].shown = shown;
                changed
            }
            (Some(i), None) => {
                self.folders.swap_remove(i);
                true
            }
            (None, Some(shown)) => {
                let Some(leaf) = path.file_name() else {
                    return false;
                };
                self.folders.push(Named {
                    leaf: Arc::from(leaf.to_string_lossy().as_ref()),
                    key,
                    shown,
                });
                true
            }
            (None, None) => false,
        }
    }

    /// The name the `desktop.ini` of the folder `path` gives it, when it was read.
    pub(crate) fn of(&self, path: &Path) -> Option<&str> {
        if self.folders.is_empty() {
            return None;
        }
        let name = path.file_name()?.to_string_lossy();
        // The name is compared first: almost no path passes it, and only those get a key made.
        let candidate = |n: &&Named| {
            n.leaf.eq_ignore_ascii_case(&name)
                || (!n.leaf.is_ascii() && n.leaf.to_lowercase() == name.to_lowercase())
        };
        if !self.folders.iter().any(|n| candidate(&n)) {
            return None;
        }
        let key = arke_core::path::key(path);
        self.folders
            .iter()
            .find(|n| n.key == key)
            .map(|n| &*n.shown)
    }
}

impl Explorer {
    /// Starts reading the localized names of a listing that just completed; once per listing.
    pub(super) fn follow_localized(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.model.as_ref().filter(|m| m.complete) else {
            return;
        };
        // The usual frame: this listing's names are read already. Compared in place, so a frame
        // copies no path.
        if self
            .localized
            .at
            .as_ref()
            .is_some_and(|(path, generation)| {
                *generation == model.generation && *path == model.path
            })
        {
            return;
        }
        let at = (model.path.clone(), model.generation);
        let same_folder = self.localized.at.as_ref().is_some_and(|(p, _)| *p == at.0);
        if !same_folder {
            self.localized.names.clear();
        }
        self.localized.at = Some(at.clone());
        if arke_core::site::off_disk(&at.0) {
            self.localized.names.clear();
            return;
        }
        // The known folders here (Desktop, Downloads...), wherever the user put them, have the
        // name the sidebar gives them whether or not they have a `desktop.ini` (#1820).
        let known: HashMap<Arc<str>, Arc<str>> = self.known.names_in(&at.0).into_iter().collect();
        // A folder that was a known folder's default place and is not any more is an ordinary one,
        // even with the `desktop.ini` Windows left in it.
        let candidates: Vec<Arc<str>> = model
            .entries
            .iter()
            .filter(|e| e.is_dir_like() && crate::localized::may_have_name(e.attributes))
            .filter(|e| !self.known.is_vacated(&at.0.join(&*e.name)))
            .map(|e| Arc::clone(&e.name))
            .collect();
        // The folder itself, once after it is entered (a refresh asks nothing more): its parent
        // may never have been listed, as when it was typed in or restored with the tabs. A known
        // folder has its name already.
        let own = self.localized.entered.as_ref() != Some(&at.0)
            && self.known.name_of(&at.0).is_none()
            && !self.known.is_vacated(&at.0);
        // A refresh of the same folder: the names it had stay on meanwhile.
        self.put_localized_names(cx);
        if candidates.is_empty() && !own {
            if self.localized.names != known {
                self.localized.names = known;
                self.put_localized_names(cx);
            }
            return;
        }
        let (tx, rx) = flume::bounded(1);
        let dir = at.0.clone();
        let fs = Arc::clone(&self.services.fs);
        super::spawn_thread("localized-names", move || {
            let mut found = known;
            // Every folder asked and what it gave, a folder with no name of its own included.
            let mut asked: Vec<(PathBuf, Option<Arc<str>>)> = Vec::new();
            for name in candidates {
                let path = dir.join(&*name);
                let shown: Option<Arc<str>> = crate::localized::read(&*fs, &path)
                    .filter(|shown| *shown != *name)
                    .map(Arc::from);
                if let Some(shown) = &shown {
                    found.insert(name, Arc::clone(shown));
                }
                asked.push((path, shown));
            }
            if own {
                let leaf = dir.file_name().map(|n| n.to_string_lossy().into_owned());
                let shown = crate::localized::read_marked(&*fs, &dir)
                    .filter(|shown| leaf.as_deref() != Some(shown.as_str()))
                    .map(Arc::from);
                asked.push((dir.clone(), shown));
            }
            let _ = tx.send((found, asked));
        });
        cx.spawn(async move |this, cx| {
            let Ok((found, asked)) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.localized.at.as_ref() != Some(&at) {
                    return;
                }
                let mut changed = false;
                if own {
                    this.localized.entered = Some(at.0.clone());
                }
                for (path, shown) in asked {
                    changed |= this.localized.remember(&path, shown);
                }
                if this.localized.names != found {
                    this.localized.names = found;
                    this.put_localized_names(cx);
                }
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Takes the sidebar's places, and the map of known folders made from them (#1820): the names
    /// of the listing are read again, since a folder may have become one.
    pub(crate) fn set_places(&mut self, places: Arc<[crate::shell::Place]>) {
        let known = crate::known_places::KnownMap::of(&places);
        // Places load again for a drive that came or went: that changes no name.
        if *self.known != known {
            self.known = Arc::new(known);
            self.localized.at = None;
        }
        self.places = places;
    }

    /// Puts the names read onto the listing's entries (and takes them off folders that lost
    /// theirs), as a change to the listing: it sorts them in again.
    fn put_localized_names(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.model.as_ref() else {
            return;
        };
        let upserts: Vec<Entry> = model
            .entries
            .iter()
            .filter_map(|e| {
                let want = self.localized.names.get(&e.name).cloned();
                (e.shown != want).then(|| e.with_shown(want))
            })
            .collect();
        if upserts.is_empty() {
            return;
        }
        let generation = model.generation;
        self.apply_folder_delta(
            generation,
            arke_core::Delta {
                upserts,
                removed: Vec::new(),
            },
            cx,
        );
        cx.notify();
    }

    /// A change to the listing keeps the localized names of the folders it brings in again.
    pub(super) fn keep_localized_names(&self, delta: &mut arke_core::Delta) {
        if self.localized.names.is_empty()
            || self.localized.at.as_ref().map(|(p, _)| p) != self.model.as_ref().map(|m| &m.path)
        {
            return;
        }
        for entry in &mut delta.upserts {
            let want = self.localized.names.get(&entry.name).cloned();
            if entry.shown != want {
                *entry = entry.with_shown(want);
            }
        }
    }

    /// Renames the folder `name` (named by its desktop.ini) to `shown` as File Explorer does:
    /// its desktop.ini is rewritten, the folder keeps its own name (#370).
    pub(super) fn rename_shown(&mut self, name: Arc<str>, shown: String, cx: &mut Context<Self>) {
        let Some(dir) = self.current_path().map(|p| p.join(&*name)) else {
            return;
        };
        let (tx, rx) = flume::bounded(1);
        let text = shown.clone();
        let folder = dir.clone();
        super::spawn_thread("rename-shown", move || {
            let _ = tx.send(crate::localized::write_name(&dir, &text));
        });
        cx.spawn(async move |this, cx| {
            let Ok(written) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                match written {
                    Ok(()) => {
                        // The tab and path bar of a pane inside it follow the list.
                        this.localized
                            .remember(&folder, Some(Arc::from(shown.as_str())));
                        this.localized.names.insert(name, Arc::from(shown));
                        this.put_localized_names(cx);
                    }
                    Err(e) => {
                        this.error = Some(
                            rust_i18n::t!("props.rename_failed", error = e.to_string())
                                .into_owned(),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The name an item is shown by: a folder's localized name (#370), otherwise its own
    /// (without the extension unless extensions are shown).
    pub(crate) fn shown_name_of(&self, entry: &Entry) -> SharedString {
        match &entry.shown {
            Some(shown) => SharedString::from(shown.to_string()),
            None => super::view::cells::shown_name(entry, self.display.show_extensions),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name read for a folder is found by its place only: another folder of the same name, in
    /// another place, has none; a folder that no longer gives one loses it.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_name_belongs_to_the_folder_it_was_read_for() {
        let mut names = LocalizedNames::default();
        let here = Path::new(r"E:\Disk\Downloads");
        assert_eq!(names.of(here), None);
        assert!(names.remember(here, Some(Arc::from("Zu Sortieren"))));
        assert!(
            !names.remember(here, Some(Arc::from("Zu Sortieren"))),
            "no change"
        );
        assert_eq!(names.of(here), Some("Zu Sortieren"));
        assert_eq!(
            names.of(Path::new(r"e:\disk\DOWNLOADS")),
            Some("Zu Sortieren")
        );
        assert_eq!(names.of(Path::new(r"C:\Users\me\Downloads")), None);
        assert_eq!(names.of(Path::new(r"E:\Disk")), None);
        assert!(names.remember(here, Some(Arc::from("Eingang"))));
        assert_eq!(names.of(here), Some("Eingang"));
        assert!(names.remember(here, None));
        assert_eq!(names.of(here), None);
        assert!(!names.remember(here, None));
    }
}
