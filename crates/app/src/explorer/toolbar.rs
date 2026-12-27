// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The pane row's buttons from the keyboard (#322): F6 stops at the row (after the path bar,
//! before the search box), Left and Right move between its buttons, Home and End go to the first
//! and last, Space and Enter press the one it is on, and Escape goes back to the list.
//!
//! The row is one stop: the row itself has the focus, the button it is on is read as focused
//! (`aria_active_descendant`) and shows the keyboard ring. Space and Enter press the row (GPUI
//! does that for the focused element), which runs that button's click.
//!
//! Tab and Shift+Tab go through the row in one step, as a Windows toolbar does; the arrows, Home
//! and End move between its buttons (`workspace/sidebar_keys.rs`).
//!
//! The row takes the keyboard only through F6 or Tab: it tracks its focus handle only while that
//! handle is focused, so a click on a button leaves the keyboard where it was (in the list).
//! Buttons are recorded only while the row has the focus, so it costs nothing more otherwise.
//!
//! The row's flyouts, Sort and View options, work the same way once Space or Enter opened them
//! (see [`FlyoutKeys`]).
//!
//! Shift+F10 or the Menu key opens the menu of the button the keyboard is on, as its right click
//! does, and Shift+Alt with Left or Right (Home, End) moves the button among its segment's
//! (`explorer/bar_layout.rs`, R-2); screen readers are told where it went.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    App, Bounds, ClickEvent, Context, Div, FocusHandle, KeyDownEvent, Pixels, Stateful, WeakEntity,
    Window, canvas, prelude::*,
};

use super::{Explorer, ViewMode};
use crate::key_reorder::KeyMove;
use crate::settings::{Density, Settings};

/// What pressing a button does: its click.
type Press = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

thread_local! {
    /// The row being drawn while it has the focus (see [`ToolbarKeys::begin`]).
    static ROW: RefCell<Option<Row>> = const { RefCell::new(None) };
}

/// The buttons of the row being drawn.
struct Row {
    /// The button the keyboard is on; `None`: the first.
    at: Option<&'static str>,
    /// The ring shows on it (the keyboard is in use).
    ring: bool,
    buttons: Vec<(&'static str, Press)>,
    /// Where the button the keyboard is on is drawn, for its menu.
    drawn: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// These are the navigation group's, drawn just before the row ([`ToolbarKeys::begin_lead`]).
    lead: bool,
}

/// The row's keyboard state, kept between frames. The Recycle Bin's command bar is such a row too
/// (`recycle_bin/sort.rs`, #1042).
pub(crate) struct ToolbarKeys {
    pub(crate) focus: FocusHandle,
    /// The button the keyboard is on, by id.
    at: Option<&'static str>,
    /// The buttons drawn last frame, in order, while the row had the focus.
    buttons: Vec<(&'static str, Press)>,
    /// Where the button the keyboard is on was drawn last frame: its menu opens under it.
    drawn: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// What screen readers were last told about the row's arrangement (a button moved or
    /// hidden).
    pub(super) said: Option<String>,
}

impl ToolbarKeys {
    pub(crate) fn new(focus: FocusHandle) -> Self {
        Self {
            focus,
            at: None,
            buttons: Vec::new(),
            drawn: Rc::new(Cell::new(None)),
            said: None,
        }
    }

    /// The keyboard goes to the row, on its first button.
    pub(crate) fn enter(&mut self, window: &mut Window, cx: &mut App) {
        self.at = None;
        window.focus(&self.focus, cx);
    }

    /// The row's buttons are about to be built; `held`: the row has the focus, `ring`: by key.
    pub(crate) fn begin(&self, held: bool, ring: bool) {
        let at = self.at;
        let drawn = Rc::clone(&self.drawn);
        ROW.with_borrow_mut(|row| {
            // The navigation group's buttons, drawn just before the row while it was moved there
            // (`bar_layout.rs`), stay its first.
            let lead = row
                .take()
                .filter(|r| r.lead)
                .map_or_else(Default::default, |r| r.buttons);
            *row = held.then(|| Row {
                at,
                ring,
                buttons: lead,
                drawn,
                lead: false,
            });
        });
    }

