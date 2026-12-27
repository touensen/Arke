// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The menus Settings › Context menu › Customize menu order draws, one for each kind of menu
//! (#1431): every row that kind can have, named as the real menus name them, put in the layout's
//! order the way the real ones are (`as_set`), with the pinned commands in their spots. So the
//! page shows what a right click shows, and each row says what moves when it is dragged.

use std::borrow::Cow;
use std::sync::Arc;

use gpui::{RenderImage, SharedString};
use rust_i18n::t;

use super::access::own_access;
use super::build::{
    add_cloud_items, add_custom_rows, archive_menu, buttons_as_rows, command_entry, file_pin_label,
    hide_entries, more_options, order_slot, pin_label, remote_menu,
};
use super::open_with::open_with_submenu;
use super::submenus::folded;
use super::tags::{is_tags, tags_submenu};
use super::{KEYED, MenuCommand, MenuEntry, MenuItem, action, decorate, item, lab, lab_with};
use crate::assets::Icon;
use crate::custom_commands::CustomCommand;
use crate::menu_layout::{self, Place, Plan, Put, Slot, Submenu, Token};
use crate::settings::Settings;
use crate::shell::Access;

/// What a name of a file stands for in a sample's row.
const NAME: &str = "…";
/// The archive a sample's "Compress" makes.
const ZIP: &str = "….zip";

/// The kinds of menu Settings shows the order for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuKind {
    File,
    Folder,
    Background,
    Several,
    Archive,
    Remote,
    Search,
    Side,
}

impl MenuKind {
    pub(crate) const ALL: [Self; 8] = [
        Self::File,
        Self::Folder,
        Self::Background,
        Self::Several,
        Self::Archive,
        Self::Remote,
        Self::Search,
        Self::Side,
    ];

    /// When this menu opens, as Settings' choice says it.
    pub(crate) fn sentence(self) -> Cow<'static, str> {
        match self {
            Self::File => t!("menuorder.kind_file"),
            Self::Folder => t!("menuorder.kind_folder"),
            Self::Background => t!("menuorder.kind_background"),
            Self::Several => t!("menuorder.kind_several"),
            Self::Archive => t!("menuorder.kind_archive"),
            Self::Remote => t!("menuorder.kind_remote"),
            Self::Search => t!("menuorder.kind_search"),
            Self::Side => t!("menuorder.kind_side"),
        }
    }

    /// Whether the other programs' items known of menus of `kind` (`menu_rows.rs`) are this
    /// menu's.
    fn has_items_of(self, kind: &str) -> bool {
        let mut parts = kind.split('|');
        let base = parts.next().unwrap_or_default();
        let marks: Vec<&str> = parts.collect();
        if marks.contains(&"shift") {
            return false;
        }
        let several = marks.contains(&"several");
        let place = marks.contains(&"place");
        let file = base.starts_with('.') || base == "*";
        match self {
            Self::File | Self::Search => file && !several && !place,
            Self::Several => several && !place,
            Self::Folder => base == "Directory" && !several && !place,
            Self::Background => base == r"Directory\Background",
            Self::Side => place,
            Self::Archive | Self::Remote => false,
        }
    }

    /// Every row this kind of menu can have, as built.
    pub(super) fn built(self) -> Vec<MenuEntry> {
        match self {
            Self::File => file(false),
            Self::Folder => folder(),
            Self::Background => background(),
            Self::Several => several(),
            // Of the items in it, as a right click on one opens; its empty space has the rows of
            // a folder's.
            Self::Archive => archive_menu(file(false), false),
            Self::Remote => remote_menu(file(false)),
            Self::Search => file(true),
            Self::Side => side(),
        }
    }

    /// [`Self::built`], with the user's commands `own` that this kind of menu can have.
    fn built_with(self, own: &[CustomCommand]) -> Vec<MenuEntry> {
        let mut rows = self.built();
        let shown = own.iter().filter(|command| match self {
            Self::File | Self::Search => command.files,
            Self::Folder => command.folders,
            Self::Side => command.folders || command.files,
            Self::Background => command.background,
            Self::Several => {
                (command.files || command.folders)
                    && !command.parsed().is_ok_and(|line| line.takes_one())
            }
            Self::Archive | Self::Remote => false,
        });
        let shown = shown.map(|c| (c.key(), c.name.clone())).collect();
        add_custom_rows(&mut rows, shown, KEYED);
        rows
    }
}

/// What moves when a row is dragged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Owner {
    /// One of Arke's entries (`menu_layout::ENTRIES`).
    Entry(&'static str),
    /// A command of another program pinned to the menu, by pin key.
    Pin(String),
    /// A line, by its place in the layout.
    Line(usize),
    /// An item of another program, not pinned, by what it says: placed, it is pinned.
    Item(String),
}

/// A row of a menu as Settings draws it.
pub(crate) struct ShownRow {
    pub(crate) label: SharedString,
    pub(crate) access: Option<Access>,
    pub(crate) glyph: Option<Icon>,
    pub(crate) image: Option<Arc<RenderImage>>,
    pub(crate) shortcut: Option<&'static str>,
    /// The command whose key the row shows as it is when Settings draws it (`menu::command_id`),
    /// which `shortcut` doesn't hold.
    pub(crate) key_of: Option<&'static str>,
    pub(crate) submenu: bool,
    pub(crate) enabled: bool,
    /// What moves with it; `None` for a row that goes with none (it can't be dragged).
    pub(crate) owner: Option<Owner>,
    /// What is in it, when it is a submenu of the user's own (`menu_layout::Token::Submenu`), or
    /// "More options".
    pub(crate) inside: Option<Inside>,
}

