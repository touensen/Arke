// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The order of the context menus' rows, as arranged in Settings › Context menu (#263, #1431,
//! #823).
//!
//! One order for every menu (a file's, a folder's, the blank space's, ...): each menu has only
//! some of the rows, and they come in this order, with a line where the order has one between
//! them. Lines with none of a menu's rows between them are one line there, and none goes at
//! either end.
//!
//! `Settings::menu_layout` holds it as text, one token per place: an entry's key (`open`, ...,
//! `cut`), `icon:<key>` for a button of the icon row, `-` for a line and `pin:<key>` for a command
//! of another program pinned to the menu (`Settings::menu_pinned`), which is `icon:pin:<key>` as a
//! button. Four entries are buttons as built ([`BUTTONS`]), and any other that is one click with an
//! icon of its own can be ([`can_be_button`], #2350); an older version, which knows no such
//! button, has it as a row in its built-in place. It stays empty while
//! the menus are as built, so such a menu is drawn just as it is built. Tokens it doesn't know
//! (from a newer version, or edited by hand) are left out; an entry it doesn't mention (one added
//! since) goes right after the one before it in [`DEFAULT`], and a pinned command it doesn't place
//! right above "More options". "New folder" was a fixed button of a folder's icon row, which no
//! layout says anything of, until it became an entry (#2350): a layout from before then has it
//! right above "New".
//!
//! The user's own commands (`custom_commands.rs`) are entries too, each by its key
//! (`cmd:<id>`), which every function here is given (`own`): one that is gone is left out, and one
//! the layout doesn't place goes above "More options" and the pinned commands not placed.
//!
//! Rows can be put into submenus of the user's own (#218): `group:<id>:<name>` begins one, `/group`
//! ends it, and what is between them is in it. They aren't nested, and what must always be shown
//! ([`CORE`]), the icon row's buttons and "More options" are never in one ([`Token::goes_inside`]):
//! [`resolve`] ends a submenu before such a token. A menu that has none of a submenu's rows
//! doesn't have the submenu. A version that knows none of this has the rows in the same order
//! without the submenus.
//!
//! The menus as built differ in their order (a file's "Add to favorites" is far down, a folder's
//! is near the top), so no one layout draws them all. The first change made to one of them starts
//! from the layout that draws that one as it was ([`of_menu`]): only what was changed changes in it.
//!
//! The places are worked out once when the setting changes ([`plan`]), not per menu: a menu is
//! sorted by them as it is made ([`arrange`]).

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

/// Arke's own entries: each is a row of the menus (or a few rows that go together). No menu as
/// built has rows of one in two places, which a layout couldn't draw: `extract` is "Extract to"
/// and "Extract here" (`archive` is "Compress"), `panes` copying and moving to the other pane,
/// `target` a link's target and a file's location. Every other row is an entry of its own, so
/// each can be moved and turned off alone (#2240): `search_network` is a folder's "Add to
/// whole-PC search", `paste` and `undo` (Redo too) the rows of the folder's menu and the empty
/// space's, which have them in other places, and `move_place` to `secure` and `remove_recent` the
/// rows only a place's menu in the sidebar or on Home has.
pub(crate) const ENTRIES: [&str; 47] = [
    "open",
    "open_as_folder",
    "new_tab",
    "new_folder",
    "new",
    "paste",
    "paste_shortcut",
    "undo",
    "view",
    "search_folder",
    "pin",
    "move_place",
    "move_group",
    "rename_place",
    "hide_place",
    "disconnect",
    "eject",
    "format",
    "cleanup",
    "search_network",
    "forget",
    "secure",
    "terminal",
    "extract",
    "archive",
    "set_background",
    "import_settings",
    "move_new_folder",
    "panes",
    "new_window",
    "open_split",
    "paste_into",
    "target",
    "open_with",
    "tags",
    "shelf",
    "cloud",
    "copy_path",
    "relative_path",
    "reveal",
    "properties",
    "more_options",
    "remove_recent",
    "cut",
    "copy",
    "rename",
    "delete",
];

/// The entries that are buttons of the icon row as built, and can be rows instead. While the row has
/// no other, its buttons have their names under them ([`Plan::names_buttons`]).
pub(crate) const BUTTONS: [&str; 4] = ["cut", "copy", "rename", "delete"];

/// The entries that are rows only: submenus, rows without an icon, and those of several rows that
/// go together, which are no one button.
const ROWS_ONLY: [&str; 20] = [
    "new",
    "view",
    "move_place",
    "move_group",
    "rename_place",
    "hide_place",
    "disconnect",
    "eject",
    "format",
    "cleanup",
    "forget",
    "secure",
    "extract",
    "panes",
    "target",
    "open_with",
    "tags",
    "cloud",
    "more_options",
    "remove_recent",
];

/// Whether the entry `key` can be a button of the icon row (#2350): one click, with an icon.
pub(crate) fn can_be_button(key: &str) -> bool {
    !is_submenu_key(key) && !ROWS_ONLY.contains(&key)
}

/// Entries that can be moved but not turned off.
pub(crate) const CORE: [&str; 6] = ["open", "new", "cut", "copy", "rename", "delete"];

/// A line between rows.
pub(crate) const LINE: &str = "-";
/// Before a button's key: it is in the icon row.
const ICON: &str = "icon:";
/// Before a pinned command's key.
const PIN: &str = "pin:";

/// What the button of the pinned command `pin` is known by among the icon row's.
pub(crate) fn pin_button(pin: &str) -> &'static str {
    crate::custom_commands::intern(&format!("{PIN}{pin}"))
}

/// The pinned command the icon row's button `key` runs; `None` for an entry's.
pub(crate) fn button_pin(key: &str) -> Option<&str> {
    key.strip_prefix(PIN)
}

/// Before the id of a submenu of the user's own, which its name follows after a colon.
const SUBMENU: &str = "group:";
/// The end of such a submenu.
const SUBMENU_END: &str = "/group";

/// Whether `key` is one of a submenu of the user's own ([`Token::Submenu`]).
pub(crate) fn is_submenu_key(key: &str) -> bool {
    key.starts_with(SUBMENU)
}

/// Before the name of another program's item in `Settings::menu_hidden`, beside the entries' keys.
const ITEM: &str = "item:";

/// How `Settings::menu_hidden` has the item of another program known by `name`, its pin key: the
/// same for every kind of file. Older versions know no such entry, and leave it as it is.
pub(crate) fn hidden_item(name: &str) -> String {
    format!("{ITEM}{name}")
}

/// The name of the other program's item that `hidden`, one of `Settings::menu_hidden`, stands for.
pub(crate) fn item_of(hidden: &str) -> Option<&str> {
    hidden.strip_prefix(ITEM).filter(|name| !name.is_empty())
}

/// The built-in layout: a folder's menu, top to bottom, with the entries other menus have where
/// they fit, in groups as there. It draws none of the others just as built; what a layout lacks is
/// added by it. Only lines every menu with the rows around them has are in it: the one below the
/// cloud's rows comes with them (`part_cloud_items`).
pub(crate) const DEFAULT: [&str; 58] = [
    "icon:cut",
    "icon:copy",
    "icon:rename",
    "icon:delete",
    "open",
    "open_as_folder",
    "new_tab",
    LINE,
    "new_folder",
    "new",
    "paste",
    "paste_shortcut",
    "undo",
    "search_folder",
    LINE,
    "view",
    LINE,
    "pin",
    "move_place",
    "move_group",
    "rename_place",
    "hide_place",
    "disconnect",
    "eject",
    "format",
    "cleanup",
    "search_network",
    "forget",
    "secure",
    "terminal",
    LINE,
    "extract",
    LINE,
    "set_background",
    LINE,
    "import_settings",
    LINE,
    "archive",
    "move_new_folder",
    LINE,
    "panes",
    LINE,
    "new_window",
    "open_split",
    "paste_into",
    "target",
    "open_with",
    "tags",
    "shelf",
    "cloud",
    "copy_path",
    "relative_path",
    "reveal",
    "properties",
    LINE,
    "more_options",
    LINE,
    "remove_recent",
];

