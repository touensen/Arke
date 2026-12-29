// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The user's own submenus on the menu order's page (#218), "groups" to whoever uses it: made with
//! "Add group", which puts one above "More options" with its name ready to be typed.
//!
//! - One group is open at a time, beside its row as the real submenu opens, so the menu and the box
//!   of hidden entries stay where they are; the first one is until another is asked for. A click on
//!   its row closes it again, and its place stays empty until one is opened. Under it are "Rename"
//!   and "Ungroup". While there is no group the page has no place for one.
//! - A row let go on a group goes into it, last; near the row's edges it goes above or below the
//!   group instead. Held there, the group opens, to let go between two of its rows. Dragged out of
//!   it, a row is in the menu again, or in the box.
//! - Every group is shown for every kind of menu, muted where it has nothing for that kind (the
//!   real menu then leaves it out), so that something can be put into it.
//! - From the keyboard: Right or Enter on a group goes into it and Left back to its row, where Left
//!   closes it; Alt+Right puts a row into the nearest group above it, else the nearest below, and
//!   Alt+Left takes it out, right below the group; F2 renames.
//! - "More options" and the entries that can't be turned off are only in the menu itself, and the
//!   page says so when one is taken to a group.
//! - "More options" opens in the same place (#2394), with the other programs' items as the last
//!   menus had them; while there is no group it is open from the start, if any are known. In it
//!   is what isn't pinned: a row's pin, Enter or dragging it out pins it, and a pinned one let go
//!   there is unpinned. Its order is Windows', and it has no name to change.

use std::cell::Cell;

use gpui::prelude::*;
use gpui::{Entity, Focusable as _, Subscription};

use super::{
    AnyElement, App, Button, ButtonVariant, Change, ClickEvent, Context, Drag, DragMoveEvent,
    DraggedRow, Editor, FocusHandle, MenuKind, MenuOwner, Pixels, Role, Roving, Settings,
    SettingsPanel, SettingsStore, SharedString, Shown, ShownRow, Target, Token, WeakEntity, Window,
    aim, div, edit, hidden_key, icon_owners, in_layout, keep_focus, line_fits, menu_layout,
    menu_sample, owner_key, owner_of, px, row_h, rows_of, take_drops, theme,
};
use crate::a11y::A11yExt as _;
use crate::explorer::Inside;
use crate::text_input::{RenameEnd, TextInput, rename_box};

/// The rows of one list: the menu itself, or the group known by this key.
pub(super) type Level = Option<&'static str>;

/// "More options", whose list has the other programs' items.
pub(super) const MORE: &str = "more_options";

/// The group `row` is, and what it has in it.
pub(super) fn of_row(row: &ShownRow) -> Option<(&'static str, &Inside)> {
    match (&row.owner, &row.inside) {
        (Some(MenuOwner::Entry(key)), Some(inside)) => Some((key, inside)),
        _ => None,
    }
}

/// Whether the menu `shown` has a group.
pub(super) fn has_any(shown: &[Shown]) -> bool {
    own(shown).next().is_some()
}

/// Whether something in the menu `shown` can be pinned or unpinned.
pub(super) fn has_pins(shown: &[Shown]) -> bool {
    let other = |owner: &MenuOwner| matches!(owner, MenuOwner::Pin(_) | MenuOwner::Item(_));
    all_owners(shown).iter().any(other)
}

/// The groups of the menu `shown`, top to bottom.
fn own(shown: &[Shown]) -> impl Iterator<Item = (&'static str, &Inside)> {
    all(shown).filter(|(key, _)| *key != MORE)
}

/// Everything that opens beside the menu `shown`, top to bottom: its groups, and "More options".
fn all(shown: &[Shown]) -> impl Iterator<Item = (&'static str, &Inside)> {
    shown.iter().filter_map(|place| match place {
        Shown::Row(row) => of_row(row),
        Shown::Line(_) | Shown::Icons(_) => None,
    })
}

/// The rows of `level` in the menu `shown`, the icon row aside.
pub(super) fn rows_at(shown: &[Shown], level: Level) -> Vec<&Shown> {
    let Some(key) = level else {
        return rows_of(shown);
    };
    all(shown)
        .find(|(group, _)| *group == key)
        .map_or_default(|(_, inside)| inside.rows.iter().collect())
}

