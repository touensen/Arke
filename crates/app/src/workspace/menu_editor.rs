// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Settings › Context menu › Customize menu order (#1431, #823): a page of its own, over the
//! Context menu page, that shows a menu as a right click shows it and arranges it by dragging.
//!
//! - One order for every menu (`menu_layout.rs`); the choice above the menu says which kind of
//!   menu is shown (a file's, a folder's, the empty space's, ...). Rows that kind never has are
//!   not there.
//! - The whole row is what is dragged: under the pointer it takes the menu's own tint and a grip
//!   at its far end, and a dragged row is lifted, with a line where it lands. Let go between two
//!   rows, it goes right after the upper one in the one order (before the lower one at the top).
//! - A row of another program's item that isn't pinned is pinned where it is let go; the icon
//!   row's buttons are rows once dragged out of it and buttons again when dragged back.
//! - Any single command with an icon can be a button of the icon row (#2350); over the row, what
//!   can't says why. While the row has only the buttons it is built with, their names are under
//!   them; with another among them it is icons alone. It is one line: when that is full, what is
//!   let go on a button takes its place, and the button goes where that was.
//! - The box beside the menu holds the entries turned off: dragged there a row is hidden, another
//!   program's item too, and a line taken away; over it, the entries that can't be turned off
//!   are said to be always shown. Dragged back, a hidden one is shown again: an entry or a pinned
//!   command where it is let go, another program's item among the others, where it was.
//! - From the keyboard the menu and the box are a list each, and each list is one Tab stop
//!   (#2013), the menu's starting with the icon row's buttons; "Add separator" is a stop of its own
//!   between the two lists and puts the line below the row the keyboard was last on. Up, Down,
//!   Home, End, Page Up and Page Down go from row to row, Alt with Up or Down,
//!   Home or End moves the row (Shift+Alt too, as in the other lists that are reordered, #836),
//!   from the first row up into the icon row and from its last button down out of it,
//!   Space or Delete puts it into the box (or, in the box, back), Ctrl+Z takes the last change
//!   back. Screen readers are told what happened.
//! - Rows can be put into submenus of the user's own (`groups.rs`, #218), one of them open beside
//!   the menu, a list of its own for the keyboard. "More options" opens there too (#2394), with
//!   the other programs' items: their pin, or Enter, puts them into the menu and back.
//! - Every change is saved at once, as every setting is; Esc goes back to the Context menu page.
//!
//! The page is the settings page's title with Reset at its right, and under it one card: a bar
//! with which menu is shown and "Add separator", and the menu, raised as menus are, with the
//! tray of hidden entries beside it.

mod groups;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, ClickEvent, Context, DragMoveEvent, FocusHandle, KeyBinding, Pixels,
    RenderImage, Role, SharedString, Stateful, WeakEntity, Window, actions, div, img, prelude::*,
    px, svg,
};
use groups::Level;

use super::settings_panel::{SettingsPanel, Ui, choice_with};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{Button, ButtonVariant};
use crate::explorer::{
    Cues, MenuKind, MenuOwner, Shown, ShownButton, ShownRow, action_label, action_name,
    action_room, icon_row_holds, menu_built_layout, menu_sample, most_buttons, pin_is_submenu,
    pin_look, widest_menu,
};
use crate::key_reorder::{KeyMove, MoveEarlier, MoveFirst, MoveLast, MoveLater};
use crate::menu_entries::is_core;
use crate::menu_layout::{self, Token};
use crate::settings::{Settings, SettingsStore};
use crate::theme::{self, UiFont as _};

/// The key context of a row while it has the keyboard.
pub(crate) const ROW_CONTEXT: &str = "MenuEditorRow";
/// The key context of the page.
const PAGE_CONTEXT: &str = "MenuEditor";

/// Tab's order on the page (GPUI goes by these, then by where things are drawn): the controls and
/// the menu's list first, with the open group after it, then "Add group" and "Add separator", drawn
/// over the menu but used on the row the keyboard was left on, then the box of hidden entries
/// (#2013).
const MENU_TAB: isize = 0;
const ADD_TAB: isize = 1;
const HIDDEN_TAB: isize = 2;

actions!(
    menu_editor,
    [
        /// Space or Delete on a row of the menu: into the box of hidden entries; on a row of the
        /// box: back into the menu.
        HideOrShow,
        /// Ctrl+Z on the page: the last change taken back.
        UndoMenuChange,
        /// Right on a group: into it.
        EnterGroup,
        /// Enter: into a group; another program's item is pinned to the menu, or unpinned.
        PressRow,
        /// Left on a row in a group: back to the group's row.
        LeaveGroup,
        /// Alt+Right: the row into the nearest group.
        IntoGroup,
        /// Alt+Left: the row out of its group.
        OutOfGroup,
        /// F2 on a group: its name.
        RenameGroup
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    let row = Some(ROW_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("delete", HideOrShow, row),
        KeyBinding::new("space", HideOrShow, row),
        KeyBinding::new("ctrl-z", UndoMenuChange, Some(PAGE_CONTEXT)),
        KeyBinding::new("right", EnterGroup, row),
        KeyBinding::new("enter", PressRow, row),
        KeyBinding::new("left", LeaveGroup, row),
        KeyBinding::new("alt-right", IntoGroup, row),
        KeyBinding::new("alt-shift-right", IntoGroup, row),
        KeyBinding::new("alt-left", OutOfGroup, row),
        KeyBinding::new("alt-shift-left", OutOfGroup, row),
        KeyBinding::new("f2", RenameGroup, row),
    ]);
    // Alt with the arrows as well as Shift+Alt (#2013): the row's own keys, deeper than the
    // page's Alt+Up, which goes up a folder elsewhere.
    crate::key_reorder::bind_alt_keys(cx, ROW_CONTEXT, crate::key_reorder::Layout::Column);
    crate::key_reorder::bind_keys(cx, ROW_CONTEXT, crate::key_reorder::Layout::Column);
}

/// The places that say so when what is dragged over them can't go there.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Over {
    /// The box of hidden entries.
    Box,
    Icons,
}

/// The page's own state while it is open.
pub(in crate::workspace) struct Editor {
    /// Which kind of menu is shown.
    kind: MenuKind,
    /// Where a row dragged now would land.
    target: Option<Target>,
    /// What is being dragged.
    dragging: Option<DraggedRow>,
    /// It is over a place that says when it doesn't take it.
    over: Option<Over>,
    /// The icon row is full without it ([`swaps`]).
    swaps: bool,
    /// The menu settings before each change, for Ctrl+Z.
    undo: Vec<Snapshot>,
    /// Each row's keyboard focus, by what it moves ([`owner_key`]), so the keyboard stays on a
    /// row that moves.
    focus: RefCell<HashMap<String, FocusHandle>>,
    /// The ones a row drawn this time has: several rows may move as one ("Open" and "Open as
    /// folder"), and the keyboard can only be on one of them.
    taken: RefCell<HashSet<String>>,
    /// The row of the menu the keyboard was last on ([`owner_key`]): the menu's one Tab stop.
    menu_stop: RefCell<Option<String>>,
    /// The same for the box of hidden entries.
    hidden_stop: RefCell<Option<String>>,
    /// The same for the open group.
    group_stop: RefCell<Option<String>>,
    /// The keyboard was last in the open group rather than in the menu itself.
    in_group: Cell<bool>,
    /// The group asked for last, which is open while it is there ([`groups::open_in`]).
    open: groups::Asked,
    /// The group whose name is being typed.
    naming: Option<groups::Naming>,
    /// The group whose row a drag is over.
    held: Option<groups::Held>,
    /// A drag is over the open group.
    over_group: bool,
    /// How tall the icon row was drawn, for the open group to begin beside its row.
    icons_h: Rc<Cell<Pixels>>,
    /// What screen readers were told of the last change.
    said: Option<String>,
    /// Counts the changes, so the same words told twice in a row are read twice.
    turn: usize,
    /// "Add separator" found no place for one: the turn it said so in and the row that was
    /// selected ([`Self::selected`]). The page says why until either is another.
    no_line: Option<(usize, Option<String>)>,
    /// The page's own focus, which the keys of the page are on until a row has them.
    pub(in crate::workspace) page: FocusHandle,
    /// The focus of "Add group" and of "Add separator", which puts them after the menu's list in
    /// Tab's order ([`ADD_TAB`]).
    add: [FocusHandle; 2],
}

impl Editor {
    pub(in crate::workspace) fn new(cx: &mut App) -> Self {
        Self {
            kind: MenuKind::File,
            target: None,
            dragging: None,
            over: None,
            swaps: false,
            undo: Vec::new(),
            focus: RefCell::default(),
            taken: RefCell::default(),
            menu_stop: RefCell::default(),
            hidden_stop: RefCell::default(),
            group_stop: RefCell::default(),
            in_group: Cell::new(false),
            open: groups::Asked::default(),
            naming: None,
            held: None,
            over_group: false,
            icons_h: Rc::default(),
            said: None,
            turn: 0,
            no_line: None,
            page: cx.focus_handle(),
            add: [(); 2].map(|()| cx.focus_handle().tab_index(ADD_TAB)),
        }
    }

    /// The [`owner_key`] of the row the keyboard was last on, in the menu or the open group.
    fn selected(&self) -> Option<String> {
        let stop = if self.in_group.get() {
            &self.group_stop
        } else {
            &self.menu_stop
        };
        stop.borrow().clone()
    }

    /// Whether "Add separator" just found no place for one, with the row selected now.
    fn refused_line(&self) -> bool {
        (self.no_line.as_ref())
            .is_some_and(|(turn, row)| *turn == self.turn && *row == self.selected())
    }
}

/// A list's rows for the keyboard (#2013): one focus per thing that moves, top to bottom, the
/// list one Tab stop that the arrows go along, as every list of rows in Settings is
/// (`keynav::list_stop`).
struct Roving {
    stops: Rc<[FocusHandle]>,
    /// Whether each stop is a row rather than a line: where the keyboard goes when the row it was
    /// on leaves the list, as two lines that come to meet are drawn as one.
    rows: Rc<[bool]>,
    /// Each stop's [`owner_key`].
    keys: Vec<String>,
}

impl Roving {
    /// The list of `owners`; `last`: the row of it the keyboard was last on; `tab`: its place in
    /// Tab's order ([`MENU_TAB`], [`HIDDEN_TAB`]).
    fn new(
        editor: &Editor,
        (last, tab): (&RefCell<Option<String>>, isize),
        owners: &[MenuOwner],
        window: &Window,
        cx: &mut App,
    ) -> Self {
        let mut keys: Vec<String> = Vec::with_capacity(owners.len());
        let mut rows: Vec<bool> = Vec::with_capacity(owners.len());
        for owner in owners {
            let key = owner_key(owner);
            if !keys.contains(&key) {
                keys.push(key);
                rows.push(!matches!(owner, MenuOwner::Line(_)));
            }
        }
        let mut handles: Vec<FocusHandle> = {
            let mut known = editor.focus.borrow_mut();
            keys.iter()
                .map(|key| {
                    // A row keeps its handle when it goes between the lists, so its place in the
                    // order is set each time.
                    known
                        .entry(key.clone())
                        .or_insert_with(|| cx.focus_handle())
                        .clone()
                        .tab_index(tab)
                })
                .collect()
        };
        let mut last = last.borrow_mut();
        crate::keynav::list_stop(&keys, &mut handles, &mut last, window, cx);
        Self {
            stops: handles.into(),
            rows: rows.into(),
            keys,
        }
    }

    /// The keyboard of the row moving `owner`. `None` when a row drawn before it this time moves
    /// the same and has it: one drawn row per focus, as the keyboard (and a screen reader) can
    /// only be on one.
    fn of(&self, editor: &Editor, owner: &MenuOwner) -> Option<RowKeys> {
        let key = owner_key(owner);
        let at = self.keys.iter().position(|k| *k == key)?;
        editor.taken.borrow_mut().insert(key).then(|| RowKeys {
            stops: Rc::clone(&self.stops),
            rows: Rc::clone(&self.rows),
            at,
        })
    }
}

/// The keyboard of one row: its list's rows and its place among them.
struct RowKeys {
    stops: Rc<[FocusHandle]>,
    rows: Rc<[bool]>,
    at: usize,
}

impl RowKeys {
    /// Where the keyboard goes when the row leaves the list (into the box, or back): the next
    /// row, else the one before; a line only when no row is left. `None` when the list has
    /// nothing else: the keyboard then goes with the row, whose focus it keeps.
    fn after_leaving(&self) -> Option<FocusHandle> {
        let at = self.at;
        let others = || (at + 1..self.stops.len()).chain((0..at).rev());
        others()
            .find(|ix| self.rows.get(*ix).copied().unwrap_or(false))
            .or_else(|| others().next())
            .and_then(|ix| self.stops.get(ix).cloned())
    }
}

/// The buttons of the icon row of the menu `shown`, left to right; none when it hasn't one.
fn icons_of(shown: &[Shown]) -> &[ShownButton] {
    let icons = shown.iter().find_map(|place| match place {
        Shown::Icons(buttons) => Some(buttons.as_slice()),
        Shown::Row(_) | Shown::Line(_) => None,
    });
    icons.unwrap_or_default()
}

/// What the icon row's buttons move, left to right.
fn icon_owners(shown: &[Shown]) -> Vec<MenuOwner> {
    let icons = icons_of(shown).iter();
    icons.map(|button| button.owner.clone()).collect()
}

/// The things the menu `shown` moves, top to bottom, each once: the icon row's buttons first, as
/// the menu has them, so the keyboard reaches them too (#2013).
fn menu_owners(shown: &[Shown]) -> Vec<MenuOwner> {
    let mut owners = icon_owners(shown);
    owners.append(&mut groups::owners_at(shown, None));
    owners
}

/// Where a dragged row would land.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    /// Before row `n` of the menu (the icon row aside) or of a group; after the last for their
    /// number.
    Row(Level, usize),
    /// Before button `n` of the icon row; after the last for their number. In the place of button
    /// `n`, or of the last, when the row is full ([`swaps`]).
    Icon(usize),
    /// Into the group known by this key, below what is in it.
    Into(&'static str),
}

impl Target {
    /// The list it is in: a group's row is one of the menu itself.
    const fn level(self) -> Level {
        match self {
            Self::Row(level, _) => level,
            Self::Icon(_) | Self::Into(_) => None,
        }
    }
}

/// What a drag goes over: what is drawn there.
#[derive(Clone, Copy)]
enum Place {
    /// Row `n` of the menu or of a group.
    Row(Level, usize),
    /// Row `n` of the menu, which is the group known by this key.
    Group(&'static str, usize),
    /// Button `n` of the icon row.
    Icon(usize),
}

impl Place {
    /// Where `row` lands, let go here, `down` of the way (0 to 1) down it; `None` where it can't.
    fn target(self, row: &DraggedRow, down: f32) -> Option<Target> {
        let after = usize::from(down > 0.5);
        match self {
            // In Windows' order, not the user's: anywhere in it.
            Self::Row(Some(groups::MORE), _) => {
                groups::takes(groups::MORE, row).then_some(Target::Into(groups::MORE))
            }
            Self::Row(level, ix) => {
                groups::fits(&row.owner, level).then_some(Target::Row(level, ix + after))
            }
            // Into the group, but at the edges, which are for going above and below it.
            Self::Group(key, _) if groups::takes(key, row) && (0.25..=0.75).contains(&down) => {
                Some(Target::Into(key))
            }
            Self::Group(_, ix) => Some(Target::Row(None, ix + after)),
            Self::Icon(ix) => row.can_be_button().then_some(Target::Icon(ix)),
        }
    }
}

/// The menu settings one change touches.
#[derive(PartialEq, Eq)]
struct Snapshot {
    layout: Vec<String>,
    hidden: Vec<String>,
    pinned: Vec<String>,
    /// What is known of the pinned commands, forgotten as they are unpinned.
    known: crate::settings::KnownPins,
}

impl Snapshot {
    fn of(s: &Settings) -> Self {
        Self {
            layout: s.menu_layout.clone(),
            hidden: s.menu_hidden.clone(),
            pinned: s.menu_pinned.clone(),
            known: s.known_pins(),
        }
    }