/// One place of the layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Token {
    /// One of [`ENTRIES`], as a row (or rows) of its own, or a command of the user's by its key.
    Entry(&'static str),
    /// A button of the icon row: an entry ([`can_be_button`]) by its key, or a pinned command
    /// ([`pin_button`]).
    Icon(&'static str),
    Line,
    /// A command of another program pinned to the menu, by its pin key.
    Pin(String),
    /// A submenu of the user's own begins: `key` (`group:<id>`) is what it is known by, as an
    /// entry is by its own.
    Submenu {
        key: &'static str,
        name: String,
    },
    /// The submenu ends.
    End,
}

impl Token {
    /// The token `text` stands for; `None` for one this version doesn't know.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        if text == LINE {
            return Some(Self::Line);
        }
        if text == SUBMENU_END {
            return Some(Self::End);
        }
        if let Some(rest) = text.strip_prefix(SUBMENU) {
            let (id, name) = rest.split_once(':')?;
            let id: u32 = id.parse().ok()?;
            let name = name.trim();
            return (!name.is_empty()).then(|| Self::submenu(id, name));
        }
        if let Some(key) = text.strip_prefix(ICON) {
            return Self::parse(key)?.as_button();
        }
        if let Some(key) = text.strip_prefix(PIN) {
            return (!key.is_empty()).then(|| Self::Pin(key.to_owned()));
        }
        if crate::custom_commands::is_key(text) {
            return Some(Self::Entry(crate::custom_commands::intern(text)));
        }
        ENTRIES
            .iter()
            .copied()
            .find(|k| *k == text)
            .map(Self::Entry)
    }

    /// As stored.
    pub(crate) fn text(&self) -> String {
        match self {
            Self::Entry(key) => (*key).to_owned(),
            Self::Icon(key) => format!("{ICON}{key}"),
            Self::Line => LINE.to_owned(),
            Self::Pin(key) => format!("{PIN}{key}"),
            Self::Submenu { key, name } => format!("{key}:{name}"),
            Self::End => SUBMENU_END.to_owned(),
        }
    }

    fn submenu(id: u32, name: &str) -> Self {
        Self::Submenu {
            key: crate::custom_commands::intern(&format!("{SUBMENU}{id}")),
            name: name.to_owned(),
        }
    }

    /// It as a button of the icon row; `None` for what can't be one.
    pub(crate) fn as_button(&self) -> Option<Self> {
        match self {
            Self::Entry(key) => can_be_button(key).then_some(Self::Icon(key)),
            Self::Pin(pin) => Some(Self::Icon(pin_button(pin))),
            Self::Icon(key) => Some(Self::Icon(key)),
            Self::Line | Self::Submenu { .. } | Self::End => None,
        }
    }

    /// It as a row, which a button is once it is out of the icon row.
    pub(crate) fn as_row(&self) -> Self {
        match self {
            Self::Icon(key) => {
                button_pin(key).map_or(Self::Entry(key), |p| Self::Pin(p.to_owned()))
            }
            _ => self.clone(),
        }
    }

    /// The entry it places, as a row or as a button, or the submenu it begins.
    pub(crate) fn key(&self) -> Option<&'static str> {
        match self {
            Self::Icon(key) if button_pin(key).is_some() => None,
            Self::Entry(key) | Self::Icon(key) | Self::Submenu { key, .. } => Some(*key),
            Self::Line | Self::Pin(_) | Self::End => None,
        }
    }

    /// The pinned command it places, as a row or as a button.
    pub(crate) fn pin(&self) -> Option<&str> {
        match self {
            Self::Pin(pin) => Some(pin),
            Self::Icon(key) => button_pin(key),
            _ => None,
        }
    }

    /// Whether it can be in a submenu of the user's own. What can't be turned off can't, since the
    /// submenu can; "More options" is where the pinned commands come from, and stays in the menu
    /// itself.
    pub(crate) fn goes_inside(&self) -> bool {
        match self {
            Self::Entry(key) => !CORE.contains(key) && *key != "more_options",
            Self::Pin(_) | Self::Line => true,
            Self::Icon(_) | Self::Submenu { .. } | Self::End => false,
        }
    }
}

fn default_tokens() -> impl Iterator<Item = Token> {
    DEFAULT.iter().filter_map(|text| Token::parse(text))
}