/// What the rows of `level` move, top to bottom, each once.
pub(super) fn owners_at(shown: &[Shown], level: Level) -> Vec<MenuOwner> {
    let mut owners: Vec<MenuOwner> = Vec::new();
    for owner in rows_at(shown, level).into_iter().filter_map(owner_of) {
        if !owners.contains(&owner) {
            owners.push(owner);
        }
    }
    owners
}

/// What the rows of every level move.
pub(super) fn all_owners(shown: &[Shown]) -> Vec<MenuOwner> {
    let mut owners = owners_at(shown, None);
    for (key, _) in all(shown) {
        owners.append(&mut owners_at(shown, Some(key)));
    }
    owners
}

/// The level the row moving `owner` is in; `None` when it is in none.
pub(super) fn level_of(shown: &[Shown], owner: &MenuOwner) -> Option<Level> {
    std::iter::once(None)
        .chain(all(shown).map(|(key, _)| Some(key)))
        .find(|level| owners_at(shown, *level).contains(owner))
}

/// Whether `owner` can be put into a group: not a group, an entry that is always in the menu, or a
/// line, which only goes between two rows.
pub(super) fn goes_in(owner: &MenuOwner) -> bool {
    match owner {
        MenuOwner::Entry(key) => {
            !menu_layout::is_submenu_key(key) && Token::Entry(key).goes_inside()
        }
        MenuOwner::Pin(_) | MenuOwner::Item(_) => true,
        MenuOwner::Line(_) => false,
    }
}

/// Whether `row` can be let go on the group `key`: on "More options" a pinned command, and an item
/// of its own that is hidden.
pub(super) fn takes(key: &str, row: &DraggedRow) -> bool {
    if key == MORE {
        matches!(row.owner, MenuOwner::Pin(_)) || row.goes_home()
    } else {
        goes_in(&row.owner)
    }
}

/// Whether `owner` can be let go between two rows of `level`.
pub(super) fn fits(owner: &MenuOwner, level: Level) -> bool {
    level.is_none() || goes_in(owner) || matches!(owner, MenuOwner::Line(_))
}

/// `owner` put into the group `key`, last; whether it was.
pub(super) fn put_into(s: &mut Settings, kind: MenuKind, owner: &MenuOwner, key: Level) -> bool {
    let Some(key) = key.filter(|_| goes_in(owner)) else {
        return false;
    };
    if key == MORE {
        return unpin(s, kind, owner);
    }
    let mut change = Change::of(s, kind);
    let Some(from) = change.take(owner) else {
        return false;
    };
    let Some(group) = change.index(&MenuOwner::Entry(key)) else {
        return false;
    };
    change.layout = menu_layout::put_in(&change.layout, from, group);
    change.save(s);
    true
}

/// Another program's item `owner` back in "More options", pinned or hidden before; whether it was.
fn unpin(s: &mut Settings, kind: MenuKind, owner: &MenuOwner) -> bool {
    let (MenuOwner::Pin(text) | MenuOwner::Item(text)) = owner else {
        return false;
    };
    let mut change = Change::of(s, kind);
    let hidden = hidden_key(owner);
    change.hidden.retain(|k| Some(k) != hidden.as_ref());
    change.pinned.retain(|pin| pin != text);
    change.layout.retain(|token| token.pin() != Some(text));
    change.save(s);
    s.forget_pin(text);
    true
}

/// `owner` taken out of the group it is in, right below the group; out of "More options", pinned
/// right above it. What it is known by now.
fn take_out(s: &mut Settings, kind: MenuKind, owner: &MenuOwner) -> Option<MenuOwner> {
    let shown = menu_sample(kind, s);
    let group = MenuOwner::Entry(level_of(&shown, owner)??);
    let mut change = Change::of(s, kind);
    if let MenuOwner::Item(_) = owner {
        let from = change.take(owner)?;
        let more = change.index(&MenuOwner::Entry(MORE));
        change.layout = menu_layout::dropped(&change.layout, from, None, more);
        change.save(s);
        return Some(in_layout(owner));
    }
    if let MenuOwner::Line(line) = owner {
        let owners = owners_at(&shown, None);
        let at = owners.iter().position(|o| *o == group)?;
        let below = owners.get(at + 1)?;
        if !line_fits(&group, below) {
            return None;
        }
        let line = change.move_line(&shown, *line, &group)?;
        change.save(s);
        return Some(MenuOwner::Line(line));
    }
    let (from, group) = (change.index(owner)?, change.index(&group)?);
    change.layout = menu_layout::dropped(&change.layout, from, Some(group), None);
    change.save(s);
    Some(owner.clone())
}

