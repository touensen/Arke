//! The keyboard in the sidebar, and F6 between the parts of the window (#322).
//!
//! F6 (Shift+F6 back) moves the keyboard from the file list to the sidebar, the path bar, the
//! pane row's buttons (`explorer/toolbar.rs`), the search box and back to the list, as in File
//! Explorer. In the sidebar the arrow keys move a cursor over its rows (favorites, the Recycle
//! Bin, section headings, the folder tree): Right expands or steps into a folder, Left collapses
//! it or goes up to its parent, Enter or Space opens it (the keyboard then goes to the list, as
//! after a click) and Escape goes back to the list. The row under the cursor is reported to
//! screen readers as the focused item.
//!
//! The sidebar takes the keyboard only through F6: it tracks its focus handle only while that
//! handle is focused, so a click in the sidebar leaves the keyboard where it was (in the list), as
//! before.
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
use crate::a11y::A11yExt as _;
use crate::key_reorder::KeyMove;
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
        /// Enter or Space: open the row.
        SidebarOpen,
        /// Escape: back to the list.
        SidebarLeave,
        /// Shift+F10 or the Menu key (with or without Shift): the row's menu, beside it.
        SidebarMenu,
        /// F2: renames the row, where its menu has Rename (a favorite, a drive, a network
        /// place), as that item does (#795).
        SidebarRename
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
        gpui::KeyBinding::new("space", SidebarOpen, sidebar),
        gpui::KeyBinding::new("escape", SidebarLeave, sidebar),
        gpui::KeyBinding::new("shift-f10", SidebarMenu, sidebar),
        gpui::KeyBinding::new("menu", SidebarMenu, sidebar),
        gpui::KeyBinding::new("shift-menu", SidebarMenu, sidebar),
        gpui::KeyBinding::new("f2", SidebarRename, sidebar),
        // A space typed in a rename box in the sidebar is text, not "open the row" (#807).
        gpui::KeyBinding::new("space", gpui::NoAction, Some("Sidebar > TextInput")),
    ]);
    // Tab walks the stops from the places that are one (the list, the tree, the Home page, the
    // pane row). Anywhere else Tab keeps its own meaning: menus, dialogs, a rename box, the
    // settings pages. The path bar and the search box use Tab themselves (completing a path,
    // entering the search panel) and hand it on when they have nothing to do with it, so only
    // Shift+Tab is bound there.
    // A page's own search box (Home, the Recycle Bin) too: it has no use for Tab, and it isn't
    // always drawn inside one of the others (not with the sidebar collapsed, #795).
    for context in [
        "FileList",
        "Sidebar",
        "HomePage",
        "RecycleBin",
        "Toolbar",
        "PageSearch",
    ] {
        cx.bind_keys([
            gpui::KeyBinding::new("tab", FocusNextStop, Some(context)),
            gpui::KeyBinding::new("shift-tab", FocusPrevStop, Some(context)),
        ]);
    }
    for context in ["PathBar", "FilterBar"] {
        cx.bind_keys([gpui::KeyBinding::new(
            "shift-tab",
            FocusPrevStop,
            Some(context),
        )]);
    }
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
    /// A favorite that Shift+Alt with the arrows moves, as a drag does (#836): its folder, and
    /// its place among the tiles or in the list.
    pub(super) pin: Option<(std::path::PathBuf, PinSlot)>,
    /// A section's heading, which Shift+Alt with Up and Down moves among the sections (R-2).
    pub(super) section: Option<crate::layout::Item>,
}

/// The sidebar's keyboard state (in `sidebar::Sidebar`).
#[derive(Default)]
pub(super) struct SidebarKeys {
    /// The keyboard is in the sidebar (as of this frame).
    pub(super) focused: Cell<bool>,
    /// Rows drawn this frame, by key, with where they were drawn (set while painting) and
    /// whether they are in the places below the tabs.
    rows: RefCell<HashMap<SharedString, (NavRow, DrawnAt, bool)>>,
    /// The rows being drawn are in the places below the tabs (sections moved after them), which
    /// scroll on their own.
    pub(super) below: Cell<bool>,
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
    /// and whether it is in the places below the tabs.
    pub(super) fn start_frame(&self) -> Option<(Bounds<Pixels>, bool)> {
        self.below.set(false);
        let reveal = self
            .reveal
            .replace(false)
            .then(|| {
                let cursor = self.cursor.borrow().clone()?;
                let rows = self.rows.borrow();
                let (_, at, below) = rows.get(&cursor)?;
                Some((at.get()?, *below))
            })
            .flatten();
        self.rows.borrow_mut().clear();
        self.here.borrow_mut().take();
        self.nearest.borrow_mut().take();
        reveal
    }