    /// The navigation group's buttons are about to be built, just before the row's: they are the
    /// row's first (`held`, `ring`: as for [`Self::begin`]).
    pub(super) fn begin_lead(&self, held: bool, ring: bool) {
        self.begin(held, ring);
        ROW.with_borrow_mut(|row| {
            if let Some(row) = row.as_mut() {
                row.lead = true;
            }
        });
    }

    /// The row's buttons are built. Returns `true` when another frame is needed: the button the
    /// keyboard was on is gone (the first takes its place).
    pub(crate) fn end(&mut self) -> bool {
        let Some(row) = ROW.with_borrow_mut(Option::take) else {
            self.buttons.clear();
            return false;
        };
        self.buttons = row.buttons;
        match self.at {
            Some(at) if !self.buttons.iter().any(|(id, _)| *id == at) => {
                self.at = None;
                true
            }
            Some(_) => false,
            None => {
                self.at = self.buttons.first().map(|(id, _)| *id);
                false
            }
        }
    }

    /// Moves along the row for `key` (Left, Right, Home, End); `false` for any other key. The
    /// ends don't wrap round.
    pub(crate) fn step(&mut self, key: &str) -> bool {
        let Some(last) = self.buttons.len().checked_sub(1) else {
            return false;
        };
        let at = self
            .at
            .and_then(|at| self.buttons.iter().position(|(id, _)| *id == at))
            .unwrap_or(0);
        let to = match key {
            "left" => at.saturating_sub(1),
            "right" => (at + 1).min(last),
            "home" => 0,
            "end" => last,
            _ => return false,
        };
        self.at = Some(self.buttons[to].0);
        true
    }

    /// The click of the button the keyboard is on.
    fn current(&self) -> Option<Press> {
        let at = self.at?;
        self.buttons
            .iter()
            .find(|(id, _)| *id == at)
            .map(|(_, press)| Rc::clone(press))
    }

    /// Space or Enter on a view's row (a keyboard click, which GPUI gives the focused element):
    /// the click of the button it is on. Run outside the view's update, as a click on the button
    /// is.
    pub(crate) fn press<V: 'static>(
        view: &WeakEntity<V>,
        row: fn(&V) -> &Self,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut App,
    ) {
        if !matches!(event, ClickEvent::Keyboard(_)) {
            return;
        }
        let press = view.upgrade().and_then(|view| row(view.read(cx)).current());
        if let Some(press) = press {
            press(event, window, cx);
        }
    }
}

/// Whether the row being drawn has the focus.
fn drawing() -> bool {
    ROW.with_borrow(Option::is_some)
}

/// Records `el` as the row's button `id` pressed by `press`; the one the keyboard is on is read
/// as focused and shows the ring.
fn stop(el: Stateful<Div>, id: &'static str, press: Press) -> Stateful<Div> {
    let mark = ROW.with_borrow_mut(|row| {
        let row = row.as_mut()?;
        let current = match row.at {
            Some(at) => at == id,
            None => row.buttons.is_empty(),
        };
        row.buttons.push((id, press));
        Some((
            current,
            current && row.ring,
            Rc::clone(&row.drawn),
            row.lead,
        ))
    });
    let Some((current, ring, drawn, lead)) = mark else {
        return el;
    };
    let el = if current {
        // Read as focused: inside the row, as the row's active descendant; the navigation group,
        // drawn before the row (`bar_layout.rs`), isn't inside the element that has the focus,
        // so it says so itself.
        let el = if lead {
            el.a11y_focus_override()
        } else {
            el.aria_active_descendant()
        };
        // Where it is, for the menu Shift+F10 opens under it.
        el.relative().child(
            canvas(
                move |bounds, _, _| drawn.set(Some(bounds)),
                |_, (), _, _| {},
            )
            .absolute()
            .size_full(),
        )
    } else {
        el
    };
    if ring {
        el.shadow(crate::theme::focus_ring())
    } else {
        el
    }
}

/// Buttons of the pane row. Outside the row, or while it doesn't have the focus, these are just
/// `on_click` and nothing.
pub(crate) trait ToolbarStop: Sized {
    /// `on_click`, and the row's button `id` (unique in the row, the same in every state).
    fn toolbar_button(
        self,
        id: &'static str,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self;

    /// The row's button `id` for a button that acts on the mouse press (a menu): `press` is what
    /// Space and Enter do.
    fn toolbar_menu(
        self,
        id: &'static str,
        press: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self;
}

impl ToolbarStop for Stateful<Div> {
    fn toolbar_button(
        self,
        id: &'static str,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        if !drawing() {
            return self.on_click(on_click);
        }
        let click: Press = Rc::new(on_click);
        let el = self.on_click({
            let click = Rc::clone(&click);
            move |event, window, cx| click(event, window, cx)
        });
        stop(el, id, click)
    }

    fn toolbar_menu(
        self,
        id: &'static str,
        press: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        if !drawing() {
            return self;
        }
        let click: Press = Rc::new(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            press(window, cx);
        });
        stop(self, id, click)
    }
}

impl Explorer {
    /// Whether the keyboard is in the pane row (F6, `workspace/sidebar_keys.rs`).
    pub(crate) fn toolbar_held(&self, window: &Window) -> bool {
        self.toolbar.focus.is_focused(window)
    }

