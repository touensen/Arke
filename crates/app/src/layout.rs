// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The user's arrangement of the window's regions (#521, #614, #646, #648, #707): which buttons
//! of the navigation group and the pane bar show, in what order the pane bar's buttons and the
//! sidebar's sections come, and where the navigation group goes.
//!
//! Each region has items with stable keys ([`Item::key`]). The order and what is hidden are kept
//! apart in the settings (`sidebar_order`, `pane_bar_order`, `pane_bar_hidden`, `nav_hidden`, and
//! the sidebar's `hidden_sections`, which 0.11 reads too): a button added in a later version shows
//! where it belongs, and one the user took off doesn't come back. The orders follow the rules of
//! the context menu's (`menu_order.rs`): keys this version doesn't know are skipped, an item a
//! stored order doesn't name keeps its built-in place after the item before it there, and an
//! empty list is the built-in order, drawn just as before.
//!
//! The pane bar has two segments that are ordered apart (R-3): its actions (the folder's and the
//! selection's, which take turns) and its view tools. Up, the path bar, View options and "⋯" stay
//! where they are; the pane bar folds into "⋯" by its own fixed ranks, whatever the order
//! (`explorer/fold.rs`). Both panes of a split tab share one arrangement. The Recycle Bin, the
//! Shelf and the Windows folders are sections of their own since 0.13 (#1026, #1028, #1081): an
//! order stored before puts them after the favorites, where they were. The navigation group's
//! four buttons (Back, Forward, Refresh, the pen) each go on their own, in any order, to the
//! sidebar's top row or the start of the panes' bars (`Settings::nav_sidebar_top`,
//! `Settings::nav_pane_bar`, [`move_nav`]); the sidebar's button beside them only hides (#948).
//! The Shelf and the Recycle Bin are in the sidebar's bottom row, or in its list where the user
//! put them ([`foot`], [`move_foot`]).
//!
//! The editing itself is here as plain functions on [`Settings`], so the keyboard (Shift+Alt with
//! the arrows, #836), the right-click menus and the layout editor (`workspace/edit_layout.rs`)
//! share it: move one item among the items drawn now ([`move_among`], or to a place with
//! [`move_to`]), hide or show one ([`set_hidden`]), reset a whole area ([`reset`]) and put it back
//! ([`Saved::restore`]), or the whole arrangement ([`Snapshot`]).

use std::borrow::Cow;
use std::cell::RefCell;

use rust_i18n::t;

use crate::key_reorder::KeyMove;
use crate::settings::{NavPlace, Settings, SidebarSection, TabStripPlace};

pub(crate) mod marks;
pub(crate) mod places;

gpui::actions!(
    workspace,
    [
        /// The pen in the navigation group, "Edit layout…" in the regions' menus and the command
        /// palette: the layout editor (`workspace/edit_layout.rs`).
        EditLayout
    ]
);

/// A part of the window the user arranges, as its right-click menu, "Reset" and "Show hidden
/// items" treat it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Area {
    /// Back, Forward, Refresh and Edit layout, wherever they are.
    Nav,
    /// Each pane's bar (both segments).
    PaneBar,
    /// The sidebar's sections.
    Sidebar,
}

/// A run of items ordered among themselves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Region {
    /// The navigation group: its order is fixed.
    Nav,
    /// The pane bar's actions, after the path bar.
    PaneActions,
    /// The pane bar's view tools, after the divider.
    PaneTools,
    /// The sidebar's sections, above Settings.
    Sidebar,
}

/// Something the user arranges.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Item {
    Back,
    Forward,
    Refresh,
    /// The pen that opens the layout editor.
    EditLayout,
    /// The button that collapses and expands the sidebar, at the right of the sidebar's top row
    /// (#948): it can be hidden (Ctrl+B still works) but stays where it is, so it is in no
    /// region's order.
    SidebarToggle,
    Paste,
    NewFolder,
    /// Copy to and Move to the other side, in split view (one item, as their divider ends them).
    Peer,
    Open,
    Cut,
    Copy,
    Rename,
    Delete,
    Sort,
    /// The view switcher (Details, Icons, Columns); hidden, View options stands in for it.
    View,
    /// Synchronized browsing, in split view.
    Sync,
    /// Compare folders, in split view.
    Compare,
    Preview,
    Split,
    Home,
    /// The favorites: their tiles and their list.
    Favorites,
    /// The Recycle Bin's row, under the favorites as built (#1026).
    RecycleBin,
    /// The Shelf's row and its items, under the Recycle Bin as built; it moves on its own since
    /// 0.13 (#1028).
    Shelf,
    ThisPc,
    Network,
    /// The vertical tabs (with the tabs on top, the sidebar has none).
    Tabs,
}

impl Region {
    /// Its items in their built-in order.
    pub(crate) const fn items(self) -> &'static [Item] {
        match self {
            Self::Nav => &[Item::Back, Item::Forward, Item::Refresh, Item::EditLayout],
            Self::PaneActions => &[
                Item::Paste,
                Item::NewFolder,
                Item::Peer,
                Item::Open,
                Item::Cut,
                Item::Copy,
                Item::Rename,
                Item::Delete,
            ],
            Self::PaneTools => &[
                Item::Sort,
                Item::View,
                Item::Sync,
                Item::Compare,
                Item::Preview,
                Item::Split,
            ],
            Self::Sidebar => &[
                Item::Home,
                Item::Favorites,
                Item::RecycleBin,
                Item::Shelf,
                Item::ThisPc,
                Item::Network,
                Item::Tabs,
            ],
        }
    }

    /// Whether its items sit side by side (moved left and right) rather than one above another.
    pub(crate) const fn across(self) -> bool {
        !matches!(self, Self::Sidebar)
    }
}

impl Area {
    /// Its regions.
    const fn regions(self) -> &'static [Region] {
        match self {
            Self::Nav => &[Region::Nav],
            Self::PaneBar => &[Region::PaneActions, Region::PaneTools],
            Self::Sidebar => &[Region::Sidebar],
        }
    }

    /// The items that can be hidden in it, in their built-in order (the sidebar's button after
    /// the navigation group's).
    fn hideable(self) -> impl Iterator<Item = Item> {
        let toggle = (self == Self::Nav).then_some(Item::SidebarToggle);
        self.regions()
            .iter()
            .flat_map(|r| r.items().iter().copied())
            .chain(toggle)
            .filter(|item| item.hideable())
    }

    /// "Reset …" in its menu.
    pub(crate) fn reset_label(self) -> Cow<'static, str> {
        match self {
            Self::Nav => t!("layout.reset_nav"),
            Self::PaneBar => t!("layout.reset_pane_bar"),
            Self::Sidebar => t!("layout.reset_sidebar"),
        }
    }

    /// What the notice says once it was reset.
    pub(crate) fn reset_done(self) -> Cow<'static, str> {
        match self {
            Self::Nav => t!("layout.nav_reset"),
            Self::PaneBar => t!("layout.pane_bar_reset"),
            Self::Sidebar => t!("layout.sidebar_reset"),
        }
    }
}

