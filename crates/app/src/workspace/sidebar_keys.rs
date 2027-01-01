// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The keyboard in the sidebar, and F6 between the parts of the window (#322).
//!
//! F6 (Shift+F6 back) moves the keyboard from the file list to the sidebar, the path bar, the
//! pane row's buttons (`explorer/toolbar.rs`), the search box and back to the list, as in File
//! Explorer. In the sidebar the arrow keys move a cursor over its rows (favorites, the Recycle
//! Bin, section headings, the folder tree): Right expands or steps into a folder, Left collapses
//! it or goes up to its parent, Enter or Space opens it (the keyboard then goes to the list, as
//! after a click) and Escape goes back to the list. The row under the cursor is reported to
//! screen readers as the focused item. On the Shelf's items Space selects instead, Shift with the
//! arrows and Ctrl+A select more, and Delete takes them off the Shelf (`shelf_view/card.rs`).
//!
//! The sidebar takes the keyboard only through F6 and a click on one of the Shelf's items: it
//! tracks its focus handle only while that handle is focused, so any other click in the sidebar
//! leaves the keyboard where it was (in the list).
//!
//! Rows say what they do through [`NavRow`]; the same actions answer a screen reader asking to
//! click, expand or collapse a row (which also works for a row scrolled out of sight). Rows are
//! recorded only while the keyboard is in the sidebar or a screen reader is attached, so the
//! sidebar costs nothing more otherwise. Their order is where they were drawn last frame (top to
//! bottom, then left to right), which also walks the grid of favorite tiles.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    Bounds, Context, Div, Pixels, SharedString, Stateful, Window, actions, canvas, div, prelude::*,
};

use super::Workspace;
use super::sidebar::Run;
use crate::a11y::A11yExt as _;
use crate::key_reorder::KeyMove;
use crate::keynav::step_around;
use crate::settings::{PinSlot, SettingsStore};
use crate::theme;

actions!(
    sidebar_keys,
    [
        /// F6: the keyboard goes to the next part of the window (list, sidebar, path bar, the pane
        /// row's buttons, search).
        FocusNextRegion,
        /// Shift+F6: the previous part.
        FocusPrevRegion,
        /// Tab: the keyboard goes to the next stop (see [`Stop`]).
        FocusNextStop,
        /// Shift+Tab: the previous stop.
        FocusPrevStop,
        SidebarUp,
        SidebarDown,
        SidebarFirst,
        SidebarLast,
        /// Right: expand, or into the expanded folder.
        SidebarIn,
        /// Left: collapse, or up to the parent.
        SidebarOut,
        /// Enter: open the row.
        SidebarOpen,
        /// Escape: the Shelf's selection goes first, then back to the list.
        SidebarLeave,
        /// Shift+F10 or the Menu key (with or without Shift): the row's menu, beside it.
        SidebarMenu,
        /// F2: renames the row, where its menu has Rename (a favorite, a drive, a network
        /// place), as that item does (#795).
        SidebarRename,
        /// Space: selects an item of the Shelf's card or takes it out of the selection; opens any
        /// other row.
        SidebarToggle,
        /// Shift+Up and Shift+Down: the selection on the Shelf's card reaches one item further.
        SidebarExtendUp,
        SidebarExtendDown,
        /// Ctrl+A: every item on the Shelf's card.
        SidebarSelectAll,
        /// Delete: takes selected items off the Shelf, or deletes the focused tree folder to the
        /// Recycle Bin.
        SidebarTakeOff,
        /// Shift+Delete: permanently deletes the focused tree folder.
        SidebarDeletePermanent
    ]
);

pub(crate) fn bind_keys(cx: &mut gpui::App) {
    let sidebar = Some("Sidebar");
    cx.bind_keys([
        gpui::KeyBinding::new("up", SidebarUp, sidebar),
        gpui::KeyBinding::new("down", SidebarDown, sidebar),
        gpui::KeyBinding::new("home", SidebarFirst, sidebar),
        gpui::KeyBinding::new("end", SidebarLast, sidebar),
        gpui::KeyBinding::new("right", SidebarIn, sidebar),
        gpui::KeyBinding::new("left", SidebarOut, sidebar),
        gpui::KeyBinding::new("enter", SidebarOpen, sidebar),
        gpui::KeyBinding::new("space", SidebarToggle, sidebar),
        gpui::KeyBinding::new("shift-up", SidebarExtendUp, sidebar),
        gpui::KeyBinding::new("shift-down", SidebarExtendDown, sidebar),
        gpui::KeyBinding::new("ctrl-a", SidebarSelectAll, sidebar),
        gpui::KeyBinding::new("delete", SidebarTakeOff, sidebar),
        gpui::KeyBinding::new("shift-delete", SidebarDeletePermanent, sidebar),
        gpui::KeyBinding::new("escape", SidebarLeave, sidebar),
        gpui::KeyBinding::new("shift-f10", SidebarMenu, sidebar),
        gpui::KeyBinding::new("menu", SidebarMenu, sidebar),
        gpui::KeyBinding::new("shift-menu", SidebarMenu, sidebar),
        gpui::KeyBinding::new("f2", SidebarRename, sidebar),
        // A space typed in a rename box in the sidebar is text, not "open the row" (#807).
        gpui::KeyBinding::new("space", gpui::NoAction, Some("Sidebar > TextInput")),
    ]);
}

