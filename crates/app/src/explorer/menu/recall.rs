// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Other programs' items, drawn before they are read.
//!
//! Reading them takes from a few hundredths of a second to seconds. Until then the menu has the
//! items it had the last time for the same kind of item (`menu_rows.rs`), in the same places, under
//! "More options" or, expanded, in the main menu. One that is picked runs once it is read, as a
//! pinned command does.
//!
//! When they are read, no row that was there becomes another one or moves:
//! - an item that was there the last time takes the place it had, with what it says now;
//! - the place of one that isn't there this time stays, greyed: nothing happens on it, and the
//!   next menu doesn't have it;
//! - one that is new comes after all the others, below a line, and has its own place among them in
//!   the next menu.
//!
//! A type of file that was never right-clicked opens with the items every file's menu has
//! (`menu_rows::guess`, #2394). Which of them it has is only known now, so there the rows of what
//! isn't there go.
//!
//! What follows the items in the main menu moves down for new ones, and a menu that no longer fits
//! is placed again. So for a moment ([`STILL_FOR`]) a click on a row that just came or moved does
//! nothing: it was meant for what was there before.
//!
//! An item is the same one when it says the same, names of files aside (`menu_names.rs`), and is a
//! submenu or not as before. Of two that say the same, none is taken for the other unless both are
//! there again.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use rust_i18n::t;

use super::windows_menu::{entry_pin, find_pinned_as, no_others, shell_rows_mut};
use super::{ContextMenu, MenuCommand, MenuEntry, MenuItem, placeholder, text_row};
use crate::media::MenuIcon;
use crate::menu_names;
use crate::menu_rows::{self, Layout, Place, Row};

/// How long a click on a row that came or moved does nothing: longer than it takes to stop a click
/// one is about to make.
const STILL_FOR: Duration = Duration::from_millis(400);
/// How many of the selected items are looked at to tell whether they are all of one kind.
const LOOKED_AT: usize = 200;

/// What one of the places the menu opened with holds now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    /// A line between items.
    Line,
    /// The item as it was the last time, not read yet.
    Waiting,
    /// The item, read.
    Read,
    /// The item isn't there this time.
    Gone,
}

/// What the open menu knows of the last one for the same kind of item.
pub(super) struct Recall {
    /// The kind (`menu_rows.rs`).
    kind: String,
    /// Names that may be in the labels of this menu.
    names: Vec<String>,
    /// What was known as the menu was made.
    before: Option<Layout>,
    /// Nothing was known of this kind: `before` is what every file's menu has
    /// ([`menu_rows::guess`]), so the rows of what isn't there go instead of staying greyed.
    guessed: bool,
    /// The places it opened with (`before`'s), which are the first rows of the other programs'
    /// items for as long as the menu is open. None when nothing was known.
    slots: Vec<Slot>,
    /// The place of an item picked before it was read.
    picked: Option<usize>,
    /// The items read so far, for the next menu.
    read: Vec<Place>,
    /// The Windows menu was read, all of it: what isn't there says something.
    whole: bool,
    /// No item read on its own comes any more.
    all_in: bool,
}

/// Rows that came or moved under the pointer (see [`STILL_FOR`]).
#[derive(Clone, Copy)]
pub(super) struct Moved {
    level: usize,
    /// The first of them.
    from: usize,
    /// How often the levels had been placed again by then ([`ContextMenu::moves`]).
    moves: u32,
    /// When they were first drawn where they are now.
    seen: Option<Instant>,
}

impl Recall {
    /// What a menu of `item`, of `kind`, with the items `read` teaches the next one of that kind.
    #[cfg(any(windows, test))]
    pub(super) fn places_in(
        kind: &str,
        item: &std::path::Path,
        read: Vec<MenuEntry>,
    ) -> Vec<Place> {
        let mut recall = Self {
            kind: kind.to_owned(),
            names: menu_names::of_items([item]),
            before: None,
            guessed: false,
            slots: Vec::new(),
            picked: None,
            read: Vec::new(),
            whole: true,
            all_in: true,
        };
        recall.settle(&mut Vec::new(), read);
        recall.read
    }

