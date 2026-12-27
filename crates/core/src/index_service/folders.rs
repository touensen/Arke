// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What the service answers about a folder from the index while it covers the folder live:
//! sizes (with the skipped folders' totals and what changed in them) and the items under it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::IndexService;
use crate::dirsize::Usage;
use crate::index::{Delta, Index};

/// A count from the index taken apart ([`IndexService::split_count`]).
struct Split {
    /// What the index knows of each child, with its skipped folders' totals that still hold.
    known: Vec<Usage>,
    /// What to walk, each with its group: the children's first, then one per `rewalk`.
    roots: Vec<(PathBuf, usize)>,
    /// Skipped folders that changed since the index counted them, each with its child.
    rewalk: Vec<(PathBuf, usize)>,
}

impl IndexService {
    /// The delta (and with it the index it is over) for `dir`, when the index follows its volume
    /// through the change journal and is caught up (complete and current). `None` otherwise.
    /// Held as it is: the thread recording changes copies it to change it while this is held.
    fn live_index_for(&self, dir: &Path) -> Option<Arc<Delta>> {
        let shared = &self.shared;
        let root = shared
            .opts
            .roots
            .iter()
            .position(|r| crate::path::is_within(dir, r))?;
        let live = shared.journaled.lock().get(root).copied().unwrap_or(false)
            && shared.caught_up.lock().get(root).copied().unwrap_or(false)
            && shared.root_failure(root).is_none();
        if !live {
            return None;
        }
        shared.delta.read().clone()
    }

    /// Everything below `dir` as [`crate::dirsize::usage`] would walk it (totals, categories,
    /// space on disk for `cluster`-byte clusters, and the size of each folder directly inside),
    /// answered from the index in one pass when it covers `dir` live, as
    /// [`Self::child_dir_sizes`] does. The folders it skips (build folders, exclusions) count
    /// with the totals it took from the listing it was built from, so a whole drive needs no
    /// walk of them; those changed since, and the folders the index has no contents for, are
    /// walked and added, other people's profiles too (`profiles`: the service lists them without
    /// contents). Those walks are one parallel pass ([`crate::dirsize::usage_of_many`]), and
    /// `progress` is called with the running total (the index's part plus what is walked so far)
    /// while that goes on. A walk of a skipped folder that changed is kept for the next count,
    /// until it changes again. `None`: not covered, inside one of those profiles, or cancelled;
    /// walk instead. Background threads only.
    pub fn usage_below(
        &self,
        dir: &Path,
        cluster: u64,
        profiles: Option<&crate::dirsize::Profiles>,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(&crate::dirsize::Space),
    ) -> Option<crate::dirsize::Space> {
        if profiles.is_some_and(|p| p.hidden(dir)) {
            return None;
        }
        let delta = self.live_index_for(dir)?;
        let index = Arc::clone(delta.main());
        // Changes numbered so far: a walk of a skipped folder is kept unless it changes after.
        let since = self.shared.skipped.lock().seq;
        let (direct, children) = index.usage_below(dir, Some(&*delta), cluster, cancel)?;
        drop(delta);
        let groups = children.len();
        let Split {
            known,
            roots,
            rewalk,
        } = self.split_count(&children, cluster);
        let index_usage = known.iter().fold(direct, |mut all, usage| {
            all += *usage;
            all
        });
        // What was walked for each child: its group and its changed skipped folders'.
        let per_child = |walked: &[Usage]| {
            let mut out = vec![Usage::default(); groups];
            for (slot, more) in out.iter_mut().zip(walked) {
                *slot += *more;
            }
            for (j, (_, i)) in rewalk.iter().enumerate() {
                if let (Some(slot), Some(more)) = (out.get_mut(*i), walked.get(groups + j)) {
                    *slot += *more;
                }
            }
            out
        };
        let mut report = |walked: &[Usage]| {
            let mut so_far = crate::dirsize::Space {
                usage: index_usage,
                children: Vec::with_capacity(groups),
            };
            for ((child, known), more) in children.iter().zip(&known).zip(per_child(walked)) {
                so_far.usage += more;
                so_far
                    .children
                    .push((dir.join(&child.name), known.bytes + more.bytes));
            }
            progress(&so_far);
        };
        // Nothing to walk: no thread, no report (the caller has the whole answer at once).
        let walked = if roots.is_empty() {
            None
        } else {
            let walked = crate::dirsize::usage_of_many(
                self.shared.fs.as_ref(),
                roots,
                groups + rewalk.len(),
                cluster,
                cancel,
                &mut report,
            );
            Some(walked?)
        };
        if let Some(walked) = &walked
            && !rewalk.is_empty()
        {
            let mut skipped = self.shared.skipped.lock();
            for (j, (path, _)) in rewalk.iter().enumerate() {
                if let Some(usage) = walked.get(groups + j).filter(|u| !u.partial) {
                    skipped.walked(path, since, cluster, *usage);
                }
            }
        }
        let more = walked.as_deref().map(&per_child);
        let mut space = crate::dirsize::Space {
            usage: direct,
            children: Vec::with_capacity(groups),
        };
        for (i, (child, known)) in children.into_iter().zip(known).enumerate() {
            let mut usage = known;
            if let Some(more) = more.as_ref().and_then(|m| m.get(i)) {
                usage += *more;
            }
            space.usage += usage;
            space.children.push((dir.join(&child.name), usage.bytes));
        }
        if let Some(profiles) = profiles
            && let Some(way) = profiles.way_down(dir)
        {
            self.add_hidden_profiles(&index, profiles, &way, cluster, cancel, &mut space)?;
        }
        Some(space)
    }