    fn put_back(self, s: &mut Settings) {
        s.menu_layout = self.layout;
        s.menu_hidden = self.hidden;
        s.menu_pinned = self.pinned;
        s.set_known_pins(self.known);
    }
}

/// A row being dragged.
#[derive(Clone)]
struct DraggedRow {
    owner: MenuOwner,
    label: SharedString,
    glyph: Option<Icon>,
    image: Option<Arc<RenderImage>>,
    /// It opens a submenu.
    submenu: bool,
    /// It is in the box of hidden entries.
    hidden: bool,
    /// It is in "More options", which has everything Windows has: nothing is hidden there.
    in_more: bool,
}

impl DraggedRow {
    /// The row `row` of a menu, which moves `owner`.
    fn of(row: &ShownRow, owner: &MenuOwner) -> Self {
        Self {
            owner: owner.clone(),
            label: row.label.clone(),
            glyph: row.glyph,
            image: row.image.clone(),
            submenu: row.submenu,
            hidden: false,
            in_more: false,
        }
    }

    /// Whether the box takes it: what isn't in it already, the entries always shown aside.
    fn hideable(&self) -> bool {
        !self.hidden && !self.always_shown()
    }

    /// Whether it is one of the entries that can't be turned off.
    fn always_shown(&self) -> bool {
        self.in_more || matches!(&self.owner, MenuOwner::Entry(key) if is_core(key))
    }

    /// Whether it goes back to where it was, wherever it is let go: a hidden item of another
    /// program, which is where Windows has it.
    fn goes_home(&self) -> bool {
        self.hidden && matches!(self.owner, MenuOwner::Item(_))
    }

    /// Whether the icon row takes it (#2350): one command, which needs an icon to be known by
    /// there, and no submenu, which has no place to open from. Another program's command can
    /// have no icon.
    fn can_be_button(&self) -> bool {
        let one = match &self.owner {
            MenuOwner::Entry(key) => menu_layout::can_be_button(key),
            MenuOwner::Pin(_) | MenuOwner::Item(_) => !self.submenu,
            MenuOwner::Line(_) => false,
        };
        one && (self.glyph.is_some() || self.image.is_some())
    }
}

/// How `Settings::menu_hidden` has `owner`; `None` for a line, which isn't hidden but goes.
fn hidden_key(owner: &MenuOwner) -> Option<String> {
    match owner {
        MenuOwner::Entry(key) => Some((*key).to_owned()),
        MenuOwner::Pin(name) | MenuOwner::Item(name) => Some(menu_layout::hidden_item(name)),
        MenuOwner::Line(_) => None,
    }
}

/// What follows the pointer: the row, lifted off the menu, where every list that shows where an
/// item lands has it (`reorder::follow_pointer`). Rows that move as one are all there, as the
/// places of all of them are left empty.
struct Lifted {
    rows: Vec<DraggedRow>,
    /// Where in the row it was taken. What follows the pointer is drawn this far up and left of it.
    grabbed: gpui::Point<gpui::Pixels>,
}

impl Render for Lifted {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows.iter().enumerate().map(|(ix, row)| {
            div()
                .debug_selector(move || format!("menu-editor lifted {ix}"))
                .h(row_h())
                .px(theme::s_8())
                .flex()
                .items_center()
                .gap(theme::s_8())
                .child(mark(row.glyph, row.image.clone()))
                .child(div().flex_1().min_w_0().truncate().child(row.label.clone()))
                .when(ix == 0, |d| d.child(grip(theme::text_muted())))
        });
        let rows = theme::lifted(div())
            .w(menu_w())
            .flex()
            .flex_col()
            .rounded(theme::r_8())
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .children(rows);
        crate::reorder::follow_pointer(self.grabbed, row_h(), rows)
    }
}

/// The ones of `rows` lifted with `row`, itself among them: those whose places are left empty
/// ([`list_rows`]).
fn lifted_with(rows: &[&Shown], row: &DraggedRow) -> Vec<DraggedRow> {
    rows.iter()
        .filter_map(|shown| match shown {
            Shown::Row(shown) if shown.owner.as_ref() == Some(&row.owner) => {
                Some(DraggedRow::of(shown, &row.owner))
            }
            _ => None,
        })
        .collect()
}

/// The menu's width here: as wide as menus usually open.
fn menu_w() -> gpui::Pixels {
    crate::theme::scaled_px(280.)
}

/// A row's height, as a menu's row is.
fn row_h() -> gpui::Pixels {
    theme::h_ctl_md()
}

/// The menu settings as one change makes them: the whole layout, the hidden entries and the
/// pinned commands.
struct Change {
    kind: MenuKind,
    layout: Vec<Token>,
    hidden: Vec<String>,
    pinned: Vec<String>,
}

impl Change {
    /// The settings before a change made to the menu of `kind`: while the menus are as built, the
    /// layout is the one that draws this menu as it is, so nothing else in it changes.
    fn of(s: &Settings, kind: MenuKind) -> Self {
        let layout = if s.menu_layout.is_empty() {
            menu_built_layout(kind, &s.commands, &s.menu_pinned)
        } else {
            let own = crate::custom_commands::keys(&s.commands);
            menu_layout::resolve(&s.menu_layout, &own, &s.menu_pinned)
        };
        Self {
            kind,
            layout,
            hidden: s.menu_hidden.clone(),
            pinned: s.menu_pinned.clone(),
        }
    }

    /// Takes away the line at `line` of the layout, as the menu `shown` has it.
    fn drop_line(&mut self, shown: &[Shown], line: usize) {
        let owners = groups::all_owners(shown);
        let items = owners.iter().any(|o| matches!(o, MenuOwner::Item(_)));
        self.layout = menu_layout::without_line(&self.layout, line, |token| match token {
            // In its place are the other programs' items.
            Token::Entry("more_options") if items => true,
            Token::Entry(key) | Token::Submenu { key, .. } => {
                owners.contains(&MenuOwner::Entry(key))
            }
            Token::Pin(key) => owners.contains(&MenuOwner::Pin(key.clone())),
            Token::Icon(_) | Token::Line | Token::End => false,
        });
    }

    /// The line at `line` of the layout, as the menu `shown` has it, put right below the rows of
    /// `above`: where it is now.
    fn move_line(&mut self, shown: &[Shown], line: usize, above: &MenuOwner) -> Option<usize> {
        self.drop_line(shown, line);
        self.put_line(above)
    }

    /// A line right below the rows of `above`: where it is.
    fn put_line(&mut self, above: &MenuOwner) -> Option<usize> {
        let (layout, at) = menu_layout::with_line(&self.layout, self.index(above)?);
        self.layout = layout;
        Some(at)
    }

    /// Where `owner` is in the layout.
    fn index(&self, owner: &MenuOwner) -> Option<usize> {
        match owner {
            MenuOwner::Entry(key) => self.layout.iter().position(|t| t.key() == Some(*key)),
            MenuOwner::Pin(key) => {
                let pin = Some(key.as_str());
                self.layout.iter().position(|t| t.pin() == pin)
            }
            MenuOwner::Line(at) => (self.layout.get(*at) == Some(&Token::Line)).then_some(*at),
            // Not in it: it comes where "More options" is.
            MenuOwner::Item(_) => self.index(&MenuOwner::Entry("more_options")),
        }
    }

    /// `owner` made ready to move, as a row: where it is in the layout. An item of another
    /// program is pinned (and put last, for now), a button becomes a row, a hidden entry shows.
    fn take(&mut self, owner: &MenuOwner) -> Option<usize> {
        let shown = hidden_key(owner);
        self.hidden.retain(|k| Some(k) != shown.as_ref());
        match owner {
            MenuOwner::Item(text) => {
                if !self.pinned.contains(text) {
                    self.pinned.push(text.clone());
                }
                self.layout.push(Token::Pin(text.clone()));
                Some(self.layout.len() - 1)
            }
            MenuOwner::Entry(_) | MenuOwner::Pin(_) => {
                let at = self.index(owner)?;
                self.layout[at] = self.layout[at].as_row();
                Some(at)
            }
            MenuOwner::Line(_) => self.index(owner),
        }
    }

    /// `owner` made a button of the icon row, before button `at` of the menu that has the buttons
    /// `icons` there; after the last for their number. Whether it was.
    fn put_button(&mut self, owner: &MenuOwner, icons: &[MenuOwner], at: usize) -> bool {
        let Some(from) = self.take(owner) else {
            return false;
        };
        let Some(button) = self.layout[from].as_button() else {
            return false;
        };
        self.layout[from] = button;
        let place = |change: &Self, ix: Option<usize>| change.index(icons.get(ix?)?);
        let mut after = place(self, at.min(icons.len()).checked_sub(1));
        let mut before = place(self, Some(at));
        if after.is_none() && before.is_none() {
            // This menu has none: after the ones the others have.
            let icon = |(ix, token): (usize, &Token)| ix != from && matches!(token, Token::Icon(_));
            after = self.layout.iter().enumerate().rposition(icon);
            before = Some(0);
        }
        self.layout = menu_layout::dropped(&self.layout, from, after, before);
        true
    }

    /// `owner` made the button of the icon row that `button` is, which becomes a row where `owner`
    /// was: right below the group for one that can't be in it.
    fn swap_button(&mut self, owner: &MenuOwner, button: &MenuOwner) -> bool {
        let Some(mut from) = self.take(owner) else {
            return false;
        };
        if matches!(owner, MenuOwner::Item(_)) {
            // It was one of the items in the place of "More options".
            let more = self.index(owner);
            self.layout = menu_layout::dropped(&self.layout, from, None, more);
            from = more.unwrap_or(from);
        }
        let Some((to, new)) = self.index(button).zip(self.layout[from].as_button()) else {
            return false;
        };
        let row = std::mem::replace(&mut self.layout[to], new).as_row();
        let group = menu_layout::submenu_of(&self.layout, from).filter(|_| !row.goes_inside());
        self.layout[from] = row;
        if group.is_some() {
            self.layout = menu_layout::dropped(&self.layout, from, group, None);
        }
        true
    }

    /// `owner`, a button of the icon row, made the first row of the menu `shown`.
    fn out_of_icons(&mut self, owner: &MenuOwner, shown: &[Shown]) {
        let Some(from) = self.take(owner) else {
            return;
        };
        let first = groups::owners_at(shown, None);
        let first = first.first().and_then(|first| self.index(first));
        self.layout = menu_layout::dropped(&self.layout, from, None, first);
    }

    fn save(self, s: &mut Settings) {
        let built = menu_built_layout(self.kind, &s.commands, &self.pinned);
        s.menu_layout = menu_layout::stored(&self.layout, &built);
        s.menu_hidden = self.hidden;
        s.menu_pinned = self.pinned;
    }
}

/// What a place of the menu moves, if anything.
fn owner_of(shown: &Shown) -> Option<MenuOwner> {
    match shown {
        Shown::Row(row) => row.owner.clone(),
        Shown::Line(owner) => owner.clone(),
        Shown::Icons(_) => None,
    }
}

/// A row's name for its focus and for tests: what it moves.
fn owner_key(owner: &MenuOwner) -> String {
    match owner {
        MenuOwner::Entry(key) => format!("entry {key}"),
        MenuOwner::Pin(key) => format!("pin {key}"),
        MenuOwner::Line(at) => format!("line {at}"),
        MenuOwner::Item(text) => format!("item {text}"),
    }
}

/// The rows of `shown` (the icon row aside), each as what it moves.
fn rows_of(shown: &[Shown]) -> Vec<&Shown> {
    shown
        .iter()
        .filter(|s| !matches!(s, Shown::Icons(_)))
        .collect()
}

/// Whether row `at` of `rows` goes with the one above it: rows of one entry ("Open" and "Open as
/// folder") move as one, with the line between them if they have one (a drive's own rows below
/// "Add to favorites"), which is none of the layout's.
fn goes_along(rows: &[&Shown], at: usize) -> bool {
    let owner = |ix: usize| rows.get(ix).and_then(|row| owner_of(row));
    let theirs = |ix: usize| matches!(rows.get(ix), Some(Shown::Line(None)));
    let Some(up) = at.checked_sub(1) else {
        return false;
    };
    let above = if theirs(up) {
        up.checked_sub(1)
    } else {
        Some(up)
    };
    theirs(at) || (owner(at).is_some() && above.and_then(owner) == owner(at))
}

/// Where a row let go before row `at` of `rows` lands, and the line is drawn: between two rows of
/// one entry there is no place, so below the last of them.
fn landing(rows: &[&Shown], at: usize) -> usize {
    (at..rows.len())
        .find(|&ix| !goes_along(rows, ix))
        .unwrap_or(rows.len())
}

/// `dragged` let go before row `at` of the menu of `kind`, or of a group in it (`level`): right
/// after the row above it in the one order, or right before the one below when nothing is above it
/// (#1431). A line only goes between two rows: anywhere else it wouldn't be seen, and it stays
/// where it was. A hidden item of another program is shown again where it was
/// ([`DraggedRow::goes_home`]), but in a group it is pinned there.
fn drop_row(s: &mut Settings, kind: MenuKind, dragged: &DraggedRow, (level, at): (Level, usize)) {
    if dragged.goes_home() && level.is_none() {
        show_hidden(s, kind, &dragged.owner);
        return;
    }
    if !groups::fits(&dragged.owner, level) {
        return;
    }
    let shown = menu_sample(kind, s);
    let rows = groups::rows_at(&shown, level);
    if rows.is_empty() {
        groups::put_into(s, kind, &dragged.owner, level);
        return;
    }
    let at = landing(&rows, at);
    let above = rows[..at].iter().rev().find_map(|row| owner_of(row));
    let below = rows[at..].iter().find_map(|row| owner_of(row));
    let mut change = Change::of(s, kind);
    if let MenuOwner::Line(line) = dragged.owner {
        if let (Some(above), Some(below)) = (&above, &below)
            && line_fits(above, below)
            && change.move_line(&shown, line, above).is_some()
        {
            change.save(s);
        }
        return;
    }
    let Some(from) = change.take(&dragged.owner) else {
        return;
    };
    let after = above.as_ref().and_then(|o| change.index(o));
    let before = below.as_ref().and_then(|o| change.index(o));
    change.layout = menu_layout::dropped(&change.layout, from, after, before);
    change.save(s);
}

/// Whether a line between `above` and `below` is seen: they are rows, not lines, and not both other
/// programs' items, whose order and lines are theirs.
fn line_fits(above: &MenuOwner, below: &MenuOwner) -> bool {
    let line = |owner: &MenuOwner| matches!(owner, MenuOwner::Line(_));
    !line(above) && !line(below) && !matches!(above, MenuOwner::Item(_))
}

/// Whether the icon row has no room for `dragged` in the menu of `kind`: it is one line in every
/// menu, and takes as many buttons as fit there ([`icon_row_holds`]). What is let go in it then
/// takes a button's place.
fn swaps(s: &Settings, kind: MenuKind, dragged: &DraggedRow) -> bool {
    let shown = menu_sample(kind, s);
    let icons = icon_owners(&shown);
    if !dragged.can_be_button() || icons.contains(&dragged.owner) {
        return false;
    }
    let mut with = s.clone();
    let mut change = Change::of(s, kind);
    change.put_button(&dragged.owner, &icons, icons.len());
    change.save(&mut with);
    let count = most_buttons(&with);
    count > icon_row_holds() && count > most_buttons(s)
}

