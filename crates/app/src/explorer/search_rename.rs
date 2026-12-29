// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Renaming in search results (#2295). The box and the rename itself are the list's (`ops/rename.rs`),
//! with the hits' paths below the search root as the rows' names, as the rows of expanded folders
//! have theirs.
//!
//! A hit renamed in Arke stays where it is in the results, also when its new name no longer
//! matches: it would seem to be lost otherwise. It stays until something else is searched for,
//! however often the results come again meanwhile. Undoing the rename gives it its name back.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::{Entry, SearchHit, SearchResults};
use gpui::Context;

use super::Explorer;
use crate::workspace::Renames;

/// A hit renamed since what is searched for was typed.
pub(super) struct RenamedHit {
    hit: Arc<SearchHit>,
    /// Where it was among the hits, in relevance order.
    place: usize,
    /// It was among the similar ones, at the end.
    similar: bool,
}

/// `hit` (below `root`) as `renames` leave it; `None` when it was not renamed.
fn renamed(root: &Path, hit: &SearchHit, renames: &Renames) -> Option<SearchHit> {
    let now = renames.rebased(&root.join(&*hit.rel))?;
    let rel = now.strip_prefix(root).ok()?.to_string_lossy();
    Some(SearchHit {
        rel: Arc::from(rel.as_ref()),
        entry: hit.entry.renamed(&now.file_name()?.to_string_lossy()),
        snippet: hit.snippet.clone(),
    })
}

impl Explorer {
    /// The rows a rename is about, each named as [`super::ops::Renaming::name`] has it. `level`:
    /// see [`super::ops::Renaming::level`].
    pub(super) fn rename_rows(&mut self, level: Option<&Path>) -> Option<Arc<Vec<Entry>>> {
        if let Some(dir) = level {
            self.level_model(dir)
                .map(|model| Arc::clone(&model.entries))
        } else if self.search.mode {
            self.search_keys()
        } else {
            self.view()
        }
    }

    /// The folder those names start from: the top of the search in its results, which is nothing
    /// for "this PC", whose hits have whole paths.
    pub(super) fn rename_root(&self, level: Option<&Path>) -> Option<PathBuf> {
        if let Some(dir) = level {
            Some(dir.to_path_buf())
        } else if self.search.mode {
            self.search
                .results
                .as_ref()
                .map(|results| results.root.clone())
        } else {
            self.current_path().map(Path::to_path_buf)
        }
    }

