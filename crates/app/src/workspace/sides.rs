// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Two folders beside each other: which panes the window shows, and with the tabs on top the two
//! sides, each with a tab strip of its own.
//!
//! - Tabs in the sidebar: a split tab holds both folders ([`Tab::is_split`], `panes.rs`).
//! - Tabs on top: every tab has one folder. A tab is on the left or on the right
//!   ([`Tab::right`]), and each side shows one of its own ([`Sides::shown`]). The tabs of the left
//!   side come first in `Workspace::tabs`, then those of the right one, each side's pinned tabs
//!   first. The side in use is the active tab's.
//! - [`Workspace::shown`] says what is shown either way, so what works on the pair (the divider,
//!   synchronized browsing, comparing, "copy to the other side") is written once.
//! - [`Workspace::settle_tabs`] turns one form into the other when the tabs move between the
//!   sidebar and the top, or tabs saved in the other form come back.

use std::ops::Range;
use std::path::PathBuf;
use std::time::Instant;

use gpui::{Context, Entity, EntityId, Pixels, Window};

use super::panes::Merged;
use super::saved::CompareState;
use super::{Tab, Workspace};
use crate::explorer::Explorer;
use crate::settings::SessionSplit;
use crate::theme;

/// The least width a side is drawn at. Narrower, the side in use takes the whole width and the
/// other waits behind it. Half of a 1920 px screen (960 px, less the sidebar) still has both.
pub(super) fn side_min() -> Pixels {
    theme::scaled_px(280.)
}

/// What two folders beside each other share.
pub(super) struct Pair {
    /// Width fraction of the left one.
    pub(super) ratio: f32,
    /// Synchronized browsing.
    pub(super) synced: bool,
    /// Folder comparison is on (the marks live on each pane).
    pub(super) compare: Option<CompareState>,
}

impl Default for Pair {
    fn default() -> Self {
        Self {
            ratio: 0.5,
            synced: false,
            compare: None,
        }
    }
}

/// The window's two sides, with the tabs on top.
pub(super) struct Sides {
    /// The tab (its id) the left and the right side show.
    pub(super) shown: [u64; 2],
    pub(super) pair: Pair,
    /// The tab the split button just opened on the folder the other side shows: closing the
    /// split again before it was used closes it, so clicking the button back and forth leaves
    /// no tabs behind (#796).
    pub(super) fresh: Option<u64>,
}

/// The split tabs that were taken apart when the tabs moved to the top: they are put together
/// again when the tabs move back while they are still the same tabs, so a click on the layout
/// button by mistake loses nothing.
pub(super) struct Parted {
    /// The window's tabs (their ids) once they were taken apart.
    tabs: Vec<u64>,
    halves: Vec<Halves>,
}

/// The tabs a split tab was taken apart into: left and right.
#[derive(Clone, Copy)]
struct Halves {
    ids: [u64; 2],
    /// They were one tab the user split, not two put together: closing the split leaves one.
    plain: bool,
}

/// A pane of the window: its tab, and which of the tab's panes it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Spot {
    pub(super) tab: usize,
    pub(super) pane: usize,
}

/// The panes the window shows, left to right.
#[derive(Clone, Copy, Debug)]
pub(super) struct Shown {
    left: Spot,
    right: Option<Spot>,
    /// Which of them is in use.
    active: usize,
}

impl Shown {
    const fn one(spot: Spot) -> Self {
        Self {
            left: spot,
            right: None,
            active: 0,
        }
    }

    /// Two folders beside each other.
    pub(super) const fn is_two(&self) -> bool {
        self.right.is_some()
    }

    pub(super) fn spots(&self) -> impl Iterator<Item = Spot> + use<> {
        [Some(self.left), self.right].into_iter().flatten()
    }

    /// The left one (0) or the right one (1).
    pub(super) fn get(&self, side: usize) -> Option<Spot> {
        self.spots().nth(side)
    }

    pub(super) fn position(&self, spot: Spot) -> Option<usize> {
        self.spots().position(|s| s == spot)
    }