/// `dragged` let go before button `at` of the icon row in the menu of `kind`: a button there
/// (#2350), or, when the row is full ([`swaps`]), in the place of that button, or of the last for
/// their number; of the last one of the fullest menu when this one has none. What screen readers
/// are told; `None` when it was a button already or can't be one.
fn drop_button(
    s: &mut Settings,
    kind: MenuKind,
    dragged: &DraggedRow,
    at: usize,
) -> Option<String> {
    if !dragged.can_be_button() {
        return None;
    }
    let shown = menu_sample(kind, s);
    let owners = icon_owners(&shown);
    let was = owners.contains(&dragged.owner);
    let fullest = if owners.is_empty() {
        let menus = MenuKind::ALL.into_iter().map(|kind| menu_sample(kind, s));
        menus.max_by_key(|menu| icons_of(menu).len())
    } else {
        None
    };
    let icons = icons_of(fullest.as_ref().unwrap_or(&shown));
    let swapped = if swaps(s, kind, dragged) {
        icons.get(at).or_else(|| icons.last())
    } else {
        None
    };
    let mut change = Change::of(s, kind);
    let done = match swapped {
        Some(button) => change.swap_button(&dragged.owner, &button.owner),
        None => change.put_button(&dragged.owner, &owners, at),
    };
    if !done {
        return None;
    }
    change.save(s);
    (!was).then(|| {
        swapped.map_or_else(
            || t!("menuorder.group_in", name = t!("menuorder.icon_row")).into_owned(),
            |button| t!("menuorder.icons_swapped", name = button.label).into_owned(),
        )
    })
}

/// `dragged` put into the box: an entry or another program's item turned off, a line taken away. A
/// pinned command stays pinned, to come back where it was. What can't be turned off stays.
fn drop_hidden(s: &mut Settings, kind: MenuKind, dragged: &DraggedRow) {
    if !dragged.hideable() {
        return;
    }
    let mut change = Change::of(s, kind);
    if let Some(key) = hidden_key(&dragged.owner) {
        if !change.hidden.contains(&key) {
            change.hidden.push(key);
        }
    } else if let Some(at) = change.index(&dragged.owner) {
        change.drop_line(&menu_sample(kind, s), at);
    }
    change.save(s);
}

/// [`drop_hidden`], and what screen readers are told of it.
fn hide(s: &mut Settings, kind: MenuKind, dragged: &DraggedRow) -> String {
    drop_hidden(s, kind, dragged);
    if dragged.always_shown() {
        t!("menuorder.always_shown").into_owned()
    } else {
        t!("menuorder.hidden").into_owned()
    }
}

/// The hidden `owner` shown again, where it was in the order; a button of the icon row that has
/// become full since is the first row of the menu of `kind`.
fn show_hidden(s: &mut Settings, kind: MenuKind, owner: &MenuOwner) {
    let key = hidden_key(owner);
    let before = most_buttons(s);
    s.menu_hidden.retain(|k| Some(k) != key.as_ref());
    let count = most_buttons(s);
    if count > before && count > icon_row_holds() {
        let mut change = Change::of(s, kind);
        change.out_of_icons(owner, &menu_sample(kind, s));
        change.save(s);
    }
}

/// A line put into the menu of `kind`: right below `below`, the row selected (#2013), where it
/// has a row under it to be seen between; with none selected, below the menu's first row that has
/// another right under it in its group, where it shows at once. Dragged from there to where it
/// belongs. Whether there was a place for it.
fn add_line(s: &mut Settings, kind: MenuKind, below: Option<&MenuOwner>) -> bool {
    if let Some(added) = below.and_then(|owner| add_line_below(s, kind, owner)) {
        return added;
    }
    let mut change = Change::of(s, kind);
    let mut above: Option<MenuOwner> = None;
    for row in rows_of(&menu_sample(kind, s)) {
        match row {
            Shown::Line(_) => above = None,
            Shown::Row(row) => {
                if let (Some(up), Some(owner)) = (&above, &row.owner)
                    && up != owner
                    && change.put_line(up).is_some()
                {
                    change.save(s);
                    return true;
                }
                above.clone_from(&row.owner);
            }
            Shown::Icons(_) => {}
        }
    }
    false
}

/// A line right below the rows of `owner` in the menu of `kind`, if there is a row under them for
/// it to go between: whether there is (a line already there, or the end of the menu, leaves the menu
/// as it is). `None` for an icon button or another program's item, which a line can't follow.
fn add_line_below(s: &mut Settings, kind: MenuKind, owner: &MenuOwner) -> Option<bool> {
    let shown = menu_sample(kind, s);
    if icon_owners(&shown).contains(owner) || matches!(owner, MenuOwner::Item(_)) {
        return None;
    }
    let owners = groups::owners_at(&shown, groups::level_of(&shown, owner)?);
    let next = owners.iter().skip_while(|o| *o != owner).nth(1);
    if !next.is_some_and(|next| line_fits(owner, next)) {
        return Some(false);
    }
    let mut change = Change::of(s, kind);
    let put = change.put_line(owner).is_some();
    if put {
        change.save(s);
    }
    Some(put)
}

/// What a row moved by the keyboard is now.
struct Moved {
    /// Its place among the menu's rows (the icon row's buttons aside).
    place: usize,
    /// How many places there are.
    count: usize,
    /// How many places come before the first row: the icon row's buttons, which the keyboard
    /// counts too.
    before: usize,
    owner: MenuOwner,
}

/// Shift+Alt with an arrow, Home or End on the icon row's button `owner`: it moves one place (or
/// to an end) among the buttons, and stays a button.
fn move_icon_by_key(
    s: &mut Settings,
    kind: MenuKind,
    owner: &MenuOwner,
    to: KeyMove,
) -> Option<Moved> {
    let shown = menu_sample(kind, s);
    let buttons = icon_owners(&shown);
    let at = buttons.iter().position(|o| o == owner)?;
    let place = crate::key_reorder::target(at, buttons.len(), to)?;
    // Told as a place of the whole list the keyboard goes along, which the buttons start.
    let count = menu_owners(&shown).len();
    let mut change = Change::of(s, kind);
    let from = change.index(owner)?;
    let (after, before) = if place < at {
        let after = place.checked_sub(1).and_then(|p| change.index(&buttons[p]));
        (after, change.index(&buttons[place]))
    } else {
        (change.index(&buttons[place]), None)
    };
    change.layout = menu_layout::dropped(&change.layout, from, after, before);
    change.save(s);
    Some(Moved {
        place,
        count,
        before: 0,
        owner: owner.clone(),
    })
}

/// Shift+Alt with Up on the menu's first row, and with Down on the icon row's last button: into the
/// icon row, last (in the place of its last button when it is full, [`swaps`]), and out of it.
/// What `owner` is known by then, and what screen readers are told: also why it can't go there.
/// `None` when it isn't such a move.
fn cross_by_key(
    s: &mut Settings,
    kind: MenuKind,
    owner: &MenuOwner,
    to: KeyMove,
) -> Option<(MenuOwner, String)> {
    let shown = menu_sample(kind, s);
    match to {
        KeyMove::Earlier | KeyMove::Above => {
            let first = rows_of(&shown).into_iter().find_map(|place| match place {
                Shown::Row(row) => Some(row),
                Shown::Line(_) | Shown::Icons(_) => None,
            })?;
            if first.owner.as_ref() != Some(owner) {
                return None;
            }
            let row = DraggedRow::of(first, owner);
            if !row.can_be_button() {
                return Some((owner.clone(), t!("menuorder.icons_refused").into_owned()));
            }
            let said = drop_button(s, kind, &row, icons_of(&shown).len())?;
            Some((in_layout(owner), said))
        }
        KeyMove::Later | KeyMove::Below if icon_owners(&shown).last() == Some(owner) => {
            let mut change = Change::of(s, kind);
            change.out_of_icons(owner, &shown);
            change.save(s);
            let said = t!("menuorder.group_out", name = t!("menuorder.icon_row"));
            Some((owner.clone(), said.into_owned()))
        }
        _ => None,
    }
}

/// What `owner` is known by once it was put somewhere: an item of another program is pinned then.
fn in_layout(owner: &MenuOwner) -> MenuOwner {
    match owner {
        MenuOwner::Item(text) => MenuOwner::Pin(text.clone()),
        owner => owner.clone(),
    }
}

/// Shift+Alt with an arrow, Home or End on the row moving `owner`: it moves one place (or to an
/// end) among the rows of the menu of `kind`, or of the group it is in, as a drag to there does.
fn move_by_key(s: &mut Settings, kind: MenuKind, owner: &MenuOwner, to: KeyMove) -> Option<Moved> {
    let shown = menu_sample(kind, s);
    let buttons = icon_owners(&shown);
    if buttons.contains(owner) {
        return move_icon_by_key(s, kind, owner, to);
    }
    let level = groups::level_of(&shown, owner)?;
    if level == Some(groups::MORE) {
        return None;
    }
    let icons = if level.is_none() { buttons.len() } else { 0 };
    let mut owners = groups::owners_at(&shown, level);
    let count = owners.len();
    let at = owners.iter().position(|o| o == owner)?;
    let place = crate::key_reorder::target(at, count, to)?;
    let mut change = Change::of(s, kind);
    if let MenuOwner::Line(line) = owner {
        // To the nearest place between two rows that way.
        owners.remove(at);
        let fits = |place: &usize| {
            let above = place.checked_sub(1).and_then(|up| owners.get(up));
            above
                .zip(owners.get(*place))
                .is_some_and(|(above, below)| line_fits(above, below))
        };
        let place = match to {
            KeyMove::Earlier | KeyMove::Above => (0..at).rev().find(fits),
            KeyMove::Later | KeyMove::Below => (at + 1..count).find(fits),
            KeyMove::First => (0..at).find(fits),
            KeyMove::Last => (at + 1..count).rev().find(fits),
        }?;
        let line = change.move_line(&shown, *line, &owners[place - 1])?;
        change.save(s);
        return Some(Moved {
            place,
            count,
            before: icons,
            owner: MenuOwner::Line(line),
        });
    }
    let from = change.take(owner)?;
    let (after, before) = if place < at {
        let after = place.checked_sub(1).and_then(|p| change.index(&owners[p]));
        (after, change.index(&owners[place]))
    } else {
        (change.index(&owners[place]), None)
    };
    change.layout = menu_layout::dropped(&change.layout, from, after, before);
    change.save(s);
    Some(Moved {
        place,
        count,
        before: icons,
        owner: in_layout(owner),
    })
}

/// The keyboard stays on the row that moved `from` and moves `to` now.
fn keep_focus(weak: &WeakEntity<SettingsPanel>, from: &MenuOwner, to: &MenuOwner, cx: &mut App) {
    let _ = weak.update(cx, |panel, _| {
        if let Some(editor) = panel.menu_editor.as_mut() {
            let handles = editor.focus.get_mut();
            if let Some(handle) = handles.remove(&owner_key(from)) {
                handles.insert(owner_key(to), handle);
            }
        }
    });
}

/// Makes a change to the menu settings with `f`, given them and the kind of menu shown, which
/// Ctrl+Z can take back (nothing to take back when it changes nothing); `f` says what screen
/// readers are told of it.
fn edit(
    weak: &WeakEntity<SettingsPanel>,
    cx: &mut App,
    f: impl FnOnce(&mut Settings, MenuKind) -> Option<String>,
) {
    let Some(panel) = weak.upgrade() else {
        return;
    };
    let Some(kind) = panel.read(cx).menu_editor.as_ref().map(|e| e.kind) else {
        return;
    };
    let now = |cx: &mut App| Snapshot::of(&SettingsStore::global(cx).read(cx).settings);
    let before = now(cx);
    let mut said = None;
    SettingsStore::global(cx).update(cx, |store, cx| {
        store.update(|s| said = f(s, kind), cx);
    });
    let changed = now(cx) != before;
    panel.update(cx, |panel, cx| {
        if let Some(editor) = panel.menu_editor.as_mut() {
            editor.undo.extend(changed.then_some(before));
            editor.target = None;
            editor.dragging = None;
            editor.over = None;
            editor.over_group = false;
            editor.held = None;
            editor.said = said;
            editor.turn = editor.turn.wrapping_add(1);
        }
        cx.notify();
    });
}

/// Ctrl+Z: the menu settings as they were before the last change.
fn undo(weak: &WeakEntity<SettingsPanel>, cx: &mut App) {
    let Some(panel) = weak.upgrade() else {
        return;
    };
    let last = panel.update(cx, |panel, cx| {
        let editor = panel.menu_editor.as_mut()?;
        let last = editor.undo.pop();
        let said = if last.is_some() {
            t!("menu.undo")
        } else {
            t!("undo.nothing")
        };
        editor.said = Some(said.into_owned());
        editor.turn = editor.turn.wrapping_add(1);
        cx.notify();
        last
    });
    let Some(last) = last else {
        return;
    };
    SettingsStore::global(cx).update(cx, |store, cx| {
        store.update(move |s| last.put_back(s), cx);
    });
}

/// Notes that the row dragged now would land at `target`, and draws the line there; `None` while it
/// isn't over the menu.
fn aim(weak: &WeakEntity<SettingsPanel>, target: Option<Target>, cx: &mut App) {
    let _ = weak.update(cx, |panel, cx| {
        if let Some(editor) = panel.menu_editor.as_mut()
            && editor.target != target
        {
            editor.target = target;
            cx.notify();
        }
    });
}

/// The drag going on left the rows of `level`: it lands nowhere in them.
fn leave(weak: &WeakEntity<SettingsPanel>, level: Level, cx: &mut App) {
    let target = weak
        .upgrade()
        .and_then(|panel| panel.read(cx).menu_editor.as_ref()?.target);
    if target.is_some_and(|target| target.level() == level) {
        aim(weak, None, cx);
    }
}

/// Notes whether the row dragged now is `inside` the place `over`.
fn note_over(weak: &WeakEntity<SettingsPanel>, over: Over, inside: bool, cx: &mut App) {
    let _ = weak.update(cx, |panel, cx| {
        if let Some(editor) = panel.menu_editor.as_mut()
            && (editor.over == Some(over)) != inside
        {
            editor.over = inside.then_some(over);
            cx.notify();
        }
    });
}

/// What a drag going on now looks like on the page, and which group is open.
#[derive(Clone, Copy)]
struct Drag<'a> {
    /// The group, or "More options", open beside the menu; `None` when there is neither, or it was
    /// closed.
    open: Level,
    /// There is one to open: it has its place beside the menu, also while it is closed.
    groups: bool,
    /// Where the row would land.
    target: Option<Target>,
    /// What is lifted: its place is left empty.
    lifted: Option<&'a MenuOwner>,
    /// A drag is going on: no row lights up under the pointer, no grip shows.
    on: bool,
}

