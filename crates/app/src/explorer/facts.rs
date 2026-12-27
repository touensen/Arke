// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What an archive says of the items in the folder shown, beyond what any listing has (#515): the
//! packed size and the ratio (the columns a zip has, as in File Explorer), what needs the password
//! (the lock after the name) and how much is in a subfolder (the Size column, without a walk).
//!
//! All of it comes from the index the listing came from ([`arke_core::Fs::archive_facts`]), asked
//! on a background thread once a folder is listed and again when its listing changes. Drawing
//! looks a row up by name. Outside archives nothing is asked or kept.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::archive::{ArchiveKind, Unchangeable, archive_kind};
use arke_core::archive_fs::{FolderFacts, ItemFacts};
use arke_core::archive_path::{ArchivePath, holding_file, in_archive, is_archive_root};
use arke_core::format::format_size_column;
use arke_core::{Entry, EntryKind, Gen, tree};
use gpui::Context;
use rust_i18n::t;

use super::{AppEvent, Explorer, spawn_thread};

/// What an empty folder says to do: drag files in, or press the key that makes a folder, when it
/// has one (it can be changed or cleared in Settings).
pub(crate) fn empty_hint(cx: &gpui::App) -> String {
    match crate::commands::key_now("new_folder", cx) {
        Some(shortcut) => t!("list.empty_hint", shortcut = shortcut).into_owned(),
        None => t!("list.empty_drop").into_owned(),
    }
}

/// What is known of the folder shown and of those expanded in it.
#[derive(Default)]
pub(super) struct Facts {
    /// The folder shown, while it is in an archive.
    dir: Option<PathBuf>,
    /// It is in a zip, which has a packed size for each file.
    zip: bool,
    /// By row name; the folder shown is the empty one.
    folders: HashMap<Arc<str>, Known>,
    /// Goes up whenever something was learned.
    revision: u64,
}

struct Known {
    /// The listing this was last asked for: a changed archive is listed anew. A sort isn't.
    asked: Gen,
    /// `None` until the first answer; an older listing's until the next one.
    facts: Option<Arc<FolderFacts>>,
}

impl Facts {
    /// What the archive says of the row named `row`.
    fn of(&self, row: &str) -> Option<&ItemFacts> {
        let folder = self.folders.get(tree::parent(row).unwrap_or(""))?;
        folder.facts.as_ref()?.items.get(tree::leaf(row))
    }

    /// What the archive says of the folder shown.
    fn here(&self) -> Option<&Arc<FolderFacts>> {
        self.folders.get("")?.facts.as_ref()
    }
}

/// Why the archive `path` is in can't be changed, as far as its path tells. `None` for a zip, and
/// for a path that isn't in an archive.
pub(crate) fn fixed_by_path(path: &Path) -> Option<Unchangeable> {
    if !in_archive(path) {
        return None;
    }
    arke_core::archive_service::fixed_by_name(&ArchivePath::from_path(path)?)
}

/// Whether the archive `place` is in is a zip.
fn in_zip(place: &Path) -> bool {
    let archive = ArchivePath::from_path(place).map(|place| place.archive());
    let name = archive.as_deref().and_then(Path::file_name);
    name.is_some_and(|name| archive_kind(&name.to_string_lossy()) == Some(ArchiveKind::Zip))
}

impl Explorer {
    /// Before each render: asks what the archive says of the folders listed since the last one.
    pub(super) fn sync_archive_facts(&mut self) {
        let Some(model) = self.model.as_ref().filter(|m| in_archive(&m.path)) else {
            if self.facts.dir.is_some() {
                self.facts = Facts::default();
            }
            return;
        };
        if self.facts.dir.as_deref() != Some(model.path.as_path()) {
            self.facts = Facts {
                dir: Some(model.path.clone()),
                zip: in_zip(&model.path),
                ..Facts::default()
            };
        }
        // Folded up: expanded again, it is a new listing that counts from the start.
        let folders = self.facts.folders.keys();
        let folded: Vec<Arc<str>> = folders
            .filter(|name| !name.is_empty() && !self.tree_has(name))
            .cloned()
            .collect();
        let mut wanted: Vec<(Arc<str>, Gen, PathBuf)> = Vec::new();
        let expanded = self.expanded_listings().map(|(name, m)| (&**name, m));
        for (name, listed) in std::iter::once(("", model)).chain(expanded) {
            let asked = self.facts.folders.get(name).map(|known| known.asked);
            if listed.complete && asked != Some(listed.generation) {
                wanted.push((Arc::from(name), listed.generation, listed.path.clone()));
            }
        }
        let dir = model.path.clone();
        for name in folded {
            self.facts.folders.remove(&name);
        }
        if wanted.is_empty() {
            return;
        }
        for (name, asked, _) in &wanted {
            let known = self.facts.folders.entry(Arc::clone(name)).or_insert(Known {
                asked: *asked,
                facts: None,
            });
            known.asked = *asked;
        }
        let fs = Arc::clone(&self.services.fs);
        let tx = self.events_tx.clone();
        spawn_thread("archive-facts", move || {
            for (folder, generation, path) in wanted {
                match fs.archive_facts(&path) {
                    Ok(facts) => {
                        let _ = tx.send(AppEvent::ArchiveFacts {
                            dir: dir.clone(),
                            folder,
                            generation,
                            facts: Arc::new(facts),
                        });
                    }
                    Err(e) => log::info!("no more is known of {}: {e}", path.display()),
                }
            }
        });
    }