/// `stored` as a whole layout, with the user's commands `own` and the commands `pinned` now: the
/// tokens it knows, each entry and pinned command once (one no longer there or pinned left out);
/// each entry it doesn't mention right after the one before it in [`DEFAULT`] (after the submenu
/// that one is in); each of `own` and then of `pinned` it doesn't place right above "More options",
/// in order. Each submenu has an end, before what can't be in one. Empty `stored` is [`DEFAULT`].
pub(crate) fn resolve(stored: &[String], own: &[&'static str], pinned: &[String]) -> Vec<Token> {
    let given: Vec<Token> = if stored.is_empty() {
        default_tokens().collect()
    } else {
        stored
            .iter()
            .filter_map(|text| Token::parse(text))
            .collect()
    };
    let mut layout: Vec<Token> = Vec::with_capacity(DEFAULT.len() + pinned.len());
    // Whether a submenu has begun and not ended.
    let mut open = false;
    for token in given {
        let taken = if let Some(pin) = token.pin() {
            !pinned.iter().any(|key| key == pin) || layout.iter().any(|t| t.pin() == Some(pin))
        } else if let Some(key) = token.key() {
            (crate::custom_commands::is_key(key) && !own.contains(&key))
                || place_of(&layout, key).is_some()
        } else {
            token == Token::End && !open
        };
        if taken {
            continue;
        }
        if open && token != Token::End && !token.goes_inside() {
            layout.push(Token::End);
            open = false;
        }
        match token {
            Token::Submenu { .. } => open = true,
            Token::End => open = false,
            _ => {}
        }
        layout.push(token);
    }
    if open {
        layout.push(Token::End);
    }
    // The entry before it, and the last before it that is a row: a row doesn't go by a button.
    let mut before: Option<&'static str> = None;
    let mut row_before: Option<&'static str> = None;
    for token in default_tokens() {
        let Some(key) = token.key() else {
            continue;
        };
        let at = place_of(&layout, key).unwrap_or_else(|| {
            let button = matches!(token, Token::Icon(_));
            // The first of its group, not the last of the one above.
            let above_new = (key == "new_folder")
                .then(|| place_of(&layout, "new"))
                .flatten();
            let above = if button { before } else { row_before };
            let first = |t: &Token| !button && matches!(t, Token::Icon(_));
            let at = above_new.unwrap_or_else(|| {
                above.and_then(|b| place_of(&layout, b)).map_or_else(
                    || layout.iter().take_while(|t| first(t)).count(),
                    // Not into a submenu, which holds what the user put there.
                    |at| span(&layout, submenu_of(&layout, at).unwrap_or(at)).end,
                )
            });
            layout.insert(at, token);
            at
        });
        before = Some(key);
        if !matches!(layout[at], Token::Icon(_)) {
            row_before = Some(key);
        }
    }
    add_above_more(&mut layout, own, pinned);
    layout
}

/// Puts each of the user's commands `own` and of the commands `pinned` that `layout` lacks right
/// above "More options", in order.
fn add_above_more(layout: &mut Vec<Token>, own: &[&'static str], pinned: &[String]) {
    let missing: Vec<Token> = (own.iter().map(|key| Token::Entry(key)))
        .chain(pinned.iter().cloned().map(Token::Pin))
        .filter(|token| !(layout.iter()).any(|t| t.key() == token.key() && t.pin() == token.pin()))
        .collect();
    let more = place_of(layout, "more_options").unwrap_or(layout.len());
    layout.splice(more..more, missing);
}

/// The layout that draws a menu just as it is built: its `rows`, top to bottom, with its lines, and
/// the user's commands `own` and the commands `pinned` right above "More options". The entries it
/// hasn't are put where they change nothing in it, and as little as can be in the menus that have
/// them ([`add_missing`]).
pub(crate) fn of_menu(
    rows: impl IntoIterator<Item = Slot>,
    own: &[&'static str],
    pinned: &[String],
) -> Vec<Token> {
    let mut shown: Vec<Token> = Vec::with_capacity(DEFAULT.len());
    for row in rows {
        match row {
            Slot::Entry(key) if !shown.contains(&Token::Entry(key)) => {
                shown.push(Token::Entry(key));
            }
            Slot::Line if !matches!(shown.last(), None | Some(Token::Line)) => {
                shown.push(Token::Line);
            }
            Slot::Entry(_) | Slot::Line | Slot::Follow => {}
            Slot::Last => break,
        }
    }
    while shown.last() == Some(&Token::Line) {
        shown.pop();
    }
    add_missing(&mut shown);
    add_above_more(&mut shown, own, pinned);
    let mut layout: Vec<Token> = BUTTONS.iter().map(|key| Token::Icon(key)).collect();
    layout.extend(shown);
    layout
}

/// Where the entry `key` is in `layout`.
fn place_of(layout: &[Token], key: &str) -> Option<usize> {
    layout.iter().position(|token| token.key() == Some(key))
}

/// Puts the entries `layout`, a menu's rows and lines, lacks into it. One goes beside the entries it
/// is in a group with in [`DEFAULT`]; when the menu has none of them, in a group of its own after
/// the group before it there. A line only goes where there is one already, so that the menu itself
/// has no more of them.
///
/// "Add to favorites", the terminal and "Open in new window" are in another place in each menu.
/// They go where a file's menu has the first, where a folder's has the last, and nothing goes by
/// them. The rows only a place's menu has (`move_place` to `secure`, with "Add to whole-PC
/// search" among them) go one under the other below "Add to favorites", as that menu has them,
/// and the terminal below them; "Open in split pane" is right under "Open in new window".
fn add_missing(layout: &mut Vec<Token>) {
    /// Each with the entry it goes beside, and whether below (1) or above it (0). Each goes right
    /// under its entry, so the chain is done in order, the terminal after it.
    const APART: [(&str, &str, usize); 16] = [
        ("pin", "open_with", 1),
        ("move_place", "pin", 1),
        ("move_group", "move_place", 1),
        ("rename_place", "move_group", 1),
        ("hide_place", "rename_place", 1),
        ("disconnect", "hide_place", 1),
        ("eject", "disconnect", 1),
        ("format", "eject", 1),
        ("cleanup", "format", 1),
        ("search_network", "cleanup", 1),
        ("forget", "search_network", 1),
        ("secure", "forget", 1),
        ("terminal", "secure", 1),
        ("new_window", "target", 0),
        ("open_split", "new_window", 1),
        ("paste_into", "open_split", 1),
    ];
    let mut before: Option<&str> = None;
    for group in DEFAULT.split(|text| *text == LINE) {
        let group: Vec<&'static str> = group
            .iter()
            .copied()
            .filter(|key| !key.starts_with(ICON) && APART.iter().all(|(apart, ..)| apart != key))
            .collect();
        for (ix, &key) in group.iter().enumerate() {
            if place_of(layout, key).is_none() {
                let above = ix.checked_sub(1).and_then(|up| place_of(layout, group[up]));
                let below = group[ix + 1..]
                    .iter()
                    .find_map(|later| place_of(layout, later));
                let entry = Token::Entry(key);
                if let Some(at) = above.map(|at| at + 1).or(below) {
                    layout.insert(at, entry);
                } else if let Some(at) = before.and_then(|key| place_of(layout, key)) {
                    let end = end_of_group(layout, at, |token| *token == Token::Line);
                    layout.splice(end..end, [Token::Line, entry]);
                } else {
                    layout.splice(0..0, [entry, Token::Line]);
                }
            }
            before = Some(key);
        }
    }
    for (key, beside, below) in APART {
        if place_of(layout, key).is_none() {
            let at = place_of(layout, beside).map_or(layout.len(), |at| at + below);
            layout.insert(at, Token::Entry(key));
        }
    }
}

/// Where the group the place at `at` of `level` is in ends: its line, or the end.
fn end_of_group<T>(level: &[T], at: usize, is_line: impl Fn(&T) -> bool) -> usize {
    level[at..]
        .iter()
        .position(is_line)
        .map_or(level.len(), |n| at + n)
}

/// The place in `layout` of the submenu the token at `at` is in; `None` for one in the menu itself.
pub(crate) fn submenu_of(layout: &[Token], at: usize) -> Option<usize> {
    if matches!(layout.get(at), Some(Token::Submenu { .. })) {
        return None;
    }
    let edge = |token: &Token| matches!(token, Token::Submenu { .. } | Token::End);
    let begins = |at: &usize| matches!(layout[*at], Token::Submenu { .. });
    layout.get(..at)?.iter().rposition(edge).filter(begins)
}

/// The tokens the row of the token at `at` stands for: a submenu's with all that is in it, else
/// the one.
fn span(layout: &[Token], at: usize) -> Range<usize> {
    let end = match layout.get(at) {
        Some(Token::Submenu { .. }) => layout[at..]
            .iter()
            .position(|token| *token == Token::End)
            .map_or(layout.len(), |n| at + n + 1),
        _ => at + 1,
    };
    at..end
}

/// `layout` without the line at `line` as a menu that has the entries `shown` shows it: what it has
/// above and below the line, in the menu itself or in the submenu the line is in, is one group.
/// Between them the layout may have groups that menu has none of, with lines of their own: they go
/// after the group, so the menus that have them keep them.
pub(crate) fn without_line(
    layout: &[Token],
    line: usize,
    shown: impl Fn(&Token) -> bool,
) -> Vec<Token> {
    // The places of the line's own level, a submenu being one in the menu itself.
    let level = submenu_of(layout, line).map_or(0..layout.len(), |at| {
        let all = span(layout, at);
        all.start + 1..all.end - 1
    });
    let mut places: Vec<Range<usize>> = Vec::with_capacity(level.len());
    let mut at = level.start;
    while at < level.end {
        let place = span(layout, at);
        at = place.end;
        places.push(place);
    }
    let Some(line) = places.iter().position(|place| place.start == line) else {
        return layout.to_vec();
    };
    let shown = |place: &Range<usize>| shown(&layout[place.start]);
    let is_line = |place: &Range<usize>| layout[place.start] == Token::Line;
    let joined = joined(&places, line, shown, is_line);
    let tokens = |places: Vec<Range<usize>>| {
        let tokens = places.into_iter().flat_map(|place| &layout[place]);
        tokens.cloned().collect::<Vec<Token>>()
    };
    [
        &layout[..level.start],
        &tokens(joined),
        &layout[level.end..],
    ]
    .concat()
}

/// [`without_line`] in one level.
fn joined<T: Clone>(
    level: &[T],
    line: usize,
    shown: impl Fn(&T) -> bool,
    is_line: impl Fn(&T) -> bool,
) -> Vec<T> {
    let above = level[..line].iter().rposition(&shown);
    let below = level[line..].iter().position(&shown).map(|n| line + n);
    let (Some(above), Some(below)) = (above, below) else {
        return [&level[..line], &level[line + 1..]].concat();
    };
    let between = &level[above..below];
    let first = between
        .iter()
        .position(&is_line)
        .map_or(line, |n| above + n);
    let last = between
        .iter()
        .rposition(&is_line)
        .map_or(line, |n| above + n);
    let end = end_of_group(level, below, is_line);
    [
        &level[..first],
        &level[last + 1..end],
        &level[first..last],
        &level[end..],
    ]
    .concat()
}

/// What to store for `layout`: nothing while it is `built`, the one of the menu it was made from.
pub(crate) fn stored(layout: &[Token], built: &[Token]) -> Vec<String> {
    if layout == built {
        Vec::new()
    } else {
        layout.iter().map(Token::text).collect()
    }
}

/// `layout` with the token at `from` moved right after the one at `after`, or, with nothing
/// above it, right before the one at `before`; to the end with neither. A row let go between two
/// rows of a menu goes so (#1431): every menu's order is this one. A submenu goes with all that is
/// in it, and what goes after one goes after all of that; what can't be in a submenu
/// ([`Token::goes_inside`]) isn't moved into one.
pub(crate) fn dropped(
    layout: &[Token],
    from: usize,
    after: Option<usize>,
    before: Option<usize>,
) -> Vec<Token> {
    let to = match (after, before) {
        (Some(after), _) => span(layout, after).end,
        (None, Some(before)) => before,
        (None, None) => layout.len(),
    };
    moved(layout, from, to)
}

/// `layout` with a line right below what is at `above`, and where the line is.
pub(crate) fn with_line(layout: &[Token], above: usize) -> (Vec<Token>, usize) {
    let at = span(layout, above).end;
    let mut out = layout.to_vec();
    out.insert(at, Token::Line);
    (out, at)
}

/// `layout` with the token at `from` moved into the submenu at `submenu`, below what is in it.
pub(crate) fn put_in(layout: &[Token], from: usize, submenu: usize) -> Vec<Token> {
    moved(layout, from, span(layout, submenu).end - 1)
}

/// `layout` with the row of the token at `from` moved before the token now at `to`.
fn moved(layout: &[Token], from: usize, to: usize) -> Vec<Token> {
    let mut out = layout.to_vec();
    let Some(token) = layout.get(from) else {
        return out;
    };
    let row = span(layout, from);
    let to = to.min(layout.len());
    let inside = matches!(layout.get(to), Some(Token::End)) || submenu_of(layout, to).is_some();
    if (row.start..=row.end).contains(&to) || (inside && !token.goes_inside()) {
        return out;
    }
    let row: Vec<Token> = out.drain(row).collect();
    let to = if to > from { to - row.len() } else { to };
    out.splice(to..to, row);
    out
}

/// `layout` with a new submenu `name` right above "More options", nothing in it yet, and what the
/// submenu is known by. `hidden`: `Settings::menu_hidden`, which may still have one that is gone.
pub(crate) fn with_submenu(
    layout: &[Token],
    name: &str,
    hidden: &[String],
) -> (Vec<Token>, &'static str) {
    let id = |key: &str| key.strip_prefix(SUBMENU)?.parse::<u32>().ok();
    let there = layout.iter().filter_map(|token| id(token.key()?));
    let ids = there.chain(hidden.iter().filter_map(|key| id(key)));
    let new = Token::submenu(ids.max().map_or(1, |id| id.saturating_add(1)), name);
    let key = new.key().unwrap_or_default();
    let mut out = layout.to_vec();
    let at = place_of(layout, "more_options").unwrap_or(layout.len());
    out.splice(at..at, [new, Token::End]);
    (out, key)
}

/// `layout` with the submenu `key` taken apart: what is in it is in the menu itself, where the
/// submenu was.
pub(crate) fn taken_apart(layout: &[Token], key: &str) -> Vec<Token> {
    let mut out = layout.to_vec();
    if let Some(at) = place_of(layout, key).filter(|_| is_submenu_key(key)) {
        out.remove(span(layout, at).end - 1);
        out.remove(at);
    }
    out
}

/// Gives the submenu `key` of `layout` the name `name`.
pub(crate) fn rename_submenu(layout: &mut [Token], key: &str, name: &str) {
    for token in layout {
        if let Token::Submenu { key: k, name: was } = token
            && *k == key
        {
            name.clone_into(was);
        }
    }
}

/// The name of the submenu `key` of the stored layout.
pub(crate) fn submenu_name(stored: &[String], key: &str) -> Option<String> {
    let name = |text: &String| text.strip_prefix(key)?.strip_prefix(':').map(str::to_owned);
    stored.iter().find_map(name)
}

/// Where a row goes: its index in the layout (rows sort by it), the group it is in (a line goes
/// between rows of different groups), and the submenu it is in, by its place in
/// [`Plan::submenus`]. A submenu counts its groups on its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) at: u16,
    pub(crate) group: u16,
    pub(crate) inside: Option<u16>,
}

/// A submenu of the user's own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Submenu {
    pub(crate) key: &'static str,
    pub(crate) name: String,
    /// Where it is in the menu itself.
    pub(crate) place: Place,
}

/// A layout, ready to sort menus by.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Each entry that is a row, by key, and each submenu by its own.
    rows: Vec<(&'static str, Place)>,
    submenus: Vec<Submenu>,
    /// The buttons of the icon row, in its order: entries, and pinned commands ([`pin_button`]).
    icons: Vec<&'static str>,
    /// Each pinned command that is a row, by pin key, in the layout's order.
    pins: Vec<(String, Place)>,
}

impl Plan {
    pub(crate) fn of(layout: &[Token]) -> Self {
        let (mut rows, mut icons, mut pins) = (Vec::new(), Vec::new(), Vec::new());
        let mut submenus: Vec<Submenu> = Vec::new();
        // The group in the menu itself, and the one in the submenu being read.
        let (mut group, mut group_inside): (u16, u16) = (0, 0);
        let mut inside: Option<u16> = None;
        for (at, token) in layout.iter().enumerate() {
            let place = Place {
                at: u16::try_from(at).unwrap_or(u16::MAX),
                group: if inside.is_some() {
                    group_inside
                } else {
                    group
                },
                inside,
            };
            match token {
                Token::Line if inside.is_some() => group_inside = group_inside.saturating_add(1),
                Token::Line => group = group.saturating_add(1),
                Token::Entry(key) => rows.push((*key, place)),
                Token::Icon(key) => icons.push(*key),
                Token::Pin(key) => pins.push((key.clone(), place)),
                Token::Submenu { key, name } => {
                    rows.push((*key, place));
                    inside = u16::try_from(submenus.len()).ok();
                    group_inside = 0;
                    let name = name.clone();
                    submenus.push(Submenu { key, name, place });
                }
                Token::End => inside = None,
            }
        }
        Self {
            rows,
            submenus,
            icons,
            pins,
        }
    }

    /// The submenus of the user's own, in the layout's order.
    pub(crate) fn submenus(&self) -> &[Submenu] {
        &self.submenus
    }

    /// The submenu a row placed at `place` is in.
    pub(crate) fn submenu_at(&self, place: Place) -> Option<&Submenu> {
        self.submenus.get(usize::from(place.inside?))
    }

    /// Where the rows of entry `key` go; `None` for a button of the icon row.
    pub(crate) fn place(&self, key: &str) -> Option<Place> {
        self.rows
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, place)| *place)
    }

    /// Where in the icon row the button `key` is ([`pin_button`] for a pinned command's); `None` for
    /// what isn't in it.
    pub(crate) fn icon_at(&self, key: &str) -> Option<usize> {
        self.icons.iter().position(|icon| *icon == key)
    }

    /// The pinned commands that are buttons of the icon row, by pin key, each with its place in it.
    pub(crate) fn icon_pins(&self) -> impl Iterator<Item = (usize, &'static str)> {
        let pin = |(at, key): (usize, &&'static str)| button_pin(key).map(|pin| (at, pin));
        self.icons.iter().enumerate().filter_map(pin)
    }

    /// Whether the icon row's buttons have their names under them: only while it has none but the
    /// ones it is built with (#2350). It goes by what was put into the row, the ones of `hidden`
    /// (`Settings::menu_hidden`) aside, not by what the menu at hand has of it or how long the
    /// names are, so the row looks the same in every menu and every language.
    pub(crate) fn names_buttons(&self, hidden: &[String]) -> bool {
        let is_hidden = |key: &str| {
            button_pin(key).map_or_else(
                || hidden.iter().any(|h| h == key),
                |pin| hidden.iter().any(|h| item_of(h) == Some(pin)),
            )
        };
        (self.icons.iter()).all(|key| BUTTONS.contains(key) || is_hidden(key))
    }

    /// The pinned commands that are rows, by pin key, with their places, in the layout's order.
    pub(crate) fn pins(&self) -> &[(String, Place)] {
        &self.pins
    }
}