/// What a submenu of the user's own has in it. The menu itself shows the submenu only when it has
/// a row; here it is always there, so that something can be put into it. In "More options": the
/// other programs' items as they were the last time, those pinned or turned off left out.
#[derive(Default)]
pub(crate) struct Inside {
    pub(crate) rows: Vec<Shown>,
    /// It has something in other menus, or something that is turned off; in "More options", pinned.
    pub(crate) elsewhere: bool,
}

/// A button of the icon row as Settings draws it.
pub(crate) struct ShownButton {
    pub(crate) label: SharedString,
    pub(crate) glyph: Option<Icon>,
    pub(crate) image: Option<Arc<RenderImage>>,
    /// Its name is under it, as for every button of the row or for none ([`Plan::names_buttons`]).
    pub(crate) named: bool,
    /// What moves with it: an entry or a pinned command.
    pub(crate) owner: Owner,
}

/// A place of a menu as Settings draws it.
pub(crate) enum Shown {
    Row(ShownRow),
    /// A line, and the line of the layout it is.
    Line(Option<Owner>),
    Icons(Vec<ShownButton>),
}

/// The layout that draws the menu of `kind` as it is built, with the user's commands `own` and
/// the commands `pinned`: where the first change made to it starts from.
pub(crate) fn built_layout(kind: MenuKind, own: &[CustomCommand], pinned: &[String]) -> Vec<Token> {
    let keys = crate::custom_commands::keys(own);
    menu_layout::of_menu(kind.built_with(own).iter().map(order_slot), &keys, pinned)
}