    /// What `entry` is known by in the next menu: its text without names of files, and whether it
    /// is a submenu. `None` for what is no item of a program (a line, "No other options").
    fn name_of(&self, entry: &MenuEntry) -> Option<(String, bool)> {
        entry_pin(entry)?;
        let (label, submenu) = match entry {
            MenuEntry::Item(item) => (&item.label, false),
            MenuEntry::Submenu { label, .. } => (label, true),
            MenuEntry::Actions(_) | MenuEntry::Separator => return None,
        };
        // Known without a name cut out of it, it has none: a folder was just named like a word in
        // it ("Git", "Open").
        let whole = menu_names::without_quoted(label);
        let known = |row: &Row| row.text == whole && row.submenu == submenu;
        let text = if self.rows().any(|(_, row)| known(row)) {
            whole
        } else {
            menu_names::cut(label, &self.names)
        };
        Some((text, submenu))
    }

    fn rows(&self) -> impl Iterator<Item = (usize, &Row)> {
        self.before.iter().flat_map(Layout::rows)
    }

    /// Places that had an item known by `name`.
    fn places_of(&self, name: &(String, bool)) -> Vec<usize> {
        self.rows()
            .filter(|(_, row)| row.text == name.0 && row.submenu == name.1)
            .map(|(ix, _)| ix)
            .collect()
    }

    /// `entry` as the next menu is to know it.
    fn place(&self, entry: &MenuEntry, apart: bool) -> Option<Place> {
        let (text, submenu) = self.name_of(entry)?;
        let (label, access, enabled, icon) = match entry {
            MenuEntry::Item(item) => (&item.label, item.access, item.enabled, &item.icon),
            MenuEntry::Submenu {
                label,
                access,
                enabled,
                icon,
                ..
            } => (label, *access, *enabled, icon),
            MenuEntry::Actions(_) | MenuEntry::Separator => return None,
        };
        // Where the key is in the label doesn't hold once something was cut out of it.
        let as_is = text == label.trim();
        menu_rows::is_text(&text).then(|| {
            Place::Row(Row {
                text,
                submenu,
                enabled,
                access: access.filter(|access| as_is || access.at.is_none()),
                icon: icon.clone(),
                apart,
            })
        })
    }

    /// The items are read: `read`, in Windows' order. Puts them among `rows`, what the menu shows
    /// (see the module's documentation); returns the first row that came after the others, if any
    /// did.
    fn settle(&mut self, rows: &mut Vec<MenuEntry>, mut read: Vec<MenuEntry>) -> Option<usize> {
        // Which place each goes to.
        let names: Vec<Option<(String, bool)>> = read.iter().map(|e| self.name_of(e)).collect();
        let mut goes_to: Vec<Option<usize>> = vec![None; read.len()];
        for (ix, name) in names.iter().enumerate() {
            let Some(name) = name else { continue };
            let saying_it = |names: &[Option<(String, bool)>]| {
                let same = names.iter().flatten().filter(|other| *other == name);
                same.count()
            };
            let places = self.places_of(name);
            if places.len() == saying_it(&names) {
                goes_to[ix] = places.get(saying_it(&names[..ix])).copied();
            }
        }
        for (entry, place) in read.iter_mut().zip(&goes_to) {
            if let Some(was) = place.and_then(|place| rows.get(place)) {
                keep_icon(entry, was);
            }
        }
        self.read = read
            .iter()
            .filter_map(|entry| match entry {
                MenuEntry::Separator => Some(Place::Line),
                entry => self.place(entry, false),
            })
            .collect();
        if self.slots.is_empty() {
            *rows = read;
            return None;
        }
        let mut new: Vec<MenuEntry> = Vec::new();
        for (entry, place) in read.into_iter().zip(goes_to) {
            if let Some(place) = place.filter(|&place| place < rows.len()) {
                rows[place] = entry;
                self.slots[place] = Slot::Read;
            } else if !matches!(entry, MenuEntry::Separator)
                || new
                    .last()
                    .is_some_and(|last| !matches!(last, MenuEntry::Separator))
            {
                new.push(entry);
            }
        }
        if matches!(new.last(), Some(MenuEntry::Separator)) {
            new.pop();
        }
        // One read on its own may still come.
        let apart: Vec<usize> = self
            .rows()
            .filter(|(_, row)| row.apart)
            .map(|(ix, _)| ix)
            .collect();
        self.grey_waiting(rows, |ix| !apart.contains(&ix));
        log::debug!(
            "other programs' items: {} in their places, {} gone, {} to come, {} new",
            self.count(Slot::Read),
            self.count(Slot::Gone),
            self.count(Slot::Waiting),
            new.iter()
                .filter(|e| !matches!(e, MenuEntry::Separator))
                .count()
        );
        if new.is_empty() {
            return None;
        }
        let from = rows.len();
        rows.push(MenuEntry::Separator);
        rows.extend(new);
        Some(from)
    }