/// The page: the settings page's title row, the way back in it and Reset at its right; under it
/// one card, the stage: a bar with which menu is shown and "Add separator" over the menu, raised
/// as menus are, and the tray of hidden entries beside it.
pub(super) fn draw(
    editor: &Editor,
    s: &Settings,
    ui: &Ui,
    window: &Window,
    cx: &mut Context<SettingsPanel>,
) -> Vec<AnyElement> {
    let weak = cx.entity().downgrade();
    editor.taken.borrow_mut().clear();
    let shown = menu_sample(editor.kind, s);
    let dragging = cx.has_active_drag();
    let lifted = editor.dragging.as_ref().filter(|_| dragging);
    // The icon row only shows where something it takes lands (#2013).
    let target = editor.target.filter(|target| {
        lifted.is_some_and(|row| match target {
            Target::Row(level, _) => level.is_some() || !row.goes_home(),
            Target::Icon(_) => row.can_be_button(),
            Target::Into(_) => true,
        })
    });
    let open = groups::open_in(editor, &shown);
    let drag = Drag {
        open,
        groups: open.or_else(|| groups::first(&shown)).is_some(),
        target,
        lifted: lifted.map(|row| &row.owner),
        on: dragging,
    };
    let hidden: Vec<(String, DraggedRow)> = s
        .menu_hidden
        .iter()
        .filter_map(|key| hidden_row(s, key).map(|row| (key.clone(), row)))
        .collect();
    let hidden_owners: Vec<MenuOwner> = hidden.iter().map(|(_, row)| row.owner.clone()).collect();
    let menu_keys = Roving::new(
        editor,
        (&editor.menu_stop, MENU_TAB),
        &menu_owners(&shown),
        window,
        cx,
    );
    // Right after the menu for Tab, too: it is drawn after it.
    let in_group = open.map_or_else(Vec::new, |key| groups::owners_at(&shown, Some(key)));
    let group_keys = Roving::new(
        editor,
        (&editor.group_stop, MENU_TAB),
        &in_group,
        window,
        cx,
    );
    let has_keyboard =
        |keys: &Roving| (keys.stops.iter()).any(|stop| stop.contains_focused(window, cx));
    if has_keyboard(&group_keys) {
        editor.in_group.set(true);
    } else if has_keyboard(&menu_keys) {
        editor.in_group.set(false);
    }
    let hidden_keys = Roving::new(
        editor,
        (&editor.hidden_stop, HIDDEN_TAB),
        &hidden_owners,
        window,
        cx,
    );
    let title = title_row(s, &weak, cx);
    let keys = (&menu_keys, &group_keys);
    let menus = menus(editor, &shown, drag, keys, &weak, (window, cx));
    let tray = hidden_tray(editor, &hidden, drag, &hidden_keys, &weak, cx);
    let stage = div()
        .p(theme::s_24())
        .flex()
        .flex_wrap()
        .justify_center()
        .items_stretch()
        // Closer together with a group between them, which needs the room.
        .gap(if drag.groups {
            theme::s_24()
        } else {
            theme::s_32()
        })
        .child(menus)
        .child(tray);
    let card = div()
        .flex()
        .flex_col()
        .rounded(theme::r_8())
        .bg(theme::card())
        .border_1()
        .border_color(theme::line())
        .child(kind_bar(editor, ui, &weak))
        .child(stage);
    let said = editor.said.clone();
    let grouped = groups::has_any(&shown);
    let pins = groups::has_pins(&shown);
    let page = div()
        .id("menu-editor")
        .debug_selector(|| "menu-editor".to_owned())
        .key_context(PAGE_CONTEXT)
        .track_focus(&editor.page)
        .a11y(Role::Group, t!("menuorder.title"))
        // Of the page, not of its lists: a screen reader would read it again each time the
        // keyboard goes from the menu into a group or back.
        .when(crate::a11y::active(), |d| {
            d.aria_description(key_text(grouped, pins))
        })
        .a11y_announce_each(editor.turn, move || said)
        .on_action(move |_: &UndoMenuChange, _, cx| undo(&weak, cx))
        .child(card)
        .into_any_element();
    vec![title, page]
}

/// The bar over the stage: which kind of menu is shown, and "Add separator", which puts a line
/// into it.
fn kind_bar(editor: &Editor, ui: &Ui, weak: &WeakEntity<SettingsPanel>) -> AnyElement {
    let options: Vec<(MenuKind, std::borrow::Cow<'static, str>)> = MenuKind::ALL
        .iter()
        .map(|kind| (*kind, kind.sentence()))
        .collect();
    let pick = {
        let weak = weak.clone();
        move |kind: MenuKind, cx: &mut App| {
            let _ = weak.update(cx, |panel, cx| {
                if let Some(editor) = panel.menu_editor.as_mut() {
                    editor.kind = kind;
                    editor.no_line = None;
                }
                cx.notify();
            });
        }
    };
    let kind = choice_with("menu-order-kind", &options, editor.kind, pick, None, ui);
    let add = {
        let weak = weak.clone();
        Button::new(
            "menu-editor-add-line",
            t!("menuorder.add_line").into_owned(),
        )
        .variant(ButtonVariant::Quiet)
        .icon(Icon::Plus)
        .key_stop()
        .track_focus(&editor.add[1])
        .on_click(move |_: &ClickEvent, _, cx: &mut App| {
            // Below the row the keyboard was last on: the button has taken it by now.
            let selected = weak
                .upgrade()
                .and_then(|panel| panel.read(cx).menu_editor.as_ref()?.selected());
            let mut added = true;
            edit(&weak, cx, |s, kind| {
                let below = selected.as_ref().and_then(|key| {
                    let shown = menu_sample(kind, s);
                    let mut owners = icon_owners(&shown);
                    owners.append(&mut groups::all_owners(&shown));
                    owners.into_iter().find(|owner| owner_key(owner) == *key)
                });
                added = add_line(s, kind, below.as_ref());
                (!added).then(|| t!("menuorder.no_line").into_owned())
            });
            let _ = weak.update(cx, |panel, _| {
                if let Some(editor) = panel.menu_editor.as_mut() {
                    editor.no_line = (!added).then_some((editor.turn, selected));
                }
            });
        })
    };
    let a11y = crate::a11y::active();
    let refused = editor.refused_line();
    div()
        .px(theme::s_16())
        .py(theme::s_8())
        .flex()
        .items_center()
        // In a narrow window the buttons go under the rest, which would be a letter wide.
        .flex_wrap()
        .gap_x(theme::s_16())
        .gap_y(theme::s_4())
        .border_b_1()
        .border_color(theme::line())
        // The dropdown is read as "Menu", its value the kind shown.
        .when(a11y, |d| {
            d.child(crate::a11y::label_scope(t!("menuorder.kind").into_owned().into()))
        })
        .child(div().flex_none().child(kind))
        .when(a11y, |d| d.child(crate::a11y::end_label_scope()))
        // Changing one kind of menu changes the others too, which nothing else here says (#2360).
        // Why no separator was added goes in its place, where the button is (#2590).
        .child(
            div()
                .debug_selector(move || {
                    let what = if refused { "no-line" } else { "shared" };
                    format!("menu-editor-{what}")
                })
                .flex_basis(crate::theme::scaled_px(160.))
                .flex_grow(1.)
                .min_w_0()
                .text_size(theme::fs_12())
                .text_color(if refused {
                    theme::text()
                } else {
                    theme::text_muted()
                })
                .child(if refused {
                    t!("menuorder.no_line").into_owned()
                } else {
                    t!("menuorder.shared").into_owned()
                }),
        )
        .child(
            div()
                .flex_none()
                .ml_auto()
                .flex()
                .gap(theme::s_4())
                .child(groups::add_button(weak).track_focus(&editor.add[0]))
                .child(add),
        )
        .into_any_element()
}

/// The page's title: the way back to Context menu, its own name, and Reset at the right, where
/// the other settings pages have theirs.
fn title_row(
    s: &Settings,
    weak: &WeakEntity<SettingsPanel>,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    let changed = !(s.menu_layout.is_empty() && s.menu_hidden.is_empty());
    let reset = {
        let weak = weak.clone();
        Button::new("menu-editor-reset", t!("menupref.reset").into_owned())
            .variant(ButtonVariant::Quiet)
            .icon(Icon::Restore)
            .key_stop()
            .disabled(!changed)
            .on_click(move |_: &ClickEvent, _, cx: &mut App| {
                edit(&weak, cx, |s, _| {
                    s.menu_layout.clear();
                    s.menu_hidden.clear();
                    None
                });
            })
    };
    let back = div()
        .id("menu-editor-back")
        .debug_selector(|| "menu-editor-back".to_owned())
        .a11y(gpui::Role::Link, t!("settings.context_menu"))
        .cursor_pointer()
        .text_color(theme::text_muted())
        .hover(|style| style.text_color(theme::text()))
        .child(t!("settings.context_menu").into_owned())
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
            this.close_menu_editor(window, cx);
        }));
    let path = div()
        .min_w_0()
        .flex()
        .items_center()
        .gap(theme::s_8())
        .map(theme::type_page_title)
        .child(back)
        .child(
            svg()
                .path(Icon::ChevronRight.path())
                .flex_none()
                .size(theme::icon())
                .text_color(theme::text_subtle()),
        )
        .child(
            div()
                .id("settings-page-title")
                .debug_selector(|| "settings-page-title".to_owned())
                .a11y(Role::Heading, t!("menuorder.title"))
                .aria_level(1)
                .min_w_0()
                .truncate()
                .child(t!("menuorder.title").into_owned()),
        );
    // As the other pages' title rows (`settings_panel::render_content`).
    div()
        .pb(theme::s_4())
        .flex()
        .items_center()
        .justify_between()
        .gap(theme::s_16())
        .child(path)
        .child(reset)
        .into_any_element()
}

/// The menu, with the open group beside its row if there are groups. The two then share what the
/// page has room for, and keep their places whichever group is open, or none.
fn menus(
    editor: &Editor,
    shown: &[Shown],
    drag: Drag<'_>,
    (keys, group_keys): (&Roving, &Roving),
    weak: &WeakEntity<SettingsPanel>,
    (window, cx): (&Window, &mut Context<SettingsPanel>),
) -> AnyElement {
    let menu = menu_panel(editor, shown, drag, keys, weak, (window, cx));
    if !drag.groups {
        return menu;
    }
    let rows = rows_of(shown);
    let open = rows.iter().enumerate().find_map(|(at, place)| match place {
        Shown::Row(row) if groups::of_row(row).map(|(key, _)| key) == drag.open => {
            Some((drag.open?, at, row))
        }
        _ => None,
    });
    let icons = if shown.iter().any(|s| matches!(s, Shown::Icons(_))) {
        editor.icons_h.get() + theme::s_4()
    } else {
        px(0.)
    };
    let group = match open {
        Some((key, at, row)) => {
            let group = (key, row, groups::top_of(&rows, at, icons));
            groups::panel(editor, group, drag, group_keys, weak, (window, cx))
        }
        None => groups::column().into_any_element(),
    };
    div()
        .flex()
        .items_stretch()
        .flex_basis(crate::theme::scaled_px(370.))
        // All there is before the box gets wider than its names need.
        .flex_grow(12.)
        .min_w_0()
        .max_w(menu_w() * 2.)
        .child(menu)
        .child(group)
        .into_any_element()
}

/// How a menu is drawn here, a group too: raised, as menus are.
fn menu_look(el: Stateful<gpui::Div>) -> Stateful<gpui::Div> {
    el.py(theme::menu_inset())
        .flex()
        .flex_col()
        .rounded(theme::r_12())
        .bg(theme::overlay())
        .shadow(theme::elev_menu())
        .ui_font()
        .text_size(theme::fs_14())
        .text_color(theme::text())
}

/// What screen readers are told of the keys of a list, with the ones for groups and for other
/// programs' items if there are any.
fn key_text(groups: bool, pins: bool) -> String {
    let mut keys = t!("menuorder.keys").into_owned();
    let more = [
        groups.then(|| t!("menuorder.group_keys")),
        pins.then(|| t!("menuorder.pin_keys")),
    ];
    for text in more.into_iter().flatten() {
        keys.push_str("; ");
        keys.push_str(&text);
    }
    keys
}

/// The rows of a list, the mark where a dragged row lands among them.
fn list_rows(
    editor: &Editor,
    rows: &[&Shown],
    level: Level,
    drag: Drag<'_>,
    keys: &Roving,
    weak: &WeakEntity<SettingsPanel>,
    (window, cx): (&Window, &mut Context<SettingsPanel>),
) -> Vec<AnyElement> {
    let count = rows.len();
    let lands = match drag.target {
        Some(Target::Row(of, at)) if of == level && count > 0 => Some(landing(rows, at)),
        _ => None,
    };
    let mut children: Vec<AnyElement> = Vec::with_capacity(count + 1);
    for (ix, row) in rows.iter().enumerate() {
        if lands == Some(ix) {
            children.push(drop_line());
        }
        let away = drag.lifted.is_some() && owner_of(row).as_ref() == drag.lifted;
        children.push(match row {
            Shown::Row(row) => {
                let group = groups::of_row(row).map(|(key, _)| key);
                let naming = editor.naming.as_ref().filter(|n| Some(n.key) == group);
                if let Some(naming) = naming {
                    groups::naming_row(naming, window, cx)
                } else {
                    let place = (level, ix, row);
                    shown_row(editor, place, (away, drag), keys, weak, (window, cx))
                }
            }
            Shown::Line(owner) => {
                let row = (level, ix, owner.as_ref());
                line_row(editor, row, (away, drag), keys, weak)
            }
            Shown::Icons(_) => continue,
        });
    }
    if lands == Some(count) {
        children.push(drop_line());
    }
    children
}

/// `el`, the list of the rows of `level`, taking what is let go on it.
fn take_drops(
    el: Stateful<gpui::Div>,
    level: Level,
    weak: &WeakEntity<SettingsPanel>,
) -> Stateful<gpui::Div> {
    let (weak, left) = (weak.clone(), weak.clone());
    // Off the list it lands nowhere in it; back over a row, that says where (`draggable`).
    el.on_drag_move(move |e: &DragMoveEvent<DraggedRow>, _, cx| {
        if !e.bounds.contains(&e.event.position) {
            leave(&left, level, cx);
        }
    })
    .on_drop(move |row: &DraggedRow, window, cx| let_go(&weak, row, window, cx))
}

/// `row` was let go in the menu or a group: it goes where the drag says it lands.
fn let_go(weak: &WeakEntity<SettingsPanel>, row: &DraggedRow, window: &mut Window, cx: &mut App) {
    let target = weak
        .upgrade()
        .and_then(|p| p.read(cx).menu_editor.as_ref().and_then(|e| e.target));
    edit(weak, cx, |s, kind| {
        match target {
            Some(Target::Into(key)) => {
                return groups::put_into(s, kind, &row.owner, Some(key))
                    .then(|| groups::said_in(s, Some(key)));
            }
            Some(Target::Icon(at)) => return drop_button(s, kind, row, at),
            Some(Target::Row(level @ Some(_), at)) => drop_row(s, kind, row, (level, at)),
            _ if row.goes_home() => {
                show_hidden(s, kind, &row.owner);
                return Some(t!("menuorder.shown").into_owned());
            }
            Some(Target::Row(None, at)) => drop_row(s, kind, row, (None, at)),
            None => {}
        }
        None
    });
    groups::follow(weak, &row.owner, window, cx);
}

/// The menu as a right click shows it, every row draggable; for the keyboard and screen readers a
/// list named by the kind of menu shown.
fn menu_panel(
    editor: &Editor,
    shown: &[Shown],
    drag: Drag<'_>,
    keys: &Roving,
    weak: &WeakEntity<SettingsPanel>,
    (window, cx): (&Window, &mut Context<SettingsPanel>),
) -> AnyElement {
    let icons = icons_of(shown);
    let rows = rows_of(shown);
    let grouped = drag.groups;
    let refused = drag.on
        && editor.over == Some(Over::Icons)
        && (editor.dragging.as_ref()).is_some_and(|row| !row.can_be_button());
    let el = div()
        .id("menu-editor-menu")
        .debug_selector(|| "menu-editor-menu".to_owned())
        .a11y(Role::List, editor.kind.sentence())
        .aria_size_of_set(keys.stops.len())
        // Its own height, however tall the tray beside it grows.
        .self_start()
        .map(|d| {
            if grouped {
                // The narrower of the two for the group, whose names are what is being arranged.
                d.flex_basis(crate::theme::scaled_px(170.))
                    .flex_grow(3.)
                    .min_w_0()
                    .max_w(menu_w())
            } else {
                // Wider where the icon row's labels need it, as the menu is; with the place after
                // the last button (`icon_row`).
                d.flex_none()
                    .min_w(menu_w())
                    .max_w(widest_menu() + theme::s_8() + theme::s_2())
            }
        })
        .map(menu_look)
        .map(|d| match (icons, drag.on) {
            ([], true) => d.relative().child(empty_icon_row(drag, refused, weak)),
            ([], false) => d,
            _ => d.child(icon_row(editor, (icons, refused), drag, keys, weak, window)),
        })
        .children(list_rows(
            editor,
            &rows,
            None,
            drag,
            keys,
            weak,
            (window, cx),
        ));
    take_drops(el, None, weak).into_any_element()
}

/// Where a dragged row lands: the insertion mark every reordered list has, across the menu
/// between two rows, taking no room.
fn drop_line() -> AnyElement {
    div()
        .debug_selector(|| "menu-editor-drop-line".to_owned())
        .relative()
        .h(px(0.))
        .child(crate::reorder::insertion_mark(false, false))
        .into_any_element()
}

/// Where a dragged button lands in the icon row: the same mark, upright in the gap before the
/// cell it is drawn in (#2013: no longer a bar along the cell's edge, which read as a changed
/// setting's mark beside the icons).
fn icon_insertion() -> AnyElement {
    crate::reorder::insertion_mark(true, true)
        .debug_selector(|| "menu-editor-drop-caret".to_owned())
        .into_any_element()
}