impl Item {
    /// Every item.
    pub(crate) const ALL: [Self; 26] = [
        Self::Back,
        Self::Forward,
        Self::Refresh,
        Self::EditLayout,
        Self::SidebarToggle,
        Self::Paste,
        Self::NewFolder,
        Self::Peer,
        Self::Open,
        Self::Cut,
        Self::Copy,
        Self::Rename,
        Self::Delete,
        Self::Sort,
        Self::View,
        Self::Sync,
        Self::Compare,
        Self::Preview,
        Self::Split,
        Self::Home,
        Self::Favorites,
        Self::RecycleBin,
        Self::Shelf,
        Self::ThisPc,
        Self::Network,
        Self::Tabs,
    ];

    /// Its stable key in the settings.
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Back => "back",
            Self::Forward => "forward",
            Self::Refresh => "refresh",
            Self::EditLayout => "edit_layout",
            Self::SidebarToggle => "sidebar_toggle",
            Self::Paste => "paste",
            Self::NewFolder => "new_folder",
            Self::Peer => "peer",
            Self::Open => "open",
            Self::Cut => "cut",
            Self::Copy => "copy",
            Self::Rename => "rename",
            Self::Delete => "delete",
            Self::Sort => "sort",
            Self::View => "view",
            Self::Sync => "sync",
            Self::Compare => "compare",
            Self::Preview => "preview",
            Self::Split => "split",
            Self::Home => "home",
            Self::Favorites => "favorites",
            Self::RecycleBin => "recycle_bin",
            Self::Shelf => "shelf",
            Self::ThisPc => "this_pc",
            Self::Network => "network",
            Self::Tabs => "tabs",
        }
    }

    /// The region it is in.
    pub(crate) const fn region(self) -> Region {
        match self {
            Self::Back | Self::Forward | Self::Refresh | Self::EditLayout | Self::SidebarToggle => {
                Region::Nav
            }
            Self::Paste
            | Self::NewFolder
            | Self::Peer
            | Self::Open
            | Self::Cut
            | Self::Copy
            | Self::Rename
            | Self::Delete => Region::PaneActions,
            Self::Sort | Self::View | Self::Sync | Self::Compare | Self::Preview | Self::Split => {
                Region::PaneTools
            }
            Self::Home
            | Self::Favorites
            | Self::RecycleBin
            | Self::Shelf
            | Self::ThisPc
            | Self::Network
            | Self::Tabs => Region::Sidebar,
        }
    }

    /// Whether it can be taken off. The tabs stay, as they are what is open (moving them on top
    /// is the tab strip's own button). Back and Forward can go too (#948): Alt+Left and Alt+Right
    /// and the mouse's side buttons still go back and forward, and the path bar's ⌄ still lists
    /// the folders visited last.
    pub(crate) const fn hideable(self) -> bool {
        !matches!(self, Self::Tabs)
    }

    /// Whether it moves among the others of its region (for the navigation group's buttons,
    /// among those at its place): all but the sidebar's button, which stays at the right of the
    /// sidebar's top row.
    pub(crate) const fn orderable(self) -> bool {
        !matches!(self, Self::SidebarToggle)
    }

    /// Its name in menus and in what screen readers are told.
    pub(crate) fn name(self) -> Cow<'static, str> {
        match self {
            Self::Back => t!("layout.back"),
            Self::Forward => t!("layout.forward"),
            Self::Refresh => t!("layout.refresh"),
            Self::EditLayout => t!("layout.edit"),
            Self::SidebarToggle => t!("layout.sidebar_toggle"),
            Self::Paste => t!("ctx.paste"),
            Self::NewFolder => t!("ctx.new_folder"),
            Self::Peer => t!("layout.peer"),
            Self::Open => t!("sel.open"),
            Self::Cut => t!("sel.cut"),
            Self::Copy => t!("sel.copy"),
            Self::Rename => t!("sel.rename"),
            Self::Delete => t!("sel.delete"),
            Self::Sort => t!("view.sort"),
            Self::View => t!("layout.view"),
            Self::Sync => t!("compare.sync_tip"),
            Self::Compare => t!("compare.compare_tip"),
            Self::Preview => t!("layout.preview"),
            Self::Split => t!("layout.split"),
            Self::Home => t!("home.title"),
            Self::Favorites => t!("sidebar.favorites"),
            Self::RecycleBin => t!("recycle.title"),
            Self::Shelf => t!("shelf.title"),
            Self::ThisPc => t!("sidebar.this_pc"),
            Self::Network => t!("sidebar.network"),
            Self::Tabs => t!("sidebar.tabs"),
        }
    }

    /// The sidebar section it is, for the sections hidden in `hidden_sections`.
    pub(crate) const fn section(self) -> Option<SidebarSection> {
        Some(match self {
            Self::Home => SidebarSection::Home,
            Self::Favorites => SidebarSection::Favorites,
            Self::RecycleBin => SidebarSection::RecycleBin,
            Self::Shelf => SidebarSection::Shelf,
            Self::ThisPc => SidebarSection::ThisPc,
            Self::Network => SidebarSection::Network,
            _ => return None,
        })
    }

    /// The item of a sidebar section.
    pub(crate) const fn of_section(section: SidebarSection) -> Self {
        match section {
            SidebarSection::Home => Self::Home,
            SidebarSection::Favorites => Self::Favorites,
            SidebarSection::RecycleBin => Self::RecycleBin,
            SidebarSection::Shelf => Self::Shelf,
            SidebarSection::ThisPc => Self::ThisPc,
            SidebarSection::Network => Self::Network,
        }
    }

    /// The item a pane bar button is (its toolbar id, `explorer/toolbar.rs`); `None` for the ones
    /// that stay where they are (Up, "⋯").
    pub(crate) fn of_button(id: &str) -> Option<Self> {
        Some(match id {
            "back" => Self::Back,
            "forward" => Self::Forward,
            "refresh" => Self::Refresh,
            "edit-layout" => Self::EditLayout,
            "paste" => Self::Paste,
            "new-folder" => Self::NewFolder,
            "sel-copy-peer" | "sel-move-peer" => Self::Peer,
            "sel-open" => Self::Open,
            "sel-cut" => Self::Cut,
            "sel-copy" => Self::Copy,
            "sel-rename" => Self::Rename,
            "sel-delete" => Self::Delete,
            "sort-options" => Self::Sort,
            // View options is part of the switcher, and stands in for it when it is hidden.
            "view-details" | "view-list" | "view-icons" | "view-columns" | "view-photos"
            | "view-options" => Self::View,
            "toggle-sync" => Self::Sync,
            "toggle-compare" => Self::Compare,
            "toggle-preview" => Self::Preview,
            "toggle-split" => Self::Split,
            _ => return None,
        })
    }
}