/// A new group in the menu of `kind`, right above "More options", with nothing in it yet: its key.
fn add(s: &mut Settings, kind: MenuKind) -> &'static str {
    let mut change = Change::of(s, kind);
    let name = t!("menuorder.group_new");
    let (layout, key) = menu_layout::with_submenu(&change.layout, &name, &change.hidden);
    change.layout = layout;
    change.save(s);
    key
}

/// The group `key` gone, what was in it in its place.
fn take_apart(s: &mut Settings, kind: MenuKind, key: &'static str) {
    let mut change = Change::of(s, kind);
    change.layout = menu_layout::taken_apart(&change.layout, key);
    let hidden = hidden_key(&MenuOwner::Entry(key));
    change.hidden.retain(|k| Some(k) != hidden.as_ref());
    change.save(s);
}

fn rename(s: &mut Settings, kind: MenuKind, key: &str, name: &str) {
    let mut change = Change::of(s, kind);
    menu_layout::rename_submenu(&mut change.layout, key, name);
    change.save(s);
}

/// The group the keyboard puts the row moving `owner` into: the nearest above it, else the nearest
/// below. The icon row's buttons are above all of them.
fn nearest(shown: &[Shown], owner: &MenuOwner) -> Level {
    let owners = owners_at(shown, None);
    let at = owners.iter().position(|o| o == owner).unwrap_or(0);
    let mut groups = own(shown).filter_map(|(key, _)| {
        let place = owners.iter().position(|o| *o == MenuOwner::Entry(key))?;
        Some((place, key))
    });
    let mut above = None;
    let below = groups.find(|(place, key)| {
        if *place < at {
            above = Some(*key);
        }
        *place >= at
    });
    above.or_else(|| below.map(|(_, key)| key))
}

/// Which group the user wants open ([`open_in`]).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Asked {
    /// None was asked for yet: the first is open.
    #[default]
    Nothing,
    /// The one known by this key, while it is there.
    For(&'static str),
    /// The open one was closed.
    Closed,
}

/// The group open now: the one asked for while it is there, else the first, unless it was closed.
pub(super) fn open_in(editor: &Editor, shown: &[Shown]) -> Level {
    match editor.open {
        Asked::Closed => None,
        Asked::For(key) if all(shown).any(|(group, _)| group == key) => Some(key),
        Asked::For(_) | Asked::Nothing => first(shown),
    }
}

/// The group open from the start: the first; without a group, "More options" while it has
/// something in it.
pub(super) fn first(shown: &[Shown]) -> Level {
    let more = || all(shown).find(|(key, inside)| *key == MORE && !inside.rows.is_empty());
    own(shown).next().or_else(more).map(|(key, _)| key)
}

/// A group's name being typed.
pub(super) struct Naming {
    pub(super) key: &'static str,
    input: Entity<TextInput>,
    /// Its group was just added: the page scrolls to what is under the group, once. The field is
    /// right above that, and scrolling to the field would leave the rest cut off.
    new: Cell<bool>,
    /// It is the first group: the keys that go with groups are told once it has its name, as they
    /// weren't when the keyboard came to the page.
    first: bool,
    _events: [Subscription; 2],
}

/// A drag is over the row of a group, which opens when it stays there.
pub(super) struct Held {
    key: &'static str,
    /// Counts down; nothing for the group that is open already.
    _opens: Option<gpui::Task<()>>,
}

/// Opens the group `key` beside its row.
pub(super) fn open(weak: &WeakEntity<SettingsPanel>, key: &'static str, cx: &mut App) {
    let _ = weak.update(cx, |panel, cx| {
        if let Some(editor) = panel.menu_editor.as_mut() {
            editor.open = Asked::For(key);
            cx.notify();
        }
    });
}