/// The grip a row shows at its far end under the pointer.
fn grip(color: gpui::Rgba) -> AnyElement {
    svg()
        .path(Icon::Grip.path())
        .flex_none()
        .size(theme::icon_sm())
        .text_color(color)
        .into_any_element()
}

/// A row's icon, in the place the menu keeps for icons.
fn mark(glyph: Option<Icon>, image: Option<Arc<RenderImage>>) -> AnyElement {
    div()
        .size(theme::icon())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .children(image.map(|image| img(image).size(theme::icon())))
        .children(glyph.map(|glyph| {
            svg()
                .path(glyph.path())
                .size(theme::icon())
                .text_color(theme::text_muted())
        }))
        .into_any_element()
}

/// The row's keyboard (#2013): a row of its list, which is one Tab stop that the arrows go along
/// (`keynav::list_row`); moved by Alt or Shift+Alt with the arrows, Home or End; into the box (or
/// out of it) with Space or Delete, after which the keyboard goes on to the next row of the list
/// it was in. `keys`: where it is in its list (without them, `el` as it is), `within` which one
/// that is. Screen readers read it as an item of the list, its place in it told.
fn keyed(
    el: Stateful<gpui::Div>,
    owner: &MenuOwner,
    (keys, within): (Option<RowKeys>, List),
    weak: &WeakEntity<SettingsPanel>,
) -> Stateful<gpui::Div> {
    let Some(keys) = keys else {
        return el;
    };
    let hidden = within == List::Hidden;
    let mover = |to: KeyMove| {
        let (weak, owner) = (weak.clone(), owner.clone());
        move |cx: &mut App| {
            let mut now = None;
            edit(&weak, cx, |s, kind| {
                if let Some((owner, said)) = cross_by_key(s, kind, &owner, to) {
                    now = Some(owner);
                    return Some(said);
                }
                let moved = move_by_key(s, kind, &owner, to)?;
                now = Some(moved.owner);
                // Counted as the list is: the icon row's buttons come first in it.
                Some(crate::key_reorder::position_text(
                    moved.before + moved.place,
                    moved.before + moved.count,
                ))
            });
            if let Some(now) = now.filter(|now| *now != owner) {
                keep_focus(&weak, &owner, &now, cx);
            }
        }
    };
    let (earlier, later, first, last) = (
        mover(KeyMove::Earlier),
        mover(KeyMove::Later),
        mover(KeyMove::First),
        mover(KeyMove::Last),
    );
    let toggle = {
        let (weak, owner, next) = (weak.clone(), owner.clone(), keys.after_leaving());
        move |_: &HideOrShow, window: &mut Window, cx: &mut App| {
            let mut went = false;
            edit(&weak, cx, |s, kind| {
                if hidden {
                    show_hidden(s, kind, &owner);
                    went = true;
                    return Some(t!("menuorder.shown").into_owned());
                }
                let row = DraggedRow {
                    owner: owner.clone(),
                    label: SharedString::default(),
                    glyph: None,
                    image: None,
                    submenu: false,
                    hidden,
                    in_more: within == List::Group(groups::MORE),
                };
                went = row.hideable();
                Some(hide(s, kind, &row))
            });
            // What can't be turned off stays, and the keyboard with it.
            if !went {
                return;
            }
            if hidden {
                groups::reveal(&weak, &owner, cx);
            }
            if let Some(next) = &next {
                crate::keynav::focus(next, window, cx);
            } else if let List::Group(key) = within {
                // The last of a group: to the group itself.
                groups::focus_group(&weak, key, window, cx);
            }
        }
    };
    let at = keys.at;
    // Drawn as the menu it arranges: the row the keyboard is on is lit as in a menu. Its list has
    // the number of them, where a screen reader takes it from.
    let el = crate::keynav::list_row(el, keys.stops, at, crate::keynav::RowFocus::Menu)
        .aria_position_in_set(at)
        .key_context(ROW_CONTEXT)
        .on_action(toggle)
        .on_action(move |_: &MoveEarlier, _, cx| earlier(cx))
        .on_action(move |_: &MoveLater, _, cx| later(cx))
        .on_action(move |_: &MoveFirst, _, cx| first(cx))
        .on_action(move |_: &MoveLast, _, cx| last(cx));
    group_keys(el, owner, within, weak)
}

/// Which list a row is in, for its keys.
#[derive(Clone, Copy, PartialEq, Eq)]
enum List {
    /// The menu itself, which has `groups` or none, and the one that is `open`.
    Menu { groups: bool, open: Level },
    /// The group known by this key.
    Group(&'static str),
    /// The box of hidden entries.
    Hidden,
}

impl List {
    fn of(level: Level, drag: Drag<'_>) -> Self {
        let Drag { groups, open, .. } = drag;
        level.map_or(Self::Menu { groups, open }, Self::Group)
    }
}

/// The keys of a row that have to do with groups, where there are any: Alt+Left and Alt+Right,
/// which put it into one and take it out, are then the row's and not Back and Forward.
fn group_keys(
    el: Stateful<gpui::Div>,
    owner: &MenuOwner,
    list: List,
    weak: &WeakEntity<SettingsPanel>,
) -> Stateful<gpui::Div> {
    let (weak, owner) = (weak.clone(), owner.clone());
    let open = match list {
        List::Hidden => return el,
        List::Menu { open, .. } => open,
        List::Group(_) => None,
    };
    let el = match owner {
        MenuOwner::Entry(key) if key == groups::MORE || menu_layout::is_submenu_key(key) => {
            let (enter, press, close) = (weak.clone(), weak.clone(), weak.clone());
            el.on_action(move |_: &EnterGroup, window, cx| {
                groups::enter(&enter, key, window, cx);
            })
            .when(open == Some(key), |d| {
                d.on_action(move |_: &LeaveGroup, window, cx| {
                    groups::close(&close, key, window, cx);
                })
            })
            .on_action(move |_: &PressRow, window, cx| groups::enter(&press, key, window, cx))
        }
        MenuOwner::Pin(_) | MenuOwner::Item(_) => {
            let (weak, owner) = (weak.clone(), owner.clone());
            el.on_action(move |_: &PressRow, window, cx| {
                groups::toggle_pin(&weak, &owner, window, cx);
            })
        }
        MenuOwner::Entry(_) | MenuOwner::Line(_) => el,
    };
    match list {
        List::Hidden | List::Menu { groups: false, .. } => el,
        List::Group(key) => {
            let back = weak.clone();
            el.on_action(move |_: &LeaveGroup, window, cx| {
                groups::focus_group(&back, key, window, cx);
            })
            .on_action(move |_: &OutOfGroup, _, cx| groups::out(&weak, &owner, key, cx))
            .on_action(|_: &IntoGroup, _, _| {})
        }
        List::Menu { groups: true, .. } => {
            let el = match owner {
                MenuOwner::Entry(key) if menu_layout::is_submenu_key(key) => {
                    let name = weak.clone();
                    el.on_action(move |_: &RenameGroup, window, cx| {
                        groups::name(&name, key, false, window, cx);
                    })
                }
                _ => el,
            };
            el.on_action(move |_: &IntoGroup, _, cx| groups::into_nearest(&weak, &owner, cx))
                .on_action(|_: &OutOfGroup, _, _| {})
        }
    }
}

/// The pin of the row moving `owner`, another program's item: in "More options" (`level`) always
/// there, as what the list is for, elsewhere on the row the pointer (`group`) or the keyboard
/// (`held`) is on, as in the menu. `None` for Arke's own entries.
fn row_pin(
    owner: &MenuOwner,
    (level, held): (Level, bool),
    group: SharedString,
    weak: &WeakEntity<SettingsPanel>,
) -> Option<AnyElement> {
    let on = match owner {
        MenuOwner::Pin(_) => true,
        MenuOwner::Item(_) => false,
        MenuOwner::Entry(_) | MenuOwner::Line(_) => return None,
    };
    let id = format!("menu-editor-pin {}", owner_key(owner));
    let (weak, owner, selector) = (weak.clone(), owner.clone(), id.clone());
    let pin = pin_look(SharedString::from(id), on)
        .debug_selector(move || selector)
        .when(level != Some(groups::MORE) && !held, |d| {
            d.invisible().group_hover(group, gpui::Styled::visible)
        })
        // Not the row, which is dragged.
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_: &ClickEvent, window, cx| {
            cx.stop_propagation();
            groups::toggle_pin(&weak, &owner, window, cx);
        });
    Some(pin.into_any_element())
}

/// Row `ix` of the menu or of a group (`level`): drawn as the menu draws it; dragged by the whole
/// row. The first of the rows that move as one has the keyboard, and the name for tests.
fn shown_row(
    editor: &Editor,
    (level, ix, row): (Level, usize, &ShownRow),
    (away, drag): (bool, Drag<'_>),
    keys: &Roving,
    weak: &WeakEntity<SettingsPanel>,
    (window, cx): (&Window, &mut Context<SettingsPanel>),
) -> AnyElement {
    let dragging = drag.on;
    let is_group = groups::of_row(row);
    let group = SharedString::from(format!("menu-editor-row-{ix}"));
    let owner = row.owner.as_ref();
    let row_keys = owner.and_then(|owner| keys.of(editor, owner));
    let name = owner
        .filter(|_| row_keys.is_some())
        .map_or_else(|| format!("row {ix}"), owner_key);
    // The key as it is now (when the row's command can be given another), else as built.
    let shortcut = row
        .key_of
        .map_or(row.shortcut, |id| crate::commands::key_static(id, cx));
    let held = (row_keys.as_ref().and_then(|keys| keys.stops.get(keys.at)))
        .is_some_and(|stop| stop.is_focused(window));
    let pin = owner
        .filter(|_| !dragging)
        .and_then(|owner| row_pin(owner, (level, held), group.clone(), weak));
    let pinnable = pin.is_some();
    let tail = emptied(div(), away)
        .flex_none()
        .flex()
        .items_center()
        .children(shortcut.map(|s| {
            div()
                .pl(theme::s_16())
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(s)
        }))
        .children(pin)
        .when(row.submenu, |d| {
            d.child(crate::explorer::submenu_chevron(false))
        });
    let el = div()
        // Known by what it is and not by its place: moved, it stays the row the keyboard is on,
        // where a screen reader would else read the name of the one that takes its place.
        .id(SharedString::from(format!("menu-editor-row {name}")))
        .debug_selector(move || format!("menu-editor {name}"))
        .a11y(
            Role::ListItem,
            is_group.map_or_else(
                || row.label.clone(),
                |(_, inside)| groups::row_text(row, inside),
            ),
        )
        // Told as the real menu's rows tell theirs ("Alt+Enter"), not left to be read out of the
        // drawn text (#1842).
        .when_some(shortcut, gpui::StatefulInteractiveElement::aria_keyshortcuts)
        .group(group.clone())
        .relative()
        .h(row_h())
        .mx(theme::menu_inset())
        .px(theme::s_8())
        .flex()
        .items_center()
        .gap(theme::s_8())
        .rounded(theme::r_8())
        .when(!row.enabled, |d| d.text_color(theme::text_disabled()))
        .when_some(is_group, |d, (key, inside)| {
            let (click, expand) = (weak.clone(), weak.clone());
            let is_open = drag.open == Some(key);
            let show = move |weak: &_, want: bool, window: &mut Window, cx: &mut App| {
                if want {
                    groups::open(weak, key, cx);
                } else if is_open {
                    groups::close(weak, key, window, cx);
                }
            };
            // The real menu leaves it out: nothing in it is in this kind of menu.
            d.when(inside.rows.is_empty() && key != groups::MORE, |d| {
                d.text_color(theme::text_muted())
            })
            // Lit as the row of an open submenu is, and as a place that takes what is dragged.
            .when(is_open, |d| d.bg(theme::wash()))
            .when(drag.target == Some(Target::Into(key)), |d| {
                d.bg(theme::signal_wash())
            })
            .on_click(move |_: &ClickEvent, window, cx| show(&click, !is_open, window, cx))
            .aria_expanded(is_open)
            .a11y_on_expand(move |want, window, cx| show(&expand, want, window, cx))
        })
        .child(emptied(div().flex_none(), away).child(mark(row.glyph, row.image.clone())))
        .child(emptied(div(), away).flex_1().min_w_0().truncate().child(
            crate::explorer::access_text(row.label.clone(), row.access, Cues::opened(false, false)),
        ));
    let Some(owner) = owner else {
        return el.child(tail).into_any_element();
    };
    let mut dragged = DraggedRow::of(row, owner);
    dragged.in_more = level == Some(groups::MORE);
    // Under the pointer the grip takes the place of the key and the arrow; not while a drag goes
    // on, nor of a pin, which is there to be clicked.
    let tail = tail.when(!dragging && !pinnable, |d| {
        d.group_hover(group.clone(), gpui::Styled::invisible)
    });
    let place = is_group.map_or(Place::Row(level, ix), |(key, _)| Place::Group(key, ix));
    let el = el.child(tail);
    let marks = (!dragging, !dragging && !pinnable);
    let el = draggable_with(el, group, dragged, Some(place), marks, weak);
    keyed(el, owner, (row_keys, List::of(level, drag)), weak).into_any_element()
}

/// A line of the menu or of a group, which moves and goes as a row does.
fn line_row(
    editor: &Editor,
    (level, ix, owner): (Level, usize, Option<&MenuOwner>),
    (away, drag): (bool, Drag<'_>),
    keys: &Roving,
    weak: &WeakEntity<SettingsPanel>,
) -> AnyElement {
    let dragging = drag.on;
    let part = if level.is_some() {
        "group-line"
    } else {
        "line-row"
    };
    let group = SharedString::from(format!("menu-editor-line-{ix}"));
    let line = emptied(div(), away).flex_1().h(px(1.)).bg(theme::line());
    let el = div()
        .id(("menu-editor-line", ix))
        .debug_selector(move || format!("menu-editor {part} {ix}"))
        .a11y(Role::ListItem, t!("menuorder.line"))
        .group(group.clone())
        .relative()
        .mx(theme::menu_inset())
        .px(theme::s_4())
        .py(theme::s_4())
        .flex()
        .items_center()
        .rounded(theme::r_8())
        .child(line);
    let Some(owner) = owner.cloned() else {
        return el.into_any_element();
    };
    let dragged = DraggedRow {
        owner: owner.clone(),
        label: t!("menuorder.line").into_owned().into(),
        glyph: None,
        image: None,
        submenu: false,
        hidden: false,
        in_more: false,
    };
    let row_keys = keys.of(editor, &owner);
    let place = Some(Place::Row(level, ix));
    let el = draggable(el, group, dragged, place, dragging, weak);
    keyed(el, &owner, (row_keys, List::of(level, drag)), weak).into_any_element()
}

/// What is in a row, left out while the row is lifted: its place stays, empty.
fn emptied<E: gpui::Styled>(el: E, away: bool) -> E {
    if away { el.invisible() } else { el }
}

/// `el`, the row at `place` of the menu (`None`: in the box), dragged as `drag`: the whole row is
/// the handle, with the hand every list that is reordered by dragging has (`reorder::draggable`).
/// Its place is left empty while it is lifted, as there, but the row itself stays (the callers
/// hide what is in it, [`emptied`]): it still says where the row lands while the pointer is over
/// its own place. Under the pointer it takes the menu's tint and a grip at its far end, but not
/// while a drag goes on (`dragging`); dragged over, it says where the row lands
/// ([`Place::target`]).
fn draggable(
    el: Stateful<gpui::Div>,
    group: SharedString,
    drag: DraggedRow,
    place: Option<Place>,
    dragging: bool,
    weak: &WeakEntity<SettingsPanel>,
) -> Stateful<gpui::Div> {
    draggable_with(el, group, drag, place, (!dragging, !dragging), weak)
}

/// [`draggable`], with the tint and the grip under the pointer each there or not.
fn draggable_with(
    el: Stateful<gpui::Div>,
    group: SharedString,
    drag: DraggedRow,
    place: Option<Place>,
    (tint, gripped): (bool, bool),
    weak: &WeakEntity<SettingsPanel>,
) -> Stateful<gpui::Div> {
    let start = weak.clone();
    let over = weak.clone();
    crate::reorder::draggable(el, false)
        .when(tint, |d| d.hover(|style| style.bg(theme::wash())))
        .when(gripped, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(theme::s_4())
                    .flex()
                    .items_center()
                    .invisible()
                    .group_hover(group, gpui::Styled::visible)
                    .child(grip(theme::text_subtle())),
            )
        })
        .on_drag(drag, move |row, grabbed, window, cx| {
            // Another group may open over the row's own while it is held there: the keyboard, which
            // the row took as it was pressed, waits on the group's row, which stays.
            if let Some(Place::Row(Some(key), _)) = place {
                groups::focus_group(&start, key, window, cx);
            }
            let settings = SettingsStore::global(cx);
            // A line, a button or a row of the box is lifted alone.
            let mut rows = vec![row.clone()];
            let _ = start.update(cx, |panel, cx| {
                if let Some(editor) = panel.menu_editor.as_mut() {
                    let settings = &settings.read(cx).settings;
                    if let (Some(Place::Row(level, _)), false) =
                        (place, matches!(row.owner, MenuOwner::Line(_)))
                    {
                        let shown = menu_sample(editor.kind, settings);
                        rows = lifted_with(&groups::rows_at(&shown, level), row);
                    }
                    editor.swaps = swaps(settings, editor.kind, row);
                    editor.dragging = Some(row.clone());
                    // Not where the last one was let go outside.
                    editor.target = None;
                    editor.over = None;
                    editor.over_group = false;
                    editor.held = None;
                }
                // The page drawn for the drag: no tint under the pointer, the place left empty.
                cx.notify();
            });
            cx.new(|_| Lifted { rows, grabbed })
        })
        .on_drag_move(move |e: &DragMoveEvent<DraggedRow>, _, cx| {
            let Some(place) = place else {
                return;
            };
            let inside = e.bounds.contains(&e.event.position);
            if let Place::Group(key, _) = place {
                groups::hold(&over, key, inside, cx);
            }
            if inside {
                let down = (e.event.position.y - e.bounds.top()) / e.bounds.size.height;
                let target = place.target(e.drag(cx), down);
                aim(&over, target, cx);
            }
        })
}