/// Opens a row (a click on it).
pub(super) type Open = Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>;
/// Expands (`true`) or collapses a row.
pub(super) type Expand = Rc<dyn Fn(&mut Workspace, bool, &mut Context<Workspace>)>;
/// A row's menu, as its right click lists it.
pub(super) type RowMenu =
    Rc<dyn Fn(&Workspace, &mut Context<Workspace>) -> Vec<super::sidebar::SidebarRow>>;

/// Where a row was drawn, set while painting.
type DrawnAt = Rc<Cell<Option<Bounds<Pixels>>>>;

/// What a sidebar row does, for the keyboard and screen readers.
#[derive(Clone)]
pub(super) struct NavRow {
    /// Nesting: 0 for section headings, more for what is under them (Left goes up to the row
    /// before it with less).
    pub(super) depth: usize,
    /// Expanded or not, for rows that can be.
    pub(super) expanded: Option<bool>,
    pub(super) open: Open,
    pub(super) expand: Option<Expand>,
    /// The rows of its right-click menu, which Shift+F10 and the Menu key open too (#795).
    pub(super) menu: Option<RowMenu>,
    /// A favorite, or a group of them, that Shift+Alt with the arrows moves, as a drag does (#836).
    pub(super) pin: Option<Movable>,
    /// A section's heading, which Shift+Alt with Up and Down moves among the sections (R-2).
    pub(super) section: Option<crate::layout::Item>,
}

/// What Shift+Alt with the arrows moves in the favorites.
#[derive(Clone)]
pub(super) enum Movable {
    /// A favorite: its folder, and its place among the tiles or in the list.
    Favorite(std::path::PathBuf, PinSlot),
    /// A group (#1272), by its name.
    Group(String),
}

/// The parts of the sidebar with rows, in the order the keyboard goes through them. Each scrolls
/// on its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Part {
    /// The places above the tabs, and the tabs' heading.
    #[default]
    Above,
    /// The sections arranged below the tabs.
    Below,
    /// Always in view: the Shelf's card and under it the bottom row (`sidebar/foot.rs`), whose
    /// buttons are side by side.
    Foot,
}

/// The sidebar's keyboard state (in `sidebar::Sidebar`).
#[derive(Default)]
pub(super) struct SidebarKeys {
    /// The keyboard is in the sidebar (as of this frame).
    pub(super) focused: Cell<bool>,
    /// Rows drawn this frame, by key, with where they were drawn (set while painting) and
    /// the part of the sidebar they are in.
    rows: RefCell<HashMap<SharedString, (NavRow, DrawnAt, Part)>>,
    /// The runs of folders in the trees of which only the rows in view are drawn, and so in
    /// `rows`; the keyboard goes to the others too.
    runs: RefCell<Vec<Rc<Run>>>,
    /// The part the rows being drawn are in.
    pub(super) part: Cell<Part>,
    /// How much deeper the rows being drawn are than they say: 1 for the favorites in a group,
    /// which are under its title, though they are drawn no further in.
    pub(super) nest: Cell<usize>,
    /// The row under the cursor.
    pub(super) cursor: RefCell<Option<SharedString>>,
    /// A sidebar row was clicked last (#1045): the keyboard stays in the list, but F2 there with
    /// nothing selected renames the favorite of the folder shown.
    clicked: Rc<Cell<bool>>,
    /// The current folder's row, where the cursor starts.
    here: RefCell<Option<SharedString>>,
    /// When the current folder has no row (its parents are collapsed), the row of its nearest
    /// drawn ancestor, with how deep that folder is: the deepest one wins.
    nearest: RefCell<Option<(usize, SharedString)>>,
    /// Scroll the cursor's row into view once it has been drawn.
    reveal: Cell<bool>,
    /// Where the favorite under the cursor was just moved with the keyboard, as screen readers
    /// are told it ("2 of 6", #836), until the cursor moves.
    said: RefCell<Option<String>>,
}

impl SidebarKeys {
    /// A new frame of the sidebar: forgets the rows (they are recorded again as they are drawn).
    /// Returns where the cursor's row was drawn last frame, when it is to be scrolled into view,
    /// and the part it is in.
    pub(super) fn start_frame(&self) -> Option<(Bounds<Pixels>, Part)> {
        self.enter(Part::Above);
        let reveal = self
            .reveal
            .get()
            .then(|| {
                // The Shelf's list scrolls to its items itself.
                let cursor = (self.cursor.borrow().clone())
                    .filter(|key| !super::shelf_view::is_item(key))?;
                if let Some((_, at, part)) = self.rows.borrow().get(&cursor) {
                    return Some((at.get()?, *part));
                }
                let (run, ix) = self.in_run(&cursor)?;
                Some((run.bounds(ix)?, run.part()))
            })
            .flatten();
        // The rows note where they are only once the keyboard is in the sidebar: a cursor that
        // was put on a row as the keyboard came in is scrolled to a frame later.
        if reveal.is_some() || !self.rows.borrow().is_empty() {
            self.reveal.set(false);
        }
        self.rows.borrow_mut().clear();
        self.runs.borrow_mut().clear();
        self.here.borrow_mut().take();
        self.nearest.borrow_mut().take();
        reveal
    }

    /// The part of the sidebar whose rows are being drawn.
    pub(super) fn part(&self) -> Part {
        self.part.get()
    }

    /// The rows drawn from here on are in `part`. Returns the part they were in before.
    pub(super) fn enter(&self, part: Part) -> Part {
        self.part.replace(part)
    }