/// Closes the group `key`, the open one. The keyboard goes to its row when it was in it.
pub(super) fn close(
    weak: &WeakEntity<SettingsPanel>,
    key: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    let rows = owners_at(&shown_now(weak, cx), Some(key));
    let held = weak.update(cx, |panel, cx| {
        let editor = panel.menu_editor.as_mut()?;
        editor.open = Asked::Closed;
        // What is put below the row the keyboard was last on isn't put into it unseen.
        editor.in_group.set(false);
        cx.notify();
        let known = editor.focus.borrow();
        let on = |owner| (known.get(&owner_key(owner))).is_some_and(|row| row.is_focused(window));
        Some(rows.iter().any(on))
    });
    if held.ok().flatten() == Some(true) {
        focus_group(weak, key, window, cx);
    }
}

/// Notes whether the drag going on is `over` the row of the group `key`: it opens after as long as
/// every place a drag is held over does (`crate::spring`).
pub(super) fn hold(weak: &WeakEntity<SettingsPanel>, key: &'static str, over: bool, cx: &mut App) {
    let opens = weak.clone();
    let _ = weak.update(cx, |panel, cx| {
        let Some(editor) = panel.menu_editor.as_mut() else {
            return;
        };
        let held = editor.held.as_ref().is_some_and(|held| held.key == key);
        if held == over {
            return;
        }
        editor.held = over.then(|| Held {
            key,
            _opens: (editor.open != Asked::For(key)).then(|| {
                cx.spawn(async move |_, cx| {
                    let delay = crate::spring::SPRING_DELAY;
                    cx.background_executor().timer(delay).await;
                    cx.update(|cx| open(&opens, key, cx));
                })
            }),
        });
        cx.notify();
    });
}

/// Notes whether the drag going on is `over` the open group.
fn over_open(weak: &WeakEntity<SettingsPanel>, over: bool, cx: &mut App) {
    let _ = weak.update(cx, |panel, cx| {
        if let Some(editor) = panel.menu_editor.as_mut()
            && editor.over_group != over
        {
            editor.over_group = over;
            cx.notify();
        }
    });
}

/// What `owner` is known by once it is in the menu: an item of another program is pinned then, or
/// shows under "More options" alone, as one unpinned does again. The icon row is in the menu
/// itself.
fn in_menu(shown: &[Shown], owner: &MenuOwner) -> Option<(Level, MenuOwner)> {
    let owner = in_layout(owner);
    if icon_owners(shown).contains(&owner) {
        return Some((None, owner));
    }
    if let Some(level) = level_of(shown, &owner) {
        return Some((level, owner));
    }
    let item = as_item(&owner)?;
    Some((level_of(shown, &item)?, item))
}

/// What the pinned command `owner` is known by once it is unpinned.
fn as_item(owner: &MenuOwner) -> Option<MenuOwner> {
    match owner {
        MenuOwner::Pin(text) => Some(MenuOwner::Item(text.clone())),
        _ => None,
    }
}

/// Opens the group the row moving `owner` is in, if it is in one, so that it is seen.
pub(super) fn reveal(weak: &WeakEntity<SettingsPanel>, owner: &MenuOwner, cx: &mut App) {
    if let Some((Some(key), _)) = in_menu(&shown_now(weak, cx), owner) {
        open(weak, key, cx);
    }
}

/// The row moving `owner` was let go in the menu: it is seen where it is now, and the keyboard is
/// on it.
pub(super) fn follow(
    weak: &WeakEntity<SettingsPanel>,
    owner: &MenuOwner,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some((level, owner)) = in_menu(&shown_now(weak, cx), owner) {
        if let Some(key) = level {
            open(weak, key, cx);
        }
        focus_row(weak, &owner_key(&owner), window, cx);
    }
}

/// What the row above the one moving `owner` moves, in the same list, else the one below.
pub(super) fn above(
    weak: &WeakEntity<SettingsPanel>,
    owner: &MenuOwner,
    cx: &mut App,
) -> Option<MenuOwner> {
    let shown = shown_now(weak, cx);
    let owners = owners_at(&shown, level_of(&shown, owner)?);
    let at = owners.iter().position(|o| o == owner)?;
    let row = |o: &&MenuOwner| !matches!(o, MenuOwner::Line(_));
    let above = owners.iter().take(at).rfind(row);
    above
        .or_else(|| owners.iter().skip(at + 1).find(row))
        .cloned()
}

/// The keyboard goes to the row known as `key` ([`owner_key`]), also one not drawn yet.
fn focus_row(weak: &WeakEntity<SettingsPanel>, key: &str, window: &mut Window, cx: &mut App) {
    if let Some(handle) = handle_of(weak, key, cx) {
        crate::keynav::focus(&handle, window, cx);
    }
}