/// The stored order of `region`.
fn stored(region: Region, s: &Settings) -> &[String] {
    match region {
        Region::Nav => &[],
        Region::PaneActions | Region::PaneTools => &s.pane_bar_order,
        Region::Sidebar => &s.sidebar_order,
    }
}

/// `stored` as a whole order of `builtin`: its known keys in its order (each once), then each item
/// it doesn't name right after the one before it in the built-in order.
fn resolve(builtin: &[Item], stored: &[String]) -> Vec<Item> {
    let named = stored
        .iter()
        .filter_map(|key| builtin.iter().copied().find(|i| i.key() == key.as_str()));
    resolve_by(builtin, named)
}

/// `named` (each once) with what it leaves out of `builtin` put in, each right after the one
/// before it there.
fn resolve_by<T: Copy + PartialEq>(builtin: &[T], named: impl Iterator<Item = T>) -> Vec<T> {
    let mut order: Vec<T> = Vec::with_capacity(builtin.len());
    for item in named {
        if !order.contains(&item) {
            order.push(item);
        }
    }
    for (ix, item) in builtin.iter().enumerate() {
        if order.contains(item) {
            continue;
        }
        let after = builtin[..ix]
            .iter()
            .rev()
            .find_map(|prev| order.iter().position(|k| k == prev));
        order.insert(after.map_or(0, |at| at + 1), *item);
    }
    order
}

thread_local! {
    /// The stored orders last asked about, with their items: worked out again only when the
    /// stored order changed, so drawing costs a comparison.
    static ORDERS: RefCell<Vec<KnownOrder>> = const { RefCell::new(Vec::new()) };
}

/// A region, its stored order and the items it works out to.
type KnownOrder = (Region, Vec<String>, Vec<Item>);

/// The items of `region` in the order arranged.
pub(crate) fn order(region: Region, s: &Settings) -> Vec<Item> {
    let stored = stored(region, s);
    if stored.is_empty() {
        return region.items().to_vec();
    }
    ORDERS.with_borrow_mut(|cache| {
        if let Some((_, _, items)) = cache
            .iter()
            .find(|(r, seen, _)| *r == region && seen.as_slice() == stored)
        {
            return items.clone();
        }
        let items = resolve(region.items(), stored);
        cache.retain(|(r, ..)| *r != region);
        cache.push((region, stored.to_vec(), items.clone()));
        items
    })
}

/// Saves `order` as the order of `region`, nothing while it is the built-in one.
fn store(s: &mut Settings, region: Region, order: &[Item]) {
    let keys =
        |items: &[Item]| -> Vec<String> { items.iter().map(|i| i.key().to_owned()).collect() };
    match region {
        Region::Nav => {}
        Region::Sidebar => {
            let foot = self::foot(s);
            // Where the ones in the bottom row stand among the sections isn't seen.
            let seen = |i: &&Item| !foot.contains(i);
            let built_in = region.items().iter().filter(seen);
            s.sidebar_order = if order.iter().filter(seen).eq(built_in) {
                Vec::new()
            } else {
                keys(order)
            };
            // Moving a section of the list moves none in or out of the bottom row.
            if self::foot(s) != foot {
                s.sidebar_foot = Some(keys(&foot));
            }
        }
        Region::PaneActions | Region::PaneTools => {
            let (actions, tools) = if region == Region::PaneActions {
                (order.to_vec(), self::order(Region::PaneTools, s))
            } else {
                (self::order(Region::PaneActions, s), order.to_vec())
            };
            let builtin =
                actions == Region::PaneActions.items() && tools == Region::PaneTools.items();
            s.pane_bar_order = if builtin {
                Vec::new()
            } else {
                keys(&actions).into_iter().chain(keys(&tools)).collect()
            };
        }
    }
}

/// The sections the sidebar's bottom row has room for, in their order there.
const FOOT: [Item; 2] = [Item::Shelf, Item::RecycleBin];

/// Whether `item` can be in the sidebar's bottom row.
pub(crate) fn fits_foot(item: Item) -> bool {
    FOOT.contains(&item)
}

/// The sections in the sidebar's bottom row, beside Settings and the workspaces, hidden ones too.
/// Until one is moved ([`move_foot`]): those right under the favorites in the order arranged,
/// which is where they were before the row had them; one the user had put elsewhere stays there.
pub(crate) fn foot(s: &Settings) -> Vec<Item> {
    let here: Vec<Item> = s.sidebar_foot.as_ref().map_or_else(
        || {
            (order(Region::Sidebar, s).into_iter())
                .skip_while(|i| *i != Item::Favorites)
                .skip(1)
                .take_while(|i| fits_foot(*i))
                .collect()
        },
        |keys| {
            FOOT.into_iter()
                .filter(|i| keys.iter().any(|k| k == i.key()))
                .collect()
        },
    );
    FOOT.into_iter().filter(|i| here.contains(i)).collect()
}

/// The sections of the sidebar's list, in the order arranged, hidden ones too: all but the ones in
/// its bottom row.
pub(crate) fn sections(s: &Settings) -> Vec<Item> {
    let foot = foot(s);
    let mut sections = order(Region::Sidebar, s);
    sections.retain(|i| !foot.contains(i));
    sections
}

/// Puts `item` in the sidebar's bottom row (`true`), or back in its list, in the place it has in
/// the order there. Returns whether it moved.
pub(crate) fn move_foot(s: &mut Settings, item: Item, to_foot: bool) -> bool {
    let mut foot = foot(s);
    if !fits_foot(item) || foot.contains(&item) == to_foot {
        return false;
    }
    if to_foot {
        foot.push(item);
    } else {
        foot.retain(|i| *i != item);
    }
    let foot: Vec<Item> = FOOT.into_iter().filter(|i| foot.contains(i)).collect();
    s.sidebar_foot = None;
    if self::foot(s) != foot {
        s.sidebar_foot = Some(foot.iter().map(|i| i.key().to_owned()).collect());
    }
    true
}

/// Whether `item` was taken off.
pub(crate) fn is_hidden(item: Item, s: &Settings) -> bool {
    match item.region() {
        Region::Nav => s.nav_hidden.iter().any(|k| k == item.key()),
        Region::PaneActions | Region::PaneTools => {
            s.pane_bar_hidden.iter().any(|k| k == item.key())
        }
        Region::Sidebar => item.section().is_some_and(|section| s.is_hidden(section)),
    }
}

