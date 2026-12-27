// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The groups the listed favorites can be put in (#1272, #1026).
//!
//! `Settings::pinned` stays the one ordered list of all of them, which older versions read: the
//! ones in no group first, then each group's, together and in the groups' order. A group knows its
//! members by path, in the order they have in that list. [`Settings::take_row`] and
//! [`Settings::insert_row`] keep the two in step; whatever changes either in another way calls
//! [`Settings::tidy_favorite_groups`] after.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{PinSlot, Settings};
use crate::key_reorder::KeyMove;

/// A group of favorites, a block of its own under the ungrouped ones.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct FavoriteGroup {
    /// Its title. No other group has it, in any case: a group is found by its name.
    pub(crate) name: String,
    /// Folded to its title.
    pub(crate) collapsed: bool,
    pub(crate) items: Vec<PathBuf>,
}

/// A group taken apart ([`Settings::remove_favorite_group`]): what Undo puts back.
pub(crate) struct RemovedGroup {
    at: usize,
    group: FavoriteGroup,
}

impl PinSlot {
    /// The group the slot is in.
    pub(crate) const fn group(self) -> Option<usize> {
        match self {
            Self::Group { group, .. } => Some(group),
            Self::Tile(_) | Self::List(_) => None,
        }
    }

    /// The slot right after this one.
    pub(crate) const fn after(self) -> Self {
        match self {
            Self::Tile(at) => Self::Tile(at + 1),
            Self::List(at) => Self::List(at + 1),
            Self::Group { group, at } => Self::Group { group, at: at + 1 },
        }
    }
}

/// Whether two groups' names are the same one.
fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

impl Settings {
    /// Brings the groups and `pinned` in step: members no longer listed leave their group, a
    /// favorite is in one group only, and the list has the ungrouped ones first and then each
    /// group's, all in the order they had.
    pub(crate) fn tidy_favorite_groups(&mut self) {
        if self.favorite_groups.is_empty() {
            return;
        }
        let mut member: HashMap<PathBuf, usize> = HashMap::new();
        for (ix, group) in self.favorite_groups.iter_mut().enumerate() {
            for path in group.items.drain(..) {
                member.entry(path).or_insert(ix);
            }
        }
        // `None`, in no group, sorts first.
        self.pinned
            .sort_by_key(|path| member.get(path.as_path()).copied());
        for path in &self.pinned {
            if let Some(&ix) = member.get(path.as_path()) {
                self.favorite_groups[ix].items.push(path.clone());
            }
        }
    }

    /// The groups of a file just read: brought in step with its favorites, which a version without
    /// groups may have changed, and each with a name of its own.
    pub(super) fn check_favorite_groups(&mut self) {
        for mut group in std::mem::take(&mut self.favorite_groups) {
            group.name = self.free_group_name(&group.name, None);
            self.favorite_groups.push(group);
        }
        self.tidy_favorite_groups();
    }

    /// How many listed favorites are in no group: the first ones of `pinned`.
    pub(crate) fn ungrouped(&self) -> usize {
        let grouped: usize = self.favorite_groups.iter().map(|g| g.items.len()).sum();
        self.pinned.len().saturating_sub(grouped)
    }

    /// The row of `pinned` that `group`'s favorites start at.
    pub(crate) fn group_start(&self, group: usize) -> usize {
        let before = self.favorite_groups.iter().take(group);
        self.ungrouped() + before.map(|g| g.items.len()).sum::<usize>()
    }

    /// The slot of row `ix` of `pinned`, in the group it is in; `after`: the one behind it.
    pub(crate) fn row_slot(&self, ix: usize, after: bool) -> PinSlot {
        let step = usize::from(after);
        let mut start = self.ungrouped();
        if ix >= start {
            for (group, items) in self.favorite_groups.iter().map(|g| &g.items).enumerate() {
                if ix < start + items.len() {
                    let at = ix - start + step;
                    return PinSlot::Group { group, at };
                }
                start += items.len();
            }
        }
        PinSlot::List(ix + step)
    }

    /// Where the favorite at `path` is in the list, if it is.
    pub(crate) fn listed_slot(&self, path: &Path) -> Option<PinSlot> {
        let ix = self.pinned.iter().position(|p| p == path)?;
        Some(self.row_slot(ix, false))
    }