fn handle_of(weak: &WeakEntity<SettingsPanel>, key: &str, cx: &mut App) -> Option<FocusHandle> {
    let handle = weak.update(cx, |panel, cx| {
        let known = panel.menu_editor.as_mut()?.focus.get_mut();
        let new = || cx.focus_handle();
        Some(known.entry(key.to_owned()).or_insert_with(new).clone())
    });
    handle.ok().flatten()
}

/// The keyboard goes to the row of the group `key`.
pub(super) fn focus_group(
    weak: &WeakEntity<SettingsPanel>,
    key: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    focus_row(weak, &owner_key(&MenuOwner::Entry(key)), window, cx);
}

/// Tells screen readers `text`.
fn say(weak: &WeakEntity<SettingsPanel>, text: String, cx: &mut App) {
    let _ = weak.update(cx, |panel, cx| {
        if let Some(editor) = panel.menu_editor.as_mut() {
            editor.said = Some(text);
            editor.turn = editor.turn.wrapping_add(1);
        }
        cx.notify();
    });
}

/// The menu shown now, as the settings make it.
fn shown_now(weak: &WeakEntity<SettingsPanel>, cx: &mut App) -> Vec<Shown> {
    let kind = weak
        .upgrade()
        .and_then(|panel| panel.read(cx).menu_editor.as_ref().map(|e| e.kind));
    kind.map_or_else(Vec::new, |kind| {
        menu_sample(kind, &SettingsStore::global(cx).read(cx).settings)
    })
}

/// Right or Enter on the row of the group `key`: it opens, and the keyboard goes to its first row;
/// with none, it stays and why is said.
pub(super) fn enter(
    weak: &WeakEntity<SettingsPanel>,
    key: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    open(weak, key, cx);
    let shown = shown_now(weak, cx);
    if let Some(first) = owners_at(&shown, Some(key)).first() {
        focus_row(weak, &owner_key(first), window, cx);
        return;
    }
    if let Some((_, inside)) = all(&shown).find(|(group, _)| *group == key) {
        say(weak, nothing_in(key, inside), cx);
    }
}

/// Alt+Right on the row moving `owner`: into the nearest group, which opens; the keyboard stays on
/// the row.
pub(super) fn into_nearest(weak: &WeakEntity<SettingsPanel>, owner: &MenuOwner, cx: &mut App) {
    let shown = shown_now(weak, cx);
    let to = nearest(&shown, owner);
    let inside = level_of(&shown, owner).flatten().is_some();
    if inside || to.is_none() || matches!(owner, MenuOwner::Line(_)) {
        return;
    }
    if !goes_in(owner) {
        say(weak, t!("menuorder.main_only").into_owned(), cx);
        return;
    }
    edit(weak, cx, |s, kind| {
        put_into(s, kind, owner, to).then(|| said_in(s, to))
    });
    if let MenuOwner::Item(text) = owner {
        keep_focus(weak, owner, &MenuOwner::Pin(text.clone()), cx);
    }
    if let Some(key) = to {
        open(weak, key, cx);
    }
}

/// The name of the group `key`.
fn name_of(s: &Settings, key: &str) -> String {
    if key == MORE {
        return t!("menu.more_options").into_owned();
    }
    menu_layout::submenu_name(&s.menu_layout, key).unwrap_or_default()
}

/// What screen readers are told of a row put into the group `key`.
pub(super) fn said_in(s: &Settings, key: Level) -> String {
    let name = key.map_or_default(|key| name_of(s, key));
    t!("menuorder.group_in", name = name).into_owned()
}