/// The navigation group's buttons at `place` in their order, hidden ones too: those listed for
/// the panes' bars there (`Settings::nav_pane_bar`), every other one in the sidebar's top row
/// (`Settings::nav_sidebar_top`, an unlisted one after the one before it in the built-in
/// order). Both lists empty: all four in the sidebar's top row, as built.
pub(crate) fn nav_order(place: NavPlace, s: &Settings) -> Vec<Item> {
    let builtin = Region::Nav.items();
    let mut pane: Vec<Item> = Vec::new();
    for key in &s.nav_pane_bar {
        if let Some(item) = builtin.iter().copied().find(|i| i.key() == key.as_str())
            && !pane.contains(&item)
        {
            pane.push(item);
        }
    }
    match place {
        NavPlace::PaneBar => pane,
        NavPlace::SidebarTop => {
            let rest: Vec<Item> = builtin
                .iter()
                .copied()
                .filter(|i| !pane.contains(i))
                .collect();
            resolve(&rest, &s.nav_sidebar_top)
        }
    }
}

/// Where `item` of the navigation group is drawn.
pub(crate) fn nav_item_place(item: Item, s: &Settings) -> NavPlace {
    if nav_order(NavPlace::PaneBar, s).contains(&item) {
        NavPlace::PaneBar
    } else {
        NavPlace::SidebarTop
    }
}

/// The navigation group's buttons drawn at `place`, in their order, hidden ones left out.
pub(crate) fn nav_at(place: NavPlace, s: &Settings) -> Vec<Item> {
    nav_order(place, s)
        .into_iter()
        .filter(|item| !is_hidden(*item, s))
        .collect()
}

/// Puts `item` of the navigation group at `place`, just before `before` (one of the buttons
/// there) or at its end. Returns whether anything moved. Each of the four goes on its own.
pub(crate) fn move_nav(
    s: &mut Settings,
    item: Item,
    place: NavPlace,
    before: Option<Item>,
) -> bool {
    if item.region() != Region::Nav || !item.orderable() || before == Some(item) {
        return false;
    }
    let was = (
        nav_order(NavPlace::SidebarTop, s),
        nav_order(NavPlace::PaneBar, s),
    );
    let (mut top, mut pane) = was.clone();
    top.retain(|i| *i != item);
    pane.retain(|i| *i != item);
    let list = match place {
        NavPlace::SidebarTop => &mut top,
        NavPlace::PaneBar => &mut pane,
    };
    let at = before
        .and_then(|b| list.iter().position(|i| *i == b))
        .unwrap_or(list.len());
    list.insert(at, item);
    if (top.clone(), pane.clone()) == was {
        return false;
    }
    let keys =
        |items: &[Item]| -> Vec<String> { items.iter().map(|i| i.key().to_owned()).collect() };
    if top == Region::Nav.items() && pane.is_empty() {
        s.nav_sidebar_top.clear();
        s.nav_pane_bar.clear();
    } else {
        s.nav_sidebar_top = keys(&top);
        s.nav_pane_bar = keys(&pane);
    }
    true
}

/// Puts the whole navigation group at `place`, in its order there (tests).
#[cfg(test)]
pub(crate) fn put_nav_at(s: &mut Settings, place: NavPlace) {
    let all: Vec<Item> = nav_order(NavPlace::SidebarTop, s)
        .into_iter()
        .chain(nav_order(NavPlace::PaneBar, s))
        .collect();
    let mut ordered: Vec<Item> = Region::Nav.items().to_vec();
    ordered.sort_by_key(|i| all.iter().position(|a| a == i));
    for item in ordered {
        move_nav(s, item, place, None);
    }
}

/// Takes `item` off (`true`) or puts it back. Items that can't be hidden stay.
pub(crate) fn set_hidden(s: &mut Settings, item: Item, hidden: bool) {
    if hidden && !item.hideable() {
        return;
    }
    let list = match item.region() {
        Region::Nav => &mut s.nav_hidden,
        Region::PaneActions | Region::PaneTools => &mut s.pane_bar_hidden,
        Region::Sidebar => {
            if let Some(section) = item.section() {
                s.set_hidden(section, hidden);
            }
            return;
        }
    };
    let at = list.iter().position(|k| k == item.key());
    match (hidden, at) {
        (true, None) => list.push(item.key().to_owned()),
        (false, Some(ix)) => {
            list.remove(ix);
        }
        _ => {}
    }
}

/// Moves `item` one place (or to an end, `to`) among `shown`, the items of its region drawn now
/// in their order: it lands just before or after the one it passes, wherever the items not
/// drawn now (the selection's buttons with nothing selected, a hidden one) are. Returns its new
/// place among `shown` and how many there are, for what screen readers are told; `None` when it
/// stays (already first or last, or not among them).
pub(crate) fn move_among(
    s: &mut Settings,
    item: Item,
    shown: &[Item],
    to: KeyMove,
) -> Option<(usize, usize)> {
    let at = shown.iter().position(|i| *i == item)?;
    let place = crate::key_reorder::target(at, shown.len(), to)?;
    move_to(s, item, shown, place)
}

/// Moves `item` to `place` among `shown`, as [`move_among`] does one step: the layout editor's
/// drag, which may pass several items at once. `None` when it stays.
pub(crate) fn move_to(
    s: &mut Settings,
    item: Item,
    shown: &[Item],
    place: usize,
) -> Option<(usize, usize)> {
    if !item.orderable() {
        return None;
    }
    let at = shown.iter().position(|i| *i == item)?;
    if place == at || place >= shown.len() {
        return None;
    }
    let passed = shown[place];
    let region = item.region();
    if region == Region::Nav {
        // Among the buttons at its place: before the one passed, or after it.
        let here = nav_item_place(item, s);
        let order = nav_order(here, s);
        let before = if place > at {
            let ix = order.iter().position(|i| *i == passed)?;
            order[ix + 1..].iter().copied().find(|i| *i != item)
        } else {
            Some(passed)
        };
        move_nav(s, item, here, before);
        return Some((place, shown.len()));
    }
    let mut order = order(region, s);
    order.retain(|i| *i != item);
    let beside = order.iter().position(|i| *i == passed)?;
    order.insert(if place > at { beside + 1 } else { beside }, item);
    store(s, region, &order);
    Some((place, shown.len()))
}

/// What screen readers are told once `item` moved to `place` of `count`: "Network, 3 of 5".
pub(crate) fn moved_text(item: Item, place: usize, count: usize) -> String {
    t!(
        "layout.moved",
        name = item.name(),
        position = crate::key_reorder::position_text(place, count)
    )
    .into_owned()
}

/// What screen readers are told once `item` went to the sidebar's bottom row (`to_foot`) or back
/// into its list.
pub(crate) fn foot_text(item: Item, to_foot: bool) -> String {
    let place = if to_foot {
        t!("layout.region_foot")
    } else {
        t!("layout.region_sidebar")
    };
    t!("layout.moved", name = item.name(), position = place).into_owned()
}