    /// Whether the favorite at `path` is where moving it to `slot`, in the list, would put it.
    pub(crate) fn is_at(&self, path: &Path, slot: PinSlot) -> bool {
        match (self.listed_slot(path), slot) {
            (Some(PinSlot::List(is)), PinSlot::List(at)) => is == at.min(self.ungrouped() - 1),
            (Some(PinSlot::Group { group, at: is }), PinSlot::Group { group: to, at }) => {
                group == to && is == at.min(self.favorite_groups[group].items.len() - 1)
            }
            _ => false,
        }
    }

    /// How many favorites are in the same part of the list as `slot`: its group, or the ones in
    /// none.
    pub(crate) fn beside(&self, slot: PinSlot) -> usize {
        match slot.group() {
            Some(group) => self.favorite_groups.get(group).map_or(0, |g| g.items.len()),
            None => self.ungrouped(),
        }
    }

    /// Where the keyboard moves the listed favorite at `slot`: within its group or among the
    /// ungrouped ones, and past the end of those into the open group next to them, or back to the
    /// ungrouped ones. `None` when it stays.
    pub(crate) fn key_slot(&self, slot: PinSlot, to: KeyMove) -> Option<PinSlot> {
        let (group, at) = match slot {
            PinSlot::Tile(_) => return None,
            PinSlot::List(at) => (None, at),
            PinSlot::Group { group, at } => (Some(group), at),
        };
        let slot = |group: Option<usize>, at| match group {
            Some(group) => PinSlot::Group { group, at },
            None => PinSlot::List(at),
        };
        if let Some(at) = crate::key_reorder::target(at, self.beside(slot(group, at)), to) {
            return Some(slot(group, at));
        }
        let open = |ix: &usize| !self.favorite_groups[*ix].collapsed;
        match to {
            KeyMove::Earlier | KeyMove::Above => {
                Some(slot((0..group?).rev().find(open), usize::MAX))
            }
            KeyMove::Later | KeyMove::Below => {
                let next = group.map_or(0, |group| group + 1);
                let next = (next..self.favorite_groups.len()).find(open)?;
                Some(slot(Some(next), 0))
            }
            KeyMove::First | KeyMove::Last => None,
        }
    }

    /// The group the favorite at `path` is in.
    pub(crate) fn favorite_group(&self, path: &Path) -> Option<&FavoriteGroup> {
        self.favorite_groups
            .iter()
            .find(|g| g.items.iter().any(|p| p == path))
    }

    /// Takes the favorite at `path` out of the list and its group. Where it was.
    pub(super) fn take_row(&mut self, path: &Path) -> Option<PinSlot> {
        let slot = self.listed_slot(path)?;
        self.pinned.retain(|p| p != path);
        for group in &mut self.favorite_groups {
            group.items.retain(|p| p != path);
        }
        Some(slot)
    }

    /// Puts `path`, which isn't in the list, in at `slot`: past the end of the ungrouped ones or
    /// of the group means last there, and a group that is gone means none. Returns where it went.
    pub(super) fn insert_row(&mut self, path: PathBuf, slot: PinSlot) -> PinSlot {
        if let PinSlot::Group { group, at } = slot
            && group < self.favorite_groups.len()
        {
            let start = self.group_start(group);
            let items = &mut self.favorite_groups[group].items;
            let at = at.min(items.len());
            items.insert(at, path.clone());
            self.pinned
                .insert((start + at).min(self.pinned.len()), path);
            return PinSlot::Group { group, at };
        }
        let end = self.ungrouped();
        let at = match slot {
            PinSlot::List(at) => at.min(end),
            PinSlot::Tile(_) | PinSlot::Group { .. } => end,
        };
        self.pinned.insert(at, path);
        PinSlot::List(at)
    }

    /// Lists a new favorite, `path`: the last of the ungrouped ones.
    pub(crate) fn add_row(&mut self, path: &Path) {
        self.insert_row(path.to_path_buf(), PinSlot::List(usize::MAX));
    }

    /// The place of the group called `name` among the groups.
    pub(crate) fn group_named(&self, name: &str) -> Option<usize> {
        self.favorite_groups
            .iter()
            .position(|g| same_name(&g.name, name))
    }