/// The pin of the row moving `owner`, or Enter on it: an item in "More options" is pinned right
/// above it, a pinned one goes back there, which opens. The keyboard stays on the row; where that
/// is gone (no menu had the command lately), it goes to the one next to it.
pub(super) fn toggle_pin(
    weak: &WeakEntity<SettingsPanel>,
    owner: &MenuOwner,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(item) = as_item(owner) else {
        // Shown in the menu itself ("Show other programs' items"), it is pinned too.
        if level_of(&shown_now(weak, cx), owner) == Some(None) {
            edit(weak, cx, |s, _| {
                if let MenuOwner::Item(text) = owner
                    && !s.menu_pinned.contains(text)
                {
                    s.menu_pinned.push(text.clone());
                }
                None
            });
            keep_focus(weak, owner, &in_layout(owner), cx);
        } else {
            out(weak, owner, MORE, cx);
        }
        return;
    };
    let had = handle_of(weak, &owner_key(owner), cx).is_some_and(|h| h.is_focused(window));
    let near = above(weak, owner, cx);
    edit(weak, cx, |s, kind| {
        unpin(s, kind, owner).then(|| said_in(s, Some(MORE)))
    });
    keep_focus(weak, owner, &item, cx);
    match in_menu(&shown_now(weak, cx), &item) {
        Some((Some(key), _)) => open(weak, key, cx),
        Some((None, _)) => {}
        None => {
            if let Some(near) = near.filter(|_| had) {
                focus_row(weak, &owner_key(&near), window, cx);
            }
        }
    }
}

/// Alt+Left on the row moving `owner`, in the group `key`: out of it. The keyboard stays on the
/// row.
pub(super) fn out(
    weak: &WeakEntity<SettingsPanel>,
    owner: &MenuOwner,
    key: &'static str,
    cx: &mut App,
) {
    let mut now = None;
    edit(weak, cx, |s, kind| {
        now = take_out(s, kind, owner);
        now.is_some()
            .then(|| t!("menuorder.group_out", name = name_of(s, key)).into_owned())
    });
    if let Some(now) = now.filter(|now| now != owner) {
        keep_focus(weak, owner, &now, cx);
    }
}

/// "Add group": a new one, open, its name ready to be typed over.
fn add_new(weak: &WeakEntity<SettingsPanel>, window: &mut Window, cx: &mut App) {
    let mut new = None;
    edit(weak, cx, |s, kind| {
        new = Some(add(s, kind));
        None
    });
    if let Some(key) = new {
        open(weak, key, cx);
        name(weak, key, true, window, cx);
    }
}

/// "Ungroup": what is in the group `key` in its place, the keyboard on the first of it, else on the
/// row that was next to the group.
fn ungroup(weak: &WeakEntity<SettingsPanel>, key: &'static str, window: &mut Window, cx: &mut App) {
    let shown = shown_now(weak, cx);
    let row = |owner: &&MenuOwner| !matches!(owner, MenuOwner::Line(_));
    let first = owners_at(&shown, Some(key)).iter().find(row).cloned();
    let menu = owners_at(&shown, None);
    let at = menu.iter().position(|o| *o == MenuOwner::Entry(key));
    let next = at.and_then(|at| {
        let after = menu.iter().skip(at + 1).find(row);
        after.or_else(|| menu.iter().take(at).rfind(row)).cloned()
    });
    edit(weak, cx, |s, kind| {
        let name = menu_layout::submenu_name(&s.menu_layout, key).unwrap_or_default();
        take_apart(s, kind, key);
        Some(t!("menuorder.group_apart_done", name = name).into_owned())
    });
    if let Some(owner) = first.or(next) {
        focus_row(weak, &owner_key(&owner), window, cx);
    }
}

/// F2 or "Rename": the name of the group `key` becomes a field in its row, all of it selected.
/// Enter, or going elsewhere, keeps what is typed; Esc, or nothing typed, keeps the name. `new`:
/// the group was just added.
pub(super) fn name(
    weak: &WeakEntity<SettingsPanel>,
    key: &'static str,
    new: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let settings = &SettingsStore::global(cx).read(cx).settings;
    let Some(now) = menu_layout::submenu_name(&settings.menu_layout, key) else {
        return;
    };
    let first = new && own(&shown_now(weak, cx)).count() == 1;
    let _ = weak.update(cx, |panel, cx| {
        let field = |cx: &mut Context<TextInput>| {
            let hint = t!("menuorder.group_name").into_owned();
            TextInput::new(hint, cx).key_stop()
        };
        let (input, events) = rename_box(field, now, window, cx, |panel, end, window, cx| {
            // Whether to keep the name, and whether to take the keyboard back to the row.
            let how = match end {
                RenameEnd::Enter => (true, true),
                RenameEnd::Escape => (false, true),
                RenameEnd::Blur => (true, false),
            };
            named(panel, how, window, cx);
        });
        let focus = input.focus_handle(cx);
        if let Some(editor) = panel.menu_editor.as_mut() {
            editor.naming = Some(Naming {
                key,
                input,
                new: Cell::new(new),
                first,
                _events: events,
            });
            if new {
                window.focus(&focus, cx);
            } else {
                crate::keynav::focus(&focus, window, cx);
            }
        }
        cx.notify();
    });
}

