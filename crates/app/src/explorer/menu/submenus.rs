// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The submenus of the user's own in the context menus (#218, Settings › Context menu › Customize
//! menu order): what is in them are rows of the main menu, put one level down by the layout
//! (`menu_layout.rs`), and the rows of the pinned commands among either.

use std::rc::Rc;

use super::build::{command_entry, order_slot};
use super::render::footer_start;
use super::windows_menu::{entry_pin, pin_is_submenu};
use super::{ContextMenu, MenuEntry, MenuItem, drop_shadowed_button_keys};
use crate::menu_layout::{Place, Plan, Put, Submenu, among, places};

impl MenuEntry {
    /// The key of a submenu of the user's own; `None` for any other row.
    pub(super) fn own_submenu(&self) -> Option<&'static str> {
        match self {
            Self::Submenu { key: Some(key), .. } if crate::menu_layout::is_submenu_key(key) => {
                Some(key)
            }
            _ => None,
        }
    }
}

/// The row of `submenu`, with `children` in it.
pub(super) fn folded(submenu: &Submenu, children: Vec<MenuEntry>) -> MenuEntry {
    MenuEntry::Submenu {
        label: submenu.name.clone().into(),
        access: None,
        enabled: true,
        icon: None,
        glyph: None,
        children,
        shell: false,
        lazy: None,
        key: Some(submenu.key),
        pin: None,
    }
}

/// The rows of a menu with those of the user's submenus in the place of each: every row that would
/// be in the main menu without them.
pub(super) fn main_rows(entries: &[MenuEntry]) -> impl Iterator<Item = &MenuEntry> {
    entries.iter().flat_map(|entry| match entry {
        MenuEntry::Submenu { children, .. } if entry.own_submenu().is_some() => children.iter(),
        _ => std::slice::from_ref(entry).iter(),
    })
}

/// [`main_rows`], to change.
pub(super) fn main_rows_mut(entries: &mut [MenuEntry]) -> impl Iterator<Item = &mut MenuEntry> {
    entries.iter_mut().flat_map(|entry| {
        if entry.own_submenu().is_none() {
            return std::slice::from_mut(entry).iter_mut();
        }
        match entry {
            MenuEntry::Submenu { children, .. } => children.iter_mut(),
            _ => [].iter_mut(),
        }
    })
}