/// Why the icon row doesn't take what is over it.
fn icons_refusal() -> gpui::Div {
    div()
        .debug_selector(|| "menu-editor-icons-refused".to_owned())
        .map(theme::type_detail)
        .text_center()
        .child(t!("menuorder.icons_refused").into_owned())
}

/// Where the icon row goes in a menu that has none, while something is dragged: right above the
/// menu, so that no row moves under the pointer.
fn empty_icon_row(drag: Drag<'_>, refused: bool, weak: &WeakEntity<SettingsPanel>) -> AnyElement {
    let lit = drag.target == Some(Target::Icon(0));
    let (over, drop) = (weak.clone(), weak.clone());
    div()
        .id("menu-editor-icon-row")
        .debug_selector(|| "menu-editor-icon-row".to_owned())
        .absolute()
        .left_0()
        .right_0()
        .bottom(gpui::relative(1.))
        .px(theme::s_12())
        .py(theme::s_4())
        .flex()
        .justify_center()
        .rounded(theme::r_8())
        .border_1()
        .border_color(if lit {
            theme::signal_line()
        } else {
            theme::line()
        })
        .bg(if lit {
            theme::signal_wash()
        } else {
            theme::overlay()
        })
        .child(if refused {
            icons_refusal()
        } else {
            div()
                .map(theme::type_detail)
                .child(t!("menuorder.icon_row").into_owned())
        })
        .on_drag_move(move |e: &DragMoveEvent<DraggedRow>, _, cx| {
            let inside = e.bounds.contains(&e.event.position);
            note_over(&over, Over::Icons, inside, cx);
            if inside {
                let to = e.drag(cx).can_be_button().then_some(Target::Icon(0));
                aim(&over, to, cx);
            }
        })
        .on_drop(move |row: &DraggedRow, window, cx| let_go(&drop, row, window, cx))
        .into_any_element()
}

/// What a button of the full icon row has over it when what is dragged takes its place: all of it is
/// marked, as a place that takes what is dragged.
fn swap_mark() -> impl IntoElement {
    div()
        .debug_selector(|| "menu-editor-swap".to_owned())
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .rounded(theme::r_8())
        .bg(theme::signal_wash())
        .border_1()
        .border_color(theme::signal_line())
}

/// Button `ix` of the icon row's `icons`: its icon, with its name under it or while the pointer
/// is on it, as the menu has it.
fn icon_cell(
    editor: &Editor,
    (icons, ix): (&[ShownButton], usize),
    drag: Drag<'_>,
    row_keys: Option<RowKeys>,
    weak: &WeakEntity<SettingsPanel>,
) -> Option<AnyElement> {
    let button = icons.get(ix)?;
    let (count, owner) = (icons.len(), &button.owner);
    let letters: usize = icons.iter().map(|b| b.label.chars().count()).sum();
    let away = drag.lifted == Some(owner);
    let lit = drag.target == Some(Target::Icon(ix));
    // With a group open beside it the menu gives way to it in a narrow window, and so do its
    // buttons: their names are cut then, and read in full under the pointer.
    let gives_way = drag.groups;
    // Of a full row the last is also what the place after it stands for.
    let past = ix + 1 == count && drag.target == Some(Target::Icon(count));
    let image = button.image.clone();
    let image = image.map(|image| img(image).size(theme::icon()));
    let glyph = button.glyph.map(|glyph| {
        svg()
            .path(glyph.path())
            .size(theme::icon())
            .text_color(theme::text())
    });
    let cell = div()
        // As the rows: by what it is.
        .id(SharedString::from(format!(
            "menu-editor-icon {}",
            owner_key(owner)
        )))
        .debug_selector(move || format!("menu-editor icon {ix}"))
        .a11y(Role::ListItem, button.label.clone())
        .relative()
        .flex_1()
        .when(gives_way, |d| d.flex_basis(gpui::Length::Auto).min_w_0())
        .px(action_room())
        .py(theme::s_6())
        .flex()
        .flex_col()
        .items_center()
        .gap(theme::s_4())
        .rounded(theme::r_8())
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .when(lit && !editor.swaps, |d| d.child(icon_insertion()))
        .when(editor.swaps && (lit || past), |d| d.child(swap_mark()))
        .child(emptied(div(), away).children(image).children(glyph))
        .when(button.named, |d| {
            let name = button.label.clone().into_any_element();
            let name = action_label(name, &button.label, letters, count);
            d.child(emptied(div(), away).max_w_full().child(name))
        })
        .when((!button.named || gives_way) && !drag.on, |d| {
            d.tooltip(crate::workspace::tooltip(button.label.clone()))
        });
    let group = SharedString::from(format!("menu-editor-icon-{ix}"));
    let dragged = DraggedRow {
        owner: owner.clone(),
        label: button.label.clone(),
        glyph: button.glyph,
        image: button.image.clone(),
        submenu: false,
        hidden: false,
        in_more: false,
    };
    let el = draggable(
        cell.group(group.clone()),
        group,
        dragged,
        Some(Place::Icon(ix)),
        drag.on,
        weak,
    );
    // The keyboard reaches the buttons as the rows: they are the first of the menu's list
    // (#2013).
    Some(keyed(el, owner, (row_keys, List::of(None, drag)), weak).into_any_element())
}