    /// Puts the cursor on the row `key`, which is scrolled into view once it is drawn.
    pub(super) fn go_to(&self, key: SharedString) {
        *self.cursor.borrow_mut() = Some(key);
        self.said.borrow_mut().take();
        self.reveal.set(true);
    }

    /// Notes a run of folders drawn this frame, while the rows are noted (`Sidebar::nav_row`).
    pub(super) fn add_run(&self, run: &Rc<Run>) {
        if self.focused.get() || crate::a11y::active() {
            self.runs.borrow_mut().push(Rc::clone(run));
        }
    }

    /// The run the row `key` is in, and which one it is there.
    pub(super) fn in_run(&self, key: &str) -> Option<(Rc<Run>, usize)> {
        (self.runs.borrow().iter()).find_map(|run| Some((Rc::clone(run), run.find(key)?)))
    }

    /// Rows with their depth in the order they were drawn: top to bottom, then left to right. Rows
    /// not drawn yet come last, in no particular order. Of the rows out of view in a run, only the
    /// ones a key can go to are here.
    fn ordered(&self) -> Vec<(SharedString, usize)> {
        let rows = self.rows.borrow();
        let mut out: Vec<_> = rows
            .iter()
            // The Shelf's list makes its first row to measure it, also when it is scrolled away.
            .filter(|(key, (_, at, _))| at.get().is_some() || !super::shelf_view::is_item(key))
            .map(|(key, (row, at, part))| (key.clone(), row.depth, at.get(), *part))
            .collect();
        let cursor = (self.cursor.borrow().as_ref()).and_then(|key| self.in_run(key));
        for run in self.runs.borrow().iter() {
            let at = (cursor.as_ref()).and_then(|(on, ix)| Rc::ptr_eq(on, run).then_some(*ix));
            for ix in run.reachable(at) {
                let key = run.key(ix);
                if !rows.contains_key(&key) {
                    out.push((key, run.nav_depth(), run.bounds(ix), run.part()));
                }
            }
        }
        // The parts one after the other, whatever each is scrolled to.
        out.sort_by(|a, b| {
            let key = |b: Option<Bounds<Pixels>>| {
                b.map_or((f32::MAX, f32::MAX), |b| {
                    (f32::from(b.top()).round(), f32::from(b.left()))
                })
            };
            a.3.cmp(&b.3).then_with(|| {
                key(a.2)
                    .partial_cmp(&key(b.2))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        });
        (out.into_iter())
            .map(|(key, depth, ..)| (key, depth))
            .collect()
    }

    /// Notes that the row `key`, drawn this frame, is a folder above the current one, `depth`
    /// components deep. The deepest such row is where F6 lands when the current folder has no row.
    pub(super) fn note_ancestor(&self, depth: usize, key: &SharedString) {
        let mut nearest = self.nearest.borrow_mut();
        if nearest.as_ref().is_none_or(|(d, _)| depth > *d) {
            *nearest = Some((depth, key.clone()));
        }
    }

    /// Where the cursor starts: the current folder's row, else its nearest drawn ancestor's.
    fn start_row(&self) -> Option<SharedString> {
        self.here
            .borrow()
            .clone()
            .or_else(|| self.nearest.borrow().as_ref().map(|(_, k)| k.clone()))
    }

    pub(super) fn row(&self, key: &SharedString) -> Option<NavRow> {
        self.rows.borrow().get(key).map(|(row, ..)| row.clone())
    }

    /// Notes that the row `key`, drawn this frame, is the favorite `path` at `slot`: Shift+Alt
    /// with the arrows moves it (#836). For a row drawn by code that doesn't know its place
    /// among the favorites (the folder tree's).
    pub(super) fn set_pin(&self, key: &SharedString, path: &std::path::Path, slot: PinSlot) {
        if let Some((row, ..)) = self.rows.borrow_mut().get_mut(key) {
            row.pin = Some(Movable::Favorite(path.to_path_buf(), slot));
        }
    }

    /// What screen readers are told after a favorite moved (#836), while the cursor stays on it.
    pub(super) fn said(&self) -> Option<String> {
        self.said.borrow().clone()
    }

    /// Tells screen readers `text` (a section moved, hidden or shown, the sections reset), until
    /// the cursor moves.
    pub(super) fn tell(&self, text: String) {
        *self.said.borrow_mut() = Some(text);
    }

    /// Whether the row with `key` is a button of the bottom row.
    fn in_bottom_row(&self, key: &SharedString) -> bool {
        let rows = self.rows.borrow();
        rows.get(key).is_some_and(|(.., part)| *part == Part::Foot)
            && !super::shelf_view::is_item(key)
    }

    /// Where the row with `key` was last drawn.
    fn drawn_at(&self, key: &SharedString) -> Option<Bounds<Pixels>> {
        if let Some((_, at, _)) = self.rows.borrow().get(key) {
            return at.get();
        }
        let (run, ix) = self.in_run(key)?;
        run.bounds(ix)
    }
}

impl Workspace {
    /// Whether the sidebar can take the keyboard (shown, not collapsed to its icons).
    pub(super) fn sidebar_takes_keys(&self) -> bool {
        // Not while it is collapsed, nor while it has nothing to show and isn't drawn.
        !crate::theme::sidebar_gone() && !self.sidebar_is_rail()
    }

    /// The part of the window the keyboard is in.
    fn region(&self, window: &Window, cx: &gpui::App) -> Region {
        if self.sidebar.read(cx).focus.is_focused(window) {
            return Region::Sidebar;
        }
        if self.page_search_focused(window, cx) {
            return Region::Search;
        }
        let view = self.active_view().read(cx);
        if view.toolbar_held(window) || self.recycle_bar_held(window, cx) {
            return Region::Toolbar;
        }
        if view.error_toast_held(window) {
            return Region::Notice;
        }
        if view.tag_list_held(window, cx) {
            return Region::Tags;
        }
        match view.typing_in(window, cx) {
            Some(crate::explorer::TypingIn::PathBar) => Region::PathBar,
            Some(crate::explorer::TypingIn::Search) => Region::Search,
            None => Region::List,
        }
    }

    pub(super) fn focus_next_region(
        &mut self,
        _: &FocusNextRegion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_region(true, window, cx);
    }

    pub(super) fn focus_prev_region(
        &mut self,
        _: &FocusPrevRegion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_region(false, window, cx);
    }

    pub(super) fn focus_next_stop(
        &mut self,
        _: &FocusNextStop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.step_stop(true, window, cx) {
            cx.propagate();
        }
    }

    pub(super) fn focus_prev_stop(
        &mut self,
        _: &FocusPrevStop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.step_stop(false, window, cx) {
            cx.propagate();
        }
    }

    /// The stop the keyboard is on, or `None` when it is somewhere that keeps Tab: a menu, a
    /// dialog, a rename box, a page, Quick Look.
    fn stop(&self, window: &Window, cx: &gpui::App) -> Option<Stop> {
        if self.sidebar.read(cx).focus.is_focused(window) {
            return Some(Stop::Sidebar);
        }
        if self.page_search_focused(window, cx) {
            return Some(Stop::Search);
        }
        let view = self.active_view().read(cx);
        if view.toolbar_held(window) || self.recycle_bar_held(window, cx) {
            return Some(Stop::Toolbar);
        }
        match view.typing_in(window, cx) {
            Some(crate::explorer::TypingIn::PathBar) => return Some(Stop::PathBar),
            Some(crate::explorer::TypingIn::Search) => return Some(Stop::Search),
            None if view.panel_held(window) => return Some(Stop::Search),
            None => {}
        }
        if let Some(page) = self.page_focus(cx) {
            return ((self.home_open() || self.recycle_open()) && page.is_focused(window))
                .then_some(Stop::List(0));
        }
        self.drawn()
            .spots()
            .position(|spot| {
                let view = self.view_at(spot).read(cx);
                gpui::Focusable::focus_handle(view, cx).is_focused(window) && !view.list_keeps_tab()
            })
            .map(Stop::List)
    }

    /// Every stop, in the order Tab goes (see [`Stop`]).
    fn stops(&self, cx: &mut gpui::App) -> Vec<Stop> {
        let page = self.page_focus(cx).is_some();
        let lists = if page {
            1
        } else {
            self.drawn().spots().count()
        };
        let mut ring: Vec<Stop> = (0..lists).map(Stop::List).collect();
        if self.sidebar_takes_keys() {
            ring.push(Stop::Sidebar);
        }
        // A page replaces the panes, the path bar, the pane row and the search box with it: they
        // aren't drawn, so the keyboard can't be left on them. A page's own search box (#559) is
        // reached with Ctrl+F and F6, the Recycle Bin's command bar (#1042) with F6, and they
        // aren't in the round either (see `step_stop`).
        if !page {
            ring.extend([Stop::PathBar, Stop::Toolbar, Stop::Search]);
        } else if !self.sidebar_takes_keys() && self.shown_page_search(cx).is_some() {
            // With the sidebar collapsed the page would be the only stop and Tab would go
            // nowhere: its search box is in the round then (#795).
            ring.push(Stop::Search);
        }
        ring
    }

    /// Whether the keyboard is in the search box of the page the active tab shows.
    fn page_search_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.shown_page_search(cx)
            .is_some_and(|search| search.read(cx).is_focused(window, cx))
    }

    /// Tab (`forward`) or Shift+Tab: one stop on. `false` when the keyboard isn't on a stop, so
    /// the key is left to whatever else wants it.
    pub(super) fn step_stop(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(now) = self.stop(window, cx) else {
            return false;
        };
        // The Home page's sections are stops of their own.
        if now == Stop::List(0) && self.home_open() && self.home_tab_section(forward, cx) {
            return true;
        }
        let ring = self.stops(cx);
        // From a page's own search box or command bar: Tab goes on into the page, Shift+Tab to the
        // stop before it, as from the folder's box.
        if matches!(now, Stop::Search | Stop::Toolbar)
            && self.page_focus(cx).is_some()
            && !ring.contains(&now)
        {
            let next = if forward {
                ring[0]
            } else {
                ring[ring.len() - 1]
            };
            self.focus_stop(next, forward, window, cx);
            return true;
        }
        // Home's path bar (#479) is reached with Ctrl+L and F6, not in the round: Tab goes on
        // into the page under it, Shift+Tab back to the stop before the page.
        if now == Stop::PathBar && !ring.contains(&Stop::PathBar) {
            self.active_view()
                .update(cx, |e, cx| e.cancel_path_edit(window, cx));
            let next = if forward {
                Stop::List(0)
            } else {
                ring[ring.len() - 1]
            };
            self.focus_stop(next, forward, window, cx);
            return true;
        }
        let at = ring.iter().position(|s| *s == now).unwrap_or(0);
        let next = ring[step_around(Some(at), ring.len(), forward)];
        if now == Stop::PathBar {
            self.active_view()
                .update(cx, |e, cx| e.cancel_path_edit(window, cx));
        }
        self.focus_stop(next, forward, window, cx);
        true
    }

    fn focus_stop(
        &mut self,
        stop: Stop,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match stop {
            Stop::List(pane) => {
                if self.home_open() {
                    self.home_enter(forward, cx);
                }
                // A page is the only list there is.
                let on_page = self.page_focus(cx).is_some();
                match self.drawn().get(pane) {
                    Some(spot) if !on_page && spot != self.spot_in_use() => {
                        self.activate_pane(spot.tab, spot.pane, window, cx);
                    }
                    _ => self.focus_active(window, cx),
                }
            }
            Stop::Toolbar => self.focus_region(Region::Toolbar, window, cx),
            Stop::Sidebar => self.focus_region(Region::Sidebar, window, cx),
            Stop::PathBar => self.focus_region(Region::PathBar, window, cx),
            Stop::Search => self.focus_region(Region::Search, window, cx),
        }
    }

    fn step_region(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let order = Region::ORDER;
        let now = self.region(window, cx);
        let at = order.iter().position(|r| *r == now).unwrap_or(0);
        let sidebar = self.sidebar_takes_keys();
        // A page replaces the pane row, the search box and (but on Home, #479) the path bar
        // with it: F6 skips them, as Tab does (`stops`), or the keyboard is left on something
        // not drawn (#795). A page's own search box is an area of its own, and so is the Recycle
        // Bin's command bar (#1042).
        let page = self.page_focus(cx).is_some();
        let error = self.active_view().read(cx).error_toast_shown();
        let tags = self.active_view().read(cx).tag_corner_shown(cx);
        let drawn = |region: Region| match region {
            Region::Tags => !page && tags,
            Region::Sidebar => sidebar,
            Region::Toolbar => !page || self.recycle_open(),
            Region::PathBar => !page || self.home_open(),
            Region::Search => !page || self.shown_page_search(cx).is_some(),
            // Only while an error is up (#795).
            Region::Notice => !page && error,
            Region::List => true,
        };
        let mut next = at;
        let next = loop {
            next = step_around(Some(next), order.len(), forward);
            if drawn(order[next]) {
                break order[next];
            }
        };
        if now == Region::PathBar {
            self.active_view()
                .update(cx, |e, cx| e.cancel_path_edit(window, cx));
        }
        self.focus_region(next, window, cx);
    }

    pub(super) fn focus_region(
        &mut self,
        region: Region,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = self.active_view().clone();
        match region {
            Region::Sidebar => {
                let keys = &self.sidebar.read(cx).keys;
                let known = keys.cursor.borrow().as_ref().is_some_and(|c| {
                    keys.rows.borrow().contains_key(c) || keys.in_run(c).is_some()
                });
                if !known {
                    let start = keys.start_row();
                    *keys.cursor.borrow_mut() = start;
                }
                keys.reveal.set(true);
                let focus = self.sidebar.read(cx).focus.clone();
                window.focus(&focus, cx);
                // Where the rows are is known one frame later (`start_frame`).
                crate::redraw::after_this_frame(window);
                cx.notify();
            }
            Region::PathBar => match self.home_focus(cx) {
                // Home draws the path bar too (#479).
                Some(home) => view.update(cx, |e, cx| e.edit_path_on_home(home, window, cx)),
                None => view.update(cx, |e, cx| {
                    e.focus_path_bar(&crate::explorer::FocusPathBar, window, cx);
                }),
            },
            Region::Toolbar => {
                if !self.focus_recycle_bar(window, cx) {
                    view.update(cx, |e, cx| e.focus_toolbar(window, cx));
                }
            }
            Region::Search => {
                if !self.focus_page_search(window, cx) {
                    view.update(cx, |e, cx| {
                        e.focus_filter(&crate::explorer::FocusFilter, window, cx);
                    });
                }
            }
            Region::Tags => view.update(cx, |e, cx| e.hold_tag_list(window, cx)),
            Region::Notice => {
                view.update(cx, |e, cx| {
                    e.focus_error_toast(window, cx);
                });
            }
            Region::List => self.focus_active(window, cx),
        }
    }

    /// Puts the keyboard in the sidebar, on the row `key`, in view.
    pub(super) fn focus_sidebar_row(
        &mut self,
        key: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_region(Region::Sidebar, window, cx);
        *self.sidebar.read(cx).keys.cursor.borrow_mut() = Some(key);
    }

    /// Moves the cursor to the row `pick` chooses from the rows in order, each with its depth, and
    /// the cursor's place.
    fn move_sidebar_cursor(
        &mut self,
        pick: impl FnOnce(&[(SharedString, usize)], Option<usize>) -> Option<usize>,
        cx: &mut Context<Self>,
    ) {
        let keys = &self.sidebar.read(cx).keys;
        let rows = keys.ordered();
        let at = keys
            .cursor
            .borrow()
            .as_ref()
            .and_then(|c| rows.iter().position(|(k, _)| k == c));
        if let Some(to) = pick(&rows, at).and_then(|ix| rows.get(ix)) {
            keys.go_to(to.0.clone());
            cx.notify();
        }
    }

    /// Whether the keyboard is on the sidebar's rows, not in a box in it (a rename).
    fn on_sidebar_rows(&self, window: &Window, cx: &gpui::App) -> bool {
        self.sidebar.read(cx).focus.is_focused(window)
    }

    /// What Shift+Alt with the arrows moved is somewhere else: it stays in view with the cursor on
    /// it, and screen readers are told `said`.
    pub(super) fn moved_by_key(&self, said: String, cx: &mut Context<Self>) {
        let keys = &self.sidebar.read(cx).keys;
        keys.tell(said);
        keys.reveal.set(true);
        self.sidebar.update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    /// Shift+Alt with the arrows, Home or End: the favorite under the cursor moves among the
    /// tiles or in the list, saved as a drag saves it (`move_pin`), with the cursor on it, and
    /// screen readers are told its new place (#836). A group moves among the groups the same way.
    /// Other rows don't move.
    pub(super) fn sidebar_move_pin(&mut self, to: KeyMove, cx: &mut Context<Self>) {
        let Some(row) = self.sidebar.read(cx).cursor_row() else {
            return;
        };
        // A section's heading: the section moves among the ones drawn (R-2), the keyboard stays
        // on its heading, and screen readers are told where it went ("Network, 3 of 5").
        if let Some(section) = row.section {
            let shown = super::arrange::sidebar_shown(cx);
            let mut moved = None;
            SettingsStore::global(cx).update(cx, |s, cx| {
                s.update(
                    |st| moved = crate::layout::move_among(st, section, &shown, to),
                    cx,
                );
            });
            if let Some((place, count)) = moved {
                self.moved_by_key(crate::layout::moved_text(section, place, count), cx);
            }
            return;
        }
        match row.pin {
            Some(Movable::Group(name)) => self.move_group_by_key(&name, to, cx),
            Some(Movable::Favorite(path, PinSlot::Tile(at))) => {
                let places = std::sync::Arc::clone(&self.active_view().read(cx).places);
                let settings = &SettingsStore::global(cx).read(cx).settings;
                let count = settings.tiles(&places).len();
                if let Some(place) = crate::key_reorder::target(at, count, to) {
                    self.move_pin(&path, PinSlot::Tile(place), cx);
                    self.moved_by_key(crate::key_reorder::position_text(place, count), cx);
                }
            }
            Some(Movable::Favorite(path, slot)) => self.move_listed_by_key(&path, slot, to, cx),
            None => {}
        }
    }

    pub(super) fn sidebar_up(&mut self, _: &SidebarUp, _: &mut Window, cx: &mut Context<Self>) {
        if self.step_shelf(false, false, cx) {
            return;
        }
        // The bottom row's buttons are side by side: up from any of them is what is above the row,
        // the last item of the Shelf's card while it is open.
        if self.cursor_in_foot(cx) {
            if !self.to_last_on_shelf(cx) {
                let start = self.foot_start(cx);
                self.move_sidebar_cursor(|_, _| start?.checked_sub(1), cx);
            }
            return;
        }
        self.move_sidebar_cursor(|_, at| Some(at.map_or(0, |ix| ix.saturating_sub(1))), cx);
    }

    pub(super) fn sidebar_down(&mut self, _: &SidebarDown, _: &mut Window, cx: &mut Context<Self>) {
        if self.step_shelf(true, false, cx) {
            return;
        }
        self.move_sidebar_cursor(
            |rows, at| Some(at.map_or(0, |ix| (ix + 1).min(rows.len().saturating_sub(1)))),
            cx,
        );
    }

    pub(super) fn sidebar_first(
        &mut self,
        _: &SidebarFirst,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_sidebar_cursor(|_, _| Some(0), cx);
    }

    pub(super) fn sidebar_last(&mut self, _: &SidebarLast, _: &mut Window, cx: &mut Context<Self>) {
        self.move_sidebar_cursor(|rows, _| rows.len().checked_sub(1), cx);
    }

    pub(super) fn sidebar_toggle_row(
        &mut self,
        _: &SidebarToggle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.toggle_shelf_item(cx) {
            self.sidebar_open(&SidebarOpen, window, cx);
        }
    }

    pub(super) fn sidebar_extend_up(
        &mut self,
        _: &SidebarExtendUp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.on_sidebar_rows(window, cx) || !self.step_shelf(false, true, cx) {
            cx.propagate();
        }
    }

    pub(super) fn sidebar_extend_down(
        &mut self,
        _: &SidebarExtendDown,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.on_sidebar_rows(window, cx) || !self.step_shelf(true, true, cx) {
            cx.propagate();
        }
    }

    pub(super) fn sidebar_select_all(
        &mut self,
        _: &SidebarSelectAll,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.on_sidebar_rows(window, cx) || !self.select_all_on_shelf(cx) {
            cx.propagate();
        }
    }

    pub(super) fn sidebar_take_off(
        &mut self,
        _: &SidebarTakeOff,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.on_sidebar_rows(window, cx) {
            cx.propagate();
            return;
        }
        if self.take_off_shelf(cx) {
            return;
        }
        if !self.sidebar_delete_folder(false, window, cx) {
            cx.propagate();
        }
    }

    pub(super) fn sidebar_delete_permanent(
        &mut self,
        _: &SidebarDeletePermanent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.on_sidebar_rows(window, cx)
            || !self.sidebar_delete_folder(true, window, cx)
        {
            cx.propagate();
        }
    }

    /// Deletes the focused tree folder (to the Recycle Bin, or permanently when `forever` is
    /// true) if its context menu allows deleting it.
    fn sidebar_delete_folder(
        &mut self,
        forever: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(menu) = self.sidebar.read(cx).cursor_row().and_then(|r| r.menu) else {
            return false;
        };
        let delete = menu(self, cx).into_iter().find_map(|(_, action)| match action {
            super::sidebar::SidebarAction::DeleteFolder { path, .. } => {
                Some(super::sidebar::SidebarAction::DeleteFolder { path, forever })
            }
            _ => None,
        });
        let Some(action) = delete else {
            return false;
        };
        self.run_sidebar_action(action, window, cx);
        true
    }

    /// The cursor is on a button of the bottom row, where Left and Right go to the one beside it.
    fn cursor_in_foot(&self, cx: &gpui::App) -> bool {
        let keys = &self.sidebar.read(cx).keys;
        let cursor = keys.cursor.borrow().clone();
        cursor.is_some_and(|key| keys.in_bottom_row(&key))
    }

    /// Where the first button of the bottom row is among the rows in order.
    fn foot_start(&self, cx: &gpui::App) -> Option<usize> {
        let keys = &self.sidebar.read(cx).keys;
        let rows = keys.ordered();
        rows.iter().position(|(key, _)| keys.in_bottom_row(key))
    }

    pub(super) fn sidebar_in(&mut self, _: &SidebarIn, _: &mut Window, cx: &mut Context<Self>) {
        if self.cursor_in_foot(cx) {
            self.move_sidebar_cursor(
                |rows, at| Some(at.map_or(0, |ix| (ix + 1).min(rows.len().saturating_sub(1)))),
                cx,
            );
            return;
        }
        let Some(row) = self.sidebar.read(cx).cursor_row() else {
            return;
        };
        match (row.expanded, row.expand) {
            (Some(false), Some(expand)) => {
                expand(self, true, cx);
                cx.notify();
            }
            // Expanded: into its first row.
            (Some(true), _) => {
                self.move_sidebar_cursor(
                    |rows, at| {
                        let ix = at? + 1;
                        (rows.get(ix)?.1 > row.depth).then_some(ix)
                    },
                    cx,
                );
            }
            _ => {}
        }
    }

    pub(super) fn sidebar_out(&mut self, _: &SidebarOut, _: &mut Window, cx: &mut Context<Self>) {
        if self.cursor_in_foot(cx) {
            // Not past the first one: the rows above are up, not left.
            let start = self.foot_start(cx);
            self.move_sidebar_cursor(|_, at| Some(at?.saturating_sub(1).max(start?)), cx);
            return;
        }
        let Some(row) = self.sidebar.read(cx).cursor_row() else {
            return;
        };
        if let (Some(true), Some(expand)) = (row.expanded, row.expand) {
            expand(self, false, cx);
            cx.notify();
            return;
        }
        // Up to the row it is under.
        self.move_sidebar_cursor(
            |rows, at| (0..at?).rev().find(|&ix| rows[ix].1 < row.depth),
            cx,
        );
    }

    pub(super) fn sidebar_open(
        &mut self,
        _: &SidebarOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(row) = self.sidebar.read(cx).cursor_row() {
            (row.open)(self, window, cx);
        }
    }

    /// Opens the cursor's row's menu, as a right click on the row does: below its start.
    pub(super) fn sidebar_menu(
        &mut self,
        _: &SidebarMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (row, at) = {
            let sidebar = self.sidebar.read(cx);
            let Some(key) = sidebar.keys.cursor.borrow().clone() else {
                return;
            };
            (sidebar.cursor_row(), sidebar.keys.drawn_at(&key))
        };
        let (Some(menu), Some(at)) = (row.and_then(|r| r.menu), at) else {
            return;
        };
        let items = menu(self, cx);
        if !items.is_empty() {
            let position = gpui::point(at.left() + gpui::px(16.), at.bottom());
            // From the keyboard: the access keys are underlined from the start.
            self.open_folder_menu(position, items, true, window, cx);
        }
    }

    pub(super) fn sidebar_rename(
        &mut self,
        _: &SidebarRename,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.sidebar.read(cx).cursor_row().and_then(|r| r.menu) else {
            return;
        };
        let rename = menu(self, cx).into_iter().find_map(|(_, action)| {
            matches!(
                action,
                super::sidebar::SidebarAction::RenameFavorite(_)
                    | super::sidebar::SidebarAction::RenameGroup(_)
                    | super::sidebar::SidebarAction::RenamePlace(_)
                    | super::sidebar::SidebarAction::RenameWorkspace(_)
            )
            .then_some(action)
        });
        if let Some(action) = rename {
            let back = window.focused(cx);
            self.run_sidebar_action(action, window, cx);
            if let Some(back) = back {
                self.rename_returns_to(back, cx);
            }
        }
    }

    /// F2 in the list with nothing to rename there, the folder shown being `path`: right after a
    /// click in the sidebar, renames that folder's favorite, as File Explorer renames the
    /// navigation pane's item just clicked (#1045); otherwise `path` itself when it is a place
    /// that can be (a mapped drive, a network place).
    pub(super) fn rename_shown_place(
        &mut self,
        path: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clicked = self.sidebar.read(cx).keys.clicked.replace(false);
        let favorite = clicked && {
            let places = std::sync::Arc::clone(&self.active_view().read(cx).places);
            let settings = &SettingsStore::global(cx).read(cx).settings;
            crate::quick_access::is_favorite(settings, path, &places)
        };
        if !favorite {
            self.start_place_rename(path, window, cx);
            return;
        }
        let back = window.focused(cx);
        let action = super::sidebar::SidebarAction::RenameFavorite(path.to_path_buf());
        self.run_sidebar_action(action, window, cx);
        if let Some(back) = back {
            self.rename_returns_to(back, cx);
        }
    }

    pub(super) fn sidebar_move_earlier(
        &mut self,
        action: &crate::key_reorder::MoveEarlier,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar_move_pin(action.into(), cx);
    }

    pub(super) fn sidebar_move_later(
        &mut self,
        action: &crate::key_reorder::MoveLater,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar_move_pin(action.into(), cx);
    }

    pub(super) fn sidebar_move_first(
        &mut self,
        action: &crate::key_reorder::MoveFirst,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar_move_pin(action.into(), cx);
    }

    pub(super) fn sidebar_move_last(
        &mut self,
        action: &crate::key_reorder::MoveLast,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar_move_pin(action.into(), cx);
    }

    pub(super) fn sidebar_leave(
        &mut self,
        _: &SidebarLeave,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .sidebar
            .update(cx, super::sidebar::Sidebar::unselect_shelf)
        {
            return;
        }
        self.focus_active(window, cx);
        cx.notify();
    }
}

/// Where Tab stops, in the order it goes (Shift+Tab goes the other way round).
///
/// The order is F6's, each part opened up into its controls:
/// 1. the list of each pane, left to right (the other pane of a split view is the next stop
///    after this one; on the Home page the page's content);
/// 2. the sidebar tree, when it is shown (one stop; the arrows move inside it);
/// 3. the path bar;
/// 4. each button of the pane row, one by one;
/// 5. the search box, then, with Tab, its panel (scope, filters, contents), whose last row hands
///    Tab on to the first list.
///
/// On a page that replaces the panes (Home, the Recycle Bin), the stops are the page and the
/// sidebar only; each section of the Home page (favorites, drives, ...) is a stop of its own.
/// Home's path bar (#479) is reached with Ctrl+L and F6, the Recycle Bin's command bar (#1042) with
/// F6; Tab from them goes on into the page.
///
/// File Explorer's own order jumps around the window; this one follows F6, so the two keys
/// agree about where things are. The tab strip and the preview are not stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    /// The list of this pane (index in the tab).
    List(usize),
    Sidebar,
    PathBar,
    /// The pane row: the button the row is on is the stop.
    Toolbar,
    /// The search box, or its panel.
    Search,
}

/// The parts of the window F6 goes through, in its order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Region {
    List,
    Sidebar,
    PathBar,
    /// The pane row's buttons, beside the path bar; on the Recycle Bin page, its command bar's.
    Toolbar,
    Search,
    /// The list of tags in the corner of the status row, which opens (#312).
    Tags,
    /// The error toast's buttons, while one is up (#795).
    Notice,
}