    fn count(&self, what: Slot) -> usize {
        self.slots.iter().filter(|slot| **slot == what).count()
    }

    /// The places still waiting that `which` picks have no item this time. Whether there were any.
    fn grey_waiting(&mut self, rows: &mut [MenuEntry], which: impl Fn(usize) -> bool) -> bool {
        let mut any = false;
        for (ix, slot) in self.slots.iter_mut().enumerate() {
            if *slot == Slot::Waiting && which(ix) {
                *slot = Slot::Gone;
                any = true;
                if let Some(row) = rows.get_mut(ix) {
                    grey(row);
                }
                if self.picked == Some(ix) {
                    self.picked = None;
                }
            }
        }
        any
    }

    /// `entry`, read on its own, takes the place it had in `rows`; given back when it had none, or
    /// when that isn't certain.
    pub(super) fn take_place(
        &mut self,
        rows: &mut [MenuEntry],
        mut entry: MenuEntry,
    ) -> Option<MenuEntry> {
        let place = self.name_of(&entry).and_then(|name| {
            let [place] = self.places_of(&name)[..] else {
                return None;
            };
            let free = matches!(self.slots.get(place), Some(Slot::Waiting | Slot::Gone));
            (free && place < rows.len()).then_some(place)
        });
        let Some(place) = place else {
            return Some(entry);
        };
        keep_icon(&mut entry, &rows[place]);
        self.note_apart(&entry);
        rows[place] = entry;
        self.slots[place] = Slot::Read;
        None
    }

    /// `entry`, read on its own, is in the menu: the next one is to have it, too, after the items
    /// of the Windows menu.
    pub(super) fn note_apart(&mut self, entry: &MenuEntry) {
        let Some(place) = self.place(entry, true) else {
            return;
        };
        let first = !self
            .read
            .iter()
            .any(|place| matches!(place, Place::Row(row) if row.apart));
        if first {
            self.read.push(Place::Line);
        }
        self.read.push(place);
    }

    /// Keeps what was read for the next menu.
    fn remember(&self) {
        if self.whole {
            let read = self.read.clone();
            // What was only guessed isn't missing when it isn't there.
            let before = self.before.as_ref().filter(|_| !self.guessed);
            menu_rows::remember(&self.kind, before, read, self.all_in);
        }
    }