    /// Splits the children of a count from the index ([`Index::usage_below`]) into what the
    /// index knows of each, with the totals of its skipped folders that still hold, and what to
    /// walk. All of that is walked together in one pass (the walkers stay busy across folders):
    /// the folders the index has no contents for, each in its child's group, then the skipped
    /// ones that changed since, each in a group of its own (also returned, with its child) so
    /// its total can be kept.
    fn split_count(&self, children: &[crate::index::IndexedDirSize], cluster: u64) -> Split {
        let mut known: Vec<Usage> = Vec::with_capacity(children.len());
        let mut roots: Vec<(PathBuf, usize)> = Vec::new();
        let mut rewalk: Vec<(PathBuf, usize)> = Vec::new();
        let skipped = self.shared.skipped.lock();
        for (i, child) in children.iter().enumerate() {
            let mut usage = child.usage;
            for (path, recorded) in &child.skipped {
                match skipped.usage(path, recorded, Some(cluster)) {
                    Some(counted) => usage += counted,
                    None => rewalk.push((path.clone(), i)),
                }
            }
            known.push(usage);
            roots.extend(child.unindexed.iter().map(|path| (path.clone(), i)));
        }
        drop(skipped);
        let groups = children.len();
        roots.extend(
            rewalk
                .iter()
                .enumerate()
                .map(|(j, (path, _))| (path.clone(), groups + j)),
        );
        Split {
            known,
            roots,
            rewalk,
        }
    }

    /// Walks the profile folders below a count (`way`: from it down to the profiles folder) that
    /// the index holds nothing in, as the service lists other people's: what can be read counts
    /// (`Default`), the rest makes it partial, as a walk would. Only for a count of the profiles
    /// folder or above it (a drive), so others pay nothing. `None` when cancelled.
    fn add_hidden_profiles(
        &self,
        index: &Index,
        profiles: &crate::dirsize::Profiles,
        way: &[String],
        cluster: u64,
        cancel: &AtomicBool,
        space: &mut crate::dirsize::Space,
    ) -> Option<()> {
        let fs = self.shared.fs.as_ref();
        let Ok(listed) = fs.read_dir(&profiles.dir) else {
            return Some(());
        };
        let hidden: Vec<PathBuf> = listed
            .filter_map(Result::ok)
            .filter(|e| e.kind == crate::entry::EntryKind::Dir && profiles.hides(&e.name))
            .map(|e| profiles.dir.join(&*e.name))
            .collect();
        if hidden.is_empty() {
            return Some(());
        }
        // In the index with nothing inside: listed without contents. (A folder that is really
        // empty walks to nothing; one built by a walk has its contents and is left alone.)
        for (path, inside) in index.children_of(&hidden, cancel) {
            if !inside.is_empty() {
                continue;
            }
            let walked = crate::dirsize::usage(fs, &path, cluster, cancel, &mut |_| {})?;
            let child = way
                .first()
                .cloned()
                .or_else(|| path.file_name().map(|n| n.to_string_lossy().to_lowercase()));
            if let Some(child) = child
                && let Some(slot) = space.children.iter_mut().find(|(p, _)| {
                    p.file_name()
                        .is_some_and(|n| n.to_string_lossy().to_lowercase() == child)
                })
            {
                slot.1 += walked.usage.bytes;
            }
            space.usage += walked.usage;
        }
        (!cancel.load(Ordering::Relaxed)).then_some(())
    }