/// What [`plan`] was last asked about, and the plan it made of it.
#[derive(Default)]
struct Cached {
    stored: Vec<String>,
    own: Vec<&'static str>,
    pinned: Vec<String>,
    plan: Option<Rc<Plan>>,
    /// How many plans were made.
    made: usize,
}

thread_local! {
    static PLAN: RefCell<Cached> = RefCell::default();
}

/// The plan of `stored` with the user's commands `own` and the commands `pinned` now, or `None`
/// while the menus are as built (nothing to rearrange). Worked out again only when one of them
/// changed since the last call.
pub(crate) fn plan(stored: &[String], own: &[&'static str], pinned: &[String]) -> Option<Rc<Plan>> {
    if stored.is_empty() {
        return None;
    }
    PLAN.with_borrow_mut(|last| {
        if last.stored != stored || last.own != own || last.pinned != pinned || last.plan.is_none()
        {
            *last = Cached {
                stored: stored.to_vec(),
                own: own.to_vec(),
                pinned: pinned.to_vec(),
                plan: Some(Rc::new(Plan::of(&resolve(stored, own, pinned)))),
                made: last.made + 1,
            };
        }
        last.plan.clone()
    })
}

/// How many plans [`plan`] has worked out on this thread: opening menus makes none while the
/// setting stays as it is.
#[cfg(test)]
pub(crate) fn plans_made() -> usize {
    PLAN.with_borrow(|last| last.made)
}

/// What a row of a menu is to the layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Slot {
    /// A row of one of [`ENTRIES`] (one the plan has no row for counts as [`Slot::Follow`]).
    Entry(&'static str),
    /// No entry of its own: goes with the row before it.
    Follow,
    /// Stays at the end (the icon row).
    Last,
    Line,
}

/// `entries`, as a menu is built, in the order of `plan`, with its lines from `line`. Rows of one
/// entry, and the rows following them, keep their order. Of the built lines only the ones above a
/// row that follows stay (a drive's own rows, below "Add to favorites"): the plan knows nothing of
/// them. The rows of a submenu of the user's own are put into the one row `fold` makes of them.
pub(crate) fn arrange<T>(
    entries: Vec<T>,
    plan: &Plan,
    slot: impl Fn(&T) -> Slot,
    line: impl Fn() -> T,
    fold: impl Fn(&Submenu, Vec<T>) -> T,
) -> Vec<T> {
    // (place, whether a line of its own is above it, row)
    let mut placed: Vec<(Place, bool, T)> = Vec::with_capacity(entries.len());
    let mut last: Vec<T> = Vec::new();
    let mut place = Place::default();
    let mut parted = false;
    for entry in entries {
        let at = match slot(&entry) {
            Slot::Line => {
                parted = true;
                continue;
            }
            Slot::Last => {
                last.push(entry);
                continue;
            }
            Slot::Entry(key) => plan.place(key),
            Slot::Follow => None,
        };
        place = at.unwrap_or(place);
        placed.push((place, parted && at.is_none(), entry));
        parted = false;
    }
    // Stable: the rows of one entry, and the ones following it, stay together and in order.
    placed.sort_by_key(|(place, ..)| place.at);
    let mut out = Vec::with_capacity(placed.len() + last.len() + 8);
    let mut group = None;
    let add = |level: &mut Vec<T>, group: &mut Option<u16>, own: u16, parted: bool, row: T| {
        if group.is_some_and(|g| g != own || parted) {
            level.push(line());
        }
        *group = Some(own);
        level.push(row);
    };
    let mut rows = placed.into_iter().peekable();
    while let Some((place, parted, entry)) = rows.next() {
        let Some(submenu) = plan.submenu_at(place) else {
            add(&mut out, &mut group, place.group, parted, entry);
            continue;
        };
        // Its rows are one after the other, as its tokens are.
        let (mut inside, mut own) = (vec![entry], Some(place.group));
        while let Some((place, parted, entry)) = rows.next_if(|(p, ..)| p.inside == place.inside) {
            add(&mut inside, &mut own, place.group, parted, entry);
        }
        let row = fold(submenu, inside);
        add(&mut out, &mut group, submenu.place.group, false, row);
    }
    if !last.is_empty() {
        if !out.is_empty() {
            out.push(line());
        }
        out.extend(last);
    }
    out
}

/// The places of `rows` as [`arrange`] left them, one level of a menu: none for a line, the one of
/// the row before it for a row that follows.
pub(crate) fn places<T>(rows: &[T], plan: &Plan, slot: impl Fn(&T) -> Slot) -> Vec<Option<Place>> {
    let mut place = Place::default();
    let of = |row| {
        match slot(row) {
            Slot::Line | Slot::Last => return None,
            Slot::Entry(key) => place = plan.place(key).unwrap_or(place),
            Slot::Follow => {}
        }
        Some(place)
    };
    rows.iter().map(of).collect()
}

/// What is at a place of a level once rows were put [`among`] its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Put {
    /// One of its own rows, or its lines.
    Own(usize),
    /// One of the rows added.
    Added(usize),
    /// A line there because of the rows added.
    Line,
}