    /// The items were guessed: the rows of those that aren't there go, and the lines that then have
    /// nothing above or below them. Returns which rows went, in order.
    fn collapse(&mut self, rows: &mut Vec<MenuEntry>) -> Vec<usize> {
        if !self.guessed {
            return Vec::new();
        }
        let mut went = Vec::new();
        // The last line that stays so far, while no row that stays came after it.
        let mut line = None;
        let mut any = false;
        for (ix, slot) in self.slots.iter().enumerate() {
            match slot {
                Slot::Gone => went.push(ix),
                Slot::Line if line.is_some() || !any => went.push(ix),
                Slot::Line => line = Some(ix),
                Slot::Waiting | Slot::Read => {
                    any = true;
                    line = None;
                }
            }
        }
        went.extend(line);
        went.sort_unstable();
        for &ix in went.iter().rev() {
            self.slots.remove(ix);
            if ix < rows.len() {
                rows.remove(ix);
            }
            if let Some(before) = &mut self.before {
                before.places.remove(ix);
            }
        }
        for (ix, slot) in self.slots.iter().enumerate() {
            if *slot == Slot::Waiting
                && let Some(MenuEntry::Item(item)) = rows.get_mut(ix)
            {
                item.command = MenuCommand::Recalled(ix);
            }
        }
        self.picked = self.picked.and_then(|ix| moved_to(ix, &went));
        // The line above the new ones, with nothing above it any more.
        if self.slots.is_empty() && matches!(rows.first(), Some(MenuEntry::Separator)) {
            rows.remove(0);
        }
        if rows.is_empty() {
            rows.push(no_others());
        }
        went
    }
}

/// Where row `ix` is once the rows `went` are gone; `None` when it is one of them.
fn moved_to(ix: usize, went: &[usize]) -> Option<usize> {
    let above = went.partition_point(|&gone| gone < ix);
    (went.get(above) != Some(&ix)).then(|| ix - above)
}

/// `entry` keeps the picture of the row it replaces where it is the same one: it is uploaded
/// already.
fn keep_icon(entry: &mut MenuEntry, was: &MenuEntry) {
    const fn icon_of(entry: &MenuEntry) -> Option<&MenuIcon> {
        match entry {
            MenuEntry::Item(MenuItem { icon, .. }) | MenuEntry::Submenu { icon, .. } => {
                icon.as_ref()
            }
            MenuEntry::Actions(_) | MenuEntry::Separator => None,
        }
    }
    let Some(was) = icon_of(was) else { return };
    let same = |new: &MenuIcon| crate::menu_pin_looks::same(new.original(), was.original());
    if icon_of(entry).is_some_and(same)
        && let MenuEntry::Item(MenuItem { icon, .. }) | MenuEntry::Submenu { icon, .. } = entry
    {
        *icon = Some(was.clone());
    }
}

/// `row` isn't there this time: it looks the same but for its color, and does nothing. Also what
/// becomes of a pinned command's row drawn before its source answered (`pinned_rows_of`).
pub(super) fn grey(row: &mut MenuEntry) {
    match row {
        MenuEntry::Item(item) => {
            item.enabled = false;
            item.command = MenuCommand::MoreOptions;
            item.pin = None;
        }
        MenuEntry::Submenu {
            enabled, pin, lazy, ..
        } => {
            *enabled = false;
            *pin = None;
            *lazy = None;
        }
        MenuEntry::Actions(_) | MenuEntry::Separator => {}
    }
}

/// What the menu has in place `ix` until the item there is read: `place` as it was the last time.
fn as_it_was(ix: usize, place: &Place) -> MenuEntry {
    let Place::Row(row) = place else {
        return MenuEntry::Separator;
    };
    let icon = row.icon.clone();
    let pin = Some(row.text.clone());
    if row.submenu {
        return MenuEntry::Submenu {
            label: row.text.clone().into(),
            access: row.access,
            enabled: row.enabled,
            icon,
            glyph: None,
            children: vec![placeholder(t!("menu.loading"))],
            shell: true,
            lazy: None,
            key: None,
            pin,
        };
    }
    let command = MenuCommand::Recalled(ix);
    MenuEntry::Item(MenuItem {
        access: row.access,
        icon,
        pin,
        ..text_row(row.text.clone().into(), None, command, row.enabled)
    })
}

/// Whether two of the selected items are of one kind, as far as their menu goes.
fn alike((a, a_folder): &(PathBuf, bool), (b, b_folder): &(PathBuf, bool)) -> bool {
    let same_type = || match (a.extension(), b.extension()) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        (None, None) => true,
        _ => false,
    };
    a_folder == b_folder && (*a_folder || same_type())
}