    /// The pane row's place for the keyboard, for what took it from there to give it back, on the
    /// button it was on.
    pub(crate) const fn toolbar_focus(&self) -> &FocusHandle {
        &self.toolbar.focus
    }

    /// F6: the keyboard goes to the pane row, on its first button.
    pub(crate) fn focus_toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toolbar.enter(window, cx);
        cx.notify();
    }

    /// The arrows, Home and End in the row; Escape closes an open flyout, else goes back to the
    /// list. Shift+F10 and the Menu key open the menu of the button the keyboard is on; Shift+Alt
    /// with the arrows, Home or End moves it (R-2).
    pub(super) fn toolbar_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let m = &event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if (key == "f10" && m.shift && !m.control && !m.alt) || key == "menu" {
            let item = self.toolbar.at.and_then(crate::layout::Item::of_button);
            let at = self.toolbar.drawn.get().map_or_else(
                || {
                    let size = window.viewport_size();
                    gpui::point(size.width / 2., size.height / 3.)
                },
                |b| gpui::point(b.left(), b.bottom()),
            );
            self.open_bar_menu(item, at, true, cx);
            cx.stop_propagation();
            return;
        }
        if m.shift && m.alt && !m.control && !m.platform {
            let to = match key {
                "left" => Some(KeyMove::Earlier),
                "right" => Some(KeyMove::Later),
                "home" => Some(KeyMove::First),
                "end" => Some(KeyMove::Last),
                _ => None,
            };
            if let (Some(to), Some(id)) = (to, self.toolbar.at)
                && self.move_bar_button(id, to, cx)
            {
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => {
                if !self.close_view_options(cx) && !self.escape_sort_options(cx) {
                    window.focus(&self.list_focus, cx);
                }
            }
            key => {
                if !self.toolbar.step(key) {
                    return;
                }
                // The keyboard moved on: what was said about the last button is done.
                self.toolbar.said = None;
            }
        }
        cx.stop_propagation();
        cx.notify();
    }
}

// ───────────────────────── The row's flyouts ─────────────────────────