    /// Which of them is in use: 0 the left one, 1 the right one.
    pub(super) const fn active(&self) -> usize {
        self.active
    }

    /// The one in use alone.
    fn alone(&self) -> Self {
        match self.right {
            Some(right) if self.active == 1 => Self::one(right),
            _ => Self::one(self.left),
        }
    }
}

/// Where a new tab goes: before `at` of all the tabs, on which side.
#[derive(Clone, Copy, Debug)]
pub(super) struct Slot {
    pub(super) at: usize,
    pub(super) right: bool,
}

/// What is shown.
impl Workspace {
    /// The panes shown: the active tab's, or with two sides the tab each of them shows. In a
    /// narrow window only the one in use is drawn ([`Self::drawn`]).
    pub(super) fn shown(&self) -> Shown {
        let tab = &self.tabs[self.active];
        let here = |pane| Spot {
            tab: self.active,
            pane,
        };
        if tab.is_split() {
            return Shown {
                left: here(0),
                right: Some(here(1)),
                active: tab.active_pane.min(1),
            };
        }
        let Some(other) = self.beside_tab().map(|tab| Spot { tab, pane: 0 }) else {
            return Shown::one(here(0));
        };
        if tab.right {
            Shown {
                left: other,
                right: Some(here(0)),
                active: 1,
            }
        } else {
            Shown {
                left: here(0),
                right: Some(other),
                active: 0,
            }
        }
    }

    /// The panes drawn: both, or only the one in use when the window is too narrow for two, or
    /// when either shows a page that takes the whole width (Settings, the Recycle Bin). Home is
    /// drawn in its side (#1031).
    pub(super) fn drawn(&self) -> Shown {
        let shown = self.shown();
        let whole_width = |spot| self.takes_whole_width(self.view_at(spot).entity_id());
        if !shown.is_two() || self.too_narrow() || shown.spots().any(whole_width) {
            shown.alone()
        } else {
            shown
        }
    }

    /// Whether `view` shows a page nothing is drawn beside (all but Home).
    fn takes_whole_width(&self, view: EntityId) -> bool {
        self.page_icon(view).is_some() && self.home_of(view).is_none()
    }

    /// Whether splitting the window with tab `ix` would show both sides: neither it nor the tab
    /// shown is on a page that takes the whole width (#2659).
    pub(super) fn can_be_beside(&self, ix: usize) -> bool {
        [ix, self.active]
            .into_iter()
            .filter_map(|ix| self.tabs.get(ix))
            .all(|tab| !self.takes_whole_width(tab.view().entity_id()))
    }

    /// The window has no room for two folders beside each other.
    pub(super) fn too_narrow(&self) -> bool {
        self.panes_width_hint() < side_min() * 2.
    }

    /// The tab the side not in use shows. `None` with one side, or with the tabs in the sidebar.
    pub(super) fn beside_tab(&self) -> Option<usize> {
        let sides = self.sides.as_ref()?;
        let right = !self.tabs.get(self.active)?.right;
        let id = sides.shown[usize::from(right)];
        self.tabs
            .iter()
            .position(|t| t.id == id && t.right == right)
            .or_else(|| self.tabs.iter().position(|t| t.right == right))
    }

    pub(super) fn view_at(&self, spot: Spot) -> &Entity<Explorer> {
        &self.tabs[spot.tab].panes[spot.pane].view
    }

    /// The pane shown beside `spot`: the other half of its tab, or what the other side shows.
    pub(super) fn beside(&self, spot: Spot) -> Option<Spot> {
        if self.tabs.get(spot.tab)?.is_split() {
            return Some(Spot {
                tab: spot.tab,
                pane: 1 - spot.pane.min(1),
            });
        }
        let shown = self.shown();
        let at = shown.position(spot)?;
        shown.get(1 - at)
    }

    /// What the two panes shown share; `None` when only one is.
    pub(super) fn pair(&self) -> Option<&Pair> {
        let tab = self.tabs.get(self.active)?;
        if tab.is_split() {
            return Some(&tab.pair);
        }
        self.beside_tab()?;
        self.sides.as_ref().map(|s| &s.pair)
    }