/// Where the pinned commands' rows go in a menu, and where [`ContextMenu::sync_pinned`] put rows
/// last: the ones of the commands, the submenus that have only such rows, and the lines these
/// brought.
#[derive(Clone, Debug, Default)]
pub(super) struct PinRows {
    /// The layout; `None` with the menus as built: right above "More options".
    plan: Option<Rc<Plan>>,
    /// The rows put into the menu itself, by index.
    top: Vec<usize>,
    /// The rows put into each of the user's submenus that has any, by its key.
    inside: Vec<(&'static str, Vec<usize>)>,
}

impl PinRows {
    pub(super) const fn new(plan: Option<Rc<Plan>>) -> Self {
        Self {
            plan,
            top: Vec::new(),
            inside: Vec::new(),
        }
    }
}

/// What a row of a level is known by before and after rows were put among the level's own.
#[derive(PartialEq, Eq)]
enum RowId {
    /// One of its own, or its lines, in their order.
    Own(usize),
    /// A pinned command's, by its pin key, or a submenu's, by its key.
    Added(String),
    Line,
}

impl RowId {
    fn of(row: &MenuEntry) -> Self {
        (entry_pin(row).or_else(|| row.own_submenu()))
            .map_or(Self::Line, |key| Self::Added(key.to_owned()))
    }
}

/// How the rows of a level moved.
struct Moves {
    /// The place each row has now; `None` for one that went away.
    to: Vec<Option<usize>>,
    /// How many there are now.
    now: usize,
    /// The first place that has another row than before.
    first: Option<usize>,
}

impl Moves {
    /// Where the row that was at `ix` is now, one below the level's (further down) moving along.
    fn of(&self, ix: usize) -> Option<usize> {
        (self.to.get(ix).copied()).unwrap_or_else(|| Some(ix + self.now - self.to.len()))
    }
}

/// The rows `rows` of a level, `was` of them put there before, with `added` in the place of those:
/// all rows, the places of the ones added, and how they moved. `end`: what is below them
/// ([`among`]).
fn with_added(
    rows: Vec<MenuEntry>,
    was: &[usize],
    added: Vec<(Place, MenuEntry)>,
    end: Option<Place>,
    plan: Option<&Plan>,
) -> (Vec<MenuEntry>, Vec<usize>, Moves) {
    let mut own: Vec<MenuEntry> = Vec::with_capacity(rows.len());
    let mut before: Vec<RowId> = Vec::with_capacity(rows.len());
    for (ix, row) in rows.into_iter().enumerate() {
        if was.contains(&ix) {
            before.push(RowId::of(&row));
        } else {
            before.push(RowId::Own(own.len()));
            own.push(row);
        }
    }
    let at = match plan {
        Some(plan) => places(&own, plan, order_slot),
        None => (own.iter())
            .map(|row| (!matches!(row, MenuEntry::Separator)).then(Place::default))
            .collect(),
    };
    let (added_at, added): (Vec<Place>, Vec<MenuEntry>) = added.into_iter().unzip();
    let from = among(&at, end, &added_at);
    let mut own: Vec<Option<MenuEntry>> = own.into_iter().map(Some).collect();
    let mut added: Vec<Option<MenuEntry>> = added.into_iter().map(Some).collect();
    let mut rows = Vec::with_capacity(from.len());
    let mut after: Vec<RowId> = Vec::with_capacity(from.len());
    let mut put = Vec::new();
    for from in from {
        let (row, id) = match from {
            Put::Own(ix) => (own[ix].take(), RowId::Own(ix)),
            Put::Added(ix) => {
                let row = added[ix].take();
                let id = row.as_ref().map_or(RowId::Line, RowId::of);
                (row, id)
            }
            Put::Line => (Some(MenuEntry::Separator), RowId::Line),
        };
        if !matches!(id, RowId::Own(_)) {
            put.push(rows.len());
        }
        rows.extend(row);
        after.push(id);
    }
    let to = (before.iter())
        .map(|id| (after.iter().position(|now| now == id)).filter(|_| *id != RowId::Line))
        .collect();
    let moves = Moves {
        to,
        now: rows.len(),
        first: (0..before.len().max(after.len())).find(|&ix| before.get(ix) != after.get(ix)),
    };
    (rows, put, moves)
}

impl ContextMenu {
    /// Puts the pinned Windows commands `pinned` where the layout has them among Arke's rows
    /// (#1431), in the user's submenus too, or right above "Show more options", skipping ones not
    /// in this menu unless they were drawn ahead: those stay, greyed. A submenu that has only such
    /// rows is there while it has one. The rows put there before are taken out first, so calling
    /// again after a pin change is enough. Open submenus and the highlighted row stay on their
    /// rows.
    pub(super) fn sync_pinned(&mut self, pinned: &[String]) {
        let Some(slot) = self.shell_slot else {
            return;
        };
        if self.expanded {
            self.pinned_keys = pinned.to_vec();
        }
        let was = std::mem::take(&mut self.pin_rows);
        let plan = was.plan.as_deref();
        let more = (plan.and_then(|plan| plan.place("more_options"))).unwrap_or_default();
        let submenus = plan.map_or(&[][..], Plan::submenus);
        let mut top: Vec<(Place, MenuEntry)> = Vec::new();
        let mut inside: Vec<Vec<(Place, MenuEntry)>> = submenus.iter().map(|_| vec![]).collect();
        let placed = plan.map_or(&[][..], Plan::pins);
        // A button of the icon row has no row (`sync_pin_buttons`); a submenu can't be one.
        let is_button = |key: &str| {
            plan.is_some_and(|plan| plan.icon_pins().any(|(_, pin)| pin == key))
                && !pin_is_submenu(key)
        };
        let in_plan =
            |key: &String| placed.iter().any(|(placed, _)| placed == key) || is_button(key);
        // Pinned while the menu is open, or with the menus as built: right above "More options".
        let new = pinned
            .iter()
            .filter(|key| !in_plan(key))
            .map(|key| (key, more));
        for (key, place) in placed.iter().map(|(key, place)| (key, *place)).chain(new) {
            let Some(row) = self.pinned_row_of(key, pinned) else {
                continue;
            };
            match place.inside {
                Some(ix) => inside[usize::from(ix)].push((place, row)),
                None => top.push((place, row)),
            }
        }
        let mut now = PinRows::new(was.plan.clone());
        for (submenu, added) in submenus.iter().zip(inside) {
            let had = (was.inside.iter()).find(|(key, _)| *key == submenu.key);
            if added.is_empty() && had.is_none() {
                continue;
            }
            let had = had.map_or(&[][..], |(_, had)| had.as_slice());
            let is_it = |entry: &MenuEntry| entry.own_submenu() == Some(submenu.key);
            let at = self.entries[..slot].iter().position(is_it);
            let children = match at.map(|at| &mut self.entries[at]) {
                Some(MenuEntry::Submenu { children, .. }) => std::mem::take(children),
                _ => Vec::new(),
            };
            let (rows, put, moves) = with_added(children, had, added, None, plan);
            if at.is_some() && self.open.first() == at.as_ref() {
                self.follow(1, &moves);
            }
            if !put.is_empty() {
                now.inside.push((submenu.key, put));
            }
            match at.filter(|at| !was.top.contains(at)) {
                // It has rows of Arke's too, so it is one of the menu's own.
                Some(at) => {
                    if let MenuEntry::Submenu { children, .. } = &mut self.entries[at] {
                        *children = rows;
                    }
                }
                None if rows.is_empty() => {}
                None => top.push((submenu.place, folded(submenu, rows))),
            }
        }
        top.sort_by_key(|(place, _)| place.at);
        let below = self.entries.split_off(slot);
        let rows = std::mem::take(&mut self.entries);
        let (rows, put, moves) = with_added(rows, &was.top, top, Some(more), plan);
        self.shell_slot = Some(rows.len());
        self.entries = rows;
        self.entries.extend(below);
        self.follow(0, &moves);
        now.top = put;
        self.pin_rows = now;
        self.settle_highlight();
        // The keyboard went into a pinned submenu while it still showed "Loading…": its first
        // row once it has one.
        if self.keyboard
            && self.highlighted.is_none()
            && self
                .open_pin()
                .is_some_and(|level| level + 1 == self.open.len())
        {
            let rows = self.level(self.open.len());
            self.highlighted = rows.iter().position(MenuEntry::selectable);
        }
        self.refresh_inline();
        self.sync_pin_buttons(pinned);
    }