/// The keyboard in the row's flyouts, Sort and View options (#322). Opened from the keyboard or
/// by a screen reader, a flyout takes the focus, on its checked choice: Up and Down (and Tab) move
/// between its choices, the one the keyboard is on is read as focused and shows the ring, Space
/// and Enter pick it, Left and Right move the icon size slider, and Escape closes the flyout and
/// goes back to its button. Like the row, the flyout is one stop: the focus is on the flyout, its
/// choices are read as focused in turn (`aria_active_descendant`). Opened with the mouse, it
/// leaves the focus where it was, as before. The Sort flyout's choices side by side and its
/// submenu take Left and Right as `explorer/sortopts.rs` says.
///
/// The Recycle Bin's Sort flyout has the same keys (`recycle_bin/sort.rs`, #1042).
pub(crate) struct FlyoutKeys {
    pub(crate) focus: FocusHandle,
    /// The choice the keyboard is on, in [`Explorer::flyout_choices`].
    pub(crate) at: usize,
    /// Where the focus was when the flyout took it; `None`: the row.
    back: Option<FocusHandle>,
}

impl FlyoutKeys {
    /// Keys for flyouts focused with `focus`.
    pub(crate) const fn new(focus: FocusHandle) -> Self {
        Self {
            focus,
            at: 0,
            back: None,
        }
    }

    /// Whether the open flyout has the keyboard.
    pub(crate) fn held(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// How choice `ix` of the open flyout is drawn: read as focused while the flyout has the
    /// keyboard and it is the one the keyboard is on, with the ring when by key.
    pub(crate) fn mark(&self, ix: Option<usize>, window: &Window) -> Mark {
        let on = ix.is_some_and(|ix| ix == self.at) && self.held(window);
        (on, on && window.last_input_was_keyboard())
    }

    /// The flyout opened from the keyboard or by a screen reader takes the focus, on choice `at`;
    /// `row`: the row its button is in.
    pub(crate) fn enter(
        &mut self,
        at: usize,
        row: &ToolbarKeys,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.back = window
            .focused(cx)
            .filter(|f| *f != self.focus && *f != row.focus);
        self.at = at;
        window.focus(&self.focus, cx);
    }

    /// The flyout closed: if it had the keyboard, the focus goes back where it was, to the `row`
    /// on `button` unless it came from elsewhere. Returns whether it had it.
    pub(crate) fn leave(
        &mut self,
        button: &'static str,
        row: &mut ToolbarKeys,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if !self.held(window) {
            return false;
        }
        if let Some(back) = self.back.take() {
            window.focus(&back, cx);
        } else {
            row.at = Some(button);
            window.focus(&row.focus, cx);
        }
        true
    }
}

/// Where `key` (with `shift`) takes the keyboard from choice `at` of a flyout whose choices end at
/// `last`, one after the other; `None` for a key that doesn't move it.
pub(super) fn step_through((key, shift): (&str, bool), at: usize, last: usize) -> Option<usize> {
    Some(match (key, shift) {
        // Tab goes round the choices, as in a dialog (#795); the arrows stop at the ends.
        ("tab", true) => (at + last) % (last + 1),
        ("tab", false) => (at + 1) % (last + 1),
        ("up" | "left", false) => at.saturating_sub(1),
        ("down" | "right", false) => (at + 1).min(last),
        ("home", false) => 0,
        ("end", false) => last,
        _ => return None,
    })
}

/// A choice in a flyout, in the order the keyboard goes through them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Choice {
    /// Sort: a column.
    SortBy(arke_core::SortColumn),
    /// Sort: ascending (`true`) or descending.
    SortOrder(bool),
    /// Sort: where folders go (#309).
    FolderOrder(crate::settings::FolderOrder),
    /// Sort: not grouped.
    GroupOff,
    /// Sort: grouped by a column, or by the sort's (`None`, #402).
    GroupBy(Option<arke_core::SortColumn>),
    /// Sort: folders as a group of their own (#995).
    FoldersOwnGroup,
    /// Sort: the segment that opens the other columns to group by.
    GroupOther,
    /// Sort: the folder's view applies to its subfolders too (#2078, #2116).
    ForSubfolders,
    /// View options: a layout.
    Layout(ViewMode),
    /// View options: the icon size slider.
    IconSize,
    /// View options: a row density.
    Density(Density),
    /// View options: a switch.
    Switch(ViewSwitch),
}