impl ContextMenu {
    /// The other programs' items for `paths` (the folder, for its empty space) were just asked
    /// for: until they are read, the menu has the ones it had the last time.
    pub(super) fn recall_items(&mut self, paths: &[PathBuf], background: bool) {
        let Some(kind) = self.kind_to_recall(background) else {
            return;
        };
        let known = menu_rows::recall(&kind);
        let guessed = known.is_none();
        let before = known.or_else(|| menu_rows::guess(&kind));
        let places: &[Place] = before
            .as_ref()
            .map_or_default(|known| known.places.as_slice());
        let rows: Vec<MenuEntry> = places
            .iter()
            .enumerate()
            .map(|(ix, place)| as_it_was(ix, place))
            .collect();
        let slots = places.iter().map(|place| match place {
            Place::Line => Slot::Line,
            Place::Row(_) => Slot::Waiting,
        });
        self.recall = Some(Recall {
            kind,
            names: menu_names::of_items(paths.iter().map(PathBuf::as_path)),
            slots: slots.collect(),
            before,
            guessed,
            picked: None,
            read: Vec::new(),
            whole: false,
            all_in: false,
        });
        if !rows.is_empty()
            && let Some(shown) = self.shell_children_mut()
        {
            *shown = rows;
        }
    }

    /// What the items of this menu go by: the kind of item, and what else other programs tell a
    /// menu by: several items, Shift held, and a place outside the file list, whose menu has other
    /// rows of Arke's own. `None` for a selection of several kinds.
    fn kind_to_recall(&self, background: bool) -> Option<String> {
        let first = self.targets.first();
        let mut kind = crate::shell::item_kind_known(first, background)?;
        let several = self.targets.len() > 1;
        if several {
            let first = first?;
            let mut looked_at = self.targets.iter().take(LOOKED_AT);
            if !looked_at.all(|target| alike(first, target)) {
                return None;
            }
        }
        let marks = [
            (several, "|several"),
            (self.extended, "|shift"),
            (self.by_window, "|place"),
        ];
        for (_, mark) in marks.iter().filter(|(on, _)| *on) {
            kind.push_str(mark);
        }
        Some(kind)
    }

    /// Whether the menu opened with items from the last time.
    pub(super) fn recalled(&self) -> bool {
        (self.recall.as_ref()).is_some_and(|recall| !recall.slots.is_empty())
    }

    /// Whether the rows the menu opened with stay where they are: they are the ones of this kind of
    /// item, not guessed.
    pub(super) fn rows_stay(&self) -> bool {
        self.recalled() && (self.recall.as_ref()).is_some_and(|recall| !recall.guessed)
    }

    /// Rows `went` of the other programs' are gone: what is open and lit in their submenu goes with
    /// its row. In the main menu, `refresh_inline` does that.
    fn rows_went(&mut self, went: &[usize]) {
        let inside = !self.expanded && self.open.first() == self.shell_slot.as_ref();
        let Some(&first) = went.first().filter(|_| inside) else {
            return;
        };
        match self.open.get(1).map(|&ix| moved_to(ix, went)) {
            Some(Some(now)) => self.open[1] = now,
            Some(None) => {
                self.open.truncate(1);
                self.highlighted = None;
            }
            None => self.highlighted = self.highlighted.and_then(|ix| moved_to(ix, went)),
        }
        self.note_moved(1, first);
    }

    /// Whether item `ix` of the other programs' isn't the real one yet.
    pub(super) fn is_waiting(&self, ix: usize) -> bool {
        (self.recall.as_ref()).is_some_and(|recall| recall.slots.get(ix) == Some(&Slot::Waiting))
    }

    /// What item `ix` of the other programs' was known by, if it isn't there this time.
    pub(super) fn gone_item(&self, ix: usize) -> Option<&str> {
        let recall = self.recall.as_ref()?;
        if recall.slots.get(ix) != Some(&Slot::Gone) {
            return None;
        }
        let mut rows = recall.rows();
        rows.find_map(|(at, row)| (at == ix).then_some(row.text.as_str()))
    }