    /// Puts a button for each pinned command the layout has in the icon row (#2350) where it has
    /// it: the place of one not read yet is held ([`Self::pinned_button_of`]). An icon row is made
    /// for them where the menu has none. The buttons put there before are taken out first, and the
    /// keys stay on the button they are on.
    pub(super) fn sync_pin_buttons(&mut self, pinned: &[String]) {
        let Some(plan) = self.pin_rows.plan.clone() else {
            return;
        };
        if plan.icon_pins().next().is_none() {
            return;
        }
        let added: Vec<(usize, MenuItem)> = plan
            .icon_pins()
            .filter_map(|(at, pin)| Some((at, self.pinned_button_of(pin, pinned)?)))
            .collect();
        let row = (self.entries.iter()).position(|entry| matches!(entry, MenuEntry::Actions(_)));
        let was = match row.map(|row| &mut self.entries[row]) {
            Some(MenuEntry::Actions(items)) => std::mem::take(items),
            _ => Vec::new(),
        };
        // What a button is known by before and after.
        let known = |item: &MenuItem| (item.pin.clone(), command_entry(item.command));
        let before: Vec<_> = was.iter().map(known).collect();
        let mut buttons: Vec<(usize, MenuItem)> = (was.into_iter())
            .filter(|item| item.pin.is_none())
            .map(|item| {
                let at = command_entry(item.command).and_then(|key| plan.icon_at(key));
                (at.unwrap_or(0), item)
            })
            .chain(added)
            .collect();
        buttons.sort_by_key(|(at, _)| *at);
        let buttons: Vec<MenuItem> = buttons.into_iter().map(|(_, item)| item).collect();
        let after: Vec<_> = buttons.iter().map(known).collect();
        if let Some(lit) = before.get(self.action) {
            let last = after.len().saturating_sub(1);
            let now = after.iter().position(|button| button == lit);
            self.action = now.unwrap_or_else(|| self.action.min(last));
        }
        match row {
            Some(row) if buttons.is_empty() => {
                // With the line above it.
                self.entries.truncate(footer_start(&self.entries).min(row));
                self.settle_highlight();
            }
            Some(row) => self.entries[row] = MenuEntry::Actions(buttons),
            None if buttons.is_empty() => {}
            None => {
                let row = [MenuEntry::Separator, MenuEntry::Actions(buttons)];
                self.entries.extend(row);
            }
        }
        // Another program's letter never takes one of Arke's.
        drop_shadowed_button_keys(&mut self.entries, |item| item.pin.is_some());
        if before != after {
            // The row is above or below the others, where a click counts as one on its first.
            self.note_moved(0, 0);
        }
    }