/// The view options flyout's switches: the same settings as in Settings, but grouping, which is
/// the folder's own (#478).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ViewSwitch {
    /// Group items, for the folder shown (not in Columns).
    GroupRows,
    /// The Details tree (Details only).
    DetailsTree,
    /// Hidden items.
    ShowHidden,
    /// File name extensions.
    ShowExtensions,
}

impl ViewSwitch {
    /// Whether it is on: its setting, or for grouping whether the folder shown is `grouped`.
    pub(super) const fn on(self, s: &Settings, grouped: bool) -> bool {
        match self {
            Self::GroupRows => grouped,
            Self::DetailsTree => s.details_tree,
            Self::ShowHidden => s.show_hidden,
            Self::ShowExtensions => s.show_extensions,
        }
    }

    /// Turns its setting the other way. Grouping has none: the folder shown changes instead
    /// ([`Explorer::flip_view_switch`]).
    pub(super) const fn flip(self, s: &mut Settings) {
        match self {
            Self::GroupRows => {}
            Self::DetailsTree => s.details_tree = !s.details_tree,
            Self::ShowHidden => s.show_hidden = !s.show_hidden,
            Self::ShowExtensions => s.show_extensions = !s.show_extensions,
        }
    }
}

impl Explorer {
    /// A view options switch was flipped: its setting, for every tab, or the grouping of the
    /// folder shown (#478).
    pub(super) fn flip_view_switch(&mut self, switch: ViewSwitch, cx: &mut Context<Self>) {
        match switch {
            ViewSwitch::GroupRows => self.toggle_grouping(cx),
            _ => change(cx, |s| switch.flip(s)),
        }
    }
}

/// Whether a choice is the one the keyboard is on, and whether it shows the ring (by key).
pub(crate) type Mark = (bool, bool);

impl Explorer {
    /// The open flyout's choices, in order; none while neither is open.
    pub(super) fn flyout_choices(&self, cx: &App) -> Vec<Choice> {
        if self.sort_options.is_open() {
            self.sort_flyout_choices(cx)
        } else if self.view_options.is_open() {
            self.view_choices()
        } else {
            Vec::new()
        }
    }

    /// Whether the open flyout has the keyboard.
    pub(super) fn flyout_held(&self, window: &Window) -> bool {
        self.flyout.held(window)
    }

    /// An open flyout's panel, which hears the keys while it has the keyboard. Only then does it
    /// track its focus: otherwise a click in it would take the focus from the list.
    pub(super) fn flyout_keys(
        &self,
        open: bool,
        panel: Stateful<Div>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        if !open || !self.flyout_held(window) {
            return panel;
        }
        panel
            .track_focus(&self.flyout.focus)
            .on_key_down(cx.listener(Self::flyout_key))
            .on_click(cx.listener(Self::flyout_press))
    }

    /// How choice `ix` of the open flyout is drawn ([`FlyoutKeys::mark`]).
    pub(super) fn flyout_mark(&self, ix: Option<usize>, window: &Window) -> Mark {
        self.flyout.mark(ix, window)
    }

    /// A flyout was opened or closed from the keyboard or by a screen reader: open, it takes the
    /// focus on choice `at`; closed, the focus goes back to `button` in the row.
    pub(super) fn flyout_by_key(
        &mut self,
        open: bool,
        at: usize,
        button: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !open {
            self.flyout_return(button, window, cx);
            return;
        }
        self.flyout.enter(at, &self.toolbar, window, cx);
        cx.notify();
    }

    /// A flyout closed: if it had the keyboard, the focus goes back where it was, to the row on
    /// `button` unless it came from elsewhere.
    pub(super) fn flyout_return(
        &mut self,
        button: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.flyout.leave(button, &mut self.toolbar, window, cx) {
            cx.notify();
        }
    }