    /// Whether the other programs' item known by `name` is left out of the main menu.
    pub(super) fn hides_name(&self, name: &str) -> bool {
        self.hidden_items.iter().any(|hidden| hidden == name)
    }

    /// Whether `entry`, item `ix` of the other programs', is: by its pin key, which its row has
    /// before it is read, too, or by the name the next menu knows it by, without names of files.
    pub(super) fn hides_item(&self, ix: usize, entry: &MenuEntry) -> bool {
        if self.hidden_items.is_empty() {
            return false;
        }
        let key = entry_pin(entry).or_else(|| self.gone_item(ix));
        key.is_some_and(|key| self.hides_name(key))
            || (self.recall.as_ref())
                .and_then(|recall| recall.name_of(entry))
                .is_some_and(|(text, _)| self.hides_name(&text))
    }

    /// The row with pin key `key` among the other programs' items that were read.
    pub(super) fn find_read(&self, key: &str) -> Option<&MenuEntry> {
        let rows = self.shell_children()?.iter().enumerate();
        let rows = rows
            .filter(|(ix, _)| !self.is_waiting(*ix))
            .map(|(_, row)| row);
        find_pinned_as(rows, key, self.pin_verbs.get(key).map(String::as_str))
    }

    /// The other programs' items are `read`: shows them, each where it was ([`Recall`]). They are
    /// kept for the next menu if `whole`: they could be read, and are all of them.
    pub(super) fn settle_items(&mut self, read: Vec<MenuEntry>, whole: bool) {
        let Some(rows) = shell_rows_mut(
            self.expanded,
            self.shell_slot,
            &mut self.entries,
            &mut self.source,
        ) else {
            return;
        };
        let Some(recall) = self.recall.as_mut() else {
            *rows = read;
            return;
        };
        let came = recall.settle(rows, read);
        recall.whole = whole;
        recall.remember();
        let went = recall.collapse(rows);
        // In the main menu, what moved is known once the rows are in it (`refresh_inline`).
        if let Some(from) = came.filter(|_| !self.expanded) {
            let above = went.partition_point(|&gone| gone < from);
            self.note_moved(1, from - above);
        }
        self.rows_went(&went);
    }

    /// Something more of the items is in, or went: the next menu is to know.
    pub(super) fn remember_items(&self) {
        if let Some(recall) = &self.recall {
            recall.remember();
        }
    }

    /// No item read on its own comes any more: the ones still waited for aren't there this time.
    /// Whether there were any.
    pub(super) fn all_items_in(&mut self) -> bool {
        let Some(recall) = self.recall.as_mut() else {
            return false;
        };
        recall.all_in = true;
        let rows = shell_rows_mut(
            self.expanded,
            self.shell_slot,
            &mut self.entries,
            &mut self.source,
        );
        let Some(rows) = rows else {
            recall.remember();
            return false;
        };
        let gone = recall.grey_waiting(rows, |_| true);
        recall.remember();
        let went = recall.collapse(rows);
        self.rows_went(&went);
        gone || !went.is_empty()
    }

    /// Item `ix` of the other programs' turned out to be none (a submenu with nothing in it, or
    /// with what Arke has): the next menu won't have it. `true` when its row stays, greyed, since
    /// the menu opened with the items it had the last time, whose rows don't move.
    pub(super) fn drop_item(&mut self, ix: usize) -> bool {
        let stays = self.recalled();
        let Some(rows) = shell_rows_mut(
            self.expanded,
            self.shell_slot,
            &mut self.entries,
            &mut self.source,
        ) else {
            return stays;
        };
        if let Some(recall) = self.recall.as_mut()
            && let Some(row) = rows.get_mut(ix)
        {
            if let Some((text, submenu)) = recall.name_of(row) {
                recall.read.retain(|place| match place {
                    Place::Row(row) => row.text != text || row.submenu != submenu,
                    Place::Line => true,
                });
            }
            if stays {
                grey(row);
                if let Some(slot) = recall.slots.get_mut(ix) {
                    *slot = Slot::Gone;
                }
            }
        }
        self.remember_items();
        stays
    }