    /// The place of the group that was `was` before the favorite at `path` was taken out: by its
    /// name, or by the others in it when it has another name now.
    pub(super) fn group_without(&self, was: &FavoriteGroup, path: &Path) -> Option<usize> {
        self.group_named(&was.name).or_else(|| {
            let others: Vec<_> = was.items.iter().filter(|p| *p != path).collect();
            let mut groups = self.favorite_groups.iter();
            groups.position(|g| !others.is_empty() && g.items.iter().eq(others.iter().copied()))
        })
    }

    /// `name`, or with the first number that makes it one no group has (`Work 2`). `but`: a group
    /// that may have it, the one being renamed.
    pub(crate) fn free_group_name(&self, name: &str, but: Option<usize>) -> String {
        let taken = |name: &str| {
            let mut others = self.favorite_groups.iter().enumerate();
            others.any(|(ix, g)| Some(ix) != but && same_name(&g.name, name))
        };
        if !taken(name) {
            return name.to_owned();
        }
        // One of these is free: they are one more than the groups.
        (2..=self.favorite_groups.len() + 2)
            .map(|n| format!("{name} {n}"))
            .find(|name| !taken(name))
            .unwrap_or_default()
    }

    /// Makes a group called `name`, the last one, with the favorite at `path` in it: a tile leaves
    /// the tiles. Returns the name it got ([`Self::free_group_name`]).
    pub(crate) fn add_favorite_group(
        &mut self,
        name: &str,
        path: &Path,
        places: &[crate::shell::Place],
    ) -> String {
        let name = self.free_group_name(name, None);
        let group = self.favorite_groups.len();
        self.favorite_groups.push(FavoriteGroup {
            name: name.clone(),
            ..FavoriteGroup::default()
        });
        self.insert_pin(path, PinSlot::Group { group, at: 0 }, places);
        name
    }

    /// Moves the favorite at `path` to the end of the group called `group`, or of the ungrouped
    /// ones. One that is there already stays put.
    pub(crate) fn move_to_group(
        &mut self,
        path: &Path,
        group: Option<&str>,
        places: &[crate::shell::Place],
    ) {
        let to = match group {
            Some(name) => match self.group_named(name) {
                Some(ix) => Some(ix),
                // Gone meanwhile, in another window.
                None => return,
            },
            None => None,
        };
        if self.listed_slot(path).is_some_and(|at| at.group() == to) {
            return;
        }
        let slot = to.map_or(PinSlot::List(usize::MAX), |group| PinSlot::Group {
            group,
            at: usize::MAX,
        });
        self.insert_pin(path, slot, places);
    }

    /// Gives the group called `name` a new one; empty keeps the one it has. A name another group
    /// has gets a number. Returns the name it has now, if there is such a group.
    pub(crate) fn rename_favorite_group(&mut self, name: &str, new: &str) -> Option<String> {
        let ix = self.group_named(name)?;
        let new = crate::place_names::clean_name(new);
        if !new.is_empty() {
            self.favorite_groups[ix].name = self.free_group_name(&new, Some(ix));
        }
        Some(self.favorite_groups[ix].name.clone())
    }

    /// Folds the group called `name` to its title, or opens it.
    pub(crate) fn toggle_favorite_group(&mut self, name: &str) {
        if let Some(ix) = self.group_named(name) {
            let group = &mut self.favorite_groups[ix];
            group.collapsed = !group.collapsed;
        }
    }

    /// Moves the group called `name` to place `to` among the groups, its favorites with it.
    pub(crate) fn move_favorite_group(&mut self, name: &str, to: usize) {
        let Some(from) = self.group_named(name) else {
            return;
        };
        let group = self.favorite_groups.remove(from);
        let to = to.min(self.favorite_groups.len());
        self.favorite_groups.insert(to, group);
        self.tidy_favorite_groups();
    }

    /// Takes the group called `name` apart: its favorites stay, at the end of the ungrouped ones.
    /// Returns what [`Self::put_back_favorite_group`] puts back.
    pub(crate) fn remove_favorite_group(&mut self, name: &str) -> Option<RemovedGroup> {
        let at = self.group_named(name)?;
        let group = self.favorite_groups.remove(at);
        self.tidy_favorite_groups();
        Some(RemovedGroup { at, group })
    }