    /// Keys in a flyout that has the keyboard (see [`FlyoutKeys`]).
    pub(super) fn flyout_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let m = &event.keystroke.modifiers;
        if m.control || m.alt || m.platform || m.function {
            return;
        }
        let key = event.keystroke.key.as_str();
        let sort = self.sort_options.is_open();
        // A submenu first: Esc goes back one level at a time.
        if key == "escape" && !m.shift && self.close_sort_submenu(cx) {
            cx.stop_propagation();
            return;
        }
        if key == "escape" && !m.shift {
            let button = if sort { "sort-options" } else { "view-options" };
            self.close_view_options(cx);
            self.close_sort_options(cx);
            self.flyout_return(button, window, cx);
            cx.stop_propagation();
            return;
        }
        let choices = self.flyout_choices(cx);
        let Some(last) = choices.len().checked_sub(1) else {
            return;
        };
        let at = self.flyout.at.min(last);
        if sort && !m.shift && matches!(key, "left" | "right") {
            self.sort_flyout_sideways(&choices, at, key == "right", cx);
            cx.stop_propagation();
            return;
        }
        let to = match (key, m.shift) {
            ("up" | "down", false) if sort => {
                self.sort_flyout_step(&choices, at, key == "down", cx)
            }
            ("left" | "right", false) if choices[at] == Choice::IconSize => {
                let size = if key == "right" {
                    self.icons.size.larger()
                } else {
                    self.icons.size.smaller()
                };
                match size {
                    Some(size) if self.view_mode == ViewMode::Photos => {
                        self.pick_photo_size(size, cx);
                    }
                    Some(size) => self.pick_icon_size(size, cx),
                    None => {}
                }
                at
            }
            _ => match step_through((key, m.shift), at, last) {
                Some(to) => to,
                None => return,
            },
        };
        self.flyout.at = to;
        if sort {
            self.sort_flyout_moved(&choices, cx);
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Space or Enter in a flyout that has the keyboard (a keyboard click, which GPUI gives the
    /// focused element): picks the choice the keyboard is on, as a click on it does.
    pub(super) fn flyout_press(
        &mut self,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(event, ClickEvent::Keyboard(_)) {
            return;
        }
        let choices = self.flyout_choices(cx);
        if let Some(&choice) = choices.get(self.flyout.at) {
            self.pick_choice(choice, window, cx);
        }
    }

    /// Picks `choice` in a flyout, as a click or a key on it does. What opens a submenu opens it
    /// with the keyboard in it; a click there opens it for the pointer instead
    /// (`explorer/sortopts.rs`).
    pub(super) fn pick_choice(
        &mut self,
        choice: Choice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match choice {
            Choice::SortBy(column) => self.pick_sort_column(column, cx),
            Choice::SortOrder(ascending) => self.pick_sort_direction(ascending, cx),
            Choice::FolderOrder(order) => self.pick_folder_order(order, cx),
            Choice::GroupOff => self.pick_group_off(cx),
            Choice::GroupBy(by) => self.pick_group_by(by, cx),
            // Greyed out: the keyboard can be on it, but nothing happens.
            Choice::FoldersOwnGroup if !self.sort_choice_usable(choice) => {}
            Choice::FoldersOwnGroup => self.toggle_folders_own_group(cx),
            Choice::GroupOther => self.open_sort_submenu(true, cx),
            Choice::ForSubfolders => self.toggle_for_subfolders(cx),
            Choice::Layout(ViewMode::Details) => {
                self.view_details(&super::ViewDetails, window, cx);
            }
            Choice::Layout(ViewMode::Icons) => self.show_icons(cx),
            Choice::Layout(ViewMode::Columns) => {
                self.view_columns(&super::ViewColumns, window, cx);
            }
            Choice::Layout(ViewMode::Photos) => {
                self.view_photos(&super::ViewPhotos, window, cx);
            }
            Choice::Layout(ViewMode::List) => self.view_list(&super::ViewList, window, cx),
            // The arrows move it.
            Choice::IconSize => {}
            Choice::Density(density) => change(cx, |s| s.density = density),
            Choice::Switch(switch) => self.flip_view_switch(switch, cx),
        }
    }
}

/// Changes the settings (every tab follows).
fn change(cx: &mut App, f: impl FnOnce(&mut Settings)) {
    crate::settings::SettingsStore::global(cx).update(cx, |s, cx| s.update(f, cx));
}