/// What screen readers are told once `item` was taken off or put back.
pub(crate) fn hidden_text(item: Item, hidden: bool) -> String {
    if hidden {
        t!("layout.hidden_done", name = item.name())
    } else {
        t!("layout.shown_done", name = item.name())
    }
    .into_owned()
}

/// The items of `area` taken off, in their order (the Shelf after the favorites).
pub(crate) fn hidden_items(area: Area, s: &Settings) -> Vec<Item> {
    area.hideable().filter(|item| is_hidden(*item, s)).collect()
}

/// Whether `area` is arranged as built in: nothing moved, nothing hidden.
pub(crate) fn is_builtin(area: Area, s: &Settings) -> bool {
    match area {
        Area::Nav => {
            s.nav_hidden.is_empty() && s.nav_sidebar_top.is_empty() && s.nav_pane_bar.is_empty()
        }
        Area::PaneBar => s.pane_bar_order.is_empty() && s.pane_bar_hidden.is_empty(),
        Area::Sidebar => {
            s.sidebar_order.is_empty()
                && s.sidebar_foot.is_none()
                && s.hidden_sections.is_empty()
                && s.hidden_places.is_empty()
                && s.place_order.is_empty()
                && s.recycle_pinned
        }
    }
}

/// An area's arrangement as it was before a reset, for Undo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Saved {
    area: Area,
    /// The order; for the navigation group, its order in the sidebar's top row.
    order: Vec<String>,
    /// The navigation group's order at the start of the panes' bars.
    pane: Vec<String>,
    hidden: Vec<String>,
    sections: Vec<SidebarSection>,
    /// The sidebar's Recycle Bin is shown (`Settings::recycle_pinned`), a section since 0.13.
    recycle: bool,
    /// What was moved in or out of the sidebar's bottom row (`Settings::sidebar_foot`).
    foot: Option<Vec<String>>,
    /// The sidebar's places taken off one by one (`Settings::hidden_places`).
    places: Vec<std::path::PathBuf>,
    /// The order of its places (`Settings::place_order`).
    place_order: Vec<std::path::PathBuf>,
}

impl Saved {
    /// Puts the area back as it was.
    pub(crate) fn restore(&self, s: &mut Settings) {
        match self.area {
            Area::Nav => {
                s.nav_hidden.clone_from(&self.hidden);
                s.nav_sidebar_top.clone_from(&self.order);
                s.nav_pane_bar.clone_from(&self.pane);
            }
            Area::PaneBar => {
                s.pane_bar_order.clone_from(&self.order);
                s.pane_bar_hidden.clone_from(&self.hidden);
            }
            Area::Sidebar => {
                s.sidebar_order.clone_from(&self.order);
                s.sidebar_foot.clone_from(&self.foot);
                s.hidden_sections.clone_from(&self.sections);
                s.recycle_pinned = self.recycle;
                s.hidden_places.clone_from(&self.places);
                s.place_order.clone_from(&self.place_order);
            }
        }
    }
}

/// Arranges `area` as built in again: every item back, in its built-in order and place.
/// Returns what it was, for Undo.
pub(crate) fn reset(s: &mut Settings, area: Area) -> Saved {
    let saved = save(s, area);
    // An empty arrangement of the area, put in its place, is the built-in one.
    Saved {
        area,
        order: Vec::new(),
        pane: Vec::new(),
        hidden: Vec::new(),
        sections: Vec::new(),
        recycle: true,
        foot: None,
        places: Vec::new(),
        place_order: Vec::new(),
    }
    .restore(s);
    saved
}

/// `area`'s arrangement as it is now, to put back later.
fn save(s: &Settings, area: Area) -> Saved {
    Saved {
        area,
        order: match area {
            Area::Nav => s.nav_sidebar_top.clone(),
            Area::PaneBar => s.pane_bar_order.clone(),
            Area::Sidebar => s.sidebar_order.clone(),
        },
        pane: if area == Area::Nav {
            s.nav_pane_bar.clone()
        } else {
            Vec::new()
        },
        hidden: match area {
            Area::Nav => s.nav_hidden.clone(),
            Area::PaneBar => s.pane_bar_hidden.clone(),
            Area::Sidebar => Vec::new(),
        },
        sections: if area == Area::Sidebar {
            s.hidden_sections.clone()
        } else {
            Vec::new()
        },
        recycle: s.recycle_pinned,
        foot: (area == Area::Sidebar)
            .then(|| s.sidebar_foot.clone())
            .flatten(),
        places: if area == Area::Sidebar {
            s.hidden_places.clone()
        } else {
            Vec::new()
        },
        place_order: if area == Area::Sidebar {
            s.place_order.clone()
        } else {
            Vec::new()
        },
    }
}

/// The whole arrangement (every area, and where the tab strip goes), as the layout editor found
/// it when it opened: Cancel and Esc put it back in one step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    areas: [Saved; 3],
    strip: TabStripPlace,
}

impl Snapshot {
    /// The arrangement in `s`.
    pub(crate) fn of(s: &Settings) -> Self {
        Self {
            areas: [Area::Nav, Area::PaneBar, Area::Sidebar].map(|area| save(s, area)),
            strip: s.tab_strip_place,
        }
    }

    /// Puts the arrangement back as it was.
    pub(crate) fn restore(&self, s: &mut Settings) {
        for saved in &self.areas {
            saved.restore(s);
        }
        s.tab_strip_place = self.strip;
    }
}

/// Arranges the whole window as built in: every area, and where the navigation group and the
/// tab strip go ("Reset layout" in Settings and the layout editor's dock). Returns what it was,
/// for Undo.
pub(crate) fn reset_all(s: &mut Settings) -> Snapshot {
    let before = Snapshot::of(s);
    Snapshot::of(&Settings::default()).restore(s);
    before
}

/// Whether the whole window is arranged as built in.
pub(crate) fn is_all_builtin(s: &Settings) -> bool {
    Snapshot::of(s) == Snapshot::of(&Settings::default())
}

/// The pane bar's arrangement as a pane draws it, worked out when the settings change
/// (`Explorer::on_settings_changed`), not on every frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Bar {
    /// The actions in their order.
    pub(crate) actions: Vec<Item>,
    /// The view tools in their order.
    pub(crate) tools: Vec<Item>,
    /// The pane bar's and the navigation group's items taken off.
    hidden: Vec<Item>,
    /// The navigation group's buttons put at the start of each pane's bar, in their order,
    /// hidden ones too ([`nav_order`]): the layout editor draws those faded.
    pub(crate) nav: Vec<Item>,
    /// The ones put in the sidebar's top row: the panes' bars draw them first while the sidebar
    /// isn't drawn (`theme::sidebar_gone`).
    top: Vec<Item>,
}