    /// The rows of `level` moved: an open submenu and the highlight stay on their rows. A submenu
    /// that went away is closed, and the highlight is on what is in the place of a row that did.
    fn follow(&mut self, level: usize, moves: &Moves) {
        if let Some(first) = moves.first {
            self.note_moved(level, first);
        }
        if let Some(&open) = self.open.get(level) {
            if let Some(open) = moves.of(open) {
                self.open[level] = open;
            } else {
                self.open.truncate(level);
                self.highlighted = Some(open);
            }
        } else if self.open.len() == level {
            self.highlighted = self.highlighted.map(|ix| moves.of(ix).unwrap_or(ix));
        }
    }

    /// The highlight is on a line, or past the last row, where a row went away: on the next row
    /// there is, else the one before.
    fn settle_highlight(&mut self) {
        let Some(ix) = self.highlighted else {
            return;
        };
        let rows = self.level(self.open.len());
        let is_row = |row: &MenuEntry| !matches!(row, MenuEntry::Separator);
        if rows.get(ix).is_some_and(is_row) {
            return;
        }
        let ix = ix.min(rows.len());
        let next = rows[ix..].iter().position(is_row).map(|n| ix + n);
        self.highlighted = next.or_else(|| rows[..ix].iter().rposition(is_row));
    }

    /// Whether the rows of `level` are the main menu's: its own, or those of one of the user's
    /// submenus in it.
    pub(super) fn is_main_level(&self, level: usize) -> bool {
        match level {
            0 => true,
            1 => (self.open.first().and_then(|&ix| self.entries.get(ix)))
                .is_some_and(|entry| entry.own_submenu().is_some()),
            _ => false,
        }
    }

    /// The level of the pinned command's submenu that is open among the main menu's rows, also a
    /// greyed one.
    pub(super) fn open_pin(&self) -> Option<usize> {
        let slot = self.shell_slot?;
        (0..self.open.len().min(2)).find(|&level| {
            let ix = self.open[level];
            self.is_main_level(level)
                && (level > 0 || ix < slot)
                && self.level(level).get(ix).and_then(entry_pin).is_some()
        })
    }

    /// Where the main menu's row `is_it` is, from the top level: in one of the user's submenus, or
    /// in the menu itself.
    pub(super) fn main_row(&self, is_it: impl Fn(&MenuEntry) -> bool) -> Option<Vec<usize>> {
        self.entries.iter().enumerate().find_map(|(at, entry)| {
            if is_it(entry) {
                return Some(vec![at]);
            }
            match entry {
                MenuEntry::Submenu { children, .. } if entry.own_submenu().is_some() => {
                    children.iter().position(&is_it).map(|ix| vec![at, ix])
                }
                _ => None,
            }
        })
    }
}