    /// Item `ix` of the other programs' was picked before it was read: it runs once it is.
    pub(super) fn pick_waiting(&mut self, ix: usize) {
        self.pending = None;
        if let Some(recall) = self.recall.as_mut() {
            recall.picked = Some(ix);
        }
    }

    /// Nothing picked before it was read is waited for any more.
    pub(super) fn forget_picked(&mut self) {
        if let Some(recall) = self.recall.as_mut() {
            recall.picked = None;
        }
    }

    /// The item picked before it was read, once it is: its command, and whether it can run.
    pub(super) fn take_picked(&mut self) -> Option<(MenuCommand, bool)> {
        let ix = self.recall.as_ref()?.picked?;
        if self.is_waiting(ix) {
            return None;
        }
        self.forget_picked();
        match self.shell_children()?.get(ix)? {
            MenuEntry::Item(item) => Some((item.command, item.enabled)),
            _ => None,
        }
    }

    /// Whether `entry` was picked and runs once it is read: it stays lit until then.
    pub(super) fn runs_soon(&self, entry: &MenuEntry) -> bool {
        matches!(entry, MenuEntry::Item(item) if self.item_runs_soon(item))
    }

    /// [`Self::runs_soon`] of an item, which may be a button of the icon row.
    pub(super) fn item_runs_soon(&self, item: &MenuItem) -> bool {
        match item.command {
            MenuCommand::Recalled(ix) => {
                (self.recall.as_ref()).is_some_and(|recall| recall.picked == Some(ix))
            }
            MenuCommand::PinPending(_) => self.pending.is_some() && self.pending == item.pin,
            _ => false,
        }
    }

    /// Closes what is open below an item that isn't there this time, with the highlight on it.
    pub(super) fn close_gone(&mut self) {
        let mut rows = self.entries.as_slice();
        let mut gone = None;
        for (level, &ix) in self.open.iter().enumerate() {
            let Some(MenuEntry::Submenu {
                enabled: true,
                children,
                ..
            }) = rows.get(ix)
            else {
                gone = Some((level, ix));
                break;
            };
            rows = children;
        }
        if let Some((level, ix)) = gone {
            self.open.truncate(level);
            self.highlighted = Some(ix);
        }
    }

    /// The keyboard is in a submenu of the other programs' items that had none to pick: its first
    /// row now that there is one.
    pub(super) fn highlight_first(&mut self) {
        let Some((&first, slot)) = self.open.first().zip(self.shell_slot) else {
            return;
        };
        let inside = if self.expanded {
            (slot..slot + self.inline_len).contains(&first)
        } else {
            first == slot
        };
        if inside && self.keyboard && self.highlighted.is_none() {
            let rows = self.level(self.open.len());
            self.highlighted = rows.iter().position(MenuEntry::selectable);
        }
    }

    /// How often the levels were placed again, which moves every row.
    fn moves(&self) -> u32 {
        self.popups.iter().map(|popup| popup.state.moves()).sum()
    }

    /// The rows of `level` from `from` on came or moved. Not in a level that isn't on the screen:
    /// nothing was seen there to click on.
    pub(super) fn note_moved(&self, level: usize, from: usize) {
        if !self.drawn.get() || self.open.len() < level {
            return;
        }
        // What moved before and wasn't drawn since did so as well.
        let unseen = self.moved.get().filter(|moved| moved.seen.is_none());
        let before = unseen.filter(|moved| moved.level == level);
        self.moved.set(Some(Moved {
            level,
            from: before.map_or(from, |before| before.from.min(from)),
            moves: before.map_or_else(|| self.moves(), |before| before.moves),
            seen: None,
        }));
    }

    /// The menu is drawn, at `now`: what moved is seen from now on.
    pub(super) fn moved_seen(&self, now: impl FnOnce() -> Instant) {
        if let Some(moved) = self.moved.get().filter(|moved| moved.seen.is_none()) {
            let seen = Some(now());
            self.moved.set(Some(Moved { seen, ..moved }));
        }
    }