    pub(super) fn pair_mut(&mut self) -> Option<&mut Pair> {
        let spot = self.spot_in_use();
        self.pair_of(spot)
    }

    /// What the pane `spot` and the one beside it share: its split tab's, or the two sides' when
    /// one of them shows it.
    pub(super) fn pair_of(&mut self, spot: Spot) -> Option<&mut Pair> {
        self.beside(spot)?;
        let tab = self.tabs.get_mut(spot.tab)?;
        if tab.is_split() {
            return Some(&mut tab.pair);
        }
        self.sides.as_mut().map(|s| &mut s.pair)
    }

    pub(super) fn spot_in_use(&self) -> Spot {
        Spot {
            tab: self.active,
            pane: self.tabs[self.active].active_pane,
        }
    }

    /// Whether browsing in the two panes shown can be synchronized: a pinned tab keeps its
    /// folder, so there would be nothing to repeat.
    pub(super) fn pair_syncable(&self) -> bool {
        let shown = self.shown();
        shown.is_two() && shown.spots().all(|s| !self.tabs[s.tab].pinned)
    }

    /// Makes the pane `spot` the one in use.
    pub(super) fn activate_spot(
        &mut self,
        spot: Spot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_pane(spot.tab, spot.pane, window, cx);
    }

    /// The active tab is the one its side shows.
    pub(super) fn note_shown(&mut self) {
        if let Some(sides) = &mut self.sides
            && let Some(tab) = self.tabs.get(self.active)
        {
            sides.shown[usize::from(tab.right)] = tab.id;
        }
    }
}

/// The tabs of each side.
impl Workspace {
    /// The places of side `right`'s tabs in `tabs`; every tab without sides.
    pub(super) fn side_range(&self, right: bool) -> Range<usize> {
        if self.sides.is_none() {
            return 0..self.tabs.len();
        }
        let left = self.tabs.iter().filter(|t| !t.right).count();
        if right {
            left..self.tabs.len()
        } else {
            0..left
        }
    }

    /// The side in use is the right one.
    pub(super) fn right_in_use(&self) -> bool {
        self.sides.is_some() && self.tabs.get(self.active).is_some_and(|t| t.right)
    }

    /// Whether tab `ix` is on the right side.
    pub(super) fn is_right(&self, ix: usize) -> bool {
        self.sides.is_some() && self.tabs.get(ix).is_some_and(|t| t.right)
    }

    /// After the last tab of the side in use: where a tab opened "at the end" goes.
    pub(super) fn end_of_tabs(&self) -> usize {
        self.side_range(self.right_in_use()).end
    }

    /// Each side has a strip of its own over it. A narrow window has the tabs of both on one,
    /// with a line between them.
    pub(super) fn two_strips(&self) -> bool {
        self.sides.is_some() && !self.too_narrow()
    }

    /// The tabs Ctrl+Tab and Ctrl+1 to 9 go through: those on the same strip.
    pub(super) fn lane(&self) -> Range<usize> {
        if self.two_strips() {
            self.side_range(self.right_in_use())
        } else {
            0..self.tabs.len()
        }
    }

    /// Makes side `right` the one in use, with the tab it shows.
    pub(super) fn activate_side(
        &mut self,
        right: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.right_in_use() != right
            && let Some(tab) = self.beside_tab()
        {
            self.activate(tab, window, cx);
        }
    }

    /// How many of the tabs at `range` are pinned (they are the first ones).
    pub(super) fn pins_in(&self, range: Range<usize>) -> usize {
        self.tabs
            .get(range)
            .map_or(0, |tabs| tabs.iter().take_while(|t| t.pinned).count())
    }

    /// The side a tab put before place `at` joins: the one of the tab before it.
    pub(super) fn slot_at(&self, at: usize) -> Slot {
        Slot {
            at,
            right: at > 0 && self.is_right(at.min(self.tabs.len()) - 1),
        }
    }