/// `rows`, the [`places`] of a level's rows, with the rows placed at `added` (in the layout's
/// order) among them: the pinned commands, whose source answers once the menu is there, and the
/// submenus that have nothing else. None goes past the end; what is there next is at `end`, if
/// anything is ("More options", which the commands come from). The level's own lines stay as they
/// are; a row added in a group of its own has a line on either side, as the layout says.
pub(crate) fn among(rows: &[Option<Place>], end: Option<Place>, added: &[Place]) -> Vec<Put> {
    let mut out = Vec::with_capacity(rows.len() + added.len() * 2);
    let mut added = added.iter().copied().enumerate().peekable();
    // The group of the last row put out.
    let mut above: Option<u16> = None;
    let mut at = 0;
    loop {
        // The lines before the next row, and that row.
        let lines = at;
        while rows.get(at).is_some_and(Option::is_none) {
            at += 1;
        }
        let lines = lines..at;
        let own = rows.get(at).copied().flatten();
        let below = own.or(end);
        let mut parted = lines.is_empty();
        while let Some((ix, place)) = added.next_if(|(_, p)| own.is_none_or(|own| p.at < own.at)) {
            // One the layout has further down than anything can go is with what is there next.
            let past = below.filter(|below| own.is_none() && place.at > below.at);
            let group = past.unwrap_or(place).group;
            if !parted && below.is_some_and(|below| below.group == group) {
                parted = true;
                out.extend(lines.clone().map(Put::Own));
            } else if above.is_some_and(|above| above != group) {
                out.push(Put::Line);
            }
            above = Some(group);
            out.push(Put::Added(ix));
        }
        if !parted {
            out.extend(lines.map(Put::Own));
        } else if matches!(out.last(), Some(Put::Added(_)))
            && below.is_some_and(|below| above != Some(below.group))
        {
            out.push(Put::Line);
        }
        let Some(own) = own else {
            return out;
        };
        above = Some(own.group);
        out.push(Put::Own(at));
        at += 1;
    }
}

/// The layout that draws the menus as the order `order` of Arke 0.13 and earlier (`menu_order`)
/// did: the same order, the icon row as it was, and lines where Settings' preview of a folder's
/// menu had them; nothing for the built-in order. Entries a folder's menu doesn't have join the
/// group of the entry before them.
pub(crate) fn from_old_order(order: &[String]) -> Vec<String> {
    use crate::menu_order::Slot as Old;
    /// A folder's menu as that preview drew it (`None`: a line).
    const FOLDER: [Option<&str>; 21] = [
        Some("open"),
        Some("new_tab"),
        None,
        Some("new"),
        Some("search_folder"),
        None,
        Some("pin"),
        Some("terminal"),
        None,
        Some("archive"),
        Some("move_new_folder"),
        None,
        Some("new_window"),
        Some("open_with"),
        Some("shelf"),
        Some("copy_path"),
        Some("relative_path"),
        Some("reveal"),
        Some("properties"),
        None,
        Some("more_options"),
    ];
    let full = crate::menu_order::resolve(order);
    let Some(ranks) = crate::menu_order::ranks_of(&full) else {
        return Vec::new();
    };
    let shown = crate::menu_order::arrange(
        FOLDER.to_vec(),
        ranks,
        |row| row.map_or(Old::Separator, Old::Key),
        || None,
    );
    let mut groups: Vec<(&str, usize)> = Vec::with_capacity(FOLDER.len());
    let mut group = 0;
    for row in shown {
        match row {
            None => group += 1,
            Some(key) => groups.push((key, group)),
        }
    }
    let mut layout: Vec<String> = BUTTONS.iter().map(|key| format!("{ICON}{key}")).collect();
    let mut last = None;
    for key in full {
        let group = groups
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, group)| *group)
            .or(last)
            .unwrap_or(0);
        if last.is_some_and(|l| l != group) {
            layout.push(LINE.to_owned());
        }
        last = Some(group);
        // The rows that went with the entry then, and are entries of their own now.
        if key == "archive" {
            layout.push("extract".to_owned());
        }
        layout.push(key.to_owned());
        match key {
            "move_new_folder" => layout.push("panes".to_owned()),
            "new_window" => layout.push("target".to_owned()),
            _ => {}
        }
    }
    layout
}

#[cfg(test)]
mod tests {
    use super::{
        BUTTONS, DEFAULT, ENTRIES, LINE, Place, Plan, Put, Slot, Submenu, Token, among, arrange,
        dropped, from_old_order, places, plans_made, put_in, rename_submenu, stored, submenu_of,
        taken_apart, with_submenu, without_line,
    };

    // Without commands of the user's own, as most of these are.
    fn resolve(stored: &[String], pinned: &[String]) -> Vec<Token> {
        super::resolve(stored, &[], pinned)
    }

    fn of_menu(rows: impl IntoIterator<Item = Slot>, pinned: &[String]) -> Vec<Token> {
        super::of_menu(rows, &[], pinned)
    }

    fn plan(stored: &[String], pinned: &[String]) -> Option<std::rc::Rc<Plan>> {
        super::plan(stored, &[], pinned)
    }

    /// The user's commands go above "More options" and what is pinned, stay where they were put,
    /// and leave the layout with the command.
    #[test]
    fn the_users_commands_are_entries_of_the_layout() {
        let (one, two) = ("cmd:1", "cmd:2");
        let pinned = texts(&["A"]);
        let tokens = super::resolve(&[], &[one, two], &pinned);
        let more = tokens
            .iter()
            .position(|t| *t == Token::Entry("more_options"))
            .unwrap();
        assert_eq!(
            tokens[more - 3..more],
            [Token::Entry(one), Token::Entry(two), Token::Pin("A".into())]
        );
        let placed = texts(&["open", "cmd:2", "cmd:9", "new_tab"]);
        let tokens = super::resolve(&placed, &[one, two], &pinned);
        assert_eq!(tokens.iter().filter(|t| t.key() == Some(two)).count(), 1);
        assert_eq!(
            tokens.iter().position(|t| t.key() == Some(two)),
            tokens
                .iter()
                .position(|t| t.key() == Some("open_as_folder"))
                .map(|at| at + 1)
        );
        assert!(tokens.iter().all(|t| t.key() != Some("cmd:9")));
        let made = super::plan(&placed, &[one, two], &[]).unwrap();
        assert!(made.place(one).is_some() && made.place(two).is_some());
        assert!(
            super::plan(&placed, &[one], &[])
                .unwrap()
                .place(two)
                .is_none()
        );
    }

    #[test]
    fn a_dropped_token_goes_right_after_the_one_above() {
        let tokens = |texts: &[&str]| -> Vec<Token> {
            texts.iter().filter_map(|t| Token::parse(t)).collect()
        };
        let layout = tokens(&["open", "new_tab", LINE, "new", "shelf"]);
        // Shelf let go between Open and New tab: right after Open.
        assert_eq!(
            dropped(&layout, 4, Some(0), Some(1)),
            tokens(&["open", "shelf", "new_tab", LINE, "new"])
        );
        // Open let go after New.
        assert_eq!(
            dropped(&layout, 0, Some(3), Some(4)),
            tokens(&["new_tab", LINE, "new", "open", "shelf"])
        );
        // Nothing above: before the one below.
        assert_eq!(
            dropped(&layout, 4, None, Some(0)),
            tokens(&["shelf", "open", "new_tab", LINE, "new"])
        );
        // Right after itself: as it was.
        assert_eq!(dropped(&layout, 1, Some(1), Some(2)), layout);
    }

    fn texts(tokens: &[&str]) -> Vec<String> {
        tokens.iter().map(ToString::to_string).collect()
    }

    fn layout(tokens: &[&str], pinned: &[&str]) -> Plan {
        Plan::of(&resolve(&texts(tokens), &texts(pinned)))
    }

    /// A row's label and slot (`"-"` a line, `"[]"` the icon row, `None` a row that follows).
    type Row = (&'static str, Option<&'static str>);