impl Bar {
    /// The arrangement in `s`.
    pub(crate) fn of(s: &Settings) -> Self {
        Self {
            actions: order(Region::PaneActions, s),
            tools: order(Region::PaneTools, s),
            hidden: Item::ALL
                .into_iter()
                .filter(|item| !matches!(item.region(), Region::Sidebar) && is_hidden(*item, s))
                .collect(),
            nav: nav_order(NavPlace::PaneBar, s),
            top: nav_order(NavPlace::SidebarTop, s),
        }
    }

    /// Whether `item` is drawn (when it has a reason to be).
    pub(crate) fn shows(&self, item: Item) -> bool {
        !self.hidden.contains(&item)
    }

    /// The navigation group's buttons drawn at the start of each pane's bar: the ones shown,
    /// and the hidden ones too while the layout editor is open (`editing`); while the sidebar
    /// isn't drawn, the sidebar's top row's first.
    pub(crate) fn nav_drawn(&self, editing: bool) -> Vec<Item> {
        let top = if crate::theme::sidebar_gone() {
            self.top.as_slice()
        } else {
            &[]
        };
        top.iter()
            .chain(&self.nav)
            .copied()
            .filter(|item| editing || self.shows(*item))
            .collect()
    }

    /// Some of the navigation group is drawn at the start of each pane's bar.
    pub(crate) fn nav_in_pane(&self, editing: bool) -> bool {
        !self.nav_drawn(editing).is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(items: &[Item]) -> Vec<&'static str> {
        items.iter().map(|i| i.key()).collect()
    }

    /// Every key names one item, and the buttons' ids name the item drawn there.
    #[test]
    fn keys_are_stable_and_unique() {
        for item in Item::ALL {
            assert_eq!(
                Item::ALL.iter().filter(|i| i.key() == item.key()).count(),
                1,
                "{item:?}"
            );
            if item.orderable() {
                assert!(item.region().items().contains(&item), "{item:?}");
            }
        }
        assert_eq!(Item::of_button("sel-move-peer"), Some(Item::Peer));
        assert_eq!(Item::of_button("view-options"), Some(Item::View));
        assert_eq!(Item::of_button("up"), None);
        assert_eq!(Item::of_button("row-more"), None);
    }

    /// The Shelf and the Recycle Bin are in the sidebar's bottom row unless the user had put them
    /// somewhere else; moving another section leaves them where they are.
    #[test]
    fn the_shelf_and_the_bin_go_to_the_bottom_row() {
        let mut s = Settings::default();
        assert_eq!(foot(&s), [Item::Shelf, Item::RecycleBin]);
        assert!(!sections(&s).iter().any(|i| fits_foot(*i)));
        // The favorites moved past This PC: the two stay in the row.
        let shown = sections(&s);
        move_among(&mut s, Item::Favorites, &shown, KeyMove::Later).expect("moves");
        assert_eq!(foot(&s), [Item::Shelf, Item::RecycleBin]);
        assert_eq!(
            sections(&s),
            [
                Item::Home,
                Item::ThisPc,
                Item::Favorites,
                Item::Network,
                Item::Tabs
            ]
        );
        // One moved to the list, then back: as before.
        let before = s.clone();
        assert!(move_foot(&mut s, Item::Shelf, false));
        assert!(!move_foot(&mut s, Item::Shelf, false), "it is there");
        assert_eq!(foot(&s), [Item::RecycleBin]);
        assert!(sections(&s).contains(&Item::Shelf));
        assert!(move_foot(&mut s, Item::Shelf, true));
        assert_eq!(foot(&s), foot(&before));
        assert!(
            !move_foot(&mut s, Item::Network, true),
            "no room for a list"
        );
        // Reset, and back.
        move_foot(&mut s, Item::RecycleBin, false);
        let moved = reset(&mut s, Area::Sidebar);
        assert!(is_builtin(Area::Sidebar, &s));
        assert_eq!(foot(&s), [Item::Shelf, Item::RecycleBin]);
        moved.restore(&mut s);
        assert_eq!(foot(&s), [Item::Shelf]);
        // Arranged before there was a bottom row: the bin the user moved to the end stays there
        // (#1028), the Shelf still under the favorites goes to the row.
        let old = Settings {
            sidebar_order: ["home", "favorites", "shelf", "this_pc", "recycle_bin"]
                .map(str::to_owned)
                .to_vec(),
            ..Settings::default()
        };
        assert_eq!(foot(&old), [Item::Shelf]);
        assert!(sections(&old).contains(&Item::RecycleBin));
        assert!(!is_builtin(Area::Sidebar, &old));
    }

    /// An empty order is the built-in one; a stored one keeps its known keys in its order, skips
    /// the others, and an item it doesn't name keeps its place after the one before it.
    #[test]
    fn a_stored_order_resolves_like_the_context_menus() {
        let s = Settings::default();
        assert_eq!(order(Region::Sidebar, &s), Region::Sidebar.items());
        let s = Settings {
            sidebar_order: vec![
                "tabs".to_owned(),
                "someday".to_owned(),
                "network".to_owned(),
                "tabs".to_owned(),
            ],
            ..Settings::default()
        };
        // Home, Favorites, the Recycle Bin, the Shelf, the Windows folders and This PC weren't
        // named: Home goes first (nothing before it), the others after the one before them in
        // the built-in order (as an order stored before 0.13 brings the new sections in).
        assert_eq!(
            keys(&order(Region::Sidebar, &s)),
            [
                "home",
                "favorites",
                "recycle_bin",
                "shelf",
                "this_pc",
                "tabs",
                "network"
            ]
        );
        // The pane bar's two segments are one stored list, each ordered by its own keys.
        let s = Settings {
            pane_bar_order: vec![
                "split".to_owned(),
                "preview".to_owned(),
                "delete".to_owned(),
                "paste".to_owned(),
            ],
            ..Settings::default()
        };
        assert_eq!(
            keys(&order(Region::PaneActions, &s)),
            [
                "delete",
                "paste",
                "new_folder",
                "peer",
                "open",
                "cut",
                "copy",
                "rename"
            ]
        );
        assert_eq!(
            keys(&order(Region::PaneTools, &s)),
            ["sort", "view", "sync", "compare", "split", "preview"]
        );
    }