/// The name being typed is done: `keep` it unless it is empty, and take the keyboard `back` to the
/// group's row.
fn named(
    panel: &mut SettingsPanel,
    (keep, back): (bool, bool),
    window: &mut Window,
    cx: &mut Context<SettingsPanel>,
) {
    let Some(naming) = panel.menu_editor.as_mut().and_then(|e| e.naming.take()) else {
        return;
    };
    let (key, first) = (naming.key, naming.first);
    let typed = naming.input.read(cx).committed_text().trim().to_owned();
    let weak = cx.entity().downgrade();
    cx.notify();
    // Once the page is free: the change is made to the page's own state too.
    window.defer(cx, move |window, cx| {
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let was = menu_layout::submenu_name(&settings.menu_layout, key);
        if keep && !typed.is_empty() && was.is_some_and(|was| was != typed) {
            edit(&weak, cx, |s, kind| {
                rename(s, kind, key, &typed);
                None
            });
        }
        if back {
            focus_group(&weak, key, window, cx);
        }
        if first {
            say(&weak, t!("menuorder.group_keys").into_owned(), cx);
        }
    });
}

/// "Add group", beside "Add separator".
pub(super) fn add_button(weak: &WeakEntity<SettingsPanel>) -> Button {
    let weak = weak.clone();
    Button::new(
        "menu-editor-add-group",
        t!("menuorder.add_group").into_owned(),
    )
    .variant(ButtonVariant::Quiet)
    .icon(super::Icon::Plus)
    .key_stop()
    .on_click(move |_: &ClickEvent, window, cx: &mut App| add_new(&weak, window, cx))
}

/// The row of a group while its name is typed.
pub(super) fn naming_row(naming: &Naming, window: &Window, cx: &App) -> AnyElement {
    div()
        .id("menu-editor-group-name")
        .debug_selector(|| "menu-editor-group-name".to_owned())
        .h(row_h())
        .mx(theme::menu_inset())
        .flex()
        .items_center()
        .child(crate::components::field(&naming.input, window, cx).w_full())
        .into_any_element()
}

/// Why the group `key`, with `inside` in it, has no rows.
fn nothing_in(key: &str, inside: &Inside) -> String {
    let text = match (key == MORE, inside.elsewhere) {
        (true, true) => t!("menuorder.more_empty"),
        (true, false) => t!("menuorder.more_unknown"),
        (false, true) => t!("menuorder.group_elsewhere"),
        (false, false) => t!("menuorder.group_empty"),
    };
    text.into_owned()
}

/// How far below the menu's top the row at `at` of `rows` is, under the icon row, which is `icons`
/// tall (zero without one).
pub(super) fn top_of(rows: &[&Shown], at: usize, icons: Pixels) -> Pixels {
    rows.iter().take(at).fold(icons, |top, row| {
        top + match row {
            Shown::Line(_) => theme::s_4() * 2. + px(1.),
            Shown::Row(_) | Shown::Icons(_) => row_h(),
        }
    })
}

/// The place beside the menu for the open group; empty while none is, so that the menu and the box
/// don't move under the pointer that closes and opens one.
pub(super) fn column() -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .flex_basis(crate::theme::scaled_px(204.))
        .flex_grow(1.)
        .min_w_0()
        .max_w(super::menu_w())
        // As a real submenu lies on its menu's edge.
        .ml(px(-3.))
}

