// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The favorites: the tiles and the list, pinning, moving, removing and putting back.

use std::path::{Path, PathBuf};

use super::{FAVORITES_MAX, PinPlace, PinSlot, RemovedFavorite, Settings};

impl Settings {
    /// Folders on the tiles: the custom list, or the known folders (excluding the profile folder itself).
    pub(crate) fn tiles(&self, places: &[crate::shell::Place]) -> Vec<PathBuf> {
        use crate::shell::{KnownFolder, PlaceKind};
        match &self.favorites {
            Some(list) => list.clone(),
            None => places
                .iter()
                .filter(|p| matches!(p.kind, PlaceKind::Folder(kf) if kf != KnownFolder::Profile))
                .map(|p| p.path.clone())
                .take(FAVORITES_MAX)
                .collect(),
        }
    }

    /// The favorites Home shows as cards: the tiles. With every favorite shown as a list
    /// ([`Self::favorites_in_list`]) there are none, so the folders that would be the tiles: how
    /// the sidebar shows them doesn't change Home (#1602).
    pub(crate) fn home_favorites(&self, places: &[crate::shell::Place]) -> Vec<PathBuf> {
        if !self.favorites_in_list() {
            return self.tiles(places);
        }
        let folders = self.pinned.iter().filter(|p| !self.is_favorite_file(p));
        folders.take(FAVORITES_MAX).cloned().collect()
    }

    /// Where the favorite at `path`, moved to place `to` of [`Self::home_favorites`], goes: into
    /// the group of the one there, which Home doesn't show.
    pub(crate) fn home_slot(&self, path: &Path, to: usize) -> PinSlot {
        if !self.favorites_in_list() {
            return PinSlot::Tile(to);
        }
        let mut folders =
            (0..self.pinned.len()).filter(|&ix| !self.is_favorite_file(&self.pinned[ix]));
        let Some(ix) = folders.nth(to) else {
            return PinSlot::List(self.pinned.len());
        };
        let from = self.pinned.iter().position(|p| p == path);
        // Taken out of a zone before, it leaves the places in this one as they are, so it goes
        // behind the one there to stand where it was put.
        let zone = |ix| self.row_slot(ix, false).group();
        let behind = from.is_some_and(|from| from < ix && zone(from) != zone(ix));
        self.row_slot(ix, behind)
    }

    /// Whether the folder is pinned, on the tiles or in the list.
    pub(crate) fn is_pinned(&self, path: &Path, places: &[crate::shell::Place]) -> bool {
        self.pinned.iter().any(|p| p == path) || self.tiles(places).iter().any(|p| p == path)
    }

    /// Pins to the tiles if there is room, otherwise to the list. Already pinned folders stay put. Returns where it went.
    /// With every favorite shown as a list ([`Self::favorites_in_list`]) it joins the list, which
    /// stays the way the user chose.
    pub(crate) fn pin(&mut self, path: &Path, places: &[crate::shell::Place]) -> PinPlace {
        if self.is_pinned(path, places) {
            return PinPlace::Already;
        }
        if self.favorites_in_list() {
            self.add_row(path);
            return PinPlace::AsList;
        }
        let mut tiles = self.tiles(places);
        if tiles.len() < FAVORITES_MAX {
            tiles.push(path.to_path_buf());
            self.favorites = Some(tiles);
            PinPlace::Tiles
        } else {
            self.add_row(path);
            PinPlace::List
        }
    }

    /// Drags a pinned folder to `slot`: reorders within an area, moves across areas.
    /// Dropping a list entry on full tiles swaps it with that tile (the displaced tile takes its
    /// list slot, but none in a group, which only takes what is put there).
    pub(crate) fn place_pin(&mut self, path: &Path, slot: PinSlot, places: &[crate::shell::Place]) {
        // A file stays in the list (#348).
        if matches!(slot, PinSlot::Tile(_)) && self.is_favorite_file(path) {
            return;
        }
        let mut tiles = self.tiles(places);
        let in_tiles = tiles.iter().position(|p| p == path);
        match (slot, in_tiles) {
            (PinSlot::Tile(to), Some(from)) => {
                let moved = tiles.remove(from);
                tiles.insert(to.min(tiles.len()), moved);
            }
            (PinSlot::Tile(to), None) => {
                // Unpinned folders cannot be added by dragging.
                let Some(from) = self.take_row(path) else {
                    return;
                };
                let moved = path.to_path_buf();
                if tiles.len() >= FAVORITES_MAX {
                    let to = to.min(tiles.len() - 1);
                    let bumped = std::mem::replace(&mut tiles[to], moved);
                    let from = from.group().map_or(from, |_| PinSlot::List(0));
                    self.insert_row(bumped, from);
                } else {
                    tiles.insert(to.min(tiles.len()), moved);
                }
            }
            (PinSlot::List(_) | PinSlot::Group { .. }, _) => {
                if self.take_row(path).is_none() {
                    let Some(from) = in_tiles else {
                        return;
                    };
                    tiles.remove(from);
                }
                self.insert_row(path.to_path_buf(), slot);
            }
        }
        self.favorites = Some(tiles);
    }