    /// Puts `tab` at `slot`, or as near as its side allows: after its pinned tabs, or for a
    /// pinned one among them. The active tab stays the same tab. Returns where it went.
    pub(super) fn put_tab(&mut self, mut tab: Tab, slot: Slot) -> usize {
        let side = self.side_range(slot.right);
        let pins = side.start + self.pins_in(side.clone());
        let at = if tab.pinned {
            slot.at.clamp(side.start, pins)
        } else {
            slot.at.clamp(pins, side.end.max(pins))
        };
        tab.right = slot.right && self.sides.is_some();
        // A new tab takes its share again.
        self.release_tab_widths();
        self.tabs.insert(at, tab);
        if self.tabs.len() > 1 && at <= self.active {
            self.active += 1;
        }
        at
    }

    /// Takes tab `ix` out of the window. When it was the one its side showed, the next tab there
    /// comes forward, else the last one; with the side's last tab gone the window has one side
    /// again.
    pub(super) fn take_tab(&mut self, ix: usize, cx: &mut Context<Self>) -> Tab {
        let tab = self.tabs.remove(ix);
        let left = self.side_range(tab.right);
        let next = (!left.is_empty()).then(|| ix.clamp(left.start, left.end - 1));
        if ix == self.active {
            let other = || {
                let id = self.sides.as_ref()?.shown[usize::from(!tab.right)];
                self.tabs.iter().position(|t| t.id == id)
            };
            self.active = next.or_else(other).unwrap_or(0);
        } else if self.active > ix {
            self.active -= 1;
        }
        let next = next.and_then(|ix| self.tabs.get(ix)).map(|t| t.id);
        if let Some(sides) = &mut self.sides
            && let shown = &mut sides.shown[usize::from(tab.right)]
            && *shown == tab.id
            && let Some(next) = next
        {
            *shown = next;
        }
        self.settle_sides(cx);
        tab
    }

    /// The tabs in their order: the left side's first, each side's pinned ones first. Keeps the
    /// active tab active.
    pub(super) fn sort_tabs(&mut self) {
        let active_id = self.tabs.get(self.active).map(|t| t.id);
        let two = self.sides.is_some();
        self.tabs.sort_by_key(|t| (two && t.right, !t.pinned));
        self.active = self
            .tabs
            .iter()
            .position(|t| Some(t.id) == active_id)
            .unwrap_or(0);
    }
}