impl Region {
    const ORDER: [Self; 7] = [
        Self::List,
        Self::Sidebar,
        Self::PathBar,
        Self::Toolbar,
        Self::Search,
        Self::Tags,
        Self::Notice,
    ];
}

impl super::sidebar::Sidebar {
    /// Gives `el` (a sidebar row with an id and a role) what the keyboard and screen readers
    /// need: the actions `row` makes, run on the window `ws`, the cursor's outline and focus
    /// report. `here`: it is the current folder's row. `row` only runs while the keyboard is in
    /// the sidebar or a screen reader is attached.
    pub(super) fn nav_row(
        &self,
        el: Stateful<Div>,
        key: SharedString,
        here: bool,
        row: impl FnOnce() -> NavRow,
        ws: gpui::WeakEntity<Workspace>,
    ) -> Stateful<Div> {
        let keys = &self.keys;
        if here {
            *keys.here.borrow_mut() = Some(key.clone());
        }
        // A click on a row moves keyboard focus and the sidebar cursor to that row.
        let clicked = Rc::clone(&keys.clicked);
        let focus = self.focus.clone();
        let renaming = self.place_rename.is_some()
            || self.favorite_rename.is_some()
            || self.tab_rename.is_some();
        let click_key = key.clone();
        let click_ws = ws.clone();
        let el = el.capture_any_mouse_down(move |e: &gpui::MouseDownEvent, window, cx| {
            if e.button == gpui::MouseButton::Left {
                clicked.set(true);
                if !renaming {
                    let _ = click_ws.update(cx, |this, cx| {
                        *this.sidebar.read(cx).keys.cursor.borrow_mut() = Some(click_key.clone());
                        cx.notify();
                    });
                    window.focus(&focus, cx);
                }
            }
        });
        let focused = keys.focused.get();
        if !focused && !crate::a11y::active() {
            return el;
        }
        let row = row();
        let open = Rc::clone(&row.open);
        let expand_ws = ws.clone();
        let mut el = el.relative().a11y_on_click(move |window, cx| {
            let _ = ws.update(cx, |this, cx| open(this, window, cx));
        });
        if let Some(expand) = row.expand.clone() {
            el = el.a11y_on_expand(move |want, _, cx| {
                let _ = expand_ws.update(cx, |this, cx| expand(this, want, cx));
            });
        }
        let at = Rc::new(Cell::new(None));
        keys.rows
            .borrow_mut()
            .insert(key.clone(), (row, Rc::clone(&at), keys.part()));
        if !focused {
            return el;
        }
        let cursor = keys.cursor.borrow().as_ref() == Some(&key);
        el.child(
            canvas(move |bounds, _, _| at.set(Some(bounds)), |_, (), _, _| {})
                .absolute()
                .size_full(),
        )
        .when(cursor, |d| {
            d.aria_active_descendant().child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(theme::r_8())
                    .border_1()
                    .border_color(theme::signal_line()),
            )
        })
    }
}