    /// The hit the keyboard is on, and all the selected ones when it is one of several.
    pub(super) fn hits_to_rename(&mut self) -> Option<(Arc<str>, Vec<Arc<str>>)> {
        let keys = self.search_keys()?;
        let pick = &self.search_pick;
        let hit = match self.search.cursor {
            Some(ix) => keys.get(ix),
            // Everything was selected before any hit was gone to (#2837).
            None if pick.picked => keys.iter().find(|e| pick.selection.contains(&e.name)),
            None => None,
        };
        let name = Arc::clone(&hit?.name);
        let several = pick.picked && pick.selection.len() > 1 && pick.selection.contains(&name);
        let batch = if several {
            keys.iter()
                .map(|entry| &entry.name)
                .filter(|name| pick.selection.contains(name))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        Some((name, batch))
    }

    /// Items were renamed in Arke (`pairs`: old path, new path): the hits that are them, or in
    /// them, go on under their new names where they are, and so does the item picked in a level
    /// of the column view.
    pub(crate) fn follow_renamed_hits(
        &mut self,
        renames: &Renames,
        pairs: &[(PathBuf, PathBuf)],
        cx: &mut Context<Self>,
    ) {
        self.level_pick_follow(renames);
        let Some(results) = self.search.results.as_ref().filter(|_| self.search.mode) else {
            return;
        };
        let root = results.root.clone();
        let order = self
            .search
            .relevance
            .clone()
            .unwrap_or_else(|| Arc::clone(&results.hits));
        let exact = order.len().saturating_sub(results.similar);
        // What the walk or the index still lists under an old name isn't there any more.
        let key = arke_core::path::key;
        let taken: HashSet<String> = pairs.iter().map(|(_, to)| key(to)).collect();
        let left: Vec<PathBuf> = pairs
            .iter()
            .map(|(from, _)| from.clone())
            .filter(|from| !taken.contains(&key(from)))
            .collect();
        self.search.gone.retain(|gone| !taken.contains(&key(gone)));
        self.search.gone.extend(left.iter().cloned());
        self.pc_query.leave_out(&left);
        // The walk doesn't have the new names: the next query starts it afresh.
        self.search.stale = true;

        let mut now: HashMap<Arc<str>, Arc<SearchHit>> = HashMap::new();
        for (place, hit) in order.iter().enumerate() {
            let Some(hit_now) = renamed(&root, hit, renames) else {
                continue;
            };
            let hit_now = Arc::new(hit_now);
            now.insert(Arc::clone(&hit.rel), Arc::clone(&hit_now));
            let known = self
                .search
                .renamed
                .iter_mut()
                .find(|known| known.hit.rel == hit.rel);
            match known {
                Some(known) => known.hit = hit_now,
                None => self.search.renamed.push(RenamedHit {
                    hit: hit_now,
                    place,
                    similar: place >= exact,
                }),
            }
        }
        if now.is_empty() {
            return;
        }
        let name_now = |name: &Arc<str>| {
            now.get(name)
                .map_or_else(|| Arc::clone(name), |hit| Arc::clone(&hit.rel))
        };
        let hits_now = |hits: &[Arc<SearchHit>]| {
            let hits = hits
                .iter()
                .map(|hit| Arc::clone(now.get(&hit.rel).unwrap_or(hit)));
            Arc::new(hits.collect::<Vec<_>>())
        };
        if let Some(results) = self.search.results.as_mut() {
            results.hits = hits_now(&results.hits);
        }
        if let Some(relevance) = self.search.relevance.as_mut() {
            *relevance = hits_now(relevance);
        }
        if self.search_pick.picked {
            let names: Vec<_> = self.search_pick.selection.names().map(name_now).collect();
            let cursor = self.search_hit(self.search.cursor);
            let selection = &mut self.search_pick.selection;
            selection.select_names(names);
            selection.set_cursor_name(cursor.map(|hit| Arc::clone(&hit.rel)));
        }
        // One being renamed next, in a folder that just was.
        if let Some(renaming) = self.renaming.as_mut() {
            renaming.name = name_now(&renaming.name);
            for name in &mut renaming.batch {
                *name = name_now(name);
            }
        }
        self.pc_results_listed();
        cx.notify();
    }

    /// `results` with the hits renamed here that they no longer have, each where it was.
    pub(super) fn with_renamed(&self, mut results: SearchResults) -> SearchResults {
        if self.search.renamed.is_empty() {
            return results;
        }
        let listed: HashSet<&str> = results.hits.iter().map(|hit| &*hit.rel).collect();
        let mut missing: Vec<&RenamedHit> = self
            .search
            .renamed
            .iter()
            .filter(|renamed| {
                !listed.contains(&*renamed.hit.rel) && !self.hit_gone(&results.root, &renamed.hit)
            })
            .collect();
        if missing.is_empty() {
            return results;
        }
        missing.sort_by_key(|renamed| renamed.place);
        let mut hits = results.hits.to_vec();
        for renamed in missing {
            let exact = hits.len().saturating_sub(results.similar);
            let place = if renamed.similar {
                results.similar += 1;
                renamed.place.clamp(exact, hits.len())
            } else {
                renamed.place.min(exact)
            };
            hits.insert(place, Arc::clone(&renamed.hit));
            results.matched = results.matched.saturating_add(1);
        }
        results.hits = Arc::new(hits);
        results
    }
}