    /// Shift+Alt with an arrow moves an item past the next one drawn, skipping the ones not drawn
    /// now, and says where it went; the built-in order stores nothing.
    #[test]
    fn an_item_moves_among_the_ones_drawn() {
        let mut s = Settings::default();
        // A file selected: Open, Cut, Copy, Rename, Delete (paste and new folder aren't drawn).
        let shown = [
            Item::Open,
            Item::Cut,
            Item::Copy,
            Item::Rename,
            Item::Delete,
        ];
        assert_eq!(
            move_among(&mut s, Item::Delete, &shown, KeyMove::Earlier),
            Some((3, 5))
        );
        assert_eq!(
            keys(&order(Region::PaneActions, &s)),
            [
                "paste",
                "new_folder",
                "peer",
                "open",
                "cut",
                "copy",
                "delete",
                "rename"
            ]
        );
        let shown = [
            Item::Open,
            Item::Cut,
            Item::Copy,
            Item::Delete,
            Item::Rename,
        ];
        assert_eq!(
            move_among(&mut s, Item::Delete, &shown, KeyMove::First),
            Some((0, 5))
        );
        assert_eq!(
            keys(&order(Region::PaneActions, &s)),
            [
                "paste",
                "new_folder",
                "peer",
                "delete",
                "open",
                "cut",
                "copy",
                "rename"
            ]
        );
        // Already first: it stays.
        let shown = [
            Item::Delete,
            Item::Open,
            Item::Cut,
            Item::Copy,
            Item::Rename,
        ];
        assert_eq!(
            move_among(&mut s, Item::Delete, &shown, KeyMove::Earlier),
            None
        );
        // Back where it was built: nothing stored.
        assert_eq!(
            move_among(&mut s, Item::Delete, &shown, KeyMove::Last),
            Some((4, 5))
        );
        assert!(s.pane_bar_order.is_empty(), "{:?}", s.pane_bar_order);
        // The Shelf, taken out of the bottom row, moves on its own (#1028).
        assert!(move_foot(&mut s, Item::Shelf, false));
        assert_eq!(
            move_among(
                &mut s,
                Item::Shelf,
                &[Item::Favorites, Item::Shelf],
                KeyMove::Earlier
            ),
            Some((0, 2))
        );
        assert_eq!(
            keys(&order(Region::Sidebar, &s))[..3],
            ["home", "shelf", "favorites"]
        );
        // What screen readers are told.
        assert_eq!(
            moved_text(Item::Network, 2, 5),
            t!(
                "layout.moved",
                name = t!("sidebar.network"),
                position = t!("a11y.position", position = "3", count = "5")
            )
        );
    }

    /// A drag passes several items at once: the item lands before or after the one it was let go
    /// on, as steps one at a time would leave it; onto itself or past the end it stays.
    #[test]
    fn an_item_moves_to_a_place_among_the_ones_drawn() {
        let mut s = Settings::default();
        let shown = Region::PaneActions.items();
        assert_eq!(move_to(&mut s, Item::Delete, shown, 3), Some((3, 8)));
        assert_eq!(
            keys(&order(Region::PaneActions, &s)),
            [
                "paste",
                "new_folder",
                "peer",
                "delete",
                "open",
                "cut",
                "copy",
                "rename"
            ]
        );
        let shown = order(Region::PaneActions, &s);
        assert_eq!(move_to(&mut s, Item::Paste, &shown, 5), Some((5, 8)));
        assert_eq!(
            keys(&order(Region::PaneActions, &s))[..6],
            ["new_folder", "peer", "delete", "open", "cut", "paste"]
        );
        let shown = order(Region::PaneActions, &s);
        assert_eq!(move_to(&mut s, Item::Paste, &shown, 5), None);
        assert_eq!(move_to(&mut s, Item::Paste, &shown, 8), None);
        assert_eq!(move_to(&mut s, Item::Refresh, &[Item::Refresh], 0), None);
    }

    /// A snapshot puts back every area and both places in one step, whatever changed since.
    #[test]
    fn a_snapshot_puts_the_whole_arrangement_back() {
        let mut s = Settings {
            pane_bar_order: vec!["delete".to_owned()],
            nav_hidden: vec!["refresh".to_owned()],
            ..Settings::default()
        };
        let before = s.clone();
        let snapshot = Snapshot::of(&s);
        set_hidden(&mut s, Item::Cut, true);
        set_hidden(&mut s, Item::Network, true);
        set_hidden(&mut s, Item::Refresh, false);
        move_among(&mut s, Item::Tabs, Region::Sidebar.items(), KeyMove::First);
        put_nav_at(&mut s, NavPlace::PaneBar);
        s.tab_strip_place = TabStripPlace::TitleBar;
        assert_ne!(s, before);
        snapshot.restore(&mut s);
        assert_eq!(s, before);
    }

    /// The tools segment keeps its order when an action moves, and the other way round.
    #[test]
    fn the_segments_are_ordered_apart() {
        let mut s = Settings::default();
        let tools = Region::PaneTools.items();
        move_among(&mut s, Item::Split, tools, KeyMove::First);
        let actions = [Item::Paste, Item::NewFolder];
        move_among(&mut s, Item::NewFolder, &actions, KeyMove::Earlier);
        assert_eq!(
            keys(&order(Region::PaneTools, &s)),
            ["split", "sort", "view", "sync", "compare", "preview"]
        );
        assert_eq!(
            keys(&order(Region::PaneActions, &s))[..2],
            ["new_folder", "paste"]
        );
    }

    /// Back, Forward and the sidebar's button can be hidden (#948), the button with the
    /// navigation group's, and come back from its "Show hidden items"; the button stays where it
    /// is.
    #[test]
    fn back_and_the_sidebar_button_hide_too() {
        let mut s = Settings::default();
        set_hidden(&mut s, Item::Back, true);
        set_hidden(&mut s, Item::SidebarToggle, true);
        assert_eq!(s.nav_hidden, ["back", "sidebar_toggle"]);
        assert_eq!(
            hidden_items(Area::Nav, &s),
            [Item::Back, Item::SidebarToggle]
        );
        assert_eq!(nav_at(NavPlace::SidebarTop, &s)[0], Item::Forward);
        assert!(!move_nav(
            &mut s,
            Item::SidebarToggle,
            NavPlace::PaneBar,
            None
        ));
        assert!(!nav_order(NavPlace::SidebarTop, &s).contains(&Item::SidebarToggle));
        set_hidden(&mut s, Item::Back, false);
        set_hidden(&mut s, Item::SidebarToggle, false);
        assert!(is_builtin(Area::Nav, &s));
    }