    fn slot(row: &Row) -> Slot {
        match row.1 {
            Some("-") => Slot::Line,
            Some("[]") => Slot::Last,
            Some(key) => Slot::Entry(key),
            None => Slot::Follow,
        }
    }

    fn arranged(rows: &[Row], plan: &Plan) -> Vec<&'static str> {
        let line = || ("—", Some("-"));
        // A submenu is the one row, by its key.
        let fold = |submenu: &Submenu, _| (submenu.key, Some(submenu.key));
        arrange(rows.to_vec(), plan, slot, line, fold)
            .into_iter()
            .map(|(label, _)| label)
            .collect()
    }

    /// A folder's menu, shortened, as built.
    const FOLDER: [Row; 14] = [
        ("Open", Some("open")),
        ("New tab", Some("new_tab")),
        ("—", Some("-")),
        ("New", Some("new")),
        ("Search", Some("search_folder")),
        ("—", Some("-")),
        ("Pin", Some("pin")),
        ("Search network", Some("search_network")),
        ("Terminal", Some("terminal")),
        ("—", Some("-")),
        ("Copy path", Some("copy_path")),
        ("Properties", Some("properties")),
        ("—", Some("-")),
        ("[]", Some("[]")),
    ];

    /// The blank space's menu, shortened, as built.
    const BACKGROUND: [Row; 9] = [
        ("New", Some("new")),
        ("Paste", Some("paste")),
        ("Undo", Some("undo")),
        ("—", Some("-")),
        ("View", Some("view")),
        ("Refresh", Some("view")),
        ("—", Some("-")),
        ("Copy path", Some("copy_path")),
        ("Properties", Some("properties")),
    ];

    #[test]
    fn every_entry_and_button_is_in_the_default_once() {
        let tokens = resolve(&[], &[]);
        for key in ENTRIES {
            assert_eq!(
                tokens.iter().filter(|t| t.key() == Some(key)).count(),
                1,
                "{key}"
            );
        }
        for key in BUTTONS {
            assert!(tokens.contains(&Token::Icon(key)), "{key}");
        }
        assert_eq!(tokens.len(), DEFAULT.len());
        // Every token reads back as it was written.
        for text in DEFAULT {
            assert_eq!(Token::parse(text).map(|t| t.text()).as_deref(), Some(text));
        }
    }

    #[test]
    fn stored_layouts_load_leniently() {
        // Unknown and repeated tokens are left out, a button given as icon and row counts once.
        let tokens = resolve(
            &texts(&[
                "properties",
                "bogus",
                "open",
                "properties",
                "cut",
                "icon:cut",
            ]),
            &[],
        );
        let at = |token: &Token| tokens.iter().position(|t| t == token);
        assert!(at(&Token::Entry("properties")).unwrap() < at(&Token::Entry("open")).unwrap());
        assert!(at(&Token::Entry("cut")).is_some(), "cut is a row");
        assert!(at(&Token::Icon("cut")).is_none());
        assert_eq!(
            tokens.iter().filter(|t| t.key().is_some()).count(),
            ENTRIES.len()
        );
        // An entry added in a later version (here: tags, left out): right after the one before
        // it in the default, wherever that went.
        let saved: Vec<&str> = DEFAULT.iter().copied().filter(|t| *t != "tags").collect();
        let tokens = resolve(&texts(&saved), &[]);
        let at = tokens
            .iter()
            .position(|t| *t == Token::Entry("open_with"))
            .unwrap();
        assert_eq!(tokens[at + 1], Token::Entry("tags"));
    }

    /// #2350: "New folder" was no entry, so a layout saved before says nothing of it, wherever the
    /// user moved the rest: it is the first of the group "New" is in. Where it was put since, it
    /// stays, as a row and as a button.
    #[test]
    fn new_folder_goes_above_new_in_a_layout_from_before() {
        let saved = |order: &[&str]| -> Vec<String> {
            let known = DEFAULT.iter().filter(|text| !order.contains(text));
            let rest = known.filter(|text| **text != "new_folder");
            order.iter().chain(rest).map(ToString::to_string).collect()
        };
        let above = |stored: &[String]| {
            let tokens = resolve(stored, &[]);
            let new = tokens.iter().position(|t| t.key() == Some("new")).unwrap();
            assert_eq!(tokens[new - 1], Token::Entry("new_folder"), "{stored:?}");
            tokens
        };
        let default = above(&saved(&[]));
        assert_eq!(default, resolve(&[], &[]), "only saved, never moved");
        let moved = above(&saved(&["properties", LINE, "copy", "new"]));
        assert_eq!(moved[0], Token::Entry("properties"));
        // The order of 0.13 has no word of it either.
        above(&super::from_old_order(&texts(&["new", "open"])));
        for own in ["new_folder", "icon:new_folder"] {
            let tokens = resolve(&saved(&[own, "properties"]), &[]);
            assert_eq!(tokens[0].text(), own);
        }
    }

    /// Any entry that is one click with an icon can be a button, and a pinned command (#2350); the
    /// others are rows wherever a layout says they are buttons.
    #[test]
    fn other_entries_and_pinned_commands_can_be_buttons() {
        let pinned = texts(&["A", "B"]);
        let mut stored = texts(&["icon:pin:A", "icon:copy_path", "icon:new", "icon:pin:Gone"]);
        stored.extend(BUTTONS.map(|key| format!("icon:{key}")));
        let tokens = resolve(&stored, &pinned);
        assert_eq!(
            written(&tokens[..7]),
            "icon:pin:A icon:copy_path icon:cut icon:copy icon:rename icon:delete open"
        );
        assert_eq!(tokens[0].pin(), Some("A"));
        assert_eq!(tokens[0].as_row(), Token::Pin("A".into()));
        // A row the layout doesn't mention goes by the row before it, not by the button.
        let path = (tokens.iter()).position(|t| *t == Token::Entry("relative_path"));
        let above = (tokens.iter()).position(|t| *t == Token::Entry("cloud"));
        assert_eq!(path, above.map(|at| at + 1));
        assert!(tokens.contains(&Token::Entry("new")), "a submenu is a row");
        let of = |pin: &str| tokens.iter().filter(|t| t.pin() == Some(pin)).count();
        assert_eq!((of("A"), of("B"), of("Gone")), (1, 1, 0));
        let plan = Plan::of(&tokens);
        assert_eq!(plan.place("copy_path"), None, "not a row too");
        assert_eq!(plan.icon_at("copy_path"), Some(1));
        assert_eq!(plan.icon_pins().collect::<Vec<_>>(), [(0, "A")]);
        assert_eq!(plan.pins().len(), 1);
    }

    /// The names go by what is in the icon row alone (#2350): the four it is built with, or fewer,
    /// have them; one other takes them all away, and hidden it isn't in the row.
    #[test]
    fn the_buttons_have_names_while_only_the_first_four_are_there() {
        let pinned = texts(&["A"]);
        let names = |stored: &[&str], hidden: &[&str]| {
            Plan::of(&resolve(&texts(stored), &pinned)).names_buttons(&texts(hidden))
        };
        assert!(names(&["icon:cut", "icon:copy"], &[]));
        assert!(names(&["cut", "copy", "rename", "delete"], &[]));
        assert!(!names(&["icon:cut", "icon:shelf"], &[]));
        assert!(!names(&["icon:pin:A"], &[]));
        assert!(names(&["icon:shelf", "icon:pin:A"], &["shelf", "item:A"]));
        assert!(!names(&["icon:shelf", "icon:pin:A"], &["shelf"]));
    }

    /// The rows that were not entries of their own once (#2240): each went with the row before it.
    /// "Move to group" came after them (#1272), and goes where they do in a layout without it.
    const ONCE_FOLLOWING: [&str; 17] = [
        "open_as_folder",
        "open_split",
        "paste_into",
        "paste",
        "undo",
        "move_place",
        "move_group",
        "rename_place",
        "hide_place",
        "disconnect",
        "eject",
        "format",
        "cleanup",
        "search_network",
        "forget",
        "secure",
        "remove_recent",
    ];

    /// #2240: every row is an entry of its own. A layout saved before the rows that went with
    /// another had a key has each right after the entry before it in the default, wherever that
    /// went; moving one row moves only that row.
    #[test]
    fn every_row_is_its_own_entry() {
        let before: Vec<&str> = DEFAULT
            .iter()
            .copied()
            .filter(|t| !ONCE_FOLLOWING.contains(t))
            .collect();
        let tokens = resolve(&texts(&before), &[]);
        let at = |tokens: &[Token], key: &str| tokens.iter().position(|t| t.key() == Some(key));
        for key in ONCE_FOLLOWING {
            let ix = DEFAULT.iter().position(|t| *t == key).unwrap();
            let above = DEFAULT[..ix].iter().rev().find(|t| **t != LINE).unwrap();
            assert_eq!(
                at(&tokens, key),
                at(&tokens, above).map(|at| at + 1),
                "{key} loads right after {above}"
            );
        }
        // Favorites kept the place it was dragged to; the rows that went with it came after it.
        let mut moved = before.clone();
        let pin = moved.iter().position(|t| *t == "pin").unwrap();
        moved.remove(pin);
        moved.insert(1, "pin");
        let tokens = resolve(&texts(&moved), &[]);
        assert_eq!(at(&tokens, "pin"), Some(1));
        assert_eq!(at(&tokens, "move_place"), Some(2));
        // Only the search row dragged to the top.
        let mut only = DEFAULT.to_vec();
        let net = only.iter().position(|t| *t == "search_network").unwrap();
        only.remove(net);
        only.insert(0, "search_network");
        let rows = arranged(&FOLDER, &layout(&only, &[]));
        assert_eq!(rows[0], "Search network");
        let pin = rows.iter().position(|r| *r == "Pin").unwrap();
        assert_eq!(rows[pin + 1], "Terminal", "Pin stayed where it was");
    }

    #[test]
    fn pinned_commands_go_above_more_options_unless_placed() {
        let pinned = texts(&["A", "B"]);
        let tokens = resolve(&[], &pinned);
        let more = tokens
            .iter()
            .position(|t| *t == Token::Entry("more_options"))
            .unwrap();
        assert_eq!(tokens[more - 2], Token::Pin("A".into()));
        assert_eq!(tokens[more - 1], Token::Pin("B".into()));
        // Placed: where it was put. One no longer pinned is left out.
        let tokens = resolve(&texts(&["open", "pin:B", "pin:Gone", "new_tab"]), &pinned);
        let open = tokens
            .iter()
            .position(|t| *t == Token::Entry("open"))
            .unwrap();
        // "Open as folder" is an entry the layout doesn't mention: right after Open, as in the
        // default, before the pin placed there.
        assert_eq!(tokens[open + 1], Token::Entry("open_as_folder"));
        assert_eq!(tokens[open + 2], Token::Pin("B".into()));
        assert!(!tokens.contains(&Token::Pin("Gone".into())));
        assert!(tokens.contains(&Token::Pin("A".into())));
        // The layout of the menu as built stores nothing.
        let built = resolve(&[], &pinned);
        assert!(stored(&built, &built).is_empty());
        assert!(!stored(&tokens, &built).is_empty());
    }

    fn written(layout: &[Token]) -> String {
        layout.iter().map(Token::text).collect::<Vec<_>>().join(" ")
    }

    /// A menu's rows make the layout that draws it as it is; what it hasn't is in groups of its
    /// own, or beside the entries it belongs to.
    #[test]
    fn a_menu_makes_the_layout_that_draws_it() {
        let layout = of_menu(BACKGROUND.iter().map(slot), &texts(&["A"]));
        assert_eq!(
            written(&layout),
            "icon:cut icon:copy icon:rename icon:delete open open_as_folder new_tab \
             - new_folder new paste paste_shortcut undo search_folder - view \
             - extract - set_background - import_settings - archive move_new_folder - panes \
             - new_window open_split paste_into target open_with pin move_place move_group \
             rename_place hide_place disconnect eject format cleanup search_network forget secure terminal tags shelf cloud \
             copy_path relative_path reveal properties - pin:A more_options - remove_recent"
        );
        let built: Vec<&str> = BACKGROUND.iter().map(|(label, _)| *label).collect();
        assert_eq!(arranged(&BACKGROUND, &Plan::of(&layout)), built);
        let layout = of_menu(FOLDER.iter().map(slot), &[]);
        let built: Vec<&str> = FOLDER.iter().map(|(label, _)| *label).collect();
        assert_eq!(arranged(&FOLDER, &Plan::of(&layout)), built);
    }

    /// The line a menu shows between two of its rows stands for all the lines between them: taken
    /// away, they are one group, and the groups it hasn't come after them.
    #[test]
    fn a_line_taken_away_joins_what_the_menu_shows() {
        let layout: Vec<Token> = ["open", "new_tab", LINE, "new", LINE, "shelf", "cloud", LINE]
            .iter()
            .chain(&["properties"])
            .filter_map(|text| Token::parse(text))
            .collect();
        let shown = |token: &Token| matches!(token.key(), Some("open" | "shelf" | "properties"));
        assert_eq!(
            written(&without_line(&layout, 4, shown)),
            "open new_tab shelf cloud - new - properties"
        );
        assert_eq!(
            written(&without_line(&layout, 7, shown)),
            "open new_tab - new - shelf cloud properties"
        );
    }

    #[test]
    fn a_moved_entry_takes_the_lines_of_the_layout() {
        // Copy path right under Open: in Open's group, and its own group keeps Properties.
        let plan = layout(
            &[
                "open",
                "copy_path",
                "new_tab",
                LINE,
                "new",
                "search_folder",
                LINE,
                "pin",
                "terminal",
                LINE,
                "properties",
            ],
            &[],
        );
        assert_eq!(
            arranged(&FOLDER, &plan),
            [
                "Open",
                "Copy path",
                "New tab",
                "—",
                "New",
                "Search",
                "—",
                "Pin",
                "Search network",
                "Terminal",
                "—",
                "Properties",
                "—",
                "[]"
            ]
        );
        // A line of its own between Copy path and Open: drawn, as the layout has it (Properties,
        // if the layout didn't have it, would go right after Copy path, as built).
        let plan = layout(
            &["copy_path", LINE, "open", "new_tab", LINE, "properties"],
            &[],
        );
        assert_eq!(
            arranged(&FOLDER, &plan)[..4],
            ["Copy path", "—", "Open", "New tab"]
        );
    }

    #[test]
    fn lines_between_rows_a_menu_lacks_are_one_or_none() {
        // The default: the blank space keeps its groups, View's being of its own.
        let plan = Plan::of(&resolve(&[], &[]));
        assert_eq!(
            arranged(&BACKGROUND, &plan),
            [
                "New",
                "Paste",
                "Undo",
                "—",
                "View",
                "Refresh",
                "—",
                "Copy path",
                "Properties"
            ]
        );
        // Copy path moved between Open and New tab, which the blank space hasn't: there it
        // comes first, in a group of its own.
        let mut moved: Vec<&str> = DEFAULT
            .iter()
            .copied()
            .filter(|t| *t != "copy_path")
            .collect();
        let open = moved.iter().position(|t| *t == "open").unwrap();
        moved.insert(open + 1, "copy_path");
        let plan = layout(&moved, &[]);
        assert_eq!(
            arranged(&BACKGROUND, &plan)[..5],
            ["Copy path", "—", "New", "Paste", "Undo"]
        );
        // No line at either end, and none twice.
        let plan = layout(&[LINE, LINE, "new", LINE, LINE, "view", LINE], &[]);
        let rows = arranged(&BACKGROUND, &plan);
        assert_ne!(rows.first(), Some(&"—"));
        assert!(rows.windows(2).all(|w| w != ["—", "—"]), "{rows:?}");
    }

    #[test]
    fn pinned_commands_are_placed_among_the_rows() {
        // A pin between Open and New tab, one at the end of Terminal's group, one not placed.
        let plan = layout(
            &[
                "open",
                "pin:A",
                "new_tab",
                LINE,
                "pin",
                "terminal",
                "pin:B",
                LINE,
                "more_options",
            ],
            &["A", "B", "C"],
        );
        let rows: [Row; 9] = [
            ("Open", Some("open")),
            ("New tab", Some("new_tab")),
            ("—", Some("-")),
            ("Pin", Some("pin")),
            ("Terminal", Some("terminal")),
            ("—", Some("-")),
            ("More", Some("more_options")),
            ("—", Some("-")),
            ("[]", Some("[]")),
        ];
        let more = 6;
        assert_eq!(
            with_pins(&rows, more, &plan),
            [
                "Open", "A", "New tab", "—", "Pin", "Terminal", "B", "—", "C", "More"
            ]
        );
        // Never past "More options".
        let plan = layout(
            &[
                "open",
                "new_tab",
                LINE,
                "pin",
                "terminal",
                LINE,
                "more_options",
                "pin:A",
            ],
            &["A"],
        );
        assert_eq!(
            with_pins(&rows, more, &plan),
            ["Open", "New tab", "—", "Pin", "Terminal", "—", "A", "More"]
        );
        // In groups of their own, with the lines the layout has around them.
        let plan = layout(
            &[
                "pin:A",
                LINE,
                "open",
                "new_tab",
                LINE,
                "pin:B",
                LINE,
                "pin",
                "terminal",
                "pin:C",
                LINE,
                "pin:D",
                LINE,
                "more_options",
            ],
            &["A", "B", "C", "D"],
        );
        assert_eq!(
            with_pins(&rows, more, &plan),
            [
                "A", "—", "Open", "New tab", "—", "B", "—", "Pin", "Terminal", "C", "—", "D", "—",
                "More"
            ]
        );
    }

    /// The first rows of a menu, up to the one at `more`, with the pinned commands of `plan`.
    fn with_pins(rows: &[Row], more: usize, plan: &Plan) -> Vec<String> {
        let at = places(rows, plan, slot);
        let pins: Vec<Place> = plan.pins().iter().map(|(_, place)| *place).collect();
        let row = |from| match from {
            Put::Own(ix) => rows[ix].0.to_owned(),
            Put::Added(ix) => plan.pins()[ix].0.clone(),
            Put::Line => "—".to_owned(),
        };
        (among(&at[..more], at[more], &pins).into_iter().map(row))
            .chain([rows[more].0.to_owned()])
            .collect()
    }

    fn tokens(texts: &[&str]) -> Vec<Token> {
        texts.iter().filter_map(|t| Token::parse(t)).collect()
    }

    /// #218: a submenu holds the rows between its two ends. One left open, or with something in it
    /// that must stay in the menu itself, ends before that; an end without a beginning, a submenu
    /// in another and one there twice are left out, never a row.
    #[test]
    fn submenus_load_leniently() {
        // The first `len` tokens from the first submenu on.
        let head = |texts: &[&str], len: usize| {
            let all = resolve(&self::texts(texts), &self::texts(&["A"]));
            let begins = |token: &Token| matches!(token, Token::Submenu { .. });
            let at = all.iter().position(begins).unwrap();
            written(&all[at..at + len])
        };
        let placed = ["group:1:My tools", "terminal", "-", "pin:A", "/group"];
        assert_eq!(head(&placed, 5), "group:1:My tools terminal - pin:A /group");
        assert_eq!(
            head(&["group:1:T", "terminal", "open", "shelf", "/group"], 3),
            "group:1:T terminal /group"
        );
        assert_eq!(
            head(&["group:1:T", "group:2:U", "shelf"], 5),
            "group:1:T /group group:2:U shelf /group"
        );
        assert_eq!(
            head(&["/group", "group:1:T", "/group", "group:1:U", "shelf"], 3),
            "group:1:T /group shelf"
        );
        for bad in ["group:", "group:x:T", "group:1", "group:1: "] {
            assert_eq!(Token::parse(bad), None, "{bad}");
        }
        // A name may have what the text uses.
        let token = Token::parse("group:7:a:b / c").unwrap();
        assert_eq!(token.key(), Some("group:7"));
        assert_eq!(token.text(), "group:7:a:b / c");
        assert_eq!(
            super::submenu_name(&self::texts(&["group:7:a:b / c"]), "group:7").as_deref(),
            Some("a:b / c")
        );
        // An entry added in a later version goes below the submenu the one before it is in.
        let saved = ["open_with", "group:1:T", "shelf", "copy_path", "/group"];
        let all = resolve(&self::texts(&saved), &[]);
        let at = all.iter().position(|t| t.key() == Some("cloud")).unwrap();
        assert_eq!(submenu_of(&all, at), None);
        let end = all.iter().position(|t| *t == Token::End).unwrap();
        assert!(end < at, "{}", written(&all));
    }

    /// A submenu moves with what is in it, what goes below it goes below all of that, and what
    /// must stay in the menu itself never goes in.
    #[test]
    fn rows_go_into_a_submenu_and_out_of_it() {
        let layout = tokens(&["open", "group:1:T", "terminal", "shelf", "/group", "reveal"]);
        assert_eq!(
            written(&dropped(&layout, 1, Some(5), None)),
            "open reveal group:1:T terminal shelf /group"
        );
        assert_eq!(
            written(&dropped(&layout, 5, Some(1), None)),
            written(&layout),
            "already right below it"
        );
        assert_eq!(
            written(&dropped(&layout, 5, Some(2), Some(3))),
            "open group:1:T terminal reveal shelf /group"
        );
        assert_eq!(
            written(&dropped(&layout, 5, None, Some(2))),
            "open group:1:T reveal terminal shelf /group"
        );
        assert_eq!(
            written(&put_in(&layout, 5, 1)),
            "open group:1:T terminal shelf reveal /group"
        );
        assert_eq!(
            written(&dropped(&layout, 2, Some(1), None)),
            "open group:1:T shelf /group terminal reveal"
        );
        assert_eq!(put_in(&layout, 0, 1), layout, "Open is always shown");
        assert_eq!(dropped(&layout, 0, Some(2), None), layout);
        assert_eq!(put_in(&layout, 1, 1), layout, "not into itself");
        assert_eq!(submenu_of(&layout, 3), Some(1));
        assert_eq!(submenu_of(&layout, 1), None);
        assert_eq!(submenu_of(&layout, 5), None);
        assert_eq!(
            written(&taken_apart(&layout, "group:1")),
            "open terminal shelf reveal"
        );
        assert_eq!(taken_apart(&layout, "open"), layout);
    }

    #[test]
    fn a_new_submenu_goes_above_more_options() {
        let layout = tokens(&["open", LINE, "group:3:T", "/group", "more_options"]);
        let (out, key) = with_submenu(&layout, "New", &texts(&["group:8", "shelf"]));
        assert_eq!(key, "group:9", "never the key of one hidden before");
        assert_eq!(
            written(&out),
            "open - group:3:T /group group:9:New /group more_options"
        );
        let mut out = out;
        rename_submenu(&mut out, key, "Tools");
        assert_eq!(
            written(&out),
            "open - group:3:T /group group:9:Tools /group more_options"
        );
    }

    /// The rows of a submenu are put into the one row for it, with the layout's lines between
    /// them; a menu with none of them hasn't the row either.
    #[test]
    fn a_submenus_rows_are_folded_into_one() {
        let plan = layout(
            &[
                "open",
                "new_tab",
                "group:1:T",
                "copy_path",
                LINE,
                "terminal",
                LINE,
                "extract",
                "/group",
                LINE,
                "new",
                "search_folder",
                "pin",
                "search_network",
                "properties",
                "group:2:U",
                "extract",
                "/group",
            ],
            &[],
        );
        let inside = std::cell::RefCell::new(Vec::new());
        let rows = arrange(
            FOLDER.to_vec(),
            &plan,
            slot,
            || ("—", Some("-")),
            |submenu, rows| {
                let rows: Vec<&str> = rows.into_iter().map(|(label, _)| label).collect();
                inside.borrow_mut().push((submenu.name.clone(), rows));
                (submenu.key, Some(submenu.key))
            },
        );
        let rows: Vec<&str> = rows.into_iter().map(|(label, _)| label).collect();
        assert_eq!(rows[..3], ["Open", "New tab", "group:1"]);
        assert!(!rows.contains(&"group:2"));
        assert_eq!(
            *inside.borrow(),
            [("T".to_owned(), vec!["Copy path", "—", "Terminal"])]
        );
    }

    /// A line taken away in a submenu joins what the menu shows there, and one of the menu itself
    /// leaves the submenus whole.
    #[test]
    fn a_line_is_taken_away_in_its_own_level() {
        let layout = tokens(&[
            "open",
            LINE,
            "group:1:T",
            "shelf",
            LINE,
            "cloud",
            LINE,
            "reveal",
            "/group",
            LINE,
            "properties",
        ]);
        let shown = |token: &Token| token.key().is_some_and(|key| key != "cloud");
        assert_eq!(
            written(&without_line(&layout, 6, shown)),
            "open - group:1:T shelf reveal - cloud /group - properties"
        );
        assert_eq!(
            written(&without_line(&layout, 1, shown)),
            "open group:1:T shelf - cloud - reveal /group - properties"
        );
    }

    #[test]
    fn the_plan_is_made_once_per_setting() {
        let stored = texts(&["properties", "open"]);
        let made = plans_made();
        let first = plan(&stored, &[]).unwrap();
        for _ in 0..100 {
            assert!(std::rc::Rc::ptr_eq(&first, &plan(&stored, &[]).unwrap()));
        }
        assert_eq!(plans_made(), made + 1, "made once for a hundred menus");
        assert!(plan(&[], &[]).is_none(), "the menus as built");
        plan(&stored, &texts(&["A"])).unwrap();
        assert_eq!(plans_made(), made + 2, "again when a command is pinned");
    }

    #[test]
    fn the_old_order_keeps_what_the_preview_showed() {
        assert!(from_old_order(&[]).is_empty());
        let built: Vec<String> = crate::menu_order::DEFAULT
            .iter()
            .map(ToString::to_string)
            .collect();
        assert!(from_old_order(&built).is_empty(), "the built-in order");
        // Properties had been dragged to the top: it joined Open's group.
        let mut order = built;
        let at = order.iter().position(|k| k == "properties").unwrap();
        let properties = order.remove(at);
        order.insert(0, properties);
        let tokens = from_old_order(&order);
        assert_eq!(
            tokens[..8],
            texts(&[
                "icon:cut",
                "icon:copy",
                "icon:rename",
                "icon:delete",
                "properties",
                "open",
                "new_tab",
                LINE
            ])
        );
        // View, which a folder's menu hasn't, stays with New, the entry before it.
        let new = tokens.iter().position(|t| t == "new").unwrap();
        assert_eq!(tokens[new + 1], "view");
        // Everything is placed once.
        let resolved = resolve(&tokens, &[]);
        assert_eq!(
            resolved.iter().filter(|t| t.key().is_some()).count(),
            ENTRIES.len()
        );
    }
}