/// The menu of `kind` as the settings `settings` make it: the rows turned off left out (they are
/// in Settings' box), the icon row first, as the menu opening down from the pointer has it.
pub(crate) fn sample(kind: MenuKind, settings: &Settings) -> Vec<Shown> {
    let pinned = &settings.menu_pinned;
    let own = crate::custom_commands::keys(&settings.commands);
    let plan = menu_layout::plan(&settings.menu_layout, &own, pinned);
    let mut built = kind.built_with(&settings.commands);
    if !settings.tags_on {
        built.retain(|entry| !is_tags(entry));
    }
    let layout = if plan.is_some() {
        menu_layout::resolve(&settings.menu_layout, &own, pinned)
    } else {
        menu_layout::of_menu(built.iter().map(order_slot), &own, pinned)
    };
    let mut entries = match &plan {
        Some(plan) => {
            let rows = buttons_as_rows(built, plan, None);
            menu_layout::arrange(rows, plan, order_slot, || MenuEntry::Separator, folded)
        }
        None => built,
    };
    entries = hide_entries(entries, &settings.menu_hidden);
    decorate(&mut entries);
    // The places the rows have in the layout, as built too: what a drag moves.
    let own_plan = Plan::of(&layout);
    let places: &Plan = plan.as_deref().unwrap_or(&own_plan);
    let named = places.names_buttons(&settings.menu_hidden);
    let mut icons = take_buttons(&mut entries, places, named);
    let more = entries
        .iter()
        .position(|e| matches!(e, MenuEntry::Submenu { shell: true, .. }));
    // Other programs' items in the box, pinned ones too, which keep their place in the layout.
    let hidden = settings.menu_hidden.iter();
    let hidden: Vec<&str> = hidden.filter_map(|h| menu_layout::item_of(h)).collect();
    let mut others = if more.is_some() {
        others_items(kind, pinned, &hidden)
    } else {
        Inside::default()
    };
    // The pinned commands, in the menu itself and in each of the user's submenus. A menu without
    // "More options" has none.
    let mut top: Vec<(Place, ShownRow)> = Vec::new();
    let mut inside: Vec<Vec<(Place, ShownRow)>> =
        places.submenus().iter().map(|_| Vec::new()).collect();
    let has = |(key, _): &&(String, Place)| more.is_some() && !hidden.contains(&key.as_str());
    for (key, place) in places.pins().iter().filter(has) {
        let level = match place.inside {
            Some(ix) => &mut inside[usize::from(ix)],
            None => &mut top,
        };
        level.push((*place, pinned_row(key)));
    }
    // Those in the icon row, as the menu has them (`ContextMenu::sync_pin_buttons`).
    let end = more.and_then(|_| places.place("more_options"));
    let is_there = |(_, key): &(usize, &str)| more.is_some() && !hidden.contains(key);
    for (at, key) in places.icon_pins().filter(is_there) {
        let row = pinned_row(key);
        if row.submenu {
            top.extend(end.map(|end| (end, row)));
        } else {
            icons.push((at, pin_button(key, row, named)));
        }
    }
    // The submenus, those with nothing in this menu too.
    let mut submenus: Vec<(&'static str, Inside)> = Vec::new();
    for (submenu, added) in places.submenus().iter().zip(inside) {
        if settings.menu_hidden.iter().any(|key| key == submenu.key) {
            continue;
        }
        let row = (entries.iter_mut()).find(|entry| entry.own_submenu() == Some(submenu.key));
        let own = if let Some(MenuEntry::Submenu { children, .. }) = row {
            std::mem::take(children)
        } else {
            top.push((submenu.place, submenu_row(submenu)));
            Vec::new()
        };
        submenus.push((
            submenu.key,
            inside_of(submenu, own, added, (places, &layout)),
        ));
    }
    top.sort_by_key(|(place, _)| place.at);
    let below = entries.split_off(more.unwrap_or(entries.len()));
    let mut shown = level(entries, end, top, places);
    let mut rows = level(below, None, Vec::new(), places);
    if settings.expand_more_options && !others.rows.is_empty() {
        // The other programs' items in the place of "More options", as in the menu.
        let items = std::mem::take(&mut others.rows);
        rows.splice(0..1, items.into_iter().map(|row| (row, end)));
    }
    shown.append(&mut rows);
    // The line above the icon row is drawn with the icon row, on top.
    while matches!(shown.last(), Some((Shown::Line(_), _))) {
        shown.pop();
    }
    name_lines(&mut shown, &layout, None);
    for (shown, _) in &mut shown {
        if let Shown::Row(row) = shown
            && let Some(Owner::Entry(key)) = row.owner
        {
            if let Some(at) = submenus.iter().position(|(of, _)| *of == key) {
                row.inside = Some(submenus.swap_remove(at).1);
            } else if key == "more_options" {
                row.inside = Some(std::mem::take(&mut others));
            }
        }
    }
    let rows = shown.into_iter().map(|(shown, _)| shown);
    icon_row(icons).into_iter().chain(rows).collect()
}

/// The other programs' items of a menu of `kind` as last seen, those pinned or hidden left out.
fn others_items(kind: MenuKind, pinned: &[String], hidden: &[&str]) -> Inside {
    let known = crate::menu_rows::known_items(|of| kind.has_items_of(of));
    let left = |row: &&crate::menu_rows::Row| {
        !pinned.contains(&row.text) && !hidden.contains(&row.text.as_str())
    };
    let rows = known.iter().filter(left);
    Inside {
        rows: rows.map(|row| Shown::Row(item_row(row))).collect(),
        elsewhere: !known.is_empty(),
    }
}

/// Takes the icon row out of `entries`: its buttons, each with its place in it.
fn take_buttons(
    entries: &mut Vec<MenuEntry>,
    places: &Plan,
    named: bool,
) -> Vec<(usize, ShownButton)> {
    let mut icons = Vec::new();
    entries.retain(|entry| {
        let MenuEntry::Actions(buttons) = entry else {
            return true;
        };
        icons.extend(buttons.iter().filter_map(|item| {
            let key = command_entry(item.command)?;
            Some((places.icon_at(key)?, button(item, key, named)))
        }));
        false
    });
    icons
}

/// The icon row with `buttons`, each with its place in it; `None` with none.
fn icon_row(mut buttons: Vec<(usize, ShownButton)>) -> Option<Shown> {
    buttons.sort_by_key(|(at, _)| *at);
    let buttons: Vec<ShownButton> = buttons.into_iter().map(|(_, button)| button).collect();
    (!buttons.is_empty()).then_some(Shown::Icons(buttons))
}

/// How many buttons the icon row has in the menu that has the most, the way `settings` have them:
/// one line holds so many (`render::icon_row_holds`).
pub(crate) fn most_buttons(settings: &Settings) -> usize {
    let count = |kind| {
        let mut shown = sample(kind, settings).into_iter();
        shown.find_map(|place| match place {
            Shown::Icons(buttons) => Some(buttons.len()),
            Shown::Row(_) | Shown::Line(_) => None,
        })
    };
    let counts = MenuKind::ALL.into_iter().filter_map(count);
    counts.max().unwrap_or(0)
}

/// What `submenu` has in it: its rows `own` with the pinned commands `added` among them.
fn inside_of(
    submenu: &Submenu,
    own: Vec<MenuEntry>,
    added: Vec<(Place, ShownRow)>,
    (plan, layout): (&Plan, &[Token]),
) -> Inside {
    let mut rows = level(own, None, added, plan);
    let begin = usize::from(submenu.place.at);
    name_lines(&mut rows, layout, Some(begin));
    let mut holds = (layout.iter().skip(begin + 1)).take_while(|token| **token != Token::End);
    Inside {
        elsewhere: rows.is_empty() && holds.any(|token| *token != Token::Line),
        rows: rows.into_iter().map(|(shown, _)| shown).collect(),
    }
}

/// The rows `entries` of one level as Settings draws them, with the ones `added`, each at its
/// place, among them, and the place of each; none for a line. `end`: what is below them.
fn level(
    entries: Vec<MenuEntry>,
    end: Option<Place>,
    added: Vec<(Place, ShownRow)>,
    plan: &Plan,
) -> Vec<(Shown, Option<Place>)> {
    let at = menu_layout::places(&entries, plan, order_slot);
    let (added_at, added): (Vec<Place>, Vec<ShownRow>) = added.into_iter().unzip();
    let mut added: Vec<Option<ShownRow>> = added.into_iter().map(Some).collect();
    let mut owner: Option<Owner> = None;
    let mut shown = Vec::with_capacity(entries.len() + added.len());
    for put in menu_layout::among(&at, end, &added_at) {
        match put {
            Put::Own(ix) if at[ix].is_none() => shown.push((Shown::Line(None), None)),
            Put::Own(ix) => {
                if let Slot::Entry(key) = order_slot(&entries[ix])
                    && plan.place(key).is_some()
                {
                    owner = Some(Owner::Entry(key));
                }
                let row = row_of(&entries[ix], owner.clone());
                shown.extend(row.map(|row| (Shown::Row(row), at[ix])));
            }
            Put::Added(ix) => {
                let row = added[ix].take();
                shown.extend(row.map(|row| (Shown::Row(row), Some(added_at[ix]))));
            }
            Put::Line => shown.push((Shown::Line(None), None)),
        }
    }
    shown
}

/// Each line of `shown`: the last line of `layout` between the rows around it, in the submenu that
/// begins at `level`, or the menu itself.
fn name_lines(shown: &mut [(Shown, Option<Place>)], layout: &[Token], level: Option<usize>) {
    let mut ix = 0;
    while ix < shown.len() {
        if matches!(shown[ix].0, Shown::Line(_)) {
            let above = shown[..ix].iter().rev().find_map(|(_, place)| *place);
            let below = shown[ix + 1..].iter().find_map(|(_, place)| *place);
            if let (Some(above), Some(below)) = (above, below) {
                let line = (usize::from(above.at) + 1..usize::from(below.at).min(layout.len()))
                    .rev()
                    .filter(|&at| layout[at] == Token::Line)
                    .find(|&at| menu_layout::submenu_of(layout, at) == level);
                shown[ix].0 = Shown::Line(line.map(Owner::Line));
            }
        }
        ix += 1;
    }
}

/// `entry` as Settings draws it; `None` for what is no row.
fn row_of(entry: &MenuEntry, owner: Option<Owner>) -> Option<ShownRow> {
    match entry {
        MenuEntry::Item(item) => Some(ShownRow {
            label: item.label.clone(),
            access: item.access,
            glyph: item.glyph,
            image: item.icon.as_ref().map(crate::media::MenuIcon::shown),
            shortcut: item.shortcut.filter(|_| item.shortcut != KEYED),
            // The rows that show their command's key, and the buttons that became rows.
            key_of: (item.shortcut == KEYED || is_built_button(item.command))
                .then(|| super::command_id(item.command))
                .flatten(),
            submenu: false,
            enabled: item.enabled,
            owner,
            inside: None,
        }),
        MenuEntry::Submenu {
            label,
            access,
            enabled,
            glyph,
            ..
        } => Some(ShownRow {
            label: label.clone(),
            access: *access,
            glyph: *glyph,
            image: None,
            shortcut: None,
            key_of: None,
            submenu: true,
            enabled: *enabled,
            owner,
            inside: None,
        }),
        MenuEntry::Actions(_) | MenuEntry::Separator => None,
    }
}

/// The row of one of the user's submenus.
fn submenu_row(submenu: &Submenu) -> ShownRow {
    ShownRow {
        label: submenu.name.clone().into(),
        access: None,
        glyph: None,
        image: None,
        shortcut: None,
        key_of: None,
        submenu: true,
        enabled: true,
        owner: Some(Owner::Entry(submenu.key)),
        inside: None,
    }
}

/// A pinned command's row, as the menu draws it ahead of its source: the last part of its key,
/// with the icon it last had.
fn pinned_row(key: &str) -> ShownRow {
    let label = key.rsplit(" › ").next().unwrap_or(key).trim().to_owned();
    // Just pinned, it has the icon it had as an item.
    let icon = crate::menu_pin_looks::icon(key).or_else(|| crate::menu_rows::icon(key));
    ShownRow {
        label: label.into(),
        access: None,
        glyph: None,
        image: icon.map(|icon| icon.shown()),
        shortcut: None,
        key_of: None,
        submenu: super::pin_is_submenu(key),
        enabled: true,
        owner: Some(Owner::Pin(key.to_owned())),
        inside: None,
    }
}

/// An item of another program as it was the last time.
fn item_row(row: &crate::menu_rows::Row) -> ShownRow {
    ShownRow {
        label: row.text.clone().into(),
        access: row.access,
        glyph: None,
        image: row.icon.as_ref().map(crate::media::MenuIcon::shown),
        shortcut: None,
        key_of: None,
        submenu: row.submenu,
        enabled: true,
        owner: Some(Owner::Item(row.text.clone())),
        inside: None,
    }
}

/// Whether `command` is a button of the icon row as built.
fn is_built_button(command: MenuCommand) -> bool {
    command_entry(command).is_some_and(|key| menu_layout::BUTTONS.contains(&key))
}

/// The icon row's button of the entry `key`.
fn button(item: &MenuItem, key: &'static str, named: bool) -> ShownButton {
    ShownButton {
        label: item.label.clone(),
        glyph: item.glyph,
        image: item.icon.as_ref().map(crate::media::MenuIcon::shown),
        named,
        owner: Owner::Entry(key),
    }
}

/// The icon row's button of the pinned command `key`, which is `row` otherwise.
fn pin_button(key: &str, row: ShownRow, named: bool) -> ShownButton {
    ShownButton {
        label: row.label,
        glyph: row.image.is_none().then_some(Icon::OpenWith),
        image: row.image,
        named,
        owner: Owner::Pin(key.to_owned()),
    }
}

/// The icon row as built.
fn buttons(rename: bool) -> MenuEntry {
    use MenuCommand as C;
    MenuEntry::Actions(vec![
        action(lab("cut", t!("menu.cut")), C::Cut, true),
        action(lab("copy", t!("menu.copy")), C::Copy, true),
        action(lab("rename", t!("menu.rename")), C::Rename, rename),
        action(lab("delete", t!("menu.delete")), C::Delete, true),
    ])
}

/// A submenu of Arke's own, as `key` of the layout, empty: Settings doesn't open it.
fn submenu(
    name: &'static str,
    label: Cow<'static, str>,
    glyph: Option<Icon>,
    key: &'static str,
) -> MenuEntry {
    let access = own_access(name, &label, None);
    MenuEntry::Submenu {
        label: label.into(),
        access,
        enabled: true,
        icon: None,
        glyph,
        children: Vec::new(),
        shell: false,
        lazy: None,
        key: Some(key),
        pin: None,
    }
}

/// The rows "Extract to" and "Extract here" of one archive.
fn extract_rows() -> [MenuEntry; 2] {
    use MenuCommand as C;
    [
        item(
            lab_with("extract_to", t!("menu.extract_to", name = NAME), NAME),
            None,
            C::ExtractToFolder,
        ),
        item(
            lab("extract_here", t!("menu.extract_here")),
            None,
            C::ExtractHere,
        ),
    ]
}

/// "Compress" and "Move to new folder", and the rows of a split view.
fn moving_rows() -> [MenuEntry; 7] {
    use MenuCommand as C;
    [
        item(
            lab_with("compress", t!("menu.compress", name = ZIP), ZIP),
            None,
            C::Compress,
        ),
        item(
            lab("move_new", t!("menu.move_to_new_folder")),
            None,
            C::MoveToNewFolder,
        ),
        MenuEntry::Separator,
        item(t!("menu.copy_to_other_pane"), KEYED, C::CopyToPeer),
        item(t!("menu.move_to_other_pane"), KEYED, C::MoveToPeer),
        item(t!("menu.extract_to_other_pane"), None, C::ExtractToPeer),
        item(t!("menu.compress_to_other_pane"), None, C::CompressToPeer),
    ]
}

/// The rows every menu of items ends with: the shelf, the paths, File Explorer, Properties, "More
/// options" and the icon row.
fn closing_rows(rows: &mut Vec<MenuEntry>, rename: bool) {
    use MenuCommand as C;
    rows.extend([
        tags_submenu(Vec::new(), true),
        item(lab("shelf", t!("menu.add_to_shelf")), KEYED, C::AddToShelf),
        item(lab("copy_path", t!("menu.copy_path")), None, C::CopyPath),
        item(
            lab("copy_rel", t!("menu.copy_relative_path")),
            None,
            C::CopyRelativePath,
        ),
        item(
            lab("reveal", super::reveal_in_file_manager_label()),
            None,
            C::RevealInExplorer,
        ),
        item(lab("props", t!("menu.properties")), KEYED, C::Properties),
        MenuEntry::Separator,
        more_options(),
        MenuEntry::Separator,
        buttons(rename),
    ]);
    add_cloud_items(rows, false);
}

/// One file's menu (`search`: a search result's), every row it can have.
fn file(search: bool) -> Vec<MenuEntry> {
    use MenuCommand as C;
    let mut rows = vec![
        item(lab("open", t!("menu.open")), Some("Enter"), C::Open),
        item(t!("menu.open_as_folder"), None, C::OpenAsFolder),
        MenuEntry::Separator,
    ];
    rows.extend(extract_rows());
    rows.extend([
        MenuEntry::Separator,
        item(
            lab("set_bg", t!("menu.set_background")),
            None,
            C::SetBackground,
        ),
        MenuEntry::Separator,
        item(
            lab("import", t!("menu.import_settings")),
            None,
            C::ImportSettings,
        ),
        MenuEntry::Separator,
    ]);
    if search {
        rows.extend([
            item(t!("menu.copy_to_other_pane"), KEYED, C::CopyToPeer),
            item(t!("menu.move_to_other_pane"), KEYED, C::MoveToPeer),
            MenuEntry::Separator,
            item(
                lab("link", t!("menu.go_to_link_target")),
                None,
                C::GoToLinkTarget,
            ),
            item(t!("menu.open_file_location"), None, C::OpenHitLocation),
            item(
                t!("menu.open_file_location_new_tab"),
                None,
                C::OpenHitLocationInNewTab,
            ),
        ]);
    } else {
        rows.extend(moving_rows());
        rows.extend([
            MenuEntry::Separator,
            item(
                lab("link", t!("menu.go_to_link_target")),
                None,
                C::GoToLinkTarget,
            ),
            item(
                lab("file_location", t!("menu.open_file_location")),
                None,
                C::OpenFileLocation,
            ),
        ]);
    }
    rows.push(open_with_submenu(&[]));
    rows.push(item(file_pin_label(false), None, C::TogglePin));
    closing_rows(&mut rows, !search);
    rows
}

/// One folder's menu, every row it can have.
fn folder() -> Vec<MenuEntry> {
    use MenuCommand as C;
    let mut rows = vec![
        item(lab("open", t!("menu.open")), Some("Enter"), C::Open),
        item(
            lab("open_tab", t!("menu.open_in_new_tab")),
            KEYED,
            C::OpenInNewTab,
        ),
        MenuEntry::Separator,
        item(
            lab("new_folder", t!("menu.new_folder")),
            None,
            C::NewFolderIn,
        ),
        submenu("new", t!("menu.new"), Some(Icon::Plus), "new"),
        item(
            lab("search_folder", t!("menu.search_in_folder")),
            None,
            C::SearchInFolder,
        ),
        MenuEntry::Separator,
        item(pin_label(false), None, C::TogglePin),
        item(t!("sidebar.search_network"), None, C::ToggleSearchNetwork),
        item(
            lab("terminal", t!("menu.open_terminal")),
            None,
            C::OpenTerminal,
        ),
        MenuEntry::Separator,
    ];
    rows.extend(moving_rows());
    rows.extend([
        MenuEntry::Separator,
        item(
            lab("new_window", t!("menu.open_new_window")),
            None,
            C::OpenInNewWindow,
        ),
        item(t!("menu.open_in_split"), None, C::OpenInSplit),
        item(t!("menu.paste"), None, C::PasteInto),
        item(
            lab("link", t!("menu.go_to_link_target")),
            None,
            C::GoToLinkTarget,
        ),
    ]);
    closing_rows(&mut rows, true);
    rows
}

/// Several items' menu, every row it can have.
fn several() -> Vec<MenuEntry> {
    use MenuCommand as C;
    let mut rows = vec![
        item(lab("open", t!("menu.open")), Some("Enter"), C::Open),
        item(
            lab("open_tab", t!("menu.open_in_new_tab")),
            KEYED,
            C::OpenInNewTab,
        ),
        MenuEntry::Separator,
        item(
            lab("extract_each", t!("menu.extract_each")),
            None,
            C::ExtractToFolder,
        ),
        item(
            lab("extract_here", t!("menu.extract_here")),
            None,
            C::ExtractHere,
        ),
        MenuEntry::Separator,
    ];
    rows.extend(moving_rows());
    rows.extend([
        MenuEntry::Separator,
        item(
            lab("new_window", t!("menu.open_new_window")),
            None,
            C::OpenInNewWindow,
        ),
    ]);
    closing_rows(&mut rows, true);
    rows
}

/// A folder's empty space, every row it can have.
fn background() -> Vec<MenuEntry> {
    use MenuCommand as C;
    vec![
        submenu("new", t!("menu.new"), Some(Icon::Plus), "new"),
        item(lab("paste", t!("menu.paste")), KEYED, C::Paste),
        item(
            lab("paste_shortcut", t!("menu.paste_shortcut")),
            KEYED,
            C::PasteShortcut,
        ),
        item(lab("undo", t!("menu.undo")), KEYED, C::Undo),
        MenuEntry::Separator,
        submenu("view", t!("menu.view"), None, "view"),
        submenu("sort_by", t!("settings.sort_by"), Some(Icon::Sort), "view"),
        item(lab("refresh", t!("menu.refresh")), KEYED, C::Refresh),
        MenuEntry::Separator,
        item(lab("copy_path", t!("menu.copy_path")), None, C::CopyPath),
        item(
            lab("open_explorer", super::open_in_file_manager_label()),
            None,
            C::RevealInExplorer,
        ),
        item(
            lab("terminal", t!("menu.open_terminal")),
            None,
            C::OpenTerminal,
        ),
        MenuEntry::Separator,
        item(pin_label(false), None, C::TogglePin),
        item(lab("props", t!("menu.properties")), KEYED, C::Properties),
        MenuEntry::Separator,
        more_options(),
    ]
}

/// A folder's or a drive's menu in the sidebar or on Home (`Workspace::folder_menu`): the window's
/// own rows follow Arke's, a drive's in a group of their own.
fn side() -> Vec<MenuEntry> {
    use MenuCommand as C;
    vec![
        item(
            lab("open_tab", t!("menu.open_in_new_tab")),
            None,
            C::OpenInNewTab,
        ),
        item(
            lab("new_window", t!("menu.open_new_window")),
            None,
            C::OpenInNewWindow,
        ),
        item(t!("menu.open_in_split"), None, C::OpenInSplit),
        MenuEntry::Separator,
        item(pin_label(false), None, C::TogglePin),
        // The window's own rows, each an entry of its own (`sidebar/menu.rs`, `place_entry`), in the
        // groups a place's menu has them: the favorites' rows, then a drive's or a network
        // place's, which the layout this menu starts from must have apart, as built.
        side_row(t!("sidebar.move_to_list"), "move_place"),
        submenu(
            "move_group",
            t!("sidebar.move_to_group"),
            Some(Icon::Folder),
            "move_group",
        ),
        side_row(t!("menu.rename"), "rename_place"),
        side_row(t!("sidebar.hide_place"), "hide_place"),
        MenuEntry::Separator,
        side_row(t!("sidebar.disconnect_drive"), "disconnect"),
        side_row(t!("sidebar.eject"), "eject"),
        side_row(t!("menu.format_drive"), "format"),
        side_row(t!("menu.disk_cleanup"), "cleanup"),
        item(t!("sidebar.search_network"), None, C::ToggleSearchNetwork),
        side_row(t!("sidebar.forget_share"), "forget"),
        side_row(t!("sidebar.require_secure"), "secure"),
        MenuEntry::Separator,
        item(
            lab("terminal", t!("menu.open_terminal")),
            None,
            C::OpenTerminal,
        ),
        item(
            lab("open_explorer", super::open_in_file_manager_label()),
            None,
            C::RevealInExplorer,
        ),
        item(t!("menu.paste"), None, C::PasteInto),
        item(lab("copy_path", t!("menu.copy_path")), None, C::CopyPath),
        item(lab("props", t!("menu.properties")), KEYED, C::Properties),
        more_options(),
        MenuEntry::Separator,
        side_row(t!("menu.remove_recent"), "remove_recent"),
    ]
}

/// A row only a place's menu has, as the entry `key` (`MenuCommand::Side`). Which row of the
/// menu it is doesn't matter here: Settings doesn't run it.
fn side_row(label: Cow<'static, str>, key: &'static str) -> MenuEntry {
    item(label, None, MenuCommand::Side(0, Some(key)))
}

#[cfg(test)]
mod tests {
    use super::{
        MenuEntry, MenuKind, Owner, Shown, built_layout, folded, hide_entries, order_slot, sample,
    };
    use crate::menu_layout::{ENTRIES, Plan, Slot, arrange};
    use crate::settings::Settings;

    /// A menu's rows by name, "—" for a line.
    fn labels(entries: &[MenuEntry]) -> Vec<String> {
        let label = |entry: &MenuEntry| match entry {
            MenuEntry::Item(item) => item.label.to_string(),
            MenuEntry::Submenu { label, .. } => label.to_string(),
            MenuEntry::Actions(_) => "[]".to_owned(),
            MenuEntry::Separator => "—".to_owned(),
        };
        entries.iter().map(label).collect()
    }

    /// The menu of `kind` as built where it has none of the rows of the entries `gone`.
    fn without(kind: MenuKind, gone: [&str; 2]) -> Vec<MenuEntry> {
        let mut entry = None;
        let mut rows = kind.built();
        rows.retain(|row| {
            match order_slot(row) {
                Slot::Entry(key) => entry = Some(key),
                Slot::Line | Slot::Last => return true,
                Slot::Follow => {}
            }
            entry.is_none_or(|key| !gone.contains(&key))
        });
        hide_entries(rows, &[])
    }

    /// A menu that has only some of the rows its kind can have, as nearly every one is, comes out
    /// of the layout its kind starts from just as it is built, whichever one or two entries it
    /// hasn't: no line is left over, and none is lost.
    #[test]
    fn a_menu_without_some_entries_is_as_built() {
        for kind in MenuKind::ALL {
            let plan = Plan::of(&built_layout(kind, &[], &[]));
            for (ix, first) in ENTRIES.into_iter().enumerate() {
                for second in ENTRIES.into_iter().skip(ix) {
                    let gone = [first, second];
                    let built = without(kind, gone);
                    let names = labels(&built);
                    let line = || MenuEntry::Separator;
                    let arranged = arrange(built, &plan, order_slot, line, folded);
                    assert_eq!(labels(&arranged), names, "{kind:?} without {gone:?}");
                }
            }
        }
    }

    /// The owners of a sample's rows.
    fn owners(kind: MenuKind, settings: &Settings) -> Vec<Option<Owner>> {
        sample(kind, settings)
            .into_iter()
            .filter_map(|shown| match shown {
                Shown::Row(row) => Some(row.owner),
                Shown::Line(_) | Shown::Icons(_) => None,
            })
            .collect()
    }

    /// A black icon of another program's item or pinned command is drawn in the light text's color
    /// in the dark theme here too, as the menu draws it, and is the same picture every time.
    #[test]
    fn a_black_icon_is_light_in_the_dark_theme() {
        use crate::media::MenuIcon;
        use crate::menu_pin_looks::{picture, remember};
        let icon = MenuIcon::new(picture(1, 1, vec![0, 0, 0, 255], 16).unwrap());
        remember("Share", Some(&icon), false);
        let row = crate::menu_rows::Row {
            text: "Share".to_owned(),
            submenu: false,
            enabled: true,
            access: None,
            icon: Some(icon.clone()),
            apart: false,
        };
        let was = crate::theme::is_dark();
        for dark in [false, true] {
            crate::theme::set_dark(dark);
            for of in [super::item_row(&row), super::pinned_row("Share")] {
                let image = of.image.expect("its icon");
                assert_eq!(image.as_bytes(0).unwrap()[0] > 100, dark);
                assert_eq!(image, icon.shown());
            }
        }
        crate::theme::set_dark(was);
    }

    /// Every entry of the layout is in some kind of menu Settings shows, so each can be placed.
    #[test]
    fn every_entry_can_be_placed() {
        let settings = Settings::default();
        for key in ENTRIES {
            let found = MenuKind::ALL.iter().any(|&kind| {
                owners(kind, &settings).contains(&Some(Owner::Entry(key)))
                    || sample(kind, &settings).iter().any(|shown| {
                        matches!(shown, Shown::Icons(buttons)
                            if buttons.iter().any(|b| b.owner == Owner::Entry(key)))
                    })
            });
            assert!(found, "{key}");
        }
    }

    /// An entry can be a button of the icon row (#2350) where every menu has it as one row that runs
    /// at a click and has an icon: `can_be_button` says so of these, and only of them.
    #[test]
    fn single_commands_with_an_icon_can_be_buttons() {
        for key in ENTRIES {
            let mut fits = true;
            for kind in MenuKind::ALL {
                let mut rows = kind.built();
                super::decorate(&mut rows);
                let mut found = 0;
                for row in rows {
                    let items = match row {
                        MenuEntry::Actions(items) => items,
                        MenuEntry::Item(item) => vec![item],
                        // A submenu, which a click opens.
                        MenuEntry::Submenu { .. } => {
                            fits &= order_slot(&row) != Slot::Entry(key);
                            continue;
                        }
                        MenuEntry::Separator => continue,
                    };
                    for item in items {
                        if super::command_entry(item.command) == Some(key) {
                            found += 1;
                            fits &= item.glyph.is_some();
                        }
                    }
                }
                fits &= found <= 1;
            }
            assert_eq!(crate::menu_layout::can_be_button(key), fits, "{key}");
        }
    }

    /// What is in the icon row isn't a row too, in every kind of menu, those built without an icon
    /// row too, and what is below keeps its order (#2350).
    #[test]
    fn an_entry_in_the_icon_row_is_no_row() {
        let with = |added: &[&str]| {
            let layout = added.iter().chain(&crate::menu_layout::DEFAULT);
            Settings {
                menu_layout: layout.map(ToString::to_string).collect(),
                ..Settings::default()
            }
        };
        let settings = Settings {
            menu_pinned: vec!["Alpha".into()],
            ..with(&["icon:copy_path", "icon:pin:Alpha"])
        };
        for kind in MenuKind::ALL {
            let mut expected = owners(kind, &with(&[]));
            expected.retain(|o| *o != Some(Owner::Entry("copy_path")));
            assert_eq!(owners(kind, &settings), expected, "{kind:?}");
            let shown = sample(kind, &settings);
            let Some(Shown::Icons(buttons)) = shown.first() else {
                panic!("{kind:?} has no icon row");
            };
            assert!(buttons.iter().all(|b| !b.named), "{kind:?}");
            assert_eq!(buttons[0].owner, Owner::Entry("copy_path"), "{kind:?}");
            let pinned = buttons
                .iter()
                .any(|b| b.owner == Owner::Pin("Alpha".into()));
            let more = expected.contains(&Some(Owner::Entry("more_options")));
            assert_eq!(pinned, more, "{kind:?}");
        }
    }

    /// Every row of every menu is an entry of its own: a row that goes with the one before it
    /// can't be dragged or turned off alone (#2240). A new command in a menu needs a key in
    /// `pref_key` (and `menu_layout::ENTRIES`).
    #[test]
    fn no_row_goes_with_the_one_before_it() {
        for kind in MenuKind::ALL {
            for row in kind.built() {
                assert_ne!(
                    order_slot(&row),
                    Slot::Follow,
                    "{kind:?}: {:?} has no entry of its own",
                    match &row {
                        MenuEntry::Item(item) => item.label.to_string(),
                        _ => String::new(),
                    }
                );
            }
        }
    }

    /// Each row that went with another is moved and turned off alone: dragged, the layout moves
    /// only its entry; turned off, only its row goes.
    #[test]
    fn rows_that_followed_another_are_moved_and_hidden_alone() {
        let hidden = |kind, key: &str| {
            let settings = Settings {
                menu_hidden: vec![key.into()],
                ..Settings::default()
            };
            owners(kind, &settings)
        };
        let all = |kind| owners(kind, &Settings::default());
        for (kind, key, beside) in [
            (MenuKind::File, "open_as_folder", "open"),
            (MenuKind::Folder, "open_split", "new_window"),
            (MenuKind::Folder, "paste_into", "new_window"),
            (MenuKind::Side, "paste_into", "terminal"),
            (MenuKind::Background, "paste", "new"),
            (MenuKind::Background, "paste_shortcut", "paste"),
            (MenuKind::Background, "undo", "paste"),
            (MenuKind::Side, "hide_place", "pin"),
            (MenuKind::Side, "forget", "search_network"),
            (MenuKind::Side, "remove_recent", "more_options"),
        ] {
            let entry = Some(Owner::Entry(key));
            let next = Some(Owner::Entry(beside));
            assert!(all(kind).contains(&entry), "{kind:?} has {key}");
            let rows = hidden(kind, key);
            assert!(!rows.contains(&entry), "{kind:?}: {key} goes alone");
            assert!(rows.contains(&next), "{kind:?}: {beside} stays");
            // Dragged to the top: only its entry is first, and the rows beside it are as before.
            let mut layout: Vec<String> = crate::menu_layout::DEFAULT
                .iter()
                .filter(|t| **t != key)
                .map(ToString::to_string)
                .collect();
            layout.insert(0, key.to_owned());
            let settings = Settings {
                menu_layout: layout,
                ..Settings::default()
            };
            let rows = owners(kind, &settings);
            assert_eq!(rows.first(), Some(&entry), "{kind:?}: {key} moved alone");
            assert!(rows.contains(&next), "{kind:?}: {beside} stays");
        }
    }

    /// #2240: in a folder's menu "Add to favorites" and "Add to whole-PC search" are two rows
    /// with two owners, and each can be turned off without the other.
    #[test]
    fn the_search_row_is_not_the_favorites_row() {
        let rows = owners(MenuKind::Folder, &Settings::default());
        assert!(rows.contains(&Some(Owner::Entry("pin"))));
        assert!(rows.contains(&Some(Owner::Entry("search_network"))));
        let settings = Settings {
            menu_hidden: vec!["search_network".into()],
            ..Settings::default()
        };
        let rows = owners(MenuKind::Folder, &settings);
        assert!(rows.contains(&Some(Owner::Entry("pin"))));
        assert!(!rows.contains(&Some(Owner::Entry("search_network"))));
    }

    /// Entries turned off are not in the menus Settings shows; pinned commands are, above "More
    /// options" while the layout doesn't place them.
    #[test]
    fn hidden_entries_go_and_pins_come() {
        let settings = Settings {
            menu_hidden: vec!["shelf".into()],
            menu_pinned: vec!["Alpha".into()],
            ..Settings::default()
        };
        let rows = owners(MenuKind::File, &settings);
        assert!(!rows.contains(&Some(Owner::Entry("shelf"))));
        let pin = rows
            .iter()
            .position(|o| *o == Some(Owner::Pin("Alpha".into())))
            .unwrap();
        assert_eq!(rows[pin + 1], Some(Owner::Entry("more_options")));
    }

    /// The user's commands are in the menus of what they are for, above the pinned ones, and are
    /// moved and turned off as any entry.
    #[test]
    fn the_users_commands_are_rows() {
        let command = |id: &str, run: &str| crate::custom_commands::CustomCommand {
            id: id.into(),
            name: id.into(),
            run: run.into(),
            folders: false,
            ..Default::default()
        };
        let mut settings = Settings {
            commands: vec![command("1", "x {file}"), command("2", "x {sources}")],
            menu_pinned: vec!["Alpha".into()],
            ..Settings::default()
        };
        let own = |key: &'static str| Some(Owner::Entry(key));
        let rows = owners(MenuKind::File, &settings);
        let at = rows.iter().position(|o| *o == own("cmd:1")).unwrap();
        assert_eq!(rows[at + 1], own("cmd:2"));
        assert_eq!(rows[at + 2], Some(Owner::Pin("Alpha".into())));
        assert!(!owners(MenuKind::Folder, &settings).contains(&own("cmd:2")));
        // One item only: not in the menu of several.
        let several = owners(MenuKind::Several, &settings);
        assert!(!several.contains(&own("cmd:1")) && several.contains(&own("cmd:2")));
        settings.menu_hidden = vec!["cmd:1".into()];
        settings.menu_layout = vec!["cmd:2".into(), "open".into()];
        let rows = owners(MenuKind::File, &settings);
        assert!(!rows.contains(&own("cmd:1")));
        assert_eq!(rows[..2], [own("cmd:2"), own("open")]);
    }

    /// A line drawn between two groups is the layout's line between them.
    #[test]
    fn lines_are_the_layouts() {
        let settings = Settings {
            menu_layout: crate::menu_layout::DEFAULT
                .iter()
                .map(ToString::to_string)
                .collect(),
            ..Settings::default()
        };
        let layout = crate::menu_layout::resolve(&settings.menu_layout, &[], &[]);
        for shown in sample(MenuKind::Folder, &settings) {
            if let Shown::Line(owner) = shown {
                let Some(Owner::Line(at)) = owner else {
                    panic!("a line of no layout line");
                };
                assert_eq!(layout[at], crate::menu_layout::Token::Line);
            }
        }
    }
}