    /// Hiding keeps the sidebar's sections in `hidden_sections` (0.11 reads it), the rest in
    /// their own lists; the tabs stay.
    #[test]
    fn hidden_items_come_back_from_their_area() {
        let mut s = Settings::default();
        set_hidden(&mut s, Item::Cut, true);
        set_hidden(&mut s, Item::Cut, true);
        set_hidden(&mut s, Item::Network, true);
        set_hidden(&mut s, Item::Shelf, true);
        set_hidden(&mut s, Item::Refresh, true);
        set_hidden(&mut s, Item::Tabs, true);
        assert_eq!(s.pane_bar_hidden, ["cut"]);
        assert_eq!(s.nav_hidden, ["refresh"]);
        assert_eq!(
            s.hidden_sections,
            [SidebarSection::Network, SidebarSection::Shelf]
        );
        assert_eq!(hidden_items(Area::PaneBar, &s), [Item::Cut]);
        assert_eq!(hidden_items(Area::Nav, &s), [Item::Refresh]);
        assert_eq!(
            hidden_items(Area::Sidebar, &s),
            [Item::Shelf, Item::Network]
        );
        let bar = Bar::of(&s);
        assert!(!bar.shows(Item::Cut) && !bar.shows(Item::Refresh));
        assert!(bar.shows(Item::Copy) && bar.shows(Item::Back));
        set_hidden(&mut s, Item::Cut, false);
        set_hidden(&mut s, Item::Network, false);
        assert!(s.pane_bar_hidden.is_empty());
        assert_eq!(s.hidden_sections, [SidebarSection::Shelf]);
    }

    /// Each of the navigation group's buttons goes on its own, to either place, before another
    /// or at the end, and moves among those beside it; all back in the sidebar's top row as built
    /// stores nothing. Hidden, a button keeps its place but isn't drawn (but by the editor). A
    /// reset of the group puts all four back; unknown keys are skipped.
    #[test]
    fn each_navigation_button_goes_on_its_own() {
        let mut s = Settings::default();
        let all = [Item::Back, Item::Forward, Item::Refresh, Item::EditLayout];
        assert_eq!(nav_at(NavPlace::SidebarTop, &s), all);
        assert!(move_nav(&mut s, Item::Refresh, NavPlace::PaneBar, None));
        assert_eq!(nav_at(NavPlace::PaneBar, &s), [Item::Refresh]);
        assert!(!move_nav(&mut s, Item::Refresh, NavPlace::PaneBar, None));
        // Forward before Refresh, at the panes' bars: Back stays.
        assert!(move_nav(
            &mut s,
            Item::Forward,
            NavPlace::PaneBar,
            Some(Item::Refresh)
        ));
        assert_eq!(
            nav_at(NavPlace::PaneBar, &s),
            [Item::Forward, Item::Refresh]
        );
        assert_eq!(
            nav_at(NavPlace::SidebarTop, &s),
            [Item::Back, Item::EditLayout]
        );
        // Moved among the buttons beside it.
        let shown = nav_at(NavPlace::PaneBar, &s);
        assert_eq!(
            move_among(&mut s, Item::Refresh, &shown, KeyMove::Earlier),
            Some((0, 2))
        );
        assert_eq!(
            nav_at(NavPlace::PaneBar, &s),
            [Item::Refresh, Item::Forward]
        );
        // Hidden: in its place, not drawn.
        set_hidden(&mut s, Item::EditLayout, true);
        assert_eq!(nav_at(NavPlace::SidebarTop, &s), [Item::Back]);
        assert_eq!(
            nav_order(NavPlace::SidebarTop, &s),
            [Item::Back, Item::EditLayout]
        );
        let bar = Bar::of(&s);
        assert!(bar.nav_in_pane(false));
        assert_eq!(bar.nav_drawn(false), [Item::Refresh, Item::Forward]);
        assert!(!is_builtin(Area::Nav, &s));
        let saved = reset(&mut s, Area::Nav);
        assert!(is_builtin(Area::Nav, &s));
        assert_eq!(nav_at(NavPlace::SidebarTop, &s), all);
        saved.restore(&mut s);
        assert_eq!(
            nav_at(NavPlace::PaneBar, &s),
            [Item::Refresh, Item::Forward]
        );
        // All back where built: nothing stored.
        move_nav(
            &mut s,
            Item::Refresh,
            NavPlace::SidebarTop,
            Some(Item::EditLayout),
        );
        move_nav(
            &mut s,
            Item::Forward,
            NavPlace::SidebarTop,
            Some(Item::Refresh),
        );
        assert_eq!(
            nav_order(NavPlace::SidebarTop, &s),
            all,
            "{:?}",
            s.nav_sidebar_top
        );
        assert!(s.nav_sidebar_top.is_empty() && s.nav_pane_bar.is_empty());
        // Unknown keys are skipped.
        s.nav_pane_bar = vec!["someday".to_owned(), "refresh".to_owned()];
        assert_eq!(nav_item_place(Item::Refresh, &s), NavPlace::PaneBar);
        assert_eq!(nav_order(NavPlace::PaneBar, &s), [Item::Refresh]);
    }

    /// "Reset layout" puts every area and both places back as built; what it returns puts the
    /// arrangement back as it was.
    #[test]
    fn a_whole_reset_is_undone_whole() {
        let mut s = Settings {
            pane_bar_hidden: vec!["cut".to_owned()],
            hidden_sections: vec![SidebarSection::Network],
            nav_hidden: vec!["edit_layout".to_owned()],
            nav_pane_bar: vec!["back".to_owned()],
            tab_strip_place: TabStripPlace::TitleBar,
            ..Settings::default()
        };
        let before = s.clone();
        assert!(!is_all_builtin(&s));
        let saved = reset_all(&mut s);
        assert!(is_all_builtin(&s));
        assert_eq!(nav_item_place(Item::Back, &s), NavPlace::SidebarTop);
        saved.restore(&mut s);
        assert_eq!(s, before);
    }

    /// A reset puts an area back as built and leaves the others; Undo puts it back as it was.
    #[test]
    fn a_reset_is_undone_whole() {
        let mut s = Settings {
            pane_bar_order: vec!["delete".to_owned()],
            pane_bar_hidden: vec!["cut".to_owned()],
            sidebar_order: vec!["tabs".to_owned()],
            hidden_sections: vec![SidebarSection::Network],
            nav_hidden: vec!["refresh".to_owned()],
            nav_pane_bar: vec!["back".to_owned(), "forward".to_owned()],
            ..Settings::default()
        };
        let before = s.clone();
        assert!(!is_builtin(Area::PaneBar, &s));
        let saved = reset(&mut s, Area::PaneBar);
        assert!(is_builtin(Area::PaneBar, &s));
        assert_eq!(s.sidebar_order, before.sidebar_order, "the sidebar stays");
        assert_eq!(
            s.nav_hidden, before.nav_hidden,
            "the navigation group stays"
        );
        let sidebar = reset(&mut s, Area::Sidebar);
        assert!(s.sidebar_order.is_empty() && s.hidden_sections.is_empty());
        let nav = reset(&mut s, Area::Nav);
        assert!(s.nav_hidden.is_empty());
        assert_eq!(
            nav_item_place(Item::Back, &s),
            NavPlace::SidebarTop,
            "all four back"
        );
        saved.restore(&mut s);
        sidebar.restore(&mut s);
        nav.restore(&mut s);
        assert_eq!(s, before);
    }
}