    /// Sizes of the subfolders of `dir` (name, size), when the index follows `dir`'s volume
    /// through the change journal and is caught up, so it is complete and current. Folders the
    /// index has no contents for (hidden system folders; build folders and exclusions unless
    /// counted from the listing and unchanged since, see [`Self::usage_below`]) are walked
    /// through `fs` and added, so totals match [`crate::dirsize::dir_size`]. `None`: not covered
    /// (no journal, not caught up, folder not indexed) or cancelled; walk instead. Background
    /// threads only.
    pub fn child_dir_sizes(
        &self,
        dir: &Path,
        cancel: &AtomicBool,
    ) -> Option<Vec<(String, crate::dirsize::DirSize)>> {
        let shared = &self.shared;
        let root = shared
            .opts
            .roots
            .iter()
            .position(|r| crate::path::is_within(dir, r))?;
        let live = shared.journaled.lock().get(root).copied().unwrap_or(false)
            && shared.caught_up.lock().get(root).copied().unwrap_or(false)
            && shared.root_failure(root).is_none();
        if !live {
            return None;
        }
        let delta = shared.delta.read().clone()?;
        let sizes = delta.main().child_dir_sizes(dir, Some(&*delta), cancel)?;
        drop(delta);
        let mut out = Vec::with_capacity(sizes.len());
        for child in sizes {
            let mut size = child.size;
            // Skipped folders: their totals from the listing, or a walk's since they changed.
            let mut walk = child.unindexed;
            {
                let skipped = shared.skipped.lock();
                for (path, recorded) in child.skipped {
                    match skipped.usage(&path, &recorded, None) {
                        Some(counted) => {
                            size.bytes += counted.bytes;
                            size.files += counted.files;
                        }
                        None => walk.push(path),
                    }
                }
            }
            for path in &walk {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                match crate::dirsize::dir_size(shared.fs.as_ref(), path, cancel) {
                    Some(walked) => {
                        size.bytes += walked.bytes;
                        size.files += walked.files;
                        size.partial |= walked.partial;
                    }
                    None => size.partial = true,
                }
            }
            out.push((child.name, size));
        }
        Some(out)
    }

    /// Every item below `dir` this index has, with the changes seen since its build, handed to
    /// `found` as the pass finds them (see [`Index::items_under`]): a search below `dir` can take
    /// these instead of walking it. `None` when the index can't stand in for a walk, before
    /// anything is handed over: not known to be current (only the saved index so far, the watcher
    /// broke or lost events, a rewalk to catch up still running), cut off at the item limit, no
    /// index yet, or `dir` not covered or on a root the build couldn't list. Also `None` when cancelled or when `found` breaks. Visits
    /// just `dir`'s subtree (the index's children table), so a small folder costs little.
    pub fn items_under(
        &self,
        dir: &Path,
        show_hidden: bool,
        cancel: &AtomicBool,
        found: &mut crate::index::ItemSink<'_>,
    ) -> Option<crate::index::IndexedTree> {
        let shared = &self.shared;
        if shared.opts.passive || !shared.is_current() || shared.is_left_out(dir) {
            return None;
        }
        let delta = shared.delta.read().clone()?;
        let index = delta.main();
        // Folders past the limit were never listed: they'd look empty. Without its children
        // table, going over the whole index could take longer than walking a small folder.
        if shared.opts.max_items.is_some_and(|max| index.len() >= max) || !index.has_children() {
            return None;
        }
        // Each item it holds as it is now comes with the index ([`crate::index::TreeItem::kept`]):
        // a search keeps the index and the items' ids, not the items.
        index.items_under_kept(dir, Some(&*delta), show_hidden, cancel, found)
    }
}