/// The open group `key`, beside its row, `top` below the menu's own top, or as far up as it has to
/// be to end with the menu; under it, what can be done with it.
pub(super) fn panel(
    editor: &Editor,
    (key, row, top): (&'static str, &ShownRow, Pixels),
    drag: Drag<'_>,
    keys: &Roving,
    weak: &WeakEntity<SettingsPanel>,
    (window, cx): (&Window, &mut Context<SettingsPanel>),
) -> AnyElement {
    let nothing = Inside::default();
    let inside = of_row(row).map_or(&nothing, |(_, inside)| inside);
    let rows: Vec<&Shown> = inside.rows.iter().collect();
    let empty = rows.is_empty();
    let level = Some(key);
    let children = super::list_rows(editor, &rows, level, drag, keys, weak, (window, cx));
    let refused = editor
        .dragging
        .as_ref()
        .filter(|_| drag.on)
        .is_some_and(|row| {
            let over = editor.over_group || editor.held.as_ref().is_some_and(|h| h.key == key);
            over && key != MORE && !fits(&row.owner, level)
        });
    let note = |text: String, selector: &'static str| {
        div()
            .debug_selector(move || selector.to_owned())
            .px(theme::s_12())
            .py(theme::s_8())
            .map(theme::type_detail)
            .child(text)
    };
    let more = key == MORE;
    let into = drag.target == Some(Target::Row(level, 0)) && empty
        || more && drag.target == Some(Target::Into(key));
    let over = weak.clone();
    let list = div()
        .id("menu-editor-group")
        .debug_selector(|| "menu-editor-group".to_owned())
        .a11y(Role::List, row.label.clone())
        .aria_size_of_set(keys.stops.len())
        .w_full()
        .flex_none()
        .map(super::menu_look)
        .children(children)
        .when(into, |d| d.bg(theme::signal_wash()))
        .when(empty, |d| {
            d.child(note(nothing_in(key, inside), "menu-editor-group-empty"))
        })
        // Why it isn't taken, as the box of hidden entries says it.
        .when(refused, |d| {
            d.child(note(
                t!("menuorder.main_only").into_owned(),
                "menu-editor-main-only",
            ))
        })
        .on_drag_move(move |e: &DragMoveEvent<DraggedRow>, _, cx| {
            let inside = e.bounds.contains(&e.event.position);
            over_open(&over, inside, cx);
            if inside && more {
                let fits = takes(key, e.drag(cx));
                aim(&over, fits.then_some(Target::Into(key)), cx);
            } else if inside && empty {
                let fits = goes_in(&e.drag(cx).owner);
                aim(&over, fits.then_some(Target::Row(level, 0)), cx);
            }
        });
    let list = take_drops(list, level, weak);
    column()
        // The room above it, given up where the group is too long to begin beside its row.
        .child(div().flex_basis(px(0.)).flex_grow(1.).max_h(top))
        .child(list)
        .when(!more, |d| d.child(tools(editor, key, row, weak)))
        .into_any_element()
}

/// Under the open group `key` of the user's own: its name to change, and taking it apart.
fn tools(
    editor: &Editor,
    key: &'static str,
    row: &ShownRow,
    weak: &WeakEntity<SettingsPanel>,
) -> impl IntoElement {
    let button = |id: &'static str, label: String| {
        Button::new(id, label)
            .variant(ButtonVariant::Quiet)
            .key_stop()
    };
    let (renames, parts) = (weak.clone(), weak.clone());
    let new = editor.naming.as_ref().is_some_and(|n| n.new.take());
    let show = gpui::canvas(
        |bounds, window, _| crate::keynav::show(bounds, window),
        |_, (), _, _| {},
    );
    div()
        .id("menu-editor-group-tools")
        .debug_selector(|| "menu-editor-group-tools".to_owned())
        .relative()
        .when(new, |d| d.child(show.absolute().size_full()))
        .a11y(Role::Group, row.label.clone())
        .flex_none()
        .pt(theme::s_4())
        .flex()
        .flex_wrap()
        .gap(theme::s_4())
        .child(
            button("menu-editor-group-rename", t!("menu.rename").into_owned())
                .on_click(move |_: &ClickEvent, window, cx| name(&renames, key, false, window, cx)),
        )
        .child(
            button(
                "menu-editor-group-apart",
                t!("menuorder.group_apart").into_owned(),
            )
            .on_click(move |_: &ClickEvent, window, cx| ungroup(&parts, key, window, cx)),
        )
}

/// The name screen readers have for the row of a group: that it is one, and how much is in it here.
/// "More options" is told as in the menu.
pub(super) fn row_text(row: &ShownRow, inside: &Inside) -> SharedString {
    if matches!(row.owner, Some(MenuOwner::Entry(MORE))) {
        return row.label.clone();
    }
    let is_row = |shown: &&Shown| matches!(shown, Shown::Row(_));
    let count = arke_core::format::format_count(inside.rows.iter().filter(is_row).count());
    t!("menuorder.group_row", name = row.label, count = count)
        .into_owned()
        .into()
}