/// Opening, closing and rearranging the sides.
impl Workspace {
    /// Two sides with the tabs on top: a new tab on `path` on the right, `left` staying on the
    /// left.
    pub(super) fn open_sides(
        &mut self,
        left: usize,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sides.is_some() {
            return;
        }
        let Some(tab) = self.tabs.get(left) else {
            return;
        };
        let left = tab.id;
        let same_folder = tab
            .view()
            .read(cx)
            .display_path()
            .is_some_and(|here| crate::explorer::same_folder(here, &path));
        let pane = self.make_pane(path, None, Instant::now(), window, cx);
        self.slide_in(pane.view.entity_id());
        let tab = Tab::new(pane);
        let id = tab.id;
        self.two_sides(left, tab);
        if let Some(sides) = &mut self.sides {
            sides.fresh = same_folder.then_some(id);
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// The window gets a right side with `tab` in it, in use; the left one shows the tab `left`.
    fn two_sides(&mut self, left: u64, mut tab: Tab) {
        for tab in &mut self.tabs {
            tab.right = false;
        }
        tab.right = true;
        self.sides = Some(Sides {
            shown: [left, tab.id],
            pair: Pair::default(),
            fresh: None,
        });
        self.release_tab_widths();
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
    }

    /// The window goes back to one side with every tab on it, the left side's first; the tab
    /// side `keep` (0 or 1) shows stays in front. A tab the split button had just opened, not
    /// used since, closes instead of staying as a second tab on the same folder.
    pub(super) fn close_sides(&mut self, keep: usize, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.shown();
        let (Some(front), Some(behind)) = (shown.get(keep.min(1)), shown.get(1 - keep.min(1)))
        else {
            return;
        };
        self.active = front.tab;
        let fresh = self.unused_fresh_tab(cx);
        if let Some(fresh) = fresh
            && (fresh != front.tab || self.same_folder_at(front, behind, cx))
        {
            if fresh == front.tab {
                self.active = behind.tab;
            }
            self.take_tab(fresh, cx);
        } else {
            self.drop_sides(cx);
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// The tab the split button opened ([`Sides::fresh`]) when it is alone on its side and
    /// nothing was done in it: no other folder was opened, and no page is over it.
    fn unused_fresh_tab(&self, cx: &gpui::App) -> Option<usize> {
        let id = self.sides.as_ref()?.fresh?;
        let ix = self.tabs.iter().position(|t| t.id == id)?;
        let tab = &self.tabs[ix];
        let view = tab.view();
        let untouched = self.side_range(tab.right).len() == 1
            && !tab.pinned
            && !view.read(cx).can_go(true)
            // It opens on Home beside Home, in a new window (`start_split`).
            && (self.page_icon(view.entity_id()).is_none()
                || self.home_of(view.entity_id()).is_some());
        untouched.then_some(ix)
    }

    /// Whether two panes show the same: the same folder, or Home both.
    fn same_folder_at(&self, a: Spot, b: Spot, cx: &gpui::App) -> bool {
        let home = |spot| self.home_of(self.view_at(spot).entity_id()).is_some();
        if home(a) || home(b) {
            return home(a) && home(b);
        }
        let path = |spot| self.view_at(spot).read(cx).display_path();
        match (path(a), path(b)) {
            (Some(a), Some(b)) => crate::explorer::same_folder(a, b),
            _ => false,
        }
    }

    /// Every tab on one side again.
    fn drop_sides(&mut self, cx: &mut Context<Self>) {
        if let Some(mut sides) = self.sides.take()
            && let Some(compare) = sides.pair.compare.take()
        {
            compare.end(cx);
        }
        for tab in &mut self.tabs {
            tab.right = false;
        }
        self.sort_tabs();
    }

    /// The two sides a saved window had, for its tabs, now open: `ids` are theirs, in the order
    /// they were saved. The other tabs go on the left. One side without `split`.
    pub(super) fn restore_sides(
        &mut self,
        split: Option<&SessionSplit>,
        ids: &[Option<u64>],
        cx: &mut Context<Self>,
    ) {
        self.drop_sides(cx);
        let Some(split) = split else {
            return;
        };
        let right = ids.get(split.right_from..).unwrap_or_default();
        for tab in &mut self.tabs {
            tab.right = right.contains(&Some(tab.id));
        }
        let first = |on_right: bool| {
            let tab = self.tabs.iter().find(|t| t.right == on_right);
            tab.map(|t| t.id)
        };
        let (Some(first_left), Some(first_right)) = (first(false), first(true)) else {
            return;
        };
        let saved = split.shown.map(|ix| ids.get(ix).copied().flatten());
        self.sides = Some(Sides {
            // One that is no longer there, or on the other side, is replaced by `beside_tab`.
            shown: [
                saved[0].unwrap_or(first_left),
                saved[1].unwrap_or(first_right),
            ],
            pair: Pair {
                ratio: split.ratio.clamp(0.2, 0.8),
                synced: split.synced,
                compare: None,
            },
            fresh: None,
        });
    }

    /// The window's two sides as saved: `kept` are the tabs (ids) saved, in order.
    pub(super) fn saved_sides(&self, kept: &[u64]) -> Option<SessionSplit> {
        let sides = self.sides.as_ref()?;
        let place = |id: u64| kept.iter().position(|&k| k == id);
        let right_from = self
            .tabs
            .iter()
            .filter(|t| t.right)
            .find_map(|t| place(t.id))
            .filter(|&at| at > 0)?;
        Some(SessionSplit {
            right_from,
            shown: [
                place(sides.shown[0]).unwrap_or(0),
                place(sides.shown[1]).unwrap_or(right_from),
            ],
            ratio: sides.pair.ratio,
            synced: sides.pair.synced,
            other: serde_json::Map::new(),
        })
    }

    /// Moves tab `ix` to side `right`, before the tab now at `at` (after its last one without),
    /// and shows it there. With one side, the tab goes to a new one beside the others.
    pub(super) fn move_to_side(
        &mut self,
        ix: usize,
        right: bool,
        at: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.len() < 2 || ix >= self.tabs.len() || self.tabs[ix].is_split() {
            return;
        }
        if self.sides.is_some() && self.tabs[ix].right == right {
            return;
        }
        let had_sides = self.sides.is_some();
        let tab = self.take_tab(ix, cx);
        let id = tab.id;
        if had_sides {
            // Before the same tab as asked, now that this one is out. Its side's last tab: the
            // window has one side, with it at the end of the others.
            let at = at.map_or(usize::MAX, |at| if at > ix { at - 1 } else { at });
            self.put_tab(tab, Slot { at, right });
        } else {
            self.slide_in(tab.view().entity_id());
            let left = self.tabs[self.active].id;
            self.two_sides(left, tab);
        }
        self.active = self.tabs.iter().position(|t| t.id == id).unwrap_or(0);
        self.note_shown();
        cx.notify();
    }

    /// Whether the window shows two folders beside each other: a new window starts as the one
    /// used last was (`start_split`).
    pub(crate) fn shows_two(&self) -> bool {
        self.shown().is_two()
    }

    /// A new window starts in two sides, since the one used last had them (#1090): both on what
    /// it opened on, the left one in use. Unsplit before the right one is used, that one closes.
    pub(crate) fn start_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.startup != super::Startup::Done {
            // Once it is where the settings say it starts.
            self.split_at_start = true;
            return;
        }
        let home = self.home_open();
        if self.shows_two() || (self.page_shown() && !home) {
            return;
        }
        let left = self.active_view().clone();
        self.toggle_split(self.spot_in_use(), window, cx);
        // The window opens with both, neither comes in later.
        self.split_cue = (None, crate::motion::Cue::default());
        if home {
            self.open_home_as(false, true, window, cx);
        }
        let right = self.tabs[self.active].id;
        if let Some(sides) = &mut self.sides {
            sides.fresh = Some(right);
        }
        if let Some((tab, pane)) = self.locate(&left) {
            self.activate_pane(tab, pane, window, cx);
        }
    }

    /// The tab menu's "Move to the other side" and "Show beside the current tab": tab `ix` on the
    /// other side of the window, or with the tabs in the sidebar in one tab with the active one.
    pub(super) fn tab_to_other_side(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !Self::horizontal_tabs(cx) {
            self.merge_tabs(ix, self.active, window, cx);
            return;
        }
        self.move_to_side(ix, !self.is_right(ix), None, cx);
        self.focus_active(window, cx);
    }

    /// The tab menu's "Open on the other side too": the folder of tab `ix` in another tab there,
    /// or beside it.
    pub(super) fn copy_tab_to_other_side(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let folder = self
            .tabs
            .get(ix)
            .and_then(|t| t.view().read(cx).display_path().map(PathBuf::from));
        let Some(folder) = folder else {
            return;
        };
        if self.sides.is_some() {
            let end = self.side_range(!self.is_right(ix)).end;
            self.open_folder_tab(folder, end, true, window, cx);
        } else {
            self.split(ix, folder, window, cx);
        }
    }

    /// Exchanges the two sides, their tabs with them. What was in use stays in use.
    pub(super) fn swap_sides(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = &mut self.tabs[self.active];
        if tab.is_split() {
            tab.panes.swap(0, 1);
            tab.active_pane = 1 - tab.active_pane.min(1);
        } else if let Some(sides) = &mut self.sides {
            sides.shown.swap(0, 1);
            for tab in &mut self.tabs {
                tab.right = !tab.right;
            }
            self.sort_tabs();
        } else {
            return;
        }
        // The marks are worked out again, seen from the other side.
        if let Some(pair) = self.pair_mut()
            && pair.compare.is_some()
        {
            pair.compare = Some(CompareState::default());
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    /// The new pane `view` slides in from the right.
    pub(super) fn slide_in(&mut self, view: EntityId) {
        self.split_cue.0 = Some(view);
        self.split_cue.1.fire();
    }

    /// The two sides as they stand: the active tab is the one its side shows, and a side without
    /// tabs is gone.
    pub(super) fn settle_sides(&mut self, cx: &mut Context<Self>) {
        if self.sides.is_none() {
            return;
        }
        let right = self.tabs.iter().filter(|t| t.right).count();
        if right == 0 || right == self.tabs.len() {
            self.drop_sides(cx);
            return;
        }
        self.note_shown();
        if let Some(beside) = self
            .beside_tab()
            .map(|ix| (self.tabs[ix].right, self.tabs[ix].id))
            && let Some(sides) = &mut self.sides
        {
            sides.shown[usize::from(beside.0)] = beside.1;
        }
    }
}

/// The tabs moving between the sidebar and the top.
impl Workspace {
    /// Before each frame: the tabs in the form their place has. On top every tab has one folder
    /// and the window two sides; in the sidebar one tab holds both. Whatever brought the other
    /// form (the setting changed, a session or workspace saved the other way, a tab from another
    /// window) ends up here.
    pub(super) fn settle_tabs(&mut self, cx: &mut Context<Self>) {
        if Self::horizontal_tabs(cx) {
            if self.tabs.iter().any(Tab::is_split) {
                self.part_split_tabs(cx);
            }
            self.settle_sides(cx);
            if self.sides.is_none() {
                for tab in &mut self.tabs {
                    tab.right = false;
                }
            }
        } else if self.sides.is_some() {
            self.join_sides(cx);
        }
    }

    /// Tabs on top: takes every split tab apart. With the active one split, its halves are what
    /// the two sides show and the others' halves go to their sides too; otherwise the window
    /// showed one folder and still does, the halves side by side among the tabs.
    fn part_split_tabs(&mut self, cx: &mut Context<Self>) {
        let Some(front) = self.tabs.get(self.active) else {
            return;
        };
        let in_use = front.view().entity_id();
        let two = self.sides.is_some() || front.is_split();
        let front = front.is_split().then_some(front.id);
        let mut halves = Vec::new();
        for tab in std::mem::take(&mut self.tabs) {
            if !tab.is_split() {
                self.tabs.push(tab);
                continue;
            }
            let was_front = Some(tab.id) == front;
            let plain = tab.merged.is_none();
            let (mut left, mut right, mut pair) = tab.part();
            // The marks were for the two as one tab: they are worked out again.
            let compared = pair.compare.take().map(|state| state.end(cx)).is_some();
            left.right = false;
            right.right = two;
            if was_front && self.sides.is_none() {
                self.sides = Some(Sides {
                    shown: [left.id, right.id],
                    pair: Pair {
                        compare: compared.then(CompareState::default),
                        ..pair
                    },
                    fresh: None,
                });
            }
            halves.push(Halves {
                ids: [left.id, right.id],
                plain,
            });
            self.tabs.extend([left, right]);
        }
        self.active = self
            .tabs
            .iter()
            .position(|t| t.view().entity_id() == in_use)
            .unwrap_or(0);
        self.sort_tabs();
        self.parted = Some(Parted {
            tabs: self.tabs.iter().map(|t| t.id).collect(),
            halves,
        });
    }

    /// Tabs in the sidebar: the two tabs shown become one split tab where the left one was, and
    /// so do the split tabs taken apart when the tabs moved to the top, while the tabs are still
    /// the same ones. The others keep their order.
    fn join_sides(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown();
        let (left, right) = (shown.get(0), shown.get(1));
        let Some(mut sides) = self.sides.take() else {
            return;
        };
        let compared = sides
            .pair
            .compare
            .take()
            .map(|state| state.end(cx))
            .is_some();
        let mut ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let parted = self.parted.take().filter(|parted| {
            let mut then = parted.tabs.clone();
            ids.sort_unstable();
            then.sort_unstable();
            ids == then
        });
        let in_use = self.tabs[self.active].view().entity_id();
        if let (Some(left), Some(right)) = (left, right) {
            let ids = [self.tabs[left.tab].id, self.tabs[right.tab].id];
            let plain = sides.fresh == Some(ids[1])
                || parted
                    .as_ref()
                    .is_some_and(|p| p.halves.iter().any(|h| h.ids == ids && h.plain));
            let pair = Pair {
                compare: compared.then(CompareState::default),
                ..sides.pair
            };
            self.join_halves(Halves { ids, plain }, pair);
        }
        for halves in parted.into_iter().flat_map(|parted| parted.halves) {
            self.join_halves(halves, Pair::default());
        }
        for tab in &mut self.tabs {
            if let Some(pane) = tab.panes.iter().position(|p| p.view.entity_id() == in_use) {
                tab.active_pane = pane;
            }
        }
        self.active = self
            .tabs
            .iter()
            .position(|t| t.view().entity_id() == in_use)
            .unwrap_or(0);
        self.sort_tabs();
    }

    /// Makes one split tab of `halves`, where the left one is. Not when one of them is part of
    /// another by now.
    fn join_halves(&mut self, halves: Halves, pair: Pair) {
        let single = |id: u64| self.tabs.iter().position(|t| t.id == id && !t.is_split());
        let (Some(left), Some(right)) = (single(halves.ids[0]), single(halves.ids[1])) else {
            return;
        };
        let right_tab = self.tabs.remove(right);
        let left = if right < left { left - 1 } else { left };
        let left_tab = self.tabs.remove(left);
        let mut tab = left_tab.join(right_tab, pair);
        if halves.plain {
            tab.merged = None;
        }
        self.tabs.insert(left, tab);
    }
}

impl Tab {
    /// Both halves of a split tab as tabs of their own, left and right, with what they shared. A
    /// tab put together from two (`Merged`) comes apart into them as they were; otherwise the
    /// halves that keep their folder are pinned.
    pub(super) fn part(mut self) -> (Self, Self, Pair) {
        let merged = self.merged.take();
        let pair = std::mem::take(&mut self.pair);
        let out = merged
            .as_ref()
            .and_then(|m| {
                self.panes
                    .iter()
                    .position(|p| p.view.entity_id() == m.side())
            })
            .unwrap_or(self.panes.len() - 1);
        let mut pane = self.panes.remove(out);
        self.active_pane = 0;
        let stays_pinned = self.pinned && self.panes.iter().all(|p| !p.free);
        let pinned = self.pinned && !pane.free;
        pane.free = false;
        let mut other = Self::new(pane);
        if let Some(merged) = merged {
            if merged.give_back(&mut other) {
                self.pinned = false;
                self.name = None;
            }
        } else {
            other.pinned = pinned;
            self.pinned = stays_pinned;
            if !stays_pinned {
                other.name = self.name.take().filter(|_| pinned);
            }
        }
        self.hold_all();
        if out == 0 {
            (other, self, pair)
        } else {
            (self, other, pair)
        }
    }

    /// One split tab of this one on the left and `right`, which closing the split gives back
    /// (`Merged`, #1300). Pinned when either was; the side that wasn't still goes anywhere.
    pub(super) fn join(mut self, right: Self, pair: Pair) -> Self {
        let carried = right.pinned && !self.pinned;
        let pinned = self.pinned || right.pinned;
        self.merged = Some(Merged::of(&right, carried));
        for pane in &mut self.panes {
            pane.free = pinned && !self.pinned;
        }
        let free = pinned && !right.pinned;
        self.panes.extend(right.panes.into_iter().map(|mut pane| {
            pane.free = free;
            pane
        }));
        if carried {
            self.name = right.name;
        }
        self.pinned = pinned;
        self.pair = pair;
        self
    }
}
