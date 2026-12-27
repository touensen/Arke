// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Properties of an archive opened as a folder and of what is in it (#515): what its index says.
//! There is nothing here to change, and nothing is unpacked: no picture, no checksum of the
//! content, no attributes. The archive as a file has the usual window, from the folder it is in.

use std::collections::HashMap;
use std::collections::hash_map::Entry as MapEntry;
use std::path::{Path, PathBuf};

use arke_core::archive::{Unchangeable, zip_method_name};
use arke_core::archive_fs::{FolderFacts, ItemFacts};
use arke_core::archive_path::ArchivePath;
use arke_core::dirsize::{Space, Usage};
use rust_i18n::t;

use super::{InfoRow, Loaded, Properties, Row};
use crate::explorer::Services;

/// What an archive says of the items shown, as one.
pub(super) struct Archived {
    facts: ItemFacts,
    /// The archive itself is shown: why it can't be changed, if it can't.
    fixed: Option<Unchangeable>,
}

/// What the archive says of `item`. `folders` keeps each folder's answer for the next item.
fn facts_of(
    services: &Services,
    item: &Path,
    folders: &mut HashMap<PathBuf, FolderFacts>,
) -> Option<(ItemFacts, Option<Unchangeable>)> {
    let place = ArchivePath::from_path(item)?;
    if place.is_root() {
        let archive = services.fs.archive_facts(item).ok()?;
        return Some((archive.folder, archive.fixed));
    }
    let folder = match folders.entry(place.parent()) {
        MapEntry::Occupied(known) => known.into_mut(),
        MapEntry::Vacant(free) => {
            let facts = services.fs.archive_facts(free.key()).ok()?;
            free.insert(facts)
        }
    };
    let facts = folder.items.get(&*place.name())?;
    Some((*facts, None))
}

/// Reads what the window shows about `targets`, which are in archives. Background thread.
pub(super) fn read_archived(services: &Services, targets: &[(PathBuf, bool)]) -> (Loaded, Space) {
    let mut loaded = Loaded::default();
    let mut space = Space::default();
    let mut folders = HashMap::new();
    let mut sum = ItemFacts {
        packed: Some(0),
        ..ItemFacts::default()
    };
    let mut fixed = None;
    for (path, _) in targets {
        let entry = match services.fs.stat(path) {
            Ok(entry) => entry,
            Err(err) => {
                log::info!("properties: cannot read {}: {err}", path.display());
                loaded.unreadable += 1;
                continue;
            }
        };
        let is_file = !entry.is_dir_like();
        let (facts, why) = facts_of(services, path, &mut folders).unwrap_or_else(|| {
            // Only what the listing has.
            let facts = ItemFacts {
                size: entry.size,
                ..ItemFacts::default()
            };
            (facts, None)
        });
        fixed = fixed.or(why);
        let packed = sum.packed.zip(facts.packed).map(|(a, b)| a + b);
        sum = ItemFacts {
            size: sum.size + facts.size,
            packed,
            encrypted: sum.encrypted || facts.encrypted,
            ..facts
        };
        space.usage += Usage {
            bytes: facts.size,
            files: facts.files + u64::from(is_file),
            folders: facts.dirs,
            ..Usage::default()
        };
        loaded.rows.push(Row {
            path: path.clone(),
            entry,
        });
    }
    loaded.archived = Some(Archived { facts: sum, fixed });
    (loaded, space)
}

impl Properties {
    /// What is shown is an archive or in one.
    pub(super) fn is_archived(&self) -> bool {
        self.loaded.as_ref().is_some_and(|l| l.archived.is_some())
    }

    /// The General card's rows only items in an archive have, after the size.
    pub(super) fn archived_rows(&self) -> Vec<InfoRow> {
        let Some(archived) = self.loaded.as_ref().and_then(|l| l.archived.as_ref()) else {
            return Vec::new();
        };
        let facts = &archived.facts;
        let mut out = Vec::new();
        if let Some(packed) = facts.packed {
            let text = Self::size_text(packed);
            out.push(InfoRow::plain("props-packed", t!("col.packed"), text));
        }
        if let Some(percent) = facts.saved_percent() {
            let text = format!("{percent}%");
            out.push(InfoRow::plain("props-ratio", t!("col.ratio"), text));
        }
        // Of several items, each has its own.
        if self.single().is_some_and(|row| !row.entry.is_dir_like()) {
            if let Some(method) = facts.method {
                let name = zip_method_name(method);
                out.push(InfoRow::plain("props-method", t!("props.method"), name));
            }
            if let Some(crc) = facts.crc32 {
                out.push(InfoRow::plain("props-crc", "CRC-32", format!("{crc:08X}")));
            }
        }
        if facts.encrypted {
            let text = t!("archive.locked").into_owned();
            out.push(InfoRow::plain("props-locked", "", text));
        }
        if let Some(why) = &archived.fixed {
            out.push(InfoRow::plain("props-fixed", "", why.to_string()));
        }
        out
    }
}