    /// The answer for the row `folder` of `dir`, unless it was listed again meanwhile.
    pub(super) fn handle_archive_facts(
        &mut self,
        dir: &Path,
        folder: &str,
        generation: Gen,
        facts: Arc<FolderFacts>,
        cx: &mut Context<Self>,
    ) {
        if self.facts.dir.as_deref() != Some(dir) {
            return;
        }
        let known = self.facts.folders.get_mut(folder);
        if let Some(known) = known.filter(|k| k.asked == generation) {
            known.facts = Some(facts);
            self.facts.revision += 1;
            cx.notify();
        }
    }

    /// Why the archive `path` is in can't be changed: what its path tells, and, of the one shown,
    /// what is in it (a signed zip, or a program with one in it). `None` for any other path.
    pub(crate) fn fixed_archive(&self, path: &Path) -> Option<Unchangeable> {
        if !in_archive(path) {
            return None;
        }
        if let Some(reason) = fixed_by_path(path) {
            return Some(reason);
        }
        let reason = self.facts.here()?.fixed?;
        let shown = self.facts.dir.as_deref()?;
        (holding_file(shown) == holding_file(path)).then_some(reason)
    }

    /// The folder shown is in a zip: its columns show.
    pub(super) const fn zip_columns(&self) -> bool {
        self.facts.zip
    }

    /// What an archive without items to show says instead: its title, and at the top of one whether
    /// there is something Arke leaves out; else, in a zip, how to put something in, as any folder.
    pub(crate) fn empty_archive_texts(&self, cx: &gpui::App) -> (String, Option<String>) {
        let here = self.current_path();
        let fixed = here.is_some_and(|here| self.fixed_archive(here).is_some());
        let fill = (!fixed).then(|| empty_hint(cx));
        if !here.is_some_and(is_archive_root) {
            return (t!("list.empty").into_owned(), fill);
        }
        let left_out = self.facts.here().map(|facts| facts.left_out);
        let hint = left_out
            .filter(|out| out.links + out.unsafe_names > 0)
            .map(|_| t!("list.archive_left_out").into_owned());
        (t!("list.empty_archive").into_owned(), hint.or(fill))
    }

    /// How much is in the folder of the row named `row`, when an archive says so.
    pub(super) fn archived_size(&self, row: &str) -> Option<u64> {
        self.facts.of(row).map(|facts| facts.size)
    }

    /// Which of the rows named `names` need a password to be taken out.
    pub(super) fn locked_flags(&self, names: &[Arc<str>]) -> Vec<bool> {
        if self.facts.dir.is_none() {
            return Vec::new();
        }
        names.iter().map(|name| self.is_locked(name)).collect()
    }

    /// Whether the row `name` needs a password to be taken out of its archive.
    pub(super) fn is_locked(&self, name: &str) -> bool {
        self.facts.dir.is_some() && self.facts.of(name).is_some_and(|facts| facts.encrypted)
    }

    /// Counts the changes of what archives say.
    pub(super) const fn facts_revision(&self) -> u64 {
        self.facts.revision
    }

    /// The "Compressed size" column's text. A folder has one where it has a size.
    pub(super) fn packed_text(&self, entry: &Entry) -> String {
        self.column_facts(entry)
            .and_then(|facts| facts.packed)
            .map_or_default(format_size_column)
    }

    /// The "Ratio" column's text: what compressing saves, as File Explorer has it.
    pub(super) fn ratio_text(&self, entry: &Entry) -> String {
        self.column_facts(entry)
            .and_then(ItemFacts::saved_percent)
            .map_or_default(|percent| format!("{percent}%"))
    }

    fn column_facts(&self, entry: &Entry) -> Option<&ItemFacts> {
        (!entry.is_dir_like() || self.folder_sizes.is_on())
            .then(|| self.facts.of(&entry.name))
            .flatten()
    }

    /// With "Calculate folder sizes" on, the sizes of the subfolders shown are the archive's: the
    /// sort by size has them as it has walked ones.
    pub(super) fn sync_archived_sizes(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.model.as_ref().filter(|m| m.complete) else {
            return;
        };
        let revision = self.facts.revision;
        if revision == 0 || self.folder_sizes.is_from(&model.path, revision) {
            return;
        }
        let sizes = model
            .entries
            .iter()
            .filter(|e| e.kind == EntryKind::Dir)
            .filter_map(|e| Some((Arc::clone(&e.name), self.facts.of(&e.name)?.size)))
            .collect();
        let dir = model.path.clone();
        self.folder_sizes.set_known(dir, sizes, revision);
        self.ensure_sorted(cx);
    }
}