    /// Undoes [`Self::remove_favorite_group`]. A favorite put into another group since stays
    /// there.
    pub(crate) fn put_back_favorite_group(&mut self, removed: &RemovedGroup) {
        let mut group = removed.group.clone();
        group.items.retain(|p| self.favorite_group(p).is_none());
        group.name = self.free_group_name(&group.name, None);
        let at = removed.at.min(self.favorite_groups.len());
        self.favorite_groups.insert(at, group);
        self.tidy_favorite_groups();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(name: &str) -> PathBuf {
        PathBuf::from(format!(r"C:\{name}"))
    }

    fn paths(names: &str) -> Vec<PathBuf> {
        names.split_whitespace().map(p).collect()
    }

    /// `a b` ungrouped, `c d` in "Work" and `e` in "Home".
    fn grouped() -> Settings {
        let group = |name: &str, items| FavoriteGroup {
            name: name.to_owned(),
            items: paths(items),
            ..FavoriteGroup::default()
        };
        Settings {
            favorites: Some(Vec::new()),
            pinned: paths("a b c d e"),
            favorite_groups: vec![group("Work", "c d"), group("Home", "e")],
            ..Settings::default()
        }
    }

    fn items(s: &Settings, group: usize) -> Vec<PathBuf> {
        s.favorite_groups[group].items.clone()
    }

    #[test]
    fn the_list_has_the_ungrouped_ones_first_and_then_each_groups() {
        let mut s = grouped();
        // As a version without groups may leave the file: another order, one gone, one new.
        s.pinned = paths("e d a new c");
        s.favorite_groups[1].items = paths("e d gone");
        s.check_favorite_groups();
        assert_eq!(s.pinned, paths("a new d c e"));
        assert_eq!(items(&s, 0), paths("d c"), "the first group that has it");
        assert_eq!(items(&s, 1), paths("e"));
        assert_eq!(s.ungrouped(), 2);
        assert_eq!(s.group_start(1), 4);
    }

    #[test]
    fn a_row_knows_its_slot() {
        let s = grouped();
        assert_eq!(s.row_slot(1, false), PinSlot::List(1));
        assert_eq!(s.row_slot(1, true), PinSlot::List(2));
        assert_eq!(s.row_slot(2, false), PinSlot::Group { group: 0, at: 0 });
        assert_eq!(s.row_slot(3, true), PinSlot::Group { group: 0, at: 2 });
        assert_eq!(s.row_slot(4, false), PinSlot::Group { group: 1, at: 0 });
        // Without groups a row is a place in the list, as ever.
        let plain = Settings {
            pinned: paths("a b"),
            ..Settings::default()
        };
        assert_eq!(plain.row_slot(1, true), PinSlot::List(2));
        assert_eq!(plain.row_slot(5, false), PinSlot::List(5));
        // Past the end is the last place, in a group as among the others.
        let last = PinSlot::Group {
            group: 0,
            at: usize::MAX,
        };
        assert!(s.is_at(&p("d"), last) && !s.is_at(&p("c"), last));
        assert!(s.is_at(&p("b"), PinSlot::List(4)) && !s.is_at(&p("e"), PinSlot::List(4)));
    }

    #[test]
    fn the_keyboard_goes_on_into_the_open_group_beside() {
        let mut s = grouped();
        let in_group = |group, at| PinSlot::Group { group, at };
        let (up, down) = (KeyMove::Earlier, KeyMove::Later);
        assert_eq!(s.key_slot(PinSlot::List(0), down), Some(PinSlot::List(1)));
        assert_eq!(s.key_slot(PinSlot::List(1), down), Some(in_group(0, 0)));
        assert_eq!(s.key_slot(in_group(0, 1), down), Some(in_group(1, 0)));
        assert_eq!(s.key_slot(in_group(1, 0), down), None, "the very last");
        let back = Some(in_group(0, usize::MAX));
        assert_eq!(s.key_slot(in_group(1, 0), up), back);
        let back = Some(PinSlot::List(usize::MAX));
        assert_eq!(s.key_slot(in_group(0, 0), up), back);
        assert_eq!(s.key_slot(PinSlot::List(0), up), None);
        // Home and End stay in the group; a collapsed one is passed by.
        assert_eq!(s.key_slot(in_group(0, 1), KeyMove::Last), None);
        assert_eq!(
            s.key_slot(in_group(0, 1), KeyMove::First),
            Some(in_group(0, 0))
        );
        s.toggle_favorite_group("Work");
        assert_eq!(s.key_slot(PinSlot::List(1), down), Some(in_group(1, 0)));
        assert_eq!(s.key_slot(in_group(1, 0), up), back);
    }

    #[test]
    fn favorites_move_in_between_and_out_of_groups() {
        let mut s = grouped();
        s.place_pin(&p("a"), PinSlot::Group { group: 0, at: 1 }, &[]);
        assert_eq!(s.pinned, paths("b c a d e"));
        assert_eq!(items(&s, 0), paths("c a d"));
        // The end of the ungrouped ones, however far the slot says.
        s.place_pin(&p("e"), PinSlot::List(usize::MAX), &[]);
        assert_eq!(s.pinned, paths("b e c a d"));
        assert!(items(&s, 1).is_empty());
        // Within its group, counted with it still there.
        let slot = PinSlot::Group { group: 0, at: 3 };
        let landed = s.insert_pin(&p("c"), slot, &[]);
        assert_eq!(landed, PinSlot::Group { group: 0, at: 2 });
        assert_eq!(items(&s, 0), paths("a d c"));
        // New ones join the ungrouped ones, not the last group.
        s.pin(&p("n"), &[]);
        s.pin_file(&p("f.txt"));
        assert_eq!(s.pinned, paths("b e n f.txt a d c"));
        s.unpin(&p("d"), &[]);
        assert_eq!(items(&s, 0), paths("a c"));
        s.insert_pins(&[(p("x"), true), (p("y.txt"), false)], slot, &[]);
        assert_eq!(items(&s, 0), paths("a c x y.txt"));
        assert!(s.is_favorite_file(&p("y.txt")));
    }

    #[test]
    fn a_tile_leaves_the_tiles_for_a_group() {
        let mut s = grouped();
        s.favorites = Some(paths("t u"));
        assert_eq!(s.add_favorite_group("work", &p("t"), &[]), "work 2");
        assert_eq!(s.favorites, Some(paths("u")));
        assert_eq!(items(&s, 2), paths("t"));
        s.move_to_group(&p("u"), Some("Home"), &[]);
        assert_eq!(items(&s, 1), paths("e u"));
        s.move_to_group(&p("e"), Some("Home"), &[]);
        assert_eq!(items(&s, 1), paths("e u"), "already there: it stays put");
        s.move_to_group(&p("e"), None, &[]);
        assert_eq!(s.pinned, paths("a b e c d u t"));
        assert!(s.move_to_tiles(&p("c"), &[]));
        assert_eq!(items(&s, 0), paths("d"));
    }

    #[test]
    fn full_tiles_put_none_in_a_group() {
        let mut s = grouped();
        let tiles: Vec<PathBuf> = (0..super::super::FAVORITES_MAX)
            .map(|n| p(&format!("t{n}")))
            .collect();
        s.favorites = Some(tiles.clone());
        // Swapped with the tile it lands on, which goes to the ungrouped ones.
        s.place_pin(&p("c"), PinSlot::Tile(0), &[]);
        assert_eq!(items(&s, 0), paths("d"));
        assert_eq!(s.listed_slot(&tiles[0]), Some(PinSlot::List(0)));
    }

    #[test]
    fn an_undone_removal_goes_back_to_its_group() {
        let mut s = grouped();
        let before = s.clone();
        let removed = s.take_favorite(&p("d"), &[]).expect("a favorite");
        assert_eq!(items(&s, 0), paths("c"));
        s.put_back_favorite(&removed, &[]);
        assert_eq!(s, before);
        // Its group moved, and then it is gone.
        let removed = s.take_favorite(&p("d"), &[]).expect("a favorite");
        s.move_favorite_group("Work", 1);
        s.put_back_favorite(&removed, &[]);
        assert_eq!(items(&s, 1), paths("c d"));
        let removed = s.take_favorite(&p("d"), &[]).expect("a favorite");
        s.remove_favorite_group("Work");
        s.put_back_favorite(&removed, &[]);
        assert_eq!(s.pinned, paths("a b c d e"));
        assert_eq!(s.ungrouped(), 4);
    }

    #[test]
    fn a_group_taken_apart_comes_back_as_it_was() {
        let mut s = grouped();
        s.toggle_favorite_group("work");
        assert!(s.favorite_groups[0].collapsed);
        let before = s.clone();
        let removed = s.remove_favorite_group("Work").expect("a group");
        assert_eq!(s.pinned, before.pinned, "only the group is gone");
        assert_eq!(s.ungrouped(), 4);
        s.put_back_favorite_group(&removed);
        assert_eq!(s, before);
        // What went into another group meanwhile stays there.
        let removed = s.remove_favorite_group("Work").expect("a group");
        s.move_to_group(&p("c"), Some("Home"), &[]);
        s.put_back_favorite_group(&removed);
        assert_eq!(items(&s, 0), paths("d"));
        assert_eq!(items(&s, 1), paths("e c"));
    }

    #[test]
    fn names_are_unique_and_never_empty() {
        let mut s = grouped();
        s.rename_favorite_group("Work", "  home ");
        assert_eq!(s.favorite_groups[0].name, "home 2");
        s.rename_favorite_group("home 2", "HOME 2");
        assert_eq!(s.favorite_groups[0].name, "HOME 2", "its own name");
        s.rename_favorite_group("HOME 2", "   ");
        assert_eq!(s.favorite_groups[0].name, "HOME 2");
    }

    #[test]
    fn groups_change_places_with_their_favorites() {
        let mut s = grouped();
        s.move_favorite_group("Home", 0);
        assert_eq!(s.pinned, paths("a b e c d"));
        assert_eq!(s.favorite_groups[0].name, "Home");
        s.move_favorite_group("Home", usize::MAX);
        assert_eq!(s, grouped());
    }

    #[test]
    fn show_all_as_list_keeps_the_groups() {
        let mut s = grouped();
        s.favorites = Some(paths("t"));
        s.set_favorites_in_list(true, &[]);
        assert_eq!(s.pinned, paths("t a b c d e"));
        s.set_favorites_in_list(false, &[]);
        assert_eq!(s.favorites, Some(paths("t a b")));
        assert_eq!(s.pinned, paths("c d e"), "the groups stay whole");
        assert_eq!(s.ungrouped(), 0);
    }

    #[test]
    fn a_favorite_moved_on_home_lands_where_it_is_put() {
        let mut s = grouped();
        // Home shows a b c d e; `a` goes to the third place, which is in a group.
        let slot = s.home_slot(&p("a"), 2);
        s.place_pin(&p("a"), slot, &[]);
        assert_eq!(s.pinned, paths("b c a d e"));
        let slot = s.home_slot(&p("d"), 1);
        s.place_pin(&p("d"), slot, &[]);
        assert_eq!(s.pinned, paths("b d c a e"));
    }

    #[test]
    fn undo_finds_a_group_renamed_meanwhile() {
        let mut s = grouped();
        let name = s.favorite_group(&p("c")).expect("in a group").name.clone();
        let before = s.pinned.clone();
        let removed = s.take_favorite(&p("c"), &[]).expect("a favorite");
        s.rename_favorite_group(&name, "Renamed");
        s.put_back_favorite(&removed, &[]);
        assert_eq!(s.pinned, before);
        let group = s.favorite_group(&p("c")).expect("back in its group");
        assert_eq!(group.name, "Renamed");
    }

    #[test]
    fn folders_put_on_the_tiles_after_a_file_in_a_group_go_there() {
        let mut s = grouped();
        s.favorites = Some(paths("t"));
        s.favorite_files.push(p("c"));
        let items = [(p("c"), false), (p("n"), true)];
        s.insert_pins(&items, PinSlot::Tile(1), &[]);
        assert_eq!(s.favorites, Some(paths("t n")));
        assert_eq!(s.pinned, paths("a b c d e"));
    }

    #[test]
    fn a_file_without_groups_has_none_and_an_empty_list_of_them_isnt_written() {
        let old: Settings = serde_json::from_str(r#"{"pinned": ["C:\\a"]}"#).expect("settings");
        assert!(old.favorite_groups.is_empty());
        let written = serde_json::to_value(&old).expect("json");
        assert!(written.get("favorite_groups").is_none());
        let written = serde_json::to_vec(&grouped()).expect("json");
        let read: Settings = serde_json::from_slice(&written).expect("settings");
        assert_eq!(read, grouped());
        // Every favorite is in the list older versions read.
        let value: serde_json::Value = serde_json::from_slice(&written).expect("json");
        assert_eq!(value["pinned"].as_array().map(Vec::len), Some(5));
    }
}