/// The icon row on top, as the menu opening down from the pointer has it, its line under it. Its
/// buttons are dragged as the rows are, into the rows and back; where a button lands is the
/// insertion mark every reordered row of tiles has, upright in the gap before it. `refused`: what
/// is over it can't go there, which is said over the buttons.
fn icon_row(
    editor: &Editor,
    (icons, refused): (&[ShownButton], bool),
    drag: Drag<'_>,
    keys: &Roving,
    weak: &WeakEntity<SettingsPanel>,
    window: &Window,
) -> AnyElement {
    let count = icons.len();
    // The button the keyboard is on, whose name isn't under it.
    let mut named: Option<(&SharedString, usize)> = None;
    let cells: Vec<AnyElement> = icons
        .iter()
        .enumerate()
        .filter_map(|(ix, button)| {
            let row_keys = keys.of(editor, &button.owner);
            let stop = row_keys.as_ref().and_then(|keys| keys.stops.get(keys.at));
            if !button.named && stop.is_some_and(|stop| stop.is_focused(window)) {
                named = Some((&button.label, ix));
            }
            icon_cell(editor, (icons, ix), drag, row_keys, weak)
        })
        .collect();
    let name = named.filter(|_| !drag.on && window.last_input_was_keyboard());
    let end = {
        let weak = weak.clone();
        div()
            .id("menu-editor-icon-end")
            .relative()
            .w(theme::s_8())
            .when(
                drag.target == Some(Target::Icon(count)) && !editor.swaps,
                |d| d.child(icon_insertion()),
            )
            .on_drag_move(move |e: &DragMoveEvent<DraggedRow>, _, cx| {
                if e.bounds.contains(&e.event.position) {
                    let to = e.drag(cx).can_be_button().then_some(Target::Icon(count));
                    aim(&weak, to, cx);
                }
            })
    };
    let over = weak.clone();
    div()
        .id("menu-editor-icon-row")
        .debug_selector(|| "menu-editor-icon-row".to_owned())
        .on_drag_move(move |e: &DragMoveEvent<DraggedRow>, _, cx| {
            let inside = e.bounds.contains(&e.event.position);
            note_over(&over, Over::Icons, inside, cx);
        })
        .relative()
        .mx(theme::menu_inset())
        .mb(theme::s_4())
        .pb(theme::s_4())
        .pl(action_room())
        .border_b_1()
        .border_color(theme::line())
        .flex()
        .gap(theme::s_2())
        .children(cells)
        .child(end)
        .children(name.map(|(name, ix)| action_name(name, (ix, count), true)))
        // Over the buttons, so that nothing moves for it.
        .when(refused, |d| {
            d.child(gpui::deferred(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .w_full()
                    .min_h(gpui::relative(1.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(theme::overlay())
                    .child(icons_refusal()),
            ))
        })
        // Also with no group yet: the first one is then in its place at once.
        .child(measured(Rc::clone(&editor.icons_h)))
        .into_any_element()
}

/// Notes in `height` how tall the icon row it is in is, line and all, which goes with the font: the
/// open group begins as far down as its row.
fn measured(height: Rc<Cell<Pixels>>) -> impl IntoElement {
    gpui::canvas(
        move |bounds, window, _| {
            let now = bounds.size.height + px(1.);
            if height.replace(now) != now {
                window.on_next_frame(|window, _| window.refresh());
            }
        },
        |_, (), _, _| {},
    )
    .absolute()
    .top_0()
    .bottom_0()
    .w_0()
}

/// The tray beside the menu: the entries turned off, each dragged back (or Space) to show it
/// again. As wide as the menu and as tall, sunk into the card where the menu is raised over it;
/// its name at its top, as a panel's part is labelled. Empty, it shows the hidden mark alone.
fn hidden_tray(
    editor: &Editor,
    hidden: &[(String, DraggedRow)],
    drag: Drag<'_>,
    keys: &Roving,
    weak: &WeakEntity<SettingsPanel>,
    cx: &mut Context<SettingsPanel>,
) -> AnyElement {
    let rows: Vec<AnyElement> = hidden
        .iter()
        .enumerate()
        .map(|(ix, (key, row))| hidden_item(editor, (ix, key.as_str(), row), drag, keys, weak))
        .collect();
    let count = rows.len();
    let refused = cx.has_active_drag()
        && editor.over == Some(Over::Box)
        && (editor.dragging.as_ref()).is_some_and(DraggedRow::always_shown);
    let empty = div()
        .flex_1()
        .min_h(theme::scaled_px(96.))
        .flex()
        .items_center()
        .justify_center()
        .child(
            svg()
                .path(Icon::EyeOff.path())
                .size(theme::icon_empty())
                .text_color(theme::text_subtle()),
        );
    let (weak, over) = (weak.clone(), weak.clone());
    div()
        .id("menu-editor-hidden")
        .debug_selector(|| "menu-editor-hidden".to_owned())
        .a11y(Role::List, t!("menuorder.hidden"))
        .aria_size_of_set(keys.stops.len())
        .map(|d| {
            if drag.groups {
                // Beside the menu and a group it gives up its room first.
                d.flex_basis(crate::theme::scaled_px(158.))
                    .flex_grow(1.)
                    .min_w_0()
                    .max_w(menu_w())
            } else {
                d.flex_none().w(menu_w())
            }
        })
        .min_h(theme::scaled_px(160.))
        .self_stretch()
        .py(theme::menu_inset())
        .flex()
        .flex_col()
        .rounded(theme::r_12())
        .border_1()
        .border_color(theme::line())
        .ui_font()
        .text_size(theme::fs_14())
        .child(tray_heading(count))
        .children(rows)
        // Why it isn't taken, under what is in the box.
        .when(refused, |d| {
            d.child(
                div()
                    .debug_selector(|| "menu-editor-refused".to_owned())
                    .px(theme::s_12())
                    .pt(theme::s_4())
                    .map(theme::type_detail)
                    .child(t!("menuorder.always_shown").into_owned()),
            )
        })
        .when(count == 0, |d| d.child(empty))
        // A place a drag is over (`theme::signal_wash`), when it takes what is dragged.
        .drag_over::<DraggedRow>(|style, row, _, _| {
            if row.hideable() {
                style
                    .bg(theme::signal_wash())
                    .border_color(theme::signal_line())
            } else {
                style
            }
        })
        .on_drag_move(move |e: &DragMoveEvent<DraggedRow>, _, cx| {
            let inside = e.bounds.contains(&e.event.position);
            note_over(&over, Over::Box, inside, cx);
        })
        .on_drop(move |row: &DraggedRow, window, cx| {
            let line = matches!(row.owner, MenuOwner::Line(_));
            let next = line.then(|| groups::above(&weak, &row.owner, cx)).flatten();
            edit(&weak, cx, |s, kind| {
                (!row.hidden).then(|| hide(s, kind, row))
            });
            // A line is gone, and the keyboard, which it took as it was picked up, with it.
            if let Some(next) = next {
                groups::follow(&weak, &next, window, cx);
            }
        })
        .into_any_element()
}

/// The tray's name, and how many entries are in it.
fn tray_heading(count: usize) -> gpui::Div {
    div()
        .px(theme::s_12())
        .pt(theme::s_8())
        .pb(theme::s_4())
        .flex()
        .items_center()
        .justify_between()
        .gap(theme::s_8())
        .child(
            div()
                .min_w_0()
                .truncate()
                .map(theme::type_panel_label)
                .child(t!("menuorder.hidden").into_owned()),
        )
        .when(count > 0, |d| {
            d.child(
                div()
                    .flex_none()
                    .map(theme::type_caption)
                    .child(arke_core::format::format_count(count)),
            )
        })
}

/// The row of the box for `key`, one of `Settings::menu_hidden`, as it is dragged back: one of
/// Arke's entries, or another program's item by the last part of its name, with the icon it last
/// had. `None` for one this version doesn't know.
fn hidden_row(s: &Settings, key: &str) -> Option<DraggedRow> {
    if let Some(name) = menu_layout::item_of(key) {
        let label = name.rsplit(" › ").next().unwrap_or(name).trim().to_owned();
        let pinned = s.menu_pinned.iter().any(|k| k == name);
        let name = name.to_owned();
        let icon = crate::menu_pin_looks::icon(&name).or_else(|| crate::menu_rows::icon(&name));
        return Some(DraggedRow {
            label: label.into(),
            glyph: None,
            image: icon.map(|icon| icon.shown()),
            submenu: pin_is_submenu(&name) || crate::menu_rows::is_submenu(&name),
            owner: if pinned {
                MenuOwner::Pin(name)
            } else {
                MenuOwner::Item(name)
            },
            hidden: true,
            in_more: false,
        });
    }
    if menu_layout::is_submenu_key(key) {
        let name = menu_layout::submenu_name(&s.menu_layout, key)?;
        return Some(DraggedRow {
            owner: MenuOwner::Entry(crate::custom_commands::intern(key)),
            label: name.into(),
            glyph: None,
            image: None,
            submenu: true,
            hidden: true,
            in_more: false,
        });
    }
    if let Some(command) = crate::custom_commands::find(&s.commands, key) {
        let key = command.key();
        let image = crate::menu_pin_looks::icon(key).map(|icon| icon.shown());
        return Some(DraggedRow {
            owner: MenuOwner::Entry(key),
            label: command.name.clone().into(),
            glyph: image.is_none().then_some(Icon::Bolt),
            image,
            submenu: false,
            hidden: true,
            in_more: false,
        });
    }
    let (icon, label) = super::menuprefs::entry_name(key)?;
    let entry = menu_layout::ENTRIES.iter().copied().find(|k| *k == key)?;
    Some(DraggedRow {
        owner: MenuOwner::Entry(entry),
        label: label.into(),
        glyph: Some(icon),
        image: None,
        // An entry with a submenu is known by its key (`menu_layout::can_be_button`).
        submenu: false,
        hidden: true,
        in_more: false,
    })
}

/// Row `ix` of the tray: the hidden entry `key`, drawn as a menu row in the muted text, dragged
/// back or shown again with Space.
fn hidden_item(
    editor: &Editor,
    (ix, key, row): (usize, &str, &DraggedRow),
    drag: Drag<'_>,
    keys: &Roving,
    weak: &WeakEntity<SettingsPanel>,
) -> AnyElement {
    let group = SharedString::from(format!("menu-editor-hidden-{ix}"));
    let away = drag.lifted == Some(&row.owner);
    let selector = format!("menu-editor hidden {key}");
    let el = div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector)
        .a11y(Role::ListItem, row.label.clone())
        .group(group.clone())
        .relative()
        .h(row_h())
        .mx(theme::menu_inset())
        .px(theme::s_8())
        .flex()
        .items_center()
        .gap(theme::s_8())
        .rounded(theme::r_8())
        .text_color(theme::text_muted())
        .child(emptied(div().flex_none(), away).child(mark(row.glyph, row.image.clone())))
        .child(
            emptied(div(), away)
                .flex_1()
                .min_w_0()
                .truncate()
                .child(row.label.clone()),
        )
        // A group, with all that is in it.
        .when(menu_layout::is_submenu_key(key), |d| {
            let tail = emptied(div(), away).flex_none();
            let tail = tail.when(!drag.on, |d| {
                d.group_hover(group.clone(), gpui::Styled::invisible)
            });
            d.child(tail.child(crate::explorer::submenu_chevron(false)))
        });
    let row_keys = keys.of(editor, &row.owner);
    let el = draggable(el, group, row.clone(), None, drag.on, weak);
    keyed(el, &row.owner, (row_keys, List::Hidden), weak).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{
        DraggedRow, MenuOwner, add_line, cross_by_key, drop_button, drop_hidden, icon_owners,
        icons_of, landing, move_by_key, rows_of, swaps,
    };
    use crate::explorer::{
        MenuKind, Shown, icon_row_holds, menu_built_layout, menu_sample, most_buttons,
    };
    use crate::key_reorder::KeyMove;
    use crate::menu_layout::{self, Token};
    use crate::settings::Settings;

    fn dragged(owner: MenuOwner) -> DraggedRow {
        DraggedRow {
            owner,
            label: gpui::SharedString::default(),
            glyph: None,
            image: None,
            submenu: false,
            hidden: false,
            in_more: false,
        }
    }

    /// The entry `key`, which has an icon, dragged.
    fn with_icon(key: &'static str) -> DraggedRow {
        DraggedRow {
            glyph: Some(crate::assets::Icon::Plus),
            ..dragged(MenuOwner::Entry(key))
        }
    }

    /// What is in the icon row of `kind`'s menu, and whether the names are there.
    fn buttons(kind: MenuKind, s: &Settings) -> (Vec<MenuOwner>, bool) {
        let shown = menu_sample(kind, s);
        let named = icons_of(&shown).iter().all(|button| button.named);
        (icon_owners(&shown), named)
    }

    /// Puts entries of a file's menu into the icon row until no more fit, and says which ones are
    /// left.
    fn fill(s: &mut Settings) -> Vec<&'static str> {
        let mut left: Vec<&'static str> = entries(MenuKind::File)
            .into_iter()
            .filter_map(|owner| match owner {
                MenuOwner::Entry(key) => menu_layout::can_be_button(key).then_some(key),
                _ => None,
            })
            .collect();
        while !swaps(s, MenuKind::File, &with_icon(left[0])) {
            let at = buttons(MenuKind::File, s).0.len();
            drop_button(s, MenuKind::File, &with_icon(left.remove(0)), at);
        }
        left
    }

    /// `dragged` let go before row `at` of the menu itself.
    fn drop_row(s: &mut Settings, kind: MenuKind, dragged: &DraggedRow, at: usize) {
        super::drop_row(s, kind, dragged, (None, at));
    }

    /// The owners of the rows of `kind`'s menu, the icon row aside.
    fn owners(kind: MenuKind, s: &Settings) -> Vec<Option<MenuOwner>> {
        menu_sample(kind, s)
            .iter()
            .filter(|shown| !matches!(shown, Shown::Icons(_)))
            .map(super::owner_of)
            .collect()
    }

    fn at(kind: MenuKind, s: &Settings, owner: &MenuOwner) -> usize {
        owners(kind, s)
            .iter()
            .position(|o| o.as_ref() == Some(owner))
            .unwrap()
    }

    /// Let go between two rows, a row goes right after the upper one, in this menu and in the
    /// others' order (#1431).
    #[test]
    fn a_row_dropped_goes_right_after_the_one_above() {
        let mut s = Settings::default();
        let copy_path = MenuOwner::Entry("copy_path");
        let open = MenuOwner::Entry("open");
        let below_open = at(MenuKind::File, &s, &open) + 1;
        let dragged = dragged(copy_path.clone());
        drop_row(&mut s, MenuKind::File, &dragged, below_open);
        // Right after Open's rows ("Open as folder" goes with Open).
        let file = owners(MenuKind::File, &s);
        let moved = at(MenuKind::File, &s, &copy_path);
        assert_eq!(file[moved - 1], Some(open.clone()), "{file:?}");
        // A folder's menu: right under Open too, before "Open in new tab".
        let folder = owners(MenuKind::Folder, &s);
        let open = at(MenuKind::Folder, &s, &open);
        assert_eq!(folder[open + 1], Some(copy_path));
        assert!(!s.menu_layout.is_empty());
    }

    /// Let go between "Extract to" and "Extract here", which are rows of one entry and move as one,
    /// a row lands below both, where the line is drawn. Rows of entries of their own ("Open" and
    /// "Open as folder" once went together) have a place between them.
    #[test]
    fn a_row_lands_below_rows_that_move_as_one() {
        let mut s = Settings::default();
        let shown = menu_sample(MenuKind::File, &s);
        let rows = rows_of(&shown);
        let extract = MenuOwner::Entry("extract");
        let of_extract: Vec<usize> = (0..rows.len())
            .filter(|&ix| super::owner_of(rows[ix]).as_ref() == Some(&extract))
            .collect();
        assert_eq!(of_extract.len(), 2, "Extract to and Extract here");
        let (first, second) = (of_extract[0], of_extract[1]);
        assert_eq!(landing(&rows, 0), 0, "above Open");
        assert_eq!(landing(&rows, 1), 1, "Open as folder is a row of its own");
        assert_eq!(landing(&rows, first), first);
        assert_eq!(landing(&rows, second), second + 1);
        assert_eq!(landing(&rows, rows.len()), rows.len());
        let properties = MenuOwner::Entry("properties");
        drop_row(&mut s, MenuKind::File, &dragged(properties.clone()), second);
        assert_eq!(at(MenuKind::File, &s, &properties), second + 1);
    }

    /// What the menu of `kind` shows, the icon row aside: each row's label, "—" for a line.
    fn labels(kind: MenuKind, s: &Settings) -> Vec<String> {
        rows_of(&menu_sample(kind, s))
            .into_iter()
            .map(|shown| match shown {
                Shown::Row(row) => row.label.to_string(),
                Shown::Line(_) | Shown::Icons(_) => "—".to_owned(),
            })
            .collect()
    }

    /// `rows` as a menu draws them: no line at either end, nor two in a row.
    fn tidy(rows: impl IntoIterator<Item = String>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for row in rows {
            if row != "—" || out.last().is_some_and(|last| last != "—") {
                out.push(row);
            }
        }
        if out.last().is_some_and(|last| last == "—") {
            out.pop();
        }
        out
    }

    /// The entries of the menu of `kind` as built, each once.
    fn entries(kind: MenuKind) -> Vec<MenuOwner> {
        let mut entries: Vec<MenuOwner> = Vec::new();
        for owner in owners(kind, &Settings::default()).into_iter().flatten() {
            if matches!(owner, MenuOwner::Entry(_)) && !entries.contains(&owner) {
                entries.push(owner);
            }
        }
        entries
    }

    /// The first row moved in a menu as built is the only thing that changes in that menu, in
    /// every kind of menu, wherever it goes (#1431).
    #[test]
    fn the_first_move_changes_nothing_else() {
        let built = Settings::default();
        for kind in MenuKind::ALL {
            let (before, owners) = (labels(kind, &built), owners(kind, &built));
            let end = before.len();
            for (ix, owner) in entries(kind).into_iter().enumerate() {
                let places: Vec<usize> = if ix == 0 {
                    (0..=end).collect()
                } else {
                    vec![0, end / 3, end / 2, end]
                };
                for at in places {
                    let mut s = Settings::default();
                    drop_row(&mut s, kind, &dragged(owner.clone()), at);
                    let to = landing(&rows_of(&menu_sample(kind, &built)), at);
                    let its = |ix: &usize| owners[*ix].as_ref() == Some(&owner);
                    let first = (0..end).find(its).unwrap();
                    let last = (0..end).rfind(its).unwrap();
                    let expected = if (first..=last + 1).contains(&to) {
                        before.clone()
                    } else {
                        let rest = |from: usize, until: usize| -> Vec<String> {
                            let others = (from..until).filter(|ix| !(first..=last).contains(ix));
                            others.map(|ix| before[ix].clone()).collect()
                        };
                        let moved = before[first..=last].to_vec();
                        tidy([rest(0, to), moved, rest(to, end)].concat())
                    };
                    assert_eq!(labels(kind, &s), expected, "{kind:?}: {owner:?} to {at}");
                }
            }
        }
    }

    /// An entry turned off first leaves the others as they are, in this kind of menu and in the
    /// others: there is no layout yet.
    #[test]
    fn the_first_entry_turned_off_changes_nothing_else() {
        let built = Settings::default();
        for kind in MenuKind::ALL {
            let before = labels(kind, &built);
            let owners = owners(kind, &built);
            for owner in entries(kind) {
                let row = dragged(owner.clone());
                if !row.hideable() {
                    continue;
                }
                let mut s = Settings::default();
                drop_hidden(&mut s, kind, &row);
                assert!(s.menu_layout.is_empty(), "{kind:?}: {owner:?}");
                let after = labels(kind, &s);
                let its = |ix: usize| owners[ix].as_ref() == Some(&owner);
                let first = (0..before.len()).find(|&ix| its(ix)).unwrap();
                assert!(!after.contains(&before[first]), "{kind:?}: {owner:?}");
                // Rows without an entry of their own that come after it stay.
                let left = (0..before.len())
                    .filter(|&ix| !its(ix) || after.contains(&before[ix]))
                    .map(|ix| before[ix].clone());
                assert_eq!(after, tidy(left), "{kind:?}: {owner:?}");
            }
        }
    }

    /// The first line added, taken away or moved is the only thing that changes in that menu, in
    /// every kind of menu.
    #[test]
    fn the_first_line_changed_changes_nothing_else() {
        let built = Settings::default();
        for kind in MenuKind::ALL {
            let before = labels(kind, &built);
            let without = |rows: &[String], at: usize| {
                let mut rows = rows.to_vec();
                assert_eq!(rows.remove(at), "—");
                rows
            };
            let mut s = Settings::default();
            add_line(&mut s, kind, None);
            let after = labels(kind, &s);
            let lines = (0..after.len()).filter(|&ix| after[ix] == "—");
            let added = lines.filter(|&ix| without(&after, ix) == before).count();
            assert_eq!(added, 1, "{kind:?}: {after:?}");

            let owners = owners(kind, &built);
            let mut first = true;
            for (ix, owner) in owners.iter().enumerate() {
                let Some(line @ MenuOwner::Line(_)) = owner else {
                    // Every line can be dragged but one between two rows that move as one.
                    let parts = before[ix] == "—";
                    assert!(!parts || owners[ix - 1] == owners[ix + 1], "{kind:?}: {ix}");
                    continue;
                };
                let mut s = Settings::default();
                drop_hidden(&mut s, kind, &dragged(line.clone()));
                assert_eq!(
                    labels(kind, &s),
                    without(&before, ix),
                    "{kind:?}: line {ix}"
                );
                if !std::mem::take(&mut first) {
                    continue;
                }
                for at in 0..=before.len() {
                    let mut s = Settings::default();
                    drop_row(&mut s, kind, &dragged(line.clone()), at);
                    let to = landing(&rows_of(&menu_sample(kind, &built)), at);
                    let row = |ix: usize| before.get(ix).is_some_and(|label| label != "—");
                    let mut expected = before.clone();
                    if to > 0 && row(to - 1) && row(to) {
                        expected.insert(to, "—".to_owned());
                        expected = without(&expected, if ix < to { ix } else { ix + 1 });
                    }
                    assert_eq!(labels(kind, &s), expected, "{kind:?}: line {ix} to {at}");
                }
            }
        }
    }

    /// The entries of the menu of `kind`, in order, "-" for a line.
    fn keys(kind: MenuKind, s: &Settings) -> String {
        let mut keys: Vec<&str> = Vec::new();
        for owner in owners(kind, s) {
            let key = match owner {
                Some(MenuOwner::Entry(key)) => key,
                Some(MenuOwner::Line(_)) | None => "-",
                other => panic!("{other:?}"),
            };
            if keys.last() != Some(&key) {
                keys.push(key);
            }
        }
        keys.join(" ")
    }

    /// What the other kinds of menu look like once one kind was changed first, where that isn't as
    /// built (before the change itself): there is one order for all, so the ones built in another
    /// order follow the one that was changed.
    fn followers(changed: MenuKind) -> &'static [(MenuKind, &'static str)] {
        match changed {
            MenuKind::File
            | MenuKind::Several
            | MenuKind::Archive
            | MenuKind::Remote
            | MenuKind::Search => AFTER_A_FILE,
            MenuKind::Folder => AFTER_A_FOLDER,
            MenuKind::Background => AFTER_THE_SPACE,
            MenuKind::Side => AFTER_THE_SIDEBAR,
        }
    }

    /// A file's menu and the ones like it: a folder's "Add to favorites" goes down to where a file
    /// has it, with "Open terminal".
    const AFTER_A_FILE: &[(MenuKind, &str)] = {
        use MenuKind as K;
        &[
            (
                K::Folder,
                "open new_tab - new_folder new search_folder - archive move_new_folder - panes \
                 - new_window open_split paste_into target pin search_network terminal tags shelf cloud \
                 copy_path relative_path reveal properties - more_options",
            ),
            (
                K::Background,
                "new paste paste_shortcut undo - view - pin terminal copy_path reveal properties - more_options",
            ),
            (
                K::Side,
                "new_tab - new_window open_split paste_into pin move_place move_group \
                 rename_place hide_place disconnect eject format cleanup search_network forget secure terminal \
                 copy_path reveal properties - more_options - remove_recent",
            ),
        ]
    };

    /// A folder's: a file's "Add to favorites" goes up.
    const AFTER_A_FOLDER: &[(MenuKind, &str)] = {
        use MenuKind as K;
        &[
            (
                K::File,
                "open open_as_folder - extract - set_background - import_settings - pin \
                 - archive move_new_folder - panes - target open_with tags shelf cloud \
                 copy_path relative_path reveal properties - more_options",
            ),
            (
                K::Background,
                "new paste paste_shortcut undo - view - pin terminal - copy_path reveal properties \
                 - more_options",
            ),
            (
                K::Archive,
                "open open_as_folder - pin - archive move_new_folder - panes - open_with tags shelf \
                 copy_path relative_path properties",
            ),
            (
                K::Remote,
                "open open_as_folder - pin - move_new_folder - panes - target tags shelf \
                 copy_path relative_path",
            ),
            (
                K::Search,
                "open open_as_folder - extract - set_background - import_settings - pin - panes \
                 - target open_with tags shelf cloud \
                 copy_path relative_path reveal properties - more_options",
            ),
            (
                K::Side,
                "new_tab - pin move_place move_group rename_place hide_place disconnect eject format \
                 cleanup search_network forget secure terminal - new_window open_split \
                 paste_into copy_path reveal properties - more_options - remove_recent",
            ),
        ]
    };

    /// The empty space's: "Add to favorites" goes down to Properties, below the paths.
    const AFTER_THE_SPACE: &[(MenuKind, &str)] = {
        use MenuKind as K;
        &[
            (
                K::File,
                "open open_as_folder - extract - set_background - import_settings \
                 - archive move_new_folder - panes - target open_with tags shelf cloud \
                 copy_path relative_path reveal - pin properties - more_options",
            ),
            (
                K::Folder,
                "open new_tab - new_folder new search_folder - archive move_new_folder - panes \
                 - new_window open_split paste_into target tags shelf cloud copy_path \
                 relative_path reveal terminal - pin search_network properties - more_options",
            ),
            (
                K::Several,
                "open new_tab - extract - archive move_new_folder - panes \
                 - new_window tags shelf cloud copy_path relative_path reveal - properties \
                 - more_options",
            ),
            (
                K::Archive,
                "open open_as_folder - archive move_new_folder - panes - open_with tags shelf \
                 copy_path relative_path - pin properties",
            ),
            (
                K::Remote,
                "open open_as_folder - move_new_folder - panes - target tags shelf \
                 copy_path relative_path - pin",
            ),
            (
                K::Search,
                "open open_as_folder - extract - set_background - import_settings - panes \
                 - target open_with tags shelf cloud copy_path relative_path reveal \
                 - pin properties - more_options",
            ),
            (
                K::Side,
                "new_tab - new_window open_split paste_into copy_path reveal terminal \
                 - pin move_place move_group rename_place hide_place disconnect eject format cleanup \
                 search_network forget secure properties - more_options - remove_recent",
            ),
        ]
    };

    /// The sidebar's: "Open in new window" under "Open in new tab", "Add to favorites" in a group
    /// of its own, the paths after "Show in File Explorer", with "More options" in their group.
    const AFTER_THE_SIDEBAR: &[(MenuKind, &str)] = {
        use MenuKind as K;
        &[
            (
                K::File,
                "open open_as_folder - extract - set_background - import_settings \
                 - archive move_new_folder - panes - pin - reveal target open_with tags shelf cloud \
                 copy_path relative_path properties more_options",
            ),
            (
                K::Folder,
                "open new_tab new_window open_split - new_folder new search_folder - archive \
                 move_new_folder - panes - pin - search_network - terminal reveal paste_into \
                 target tags shelf cloud copy_path relative_path properties more_options",
            ),
            (
                K::Background,
                "new paste paste_shortcut undo - view - pin - terminal reveal copy_path properties \
                 more_options",
            ),
            (
                K::Several,
                "open new_tab new_window - extract - archive move_new_folder - panes \
                 - reveal tags shelf cloud copy_path relative_path properties more_options",
            ),
            (
                K::Archive,
                "open open_as_folder - archive move_new_folder - panes - pin - open_with tags shelf \
                 copy_path relative_path properties",
            ),
            (
                K::Remote,
                "open open_as_folder - move_new_folder - panes - pin - target tags shelf \
                 copy_path relative_path",
            ),
            (
                K::Search,
                "open open_as_folder - extract - set_background - import_settings - panes - pin \
                 - reveal target open_with tags shelf cloud \
                 copy_path relative_path properties more_options",
            ),
        ]
    };

    /// The menu changed first is as it was, and what the others are then is [`followers`]: a
    /// decision, not an accident.
    #[test]
    fn the_other_menus_follow_the_one_changed_first() {
        let built = Settings::default();
        // Every kind is checked before it fails, so one run says what all of them are.
        let mut wrong: Vec<String> = Vec::new();
        for changed in MenuKind::ALL {
            let layout = menu_built_layout(changed, &[], &[]);
            let s = Settings {
                menu_layout: layout.iter().map(Token::text).collect(),
                ..Settings::default()
            };
            assert_eq!(labels(changed, &s), labels(changed, &built), "{changed:?}");
            let differ: Vec<(MenuKind, String)> = MenuKind::ALL
                .into_iter()
                .filter(|kind| labels(*kind, &s) != labels(*kind, &built))
                .map(|kind| (kind, keys(kind, &s)))
                .collect();
            let differ: Vec<(MenuKind, &str)> = differ
                .iter()
                .map(|(kind, keys)| (*kind, keys.as_str()))
                .collect();
            if differ != followers(changed) {
                wrong.push(format!("{changed:?} changed first: {differ:#?}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// Dropped into the box, an entry is turned off and a pinned command unpinned; one that
    /// can't be turned off stays.
    #[test]
    fn the_box_takes_what_can_go() {
        let mut s = Settings {
            menu_pinned: vec!["Alpha".into()],
            ..Settings::default()
        };
        let file = MenuKind::File;
        drop_hidden(&mut s, file, &dragged(MenuOwner::Entry("shelf")));
        assert_eq!(s.menu_hidden, ["shelf"]);
        drop_hidden(&mut s, file, &dragged(MenuOwner::Entry("open")));
        assert_eq!(s.menu_hidden, ["shelf"], "Open can't be turned off");
        drop_hidden(&mut s, file, &dragged(MenuOwner::Pin("Alpha".into())));
        assert_eq!(s.menu_hidden, ["shelf", "item:Alpha"]);
        assert_eq!(s.menu_pinned, ["Alpha"], "to come back where it was");
        assert!(!labels(file, &s).contains(&"Alpha".to_owned()));
        assert!(s.menu_layout.is_empty(), "the order as built");
    }

    /// Another program's item is turned off as Arke's rows are, in every kind of menu, and comes
    /// back where Windows has it, not pinned; one pinned comes back where it was put.
    #[test]
    fn another_programs_item_goes_into_the_box_and_back() {
        use crate::menu_rows::{Place, Row, remember};
        let item = |text: &str| {
            Place::Row(Row {
                text: text.to_owned(),
                submenu: false,
                enabled: true,
                access: None,
                icon: None,
                apart: false,
            })
        };
        let items = || vec![item("Print"), item("Edit"), item("Sign")];
        remember(".txt", None, items(), true);
        remember("Directory", None, items(), true);
        let mut s = Settings {
            expand_more_options: true,
            ..Settings::default()
        };
        let (file, folder) = (MenuKind::File, MenuKind::Folder);
        let without = |rows: &[String], gone: &str| -> Vec<String> {
            rows.iter().filter(|row| *row != gone).cloned().collect()
        };
        let before = labels(file, &s);
        assert!(before.contains(&"Print".to_owned()), "{before:?}");
        let print = dragged(MenuOwner::Item("Print".into()));
        drop_hidden(&mut s, file, &print);
        assert_eq!(s.menu_hidden, ["item:Print"]);
        assert_eq!(labels(file, &s), without(&before, "Print"));
        assert!(!labels(folder, &s).contains(&"Print".to_owned()));
        let back = DraggedRow {
            hidden: true,
            ..print
        };
        drop_row(&mut s, file, &back, 0);
        assert_eq!(labels(file, &s), before);
        assert!(s.menu_hidden.is_empty() && s.menu_pinned.is_empty());

        drop_row(&mut s, file, &dragged(MenuOwner::Item("Sign".into())), 0);
        let pinned = labels(file, &s);
        assert_eq!(pinned[0], "Sign");
        let sign = MenuOwner::Pin("Sign".into());
        drop_hidden(&mut s, file, &dragged(sign.clone()));
        assert_eq!(labels(file, &s), without(&pinned, "Sign"));
        super::show_hidden(&mut s, file, &sign);
        assert_eq!(labels(file, &s), pinned);
    }

    /// A row let go in the icon row is a button where it was let go and no row any more, in every
    /// menu that has it, and the names go; back among the rows, they come back (#2350).
    #[test]
    fn a_row_let_go_in_the_icon_row_is_a_button() {
        let mut s = Settings::default();
        let (file, folder) = (MenuKind::File, MenuKind::Folder);
        let four = buttons(file, &s);
        assert!(four.1, "the names as built");
        let copy_path = MenuOwner::Entry("copy_path");
        let before = labels(file, &s);
        assert!(drop_button(&mut s, file, &with_icon("copy_path"), 1).is_some());
        let mut with = four.0.clone();
        with.insert(1, copy_path.clone());
        for kind in [file, folder] {
            assert_eq!(buttons(kind, &s), (with.clone(), false), "{kind:?}");
            assert!(!owners(kind, &s).contains(&Some(copy_path.clone())));
        }
        let last = labels(file, &s).len();
        drop_row(&mut s, file, &with_icon("copy_path"), last);
        assert_eq!(buttons(file, &s), four);
        assert_eq!(labels(file, &s).len(), before.len(), "a row again");
    }

    /// A submenu, and an item without an icon, can't go into the icon row (#2350).
    #[test]
    fn the_icon_row_takes_no_submenu_and_nothing_without_an_icon() {
        let submenu = DraggedRow {
            submenu: true,
            ..with_icon("copy_path")
        };
        let item = MenuOwner::Item("Print".into());
        for row in [
            with_icon("new"),
            with_icon("open_with"),
            dragged(item.clone()),
            DraggedRow {
                owner: item,
                ..submenu
            },
        ] {
            let mut s = Settings::default();
            assert_eq!(drop_button(&mut s, MenuKind::File, &row, 0), None);
            assert!(s.menu_layout.is_empty() && s.menu_pinned.is_empty());
        }
    }

    /// The icon row is one line: a row let go on a button of a full one takes its place, and the
    /// button is a row where that was. By key it is the last button's (#2350).
    #[test]
    fn a_full_icon_row_swaps() {
        let mut s = Settings::default();
        let file = MenuKind::File;
        let left = fill(&mut s);
        assert_eq!(most_buttons(&s), icon_row_holds());
        let (mut icons, _) = buttons(file, &s);
        let row = MenuOwner::Entry(left[left.len() / 2]);
        let was = at(file, &s, &row);
        let count = labels(file, &s).len();
        drop_button(&mut s, file, &with_icon(left[left.len() / 2]), 1);
        let out = std::mem::replace(&mut icons[1], row);
        assert_eq!(buttons(file, &s).0, icons);
        assert_eq!(at(file, &s, &out), was, "where the other was");
        assert_eq!(labels(file, &s).len(), count);

        let first = MenuOwner::Entry(left[0]);
        move_by_key(&mut s, file, &first, KeyMove::First);
        assert!(cross_by_key(&mut s, file, &first, KeyMove::Earlier).is_some());
        let out = std::mem::replace(icons.last_mut().unwrap(), first);
        assert_eq!(buttons(file, &s).0, icons);
        assert_eq!(at(file, &s, &out), 0);
    }

    /// A button turned off and shown again once its place was taken is a row: the line has no room
    /// for it (#2350).
    #[test]
    fn a_button_shown_again_in_a_full_icon_row_is_a_row() {
        let mut s = Settings::default();
        let file = MenuKind::File;
        let shelf = MenuOwner::Entry("shelf");
        drop_button(&mut s, file, &with_icon("shelf"), 0);
        drop_hidden(&mut s, file, &dragged(shelf.clone()));
        assert!(buttons(file, &s).1, "not in the row while it is off");
        while most_buttons(&s) < icon_row_holds() {
            let next = entries(file).into_iter().find_map(|owner| match owner {
                MenuOwner::Entry(key) => {
                    let free = menu_layout::can_be_button(key) && key != "shelf";
                    (free && !buttons(file, &s).0.contains(&owner)).then_some(key)
                }
                _ => None,
            });
            drop_button(&mut s, file, &with_icon(next.unwrap()), 0);
        }
        super::show_hidden(&mut s, file, &shelf);
        assert_eq!(most_buttons(&s), icon_row_holds());
        assert_eq!(at(file, &s, &shelf), 0);
    }

    /// The icon row's last button goes out with the key that puts the first row in, and what isn't
    /// there stays an ordinary move (#2350).
    #[test]
    fn a_row_crosses_into_the_icon_row_by_key() {
        let mut s = Settings::default();
        let file = MenuKind::File;
        let (four, before) = (buttons(file, &s), labels(file, &s));
        let open = MenuOwner::Entry("open");
        assert!(cross_by_key(&mut s, file, &open, KeyMove::Later).is_none());
        let (now, _) = cross_by_key(&mut s, file, &open, KeyMove::Earlier).unwrap();
        assert_eq!(now, open);
        assert_eq!(buttons(file, &s).0.last(), Some(&open));
        assert!(cross_by_key(&mut s, file, &open, KeyMove::Earlier).is_none());
        assert!(cross_by_key(&mut s, file, &open, KeyMove::Later).is_some());
        assert_eq!((buttons(file, &s), labels(file, &s)), (four, before));

        // The first row of the empty space's menu is "New", a submenu: said, and not taken.
        let new = MenuOwner::Entry("new");
        let mut s = Settings::default();
        assert!(cross_by_key(&mut s, MenuKind::Background, &new, KeyMove::Earlier).is_some());
        assert!(s.menu_layout.is_empty());
    }

    /// Shift+Alt with the arrows moves a row one place among the menu's rows; a line added shows
    /// and moves the same way.
    #[test]
    fn rows_and_lines_move_by_key() {
        let mut s = Settings::default();
        let shelf = MenuOwner::Entry("shelf");
        let was = at(MenuKind::File, &s, &shelf);
        let moved = move_by_key(&mut s, MenuKind::File, &shelf, KeyMove::First).unwrap();
        assert_eq!(moved.place, 0);
        assert_eq!(at(MenuKind::File, &s, &shelf), 0);
        assert_ne!(was, 0);
        let lines = |s: &Settings| {
            owners(MenuKind::File, s)
                .iter()
                .filter(|o| matches!(o, Some(MenuOwner::Line(_))))
                .count()
        };
        let before = lines(&s);
        add_line(&mut s, MenuKind::File, None);
        assert_eq!(lines(&s), before + 1);
    }

    /// "Add separator" puts the line right below the selected row, where that has a row under it,
    /// not at the first place that fits (#2013).
    #[test]
    fn a_separator_goes_below_the_selected_row() {
        let kind = MenuKind::File;
        let built = Settings::default();
        let before = labels(kind, &built);
        // The row before the last of its group, other than where the first fitting place is.
        let owners_now = owners(kind, &built);
        let target = owners_now
            .iter()
            .enumerate()
            .filter_map(|(ix, o)| Some((ix, o.clone()?)))
            .filter(|(_, o)| matches!(o, MenuOwner::Entry(_)))
            .rfind(|(ix, o)| {
                let next = owners_now.get(*ix + 1).cloned().flatten();
                next.is_some_and(|next| next != *o && !matches!(next, MenuOwner::Line(_)))
            })
            .expect("a row with another right under it");
        let mut s = Settings::default();
        add_line(&mut s, kind, Some(&target.1));
        let after = labels(kind, &s);
        assert_eq!(after.len(), before.len() + 1, "{after:?}");
        let below = at(kind, &s, &target.1);
        let rows = owners(kind, &s);
        // Right under the selected row's own rows is the new line.
        let last_of_it = (below..rows.len())
            .take_while(|ix| rows[*ix].as_ref() == Some(&target.1))
            .last()
            .unwrap();
        assert!(
            matches!(rows[last_of_it + 1], Some(MenuOwner::Line(_))),
            "{after:?}"
        );
    }
}