    /// Whether row `ix` of `level` came or moved a moment ago, so that a click on it at `now` was
    /// meant for another one.
    pub(super) fn just_moved(&self, level: usize, ix: usize, now: Instant) -> bool {
        let Some(moved) = self.moved.get() else {
            return false;
        };
        let long_ago = |seen| now.saturating_duration_since(seen) >= STILL_FOR;
        let long_seen = moved.seen.is_some_and(long_ago);
        let here = moved.level == level && ix >= moved.from;
        !long_seen && (here || self.moves() != moved.moves)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// Items that say the same are of one kind only with the same extension, whatever its case;
    /// folders are, whatever they are called.
    #[test]
    fn a_selection_is_of_one_kind_or_not() {
        let item = |name: &str, folder| (Path::new("x").join(name), folder);
        assert!(alike(&item("a.TXT", false), &item("b.txt", false)));
        assert!(!alike(&item("a.txt", false), &item("b.zip", false)));
        assert!(!alike(&item("a.txt", false), &item("b", false)));
        assert!(alike(&item("a.d", true), &item("b", true)));
        assert!(!alike(&item("a", true), &item("b", false)));
    }

    fn recall(texts: &[&str]) -> (Recall, Vec<MenuEntry>) {
        let places: Vec<Place> = texts
            .iter()
            .map(|text| {
                Place::Row(Row {
                    text: (*text).to_owned(),
                    submenu: false,
                    enabled: true,
                    access: None,
                    icon: None,
                    apart: false,
                })
            })
            .collect();
        let rows = places
            .iter()
            .enumerate()
            .map(|(ix, place)| as_it_was(ix, place))
            .collect();
        let recall = Recall {
            kind: ".txt".into(),
            names: vec!["git".into()],
            slots: vec![Slot::Waiting; places.len()],
            before: Some(Layout::of(places)),
            guessed: false,
            picked: None,
            read: Vec::new(),
            whole: false,
            all_in: false,
        };
        (recall, rows)
    }

    fn read(id: u32, label: &str) -> MenuEntry {
        MenuEntry::Item(MenuItem {
            pin: Some(label.to_owned()),
            ..text_row(label.to_owned().into(), None, MenuCommand::Shell(id), true)
        })
    }

    /// What the rows run, by place; `None` for one that can't be picked.
    fn commands(rows: &[MenuEntry]) -> Vec<Option<MenuCommand>> {
        rows.iter()
            .map(|row| match row {
                MenuEntry::Item(item) => item.enabled.then_some(item.command),
                _ => None,
            })
            .collect()
    }

    /// Two programs may call their items the same. Both there again, they keep their order; with
    /// one of them missing it isn't known which, so no place gets the other's command.
    #[test]
    fn two_items_alike_are_never_taken_for_each_other() {
        let run = |id| Some(MenuCommand::Shell(id));
        let (mut both, mut rows) = recall(&["Scan", "Scan"]);
        let new = both.settle(&mut rows, vec![read(1, "Scan"), read(2, "Scan")]);
        assert_eq!(new, None);
        assert_eq!(commands(&rows), [run(1), run(2)]);

        let (mut one, mut rows) = recall(&["Scan", "Scan"]);
        let new = one.settle(&mut rows, vec![read(2, "Scan")]);
        assert_eq!(new, Some(2));
        assert_eq!(commands(&rows), [None, None, None, run(2)]);
    }

    /// A folder named like a program: its items are still known by their whole text, once they
    /// were seen elsewhere.
    #[test]
    fn a_word_that_is_a_folders_name_stays_in_a_known_item() {
        let (mut known, mut rows) = recall(&["Git here"]);
        let new = known.settle(&mut rows, vec![read(1, "Git here")]);
        assert_eq!(new, None);
        assert_eq!(commands(&rows), [Some(MenuCommand::Shell(1))]);
        let (unknown, _) = recall(&[]);
        let name = unknown.name_of(&read(1, "Git here"));
        assert_eq!(name, Some(("… here".to_owned(), false)));
    }
}