    /// Rows in the order they were drawn: top to bottom, then left to right. Rows not drawn yet
    /// come last, in no particular order.
    fn ordered(&self) -> Vec<(SharedString, NavRow)> {
        let rows = self.rows.borrow();
        let mut out: Vec<_> = rows
            .iter()
            .map(|(key, (row, at, below))| (key.clone(), row.clone(), at.get(), *below))
            .collect();
        // The places above the tabs before the ones below them, whatever either is scrolled to.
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
        out.into_iter().map(|(k, r, ..)| (k, r)).collect()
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
            row.pin = Some((path.to_path_buf(), slot));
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

    /// Where the row with `key` was last drawn.
    fn drawn_at(&self, key: &SharedString) -> Option<Bounds<Pixels>> {
        self.rows.borrow().get(key).and_then(|(_, at, _)| at.get())
    }
}

impl Workspace {
    /// Whether the sidebar can take the keyboard (shown, not collapsed to its icons).
    pub(super) fn sidebar_takes_keys(cx: &mut gpui::App) -> bool {
        // Not while it is collapsed, nor while it has nothing to show and isn't drawn.
        !crate::theme::sidebar_gone()
            && !crate::settings::SettingsStore::global(cx)
                .read(cx)
                .settings
                .sidebar_collapsed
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
        if view.toolbar_held(window) {
            return Region::Toolbar;
        }
        if view.error_toast_held(window) {
            return Region::Notice;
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
        if view.toolbar_held(window) {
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
        self.tabs[self.active]
            .panes
            .iter()
            .position(|pane| {
                let view = pane.view.read(cx);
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
            self.tabs[self.active].panes.len()
        };
        let mut ring: Vec<Stop> = (0..lists).map(Stop::List).collect();
        if Self::sidebar_takes_keys(cx) {
            ring.push(Stop::Sidebar);
        }
        // A page replaces the panes, the path bar, the pane row and the search box with it: they
        // aren't drawn, so the keyboard can't be left on them. A page's own search box (#559) is
        // reached with Ctrl+F and F6, and isn't in the round either (see `step_stop`).
        if !page {
            ring.extend([Stop::PathBar, Stop::Toolbar, Stop::Search]);
        } else if !Self::sidebar_takes_keys(cx) && self.shown_page_search(cx).is_some() {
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
        // From a page's own search box: Tab goes on into the page, Shift+Tab to the stop before
        // it, as from the folder's box.
        if now == Stop::Search && self.page_focus(cx).is_some() && !ring.contains(&Stop::Search) {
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
        let next = if forward {
            ring[(at + 1) % ring.len()]
        } else {
            ring[(at + ring.len() - 1) % ring.len()]
        };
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
                let tab = self.active;
                if pane == self.tabs[tab].active_pane {
                    self.focus_active(window, cx);
                } else {
                    self.activate_pane(tab, pane, window, cx);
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
        let sidebar = Self::sidebar_takes_keys(cx);
        // A page replaces the pane row, the search box and (but on Home, #479) the path bar
        // with it: F6 skips them, as Tab does (`stops`), or the keyboard is left on something
        // not drawn (#795). A page's own search box is an area of its own.
        let page = self.page_focus(cx).is_some();
        let error = self.active_view().read(cx).error_toast_shown();
        let drawn = |region: Region| match region {
            Region::Sidebar => sidebar,
            Region::Toolbar => !page,
            Region::PathBar => !page || self.home_open(),
            Region::Search => !page || self.shown_page_search(cx).is_some(),
            // Only while an error is up (#795).
            Region::Notice => !page && error,
            Region::List => true,
        };
        let mut next = at;
        let next = loop {
            next = if forward {
                (next + 1) % order.len()
            } else {
                (next + order.len() - 1) % order.len()
            };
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

    fn focus_region(&mut self, region: Region, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.active_view().clone();
        match region {
            Region::Sidebar => {
                let keys = &self.sidebar.read(cx).keys;
                let known = keys
                    .cursor
                    .borrow()
                    .as_ref()
                    .is_some_and(|c| keys.rows.borrow().contains_key(c));
                if !known {
                    let start = keys.start_row();
                    *keys.cursor.borrow_mut() = start;
                }
                keys.reveal.set(true);
                let focus = self.sidebar.read(cx).focus.clone();
                window.focus(&focus, cx);
                cx.notify();
            }
            Region::PathBar => match self.home_focus(cx) {
                // Home draws the path bar too (#479).
                Some(home) => view.update(cx, |e, cx| e.edit_path_on_home(home, window, cx)),
                None => view.update(cx, |e, cx| {
                    e.focus_path_bar(&crate::explorer::FocusPathBar, window, cx);
                }),
            },
            Region::Toolbar => view.update(cx, |e, cx| e.focus_toolbar(window, cx)),
            Region::Search => {
                if !self.focus_page_search(window, cx) {
                    view.update(cx, |e, cx| {
                        e.focus_filter(&crate::explorer::FocusFilter, window, cx);
                    });
                }
            }
            Region::Notice => {
                view.update(cx, |e, cx| {
                    e.focus_error_toast(window, cx);
                });
            }
            Region::List => self.focus_active(window, cx),
        }
    }

    /// Moves the cursor to the row `pick` chooses from the rows in order and the cursor's place.
    fn move_sidebar_cursor(
        &mut self,
        pick: impl FnOnce(&[(SharedString, NavRow)], Option<usize>) -> Option<usize>,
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
            *keys.cursor.borrow_mut() = Some(to.0.clone());
            keys.said.borrow_mut().take();
            keys.reveal.set(true);
            cx.notify();
        }
    }

    /// Shift+Alt with the arrows, Home or End: the favorite under the cursor moves among the
    /// tiles or in the list, saved as a drag saves it (`move_pin`), with the cursor on it, and
    /// screen readers are told its new place (#836). Other rows don't move.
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
                let keys = &self.sidebar.read(cx).keys;
                keys.tell(crate::layout::moved_text(section, place, count));
                keys.reveal.set(true);
                self.sidebar.update(cx, |_, cx| cx.notify());
                cx.notify();
            }
            return;
        }
        let Some((path, slot)) = row.pin else {
            return;
        };
        let places = std::sync::Arc::clone(&self.active_view().read(cx).places);
        let count = {
            let settings = &SettingsStore::global(cx).read(cx).settings;
            match slot {
                PinSlot::Tile(_) => settings.tiles(&places).len(),
                PinSlot::List(_) => settings.pinned.len(),
            }
        };
        let (PinSlot::Tile(at) | PinSlot::List(at)) = slot;
        let Some(place) = crate::key_reorder::target(at, count, to) else {
            return;
        };
        let moved = match slot {
            PinSlot::Tile(_) => PinSlot::Tile(place),
            PinSlot::List(_) => PinSlot::List(place),
        };
        self.move_pin(&path, moved, cx);
        let keys = &self.sidebar.read(cx).keys;
        *keys.said.borrow_mut() = Some(crate::key_reorder::position_text(place, count));
        keys.reveal.set(true);
        self.sidebar.update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    pub(super) fn sidebar_up(&mut self, _: &SidebarUp, _: &mut Window, cx: &mut Context<Self>) {
        self.move_sidebar_cursor(|_, at| Some(at.map_or(0, |ix| ix.saturating_sub(1))), cx);
    }

    pub(super) fn sidebar_down(&mut self, _: &SidebarDown, _: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn sidebar_in(&mut self, _: &SidebarIn, _: &mut Window, cx: &mut Context<Self>) {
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
                        (rows.get(ix)?.1.depth > row.depth).then_some(ix)
                    },
                    cx,
                );
            }
            _ => {}
        }
    }

    pub(super) fn sidebar_out(&mut self, _: &SidebarOut, _: &mut Window, cx: &mut Context<Self>) {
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
            |rows, at| (0..at?).rev().find(|&ix| rows[ix].1.depth < row.depth),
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
            (sidebar.keys.row(&key), sidebar.keys.drawn_at(&key))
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
        let row = {
            let sidebar = self.sidebar.read(cx);
            let Some(key) = sidebar.keys.cursor.borrow().clone() else {
                return;
            };
            sidebar.keys.row(&key)
        };
        let Some(menu) = row.and_then(|r| r.menu) else {
            return;
        };
        let rename = menu(self, cx).into_iter().find_map(|(_, action)| {
            matches!(
                action,
                super::sidebar::SidebarAction::RenameFavorite(_)
                    | super::sidebar::SidebarAction::RenamePlace(_)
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
/// Home's path bar (#479) is reached with Ctrl+L and F6; Tab from it goes on into the page.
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
enum Region {
    List,
    Sidebar,
    PathBar,
    /// The pane row's buttons, beside the path bar.
    Toolbar,
    Search,
    /// The error toast's buttons, while one is up (#795).
    Notice,
}

impl Region {
    const ORDER: [Self; 6] = [
        Self::List,
        Self::Sidebar,
        Self::PathBar,
        Self::Toolbar,
        Self::Search,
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
            .insert(key.clone(), (row, Rc::clone(&at), keys.below.get()));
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