    /// Puts a folder in at `slot`, an insertion point (a tile or list index, past the end means
    /// last), whether or not it was pinned: one already on the tiles or in the list moves there.
    /// On full tiles the last other tile makes room, going to the top of the list. Returns where
    /// the folder ended up.
    pub(crate) fn insert_pin(
        &mut self,
        path: &Path,
        slot: PinSlot,
        places: &[crate::shell::Place],
    ) -> PinSlot {
        // A file stays where it is in the list (#348): a tile is a folder's.
        if matches!(slot, PinSlot::Tile(_))
            && self.is_favorite_file(path)
            && let Some(at) = self.listed_slot(path)
        {
            return at;
        }
        let mut tiles = self.tiles(places);
        let tile = tiles.iter().position(|p| p == path);
        tiles.retain(|p| p != path);
        // `at` counted with the folder still there, at `from`.
        let without = |at: usize, from: usize| if from < at { at - 1 } else { at };
        let landed = match (slot, self.take_row(path)) {
            (PinSlot::Tile(at), _) => {
                let at = tile.map_or(at, |from| without(at, from)).min(tiles.len());
                tiles.insert(at, path.to_path_buf());
                if tiles.len() > FAVORITES_MAX
                    && let Some(last) = tiles.iter().rposition(|p| p != path)
                {
                    self.insert_row(tiles.remove(last), PinSlot::List(0));
                }
                PinSlot::Tile(tiles.iter().position(|p| p == path).unwrap_or(at))
            }
            (PinSlot::List(at), Some(PinSlot::List(from))) => {
                self.insert_row(path.to_path_buf(), PinSlot::List(without(at, from)))
            }
            (
                PinSlot::Group { group, at },
                Some(PinSlot::Group {
                    group: was,
                    at: from,
                }),
            ) if group == was => {
                let at = without(at, from);
                self.insert_row(path.to_path_buf(), PinSlot::Group { group, at })
            }
            (slot, _) => self.insert_row(path.to_path_buf(), slot),
        };
        self.favorites = Some(tiles);
        landed
    }

    /// Puts dragged `items` (each with whether it is a folder) in at `slot`, in their order
    /// ([`Self::insert_pin`]). A file has no tile (#348): at the tiles it goes to the end of the
    /// list, as from its menu ([`Self::pin_file`]).
    pub(crate) fn insert_pins(
        &mut self,
        items: &[(PathBuf, bool)],
        slot: PinSlot,
        places: &[crate::shell::Place],
    ) {
        let mut at = slot;
        for (path, folder) in items {
            if !folder {
                if matches!(at, PinSlot::Tile(_)) {
                    self.pin_file(path);
                    continue;
                }
                if !self.is_favorite_file(path) {
                    self.favorite_files.push(path.clone());
                }
            }
            let landed = self.insert_pin(path, at, places);
            // A file that stayed in its group doesn't take the ones after it there.
            if landed.group().is_none() || landed.group() == at.group() {
                at = landed.after();
            }
        }
    }

    /// Unpins, from the tiles or the list. The name and the icon the user gave it go with it.
    pub(crate) fn unpin(&mut self, path: &Path, places: &[crate::shell::Place]) {
        let tiles = self.tiles(places);
        if tiles.iter().any(|p| p == path) {
            self.favorites = Some(tiles.into_iter().filter(|p| p != path).collect());
        }
        self.take_row(path);
        self.favorite_files.retain(|p| p != path);
        self.favorite_names.remove(&crate::place_names::key(path));
        self.set_favorite_icon(path, None);
    }

    /// The picture the user chose as the icon of the favorite at `path` (#1205).
    pub(crate) fn favorite_icon(&self, path: &Path) -> Option<&Path> {
        if self.favorite_icons.is_empty() {
            return None;
        }
        self.favorite_icons
            .get(&crate::place_names::key(path))
            .map(PathBuf::as_path)
    }

    /// What the icon of the favorite at `path` is made from.
    pub(crate) fn favorite_look<'a>(&self, path: &'a Path) -> crate::media::Favorite<'a> {
        crate::media::Favorite {
            path,
            file: self.is_favorite_file(path),
            chose: self.favorite_icon(path).map(Path::to_path_buf),
        }
    }

    /// Gives a favorite an icon of its own; `None` brings back the one it has without.
    pub(crate) fn set_favorite_icon(&mut self, path: &Path, picture: Option<PathBuf>) {
        let key = crate::place_names::key(path);
        match picture {
            Some(picture) => self.favorite_icons.insert(key, picture),
            None => self.favorite_icons.remove(&key),
        };
    }

    /// [`Self::unpin`], returning what [`Self::put_back_favorite`] puts back. `None` when `path`
    /// isn't a favorite.
    pub(crate) fn take_favorite(
        &mut self,
        path: &Path,
        places: &[crate::shell::Place],
    ) -> Option<RemovedFavorite> {
        let tile = self.tiles(places).iter().position(|p| p == path);
        let removed = RemovedFavorite {
            slot: tile.map(PinSlot::Tile).or_else(|| self.listed_slot(path))?,
            group: self.favorite_group(path).cloned(),
            path: path.to_path_buf(),
            name: self.favorite_name(path).map(str::to_owned),
            icon: self.favorite_icon(path).map(Path::to_path_buf),
            file: self.is_favorite_file(path),
            default_tiles: self.favorites.is_none(),
        };
        self.unpin(path, places);
        Some(removed)
    }

    /// Undoes [`Self::take_favorite`]: the favorite goes back to its slot as it was, a file or a
    /// folder, with its name. Tiles that were the defaults, and hold the same again, are unset
    /// again.
    pub(crate) fn put_back_favorite(
        &mut self,
        removed: &RemovedFavorite,
        places: &[crate::shell::Place],
    ) {
        // First: a file never goes on the tiles.
        if removed.file && !self.is_favorite_file(&removed.path) {
            self.favorite_files.push(removed.path.clone());
        }
        let slot = match (removed.slot, &removed.group) {
            (PinSlot::Group { at, .. }, Some(was)) => self
                .group_without(was, &removed.path)
                .map_or(PinSlot::List(usize::MAX), |group| PinSlot::Group {
                    group,
                    at,
                }),
            (slot, _) => slot,
        };
        self.insert_pin(&removed.path, slot, places);
        if removed.default_tiles {
            let tiles = self.favorites.take();
            if tiles.as_ref() != Some(&self.tiles(places)) {
                self.favorites = tiles;
            }
        }
        if let Some(name) = removed.name.clone() {
            self.favorite_names
                .insert(crate::place_names::key(&removed.path), name);
        }
        self.set_favorite_icon(&removed.path, removed.icon.clone());
    }

    /// Pins or unpins. Returns where the pin went, or `None` when unpinned.
    pub(crate) fn toggle_pin(
        &mut self,
        path: &Path,
        places: &[crate::shell::Place],
    ) -> Option<PinPlace> {
        if self.is_pinned(path, places) {
            self.unpin(path, places);
            None
        } else {
            Some(self.pin(path, places))
        }
    }

    /// Moves a tile to the front of the list below.
    pub(crate) fn move_to_list(&mut self, path: &Path, places: &[crate::shell::Place]) {
        let tiles = self.tiles(places);
        if !tiles.iter().any(|p| p == path) {
            return;
        }
        self.favorites = Some(tiles.into_iter().filter(|p| p != path).collect());
        self.take_row(path);
        self.insert_row(path.to_path_buf(), PinSlot::List(0));
    }

    /// Moves a list entry to the last tile. Returns `false` and does nothing if the tiles are full.
    pub(crate) fn move_to_tiles(&mut self, path: &Path, places: &[crate::shell::Place]) -> bool {
        let mut tiles = self.tiles(places);
        if tiles.iter().any(|p| p == path) {
            return true;
        }
        // A file has no tile (#348).
        if tiles.len() >= FAVORITES_MAX || self.is_favorite_file(path) {
            return false;
        }
        self.take_row(path);
        tiles.push(path.to_path_buf());
        self.favorites = Some(tiles);
        true
    }

    /// Every favorite is a row of the list, none a tile: "Show all as list" in the Favorites
    /// heading's menu (#924, #522), the compact look that was there all along but hard to find.
    /// The default tiles (`favorites` unset) are tiles, whatever places they are made of.
    pub(crate) fn favorites_in_list(&self) -> bool {
        !self.pinned.is_empty() && self.favorites.as_ref().is_some_and(Vec::is_empty)
    }

    /// "Show all as list": the tiles go to the top of the list, in their order; picked again, the
    /// first of the list go back to the tiles, as many as they hold. Names and order are kept, and
    /// so are the groups: only the ungrouped ones go.
    pub(crate) fn set_favorites_in_list(&mut self, list: bool, places: &[crate::shell::Place]) {
        let mut tiles = self.tiles(places);
        if list {
            tiles.retain(|p| !self.pinned.contains(p));
            tiles.append(&mut self.pinned);
            self.pinned = tiles;
            self.favorites = Some(Vec::new());
        } else {
            // Files stay in the list: a tile is a folder's.
            let mut room = FAVORITES_MAX.saturating_sub(tiles.len());
            let mut ungrouped = 0..self.ungrouped();
            let files = &self.favorite_files;
            self.pinned.retain(|p| {
                if ungrouped.next().is_none() || room == 0 || files.contains(p) {
                    return true;
                }
                room -= 1;
                tiles.push(p.clone());
                false
            });
            self.favorites = Some(tiles);
        }
    }

    /// Whether [`Self::set_favorites_in_list`] has a row to put on the tiles again: a folder that
    /// is in no group.
    pub(crate) fn has_row_for_tiles(&self) -> bool {
        let ungrouped = self.pinned.iter().take(self.ungrouped());
        ungrouped.into_iter().any(|p| !self.is_favorite_file(p))
    }

    /// Whether the favorite at `path` is a file (#348).
    pub(crate) fn is_favorite_file(&self, path: &Path) -> bool {
        self.favorite_files.iter().any(|p| p == path)
    }

    /// Adds a file to the favorites (#348): at the end of the list, never on the tiles.
    pub(crate) fn pin_file(&mut self, path: &Path) -> PinPlace {
        if self.pinned.iter().any(|p| p == path) {
            return PinPlace::Already;
        }
        self.add_row(path);
        if !self.is_favorite_file(path) {
            self.favorite_files.push(path.to_path_buf());
        }
        PinPlace::AsList
    }

    /// Arke renamed items: the favorites that are one of them, or inside one, go on to the new
    /// path, in their place and with the names and icons they were given. Where the new path is a
    /// favorite already (of an item long gone), one stays. A picture chosen as an icon is
    /// followed too.
    pub(crate) fn follow_renames(&mut self, renames: &crate::workspace::Renames) {
        use crate::place_names::key;
        for picture in self.favorite_icons.values_mut() {
            if let Some(new) = renames.rebased(picture) {
                *picture = new;
            }
        }
        let (mut names, mut icons) = (Vec::new(), Vec::new());
        let mut moved = false;
        let members = self.favorite_groups.iter_mut().flat_map(|g| &mut g.items);
        for path in members {
            if let Some(new) = renames.rebased(path) {
                *path = new;
            }
        }
        let tiles = self.favorites.iter_mut().flatten();
        for path in tiles.chain(&mut self.pinned) {
            let Some(new) = renames.rebased(path) else {
                continue;
            };
            if let Some(name) = self.favorite_names.remove(&key(path)) {
                names.push((key(&new), name));
            }
            if let Some(icon) = self.favorite_icons.remove(&key(path)) {
                icons.push((key(&new), icon));
            }
            *path = new;
            moved = true;
        }
        if !moved {
            return;
        }
        for path in &mut self.favorite_files {
            if let Some(new) = renames.rebased(path) {
                *path = new;
            }
        }
        // Put back once all are read: one may take the name another gave up.
        self.favorite_names.extend(names);
        self.favorite_icons.extend(icons);
        let mut seen = std::collections::HashSet::new();
        if let Some(tiles) = &mut self.favorites {
            tiles.retain(|path| seen.insert(key(path)));
        }
        self.pinned.retain(|path| seen.insert(key(path)));
        self.tidy_favorite_groups();
    }
}
