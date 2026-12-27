// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The layout editor (R-1 D), on the real window: the window stays as it is drawn (the sidebar,
//! the pane bar, the file list, the title row), and over it every region the user arranges gets
//! an accent outline and every item a handle right where the window draws it (`layout/marks.rs`
//! says where). It is a view on the model in `layout.rs`, not a second one: every move, hide
//! and show is a change to the settings through the model's functions, saved and drawn at once
//! by the window itself, and Done keeps them; Cancel or Esc put back the arrangement the editor
//! found ([`Snapshot`]), in one step.
//!
//! Opened by the navigation group's pen, "Edit layout…" in the regions' menus, Settings and the
//! command palette ([`crate::layout::EditLayout`]). While it is open its layer takes the pointer
//! and the keys, so the window under it shows but doesn't act. Nothing of it is built or noted
//! while it is closed. It has no width preview: the window is resized as usual.
//!
//! - What can be arranged reads at a glance: the window has an accent edge, the content the
//!   editor doesn't arrange (the file list) is faded, and each region has a faint accent wash
//!   and edge with its name on a label at a corner clear of the other names. As the editor
//!   opens the regions fade in lit and settle (not with animations off). Tooltips stay hidden.
//! - The pane bar is the editor's own, over the pane's from after Up: a faded stand-in for the
//!   path box, then every one of its buttons in the order arranged, the actions, a divider, the
//!   view tools, whether the bar draws them now or not. One the bar draws only in some state
//!   has that state's badge; "Preview" in the dock shows the bar as it is with nothing
//!   selected, with a selection, or in split view. A split tab shows both panes: the editor's
//!   bar is drawn over the other one's too, following.
//! - The navigation group's four buttons each move on their own: among the buttons beside them,
//!   and between the sidebar's top row and the start of the panes' bars, where a dashed "Drop
//!   here" shows while one is dragged and the place holds none.
//! - Dragging an item lifts it, as the favorites' tiles do: a copy that looks like it (a button,
//!   or a row of the sidebar) follows the pointer where it was taken, its place stays empty
//!   with a line where it lands, and the others slide out of the way (the sidebar's rows too).
//! - Hidden items keep their place, faded with a badge: a click shows one again. Dragged to the
//!   red bin at the dock's end an item is hidden; one that can't be (the tabs) isn't taken, the
//!   bin fading and saying so. The sidebar's button only hides: it stays where it is (#948).
//! - The dock lies under the window's content (which it pushes up, so it covers nothing):
//!   "Edit layout" with a one-line hint (the tip, the first time; under the pointer, what the
//!   item is), Reset all, Cancel and Done; the preview, where the tabs go (the sidebar, the title
//!   bar or a row of their own, #388), and the bin. It wraps at a narrow width and scrolls when
//!   short.
//! - From the keyboard (the editor takes every key while open but the system's Alt+F4 and
//!   Alt+Space): Tab and Shift+Tab, or the arrows, walk the items and the dock's choices and
//!   buttons that are drawn, Home and End go to the first and the last; Shift+Alt with the
//!   arrows, Home or End moves an item as outside the editor (#836, R-2), the navigation
//!   group's on to the other place past an end; Delete hides it, Enter on a hidden one shows it
//!   again; Esc cancels. Screen readers hear these keys as the editor opens, the item the
//!   keyboard is on, and what moved, in the words the region menus use. Closed, the keyboard
//!   goes back to the sidebar or the pane row if it was there, else to the tab. The tip shows
//!   the first time only (`Settings::layout_tip_seen`).

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Div, DragMoveEvent, FocusHandle, Keystroke,
    MouseButton, MouseDownEvent, Pixels, SharedString, Stateful, WeakEntity, Window, div, point,
    prelude::*, px, size, svg,
};
use rust_i18n::t;

use super::Workspace;
use super::sidebar_keys::Part;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::key_reorder::KeyMove;
use crate::layout::marks::{self, Mark, Marks};
use crate::layout::{self, Item, Region, Snapshot};
use crate::reorder::Reorder;
use crate::settings::{NavPlace, Settings, SettingsStore, TabLayout, TabStripPlace};
use crate::theme::{self, UiFont as _};

mod places;

use places::{DraggedPlace, LastPlace, PlacePiece};

/// The icon an item's button or section has in the window.
pub(in crate::workspace) const fn item_icon(item: Item) -> Icon {
    match item {
        Item::Back => Icon::ArrowLeft,
        Item::Forward => Icon::ArrowRight,
        Item::Refresh => Icon::Refresh,
        Item::EditLayout | Item::Rename => Icon::Rename,
        Item::SidebarToggle => Icon::Sidebar,
        Item::Paste => Icon::Paste,
        Item::NewFolder => Icon::FolderPlus,
        Item::Peer | Item::Copy => Icon::Copy,
        Item::Open => Icon::Open,
        Item::Cut => Icon::Cut,
        Item::Delete | Item::RecycleBin => Icon::Trash,
        Item::Sort => Icon::Sort,
        Item::View => Icon::ViewList,
        Item::Sync => Icon::Link,
        Item::Compare => Icon::Compare,
        Item::Preview => Icon::Preview,
        Item::Split => Icon::Split,
        Item::Home => Icon::KfHome,
        Item::Favorites => Icon::Pin,
        Item::Shelf => Icon::Shelf,
        Item::ThisPc => Icon::Drive,
        Item::Network => Icon::NetDrive,
        Item::Tabs => Icon::TabsSide,
    }
}

/// The pane bar as the editor shows it: every button, or as it is drawn in one state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Scene {
    /// Every button, each state's with its badge.
    #[default]
    All,
    /// Nothing selected: the folder's buttons.
    Plain,
    /// Files selected: the selection's buttons.
    Selected,
    /// Files selected in split view: the selection's and the split view's buttons.
    Split,
}

impl Scene {
    const ALL: [Self; 4] = [Self::All, Self::Plain, Self::Selected, Self::Split];

    /// Whether the pane bar draws `item` in this state.
    const fn shows(self, item: Item) -> bool {
        let folder = matches!(item, Item::Paste | Item::NewFolder);
        let selection = matches!(
            item,
            Item::Open | Item::Cut | Item::Copy | Item::Rename | Item::Delete
        );
        let split = matches!(item, Item::Peer | Item::Sync | Item::Compare);
        match self {
            Self::All => true,
            Self::Plain => !selection && !split,
            Self::Selected => !folder && !split,
            Self::Split => !folder,
        }
    }

    /// Its name's locale key.
    const fn name(self) -> &'static str {
        match self {
            Self::All => "layout.scene_all",
            Self::Plain => "layout.scene_plain",
            Self::Selected => "layout.scene_selected",
            Self::Split => "layout.scene_split",
        }
    }

    /// Its stable key, for the elements' ids.
    const fn key(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Plain => "plain",
            Self::Selected => "selected",
            Self::Split => "split",
        }
    }
}

/// Where the keyboard is in the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    /// An item where it is drawn.
    Piece(Item),
    /// A drive or folder under This PC or Network (`edit_layout/places.rs`).
    Place(u64),
    /// A state the pane bar is shown in.
    Scene(Scene),
    /// A choice of where the tabs go.
    Tabs(TabsAt),
    /// "Reset all".
    Reset,
    Cancel,
    Done,
}

/// Where the tabs are: in the sidebar, or on top with their strip in the title bar or in a row
/// of its own (#388: all three are one choice, so the title bar is found from the sidebar too).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabsAt {
    Sidebar,
    TitleBar,
    OwnRow,
}

impl TabsAt {
    const ALL: [Self; 3] = [Self::Sidebar, Self::TitleBar, Self::OwnRow];

    fn of(s: &Settings) -> Self {
        match (s.tab_layout, s.tab_strip_place) {
            (TabLayout::Vertical, _) => Self::Sidebar,
            (TabLayout::Horizontal, TabStripPlace::TitleBar) => Self::TitleBar,
            (TabLayout::Horizontal, TabStripPlace::OwnRow) => Self::OwnRow,
        }
    }

    /// The locale key of its name.
    const fn name(self) -> &'static str {
        match self {
            Self::Sidebar => "settings.tabs_side",
            Self::TitleBar => "layout.place_title_bar",
            Self::OwnRow => "layout.place_own_row",
        }
    }

    /// Its choice's element id.
    const fn id(self) -> &'static str {
        match self {
            Self::Sidebar => "layout-tabs-side",
            Self::TitleBar => "layout-strip-title",
            Self::OwnRow => "layout-strip-row",
        }
    }
}

/// Where a dragged item is let go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    /// On an item drawn in its region.
    Item(Item),
    /// On a region, beside its items.
    Region(Region),
    /// On a place of the navigation group.
    Nav(NavPlace),
    /// On the sidebar's bottom row.
    Foot,
    /// On the bin.
    Tray,
}

/// An item being dragged.
#[derive(Clone, Copy, Debug)]
struct DraggedPiece {
    item: Item,
}

/// What follows the pointer: a copy of the item as the window draws it, lifted: a button, or a
/// row of the sidebar.
struct PieceGhost {
    icon: Icon,
    /// A row of the sidebar's name; `None` for a button.
    row: Option<SharedString>,
}

impl PieceGhost {
    fn of(item: Item) -> Self {
        Self {
            icon: item_icon(item),
            row: (item.region() == Region::Sidebar).then(|| item.name().into()),
        }
    }

    /// A row of the sidebar named `name`.
    const fn row(icon: Icon, name: SharedString) -> Self {
        Self {
            icon,
            row: Some(name),
        }
    }
}

impl Render for PieceGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let icon = svg()
            .path(self.icon.path())
            .flex_none()
            .size(theme::icon())
            .text_color(theme::text());
        let lifted = div()
            .bg(theme::overlay())
            .border_1()
            .border_color(theme::signal_line())
            .shadow(theme::elev_float())
            .ui_font();
        if let Some(name) = self.row.clone() {
            lifted
                .w(theme::sidebar_full_width() - theme::s_16())
                .h(theme::h_row_side())
                .px(theme::s_8())
                .rounded(theme::r_8())
                .flex()
                .items_center()
                .gap(theme::s_8())
                .text_size(theme::fs_13())
                .text_color(theme::text())
                .child(icon)
                .child(name)
        } else {
            lifted
                .size(theme::h_ctl())
                .rounded(theme::r_4())
                .flex()
                .items_center()
                .justify_center()
                .child(icon)
        }
    }
}

/// The open editor's state; the arrangement itself is in the settings.
pub(super) struct Editor {
    /// The arrangement as the editor found it: Cancel and Esc put it back.
    before: Snapshot,
    /// The editor's keyboard focus: one stop for the whole editor, the item it is on being the
    /// cursor.
    focus: FocusHandle,
    /// What had the keyboard when the editor opened (see [`Workspace::layout_back`]).
    back: Option<FocusHandle>,
    /// Where the keyboard was put last; where it is now is [`Self::cursor_in`]'s to say.
    cursor: Option<Stop>,
    /// What screen readers were last told.
    said: Option<String>,
    /// The drag to reorder: the item taken leaves its place empty and the others slide.
    reorder: Rc<Reorder<Item>>,
    /// The arrangement as it was when the drag going on started: Esc during it puts it back.
    drag_origin: Option<Snapshot>,
    /// The tip on how the editor works shows (the first time it opens, until closed).
    tip: bool,
    /// Where the window draws what is arranged (`layout/marks.rs`).
    marks: Rc<Marks>,
    /// The item being dragged, while a drag goes on: the places it can go show for it.
    dragging: Cell<Option<Item>>,
    /// The drive or folder being dragged.
    dragging_place: Cell<Option<u64>>,
    /// The item, drive or folder under the pointer: a label beside it says what it is.
    hovered: Option<Stop>,
    /// The state the pane bar is shown in.
    scene: Scene,
    /// The last pass of the dragged item over another ([`over_slot`]).
    last_swap: Rc<LastSwap>,
    /// The same for a drive or folder.
    last_place: Rc<LastPlace>,
}

impl Drop for Editor {
    /// Closed with its window too: the controls stop noting where they are.
    fn drop(&mut self) {
        marks::stop(&self.marks);
    }
}

impl Editor {
    /// Where the keyboard is: where it was put, or the first stop when that one isn't drawn
    /// (#1690). `None` until the window has been drawn once with the editor open, which is when
    /// it is known what is (`drawn`).
    fn cursor_in(&self, arrangement: &Arrangement, drawn: &Drawn) -> Option<Stop> {
        if drawn.is_empty() {
            return None;
        }
        let stops = arrangement.drawn_stops(drawn);
        self.cursor
            .filter(|cursor| stops.contains(cursor))
            .or_else(|| stops.first().copied())
    }
}

/// Where the window drew what is arranged, in the last frame (`layout/marks.rs`).
type Drawn = HashMap<Mark, Bounds<Pixels>>;

/// What the editor draws, worked out from the settings.
struct Arrangement {
    /// The navigation group's buttons in the sidebar's top row, in their order, hidden ones too.
    nav_top: Vec<Item>,
    /// The navigation group's buttons at the start of the panes' bars.
    nav_pane: Vec<Item>,
    /// Where the tabs are.
    tabs: TabsAt,
    /// The sidebar's sections, hidden ones too, but for the ones in its bottom row.
    sections: Vec<Item>,
    /// The ones in its bottom row.
    foot: Vec<Item>,
    /// The pane bar's actions and view tools in their order, hidden ones too, as `scene` shows
    /// them.
    actions: Vec<Item>,
    tools: Vec<Item>,
    /// What is hidden.
    hidden: Vec<Item>,
    /// The drives and folders under This PC and Network, hidden ones too.
    places: Vec<PlacePiece>,
}

/// The items `item` moves among where it is drawn (hidden ones too): the navigation group's
/// at its place, the pane bar's in `scene`, the sidebar's sections (the tabs only while they
/// are in the sidebar). One in the sidebar's bottom row keeps its place there.
fn drawn_among(item: Item, s: &Settings, scene: Scene) -> Vec<Item> {
    let region = item.region();
    if region == Region::Nav {
        return layout::nav_order(layout::nav_item_place(item, s), s);
    }
    if layout::foot(s).contains(&item) {
        return vec![item];
    }
    let vertical = s.tab_layout == TabLayout::Vertical;
    let order = if region == Region::Sidebar {
        layout::sections(s)
    } else {
        layout::order(region, s)
    };
    order
        .into_iter()
        .filter(|i| scene.shows(*i) && (*i != Item::Tabs || vertical))
        .collect()
}

impl Arrangement {
    fn of(s: &Settings, scene: Scene) -> Self {
        let horizontal = s.tab_layout == TabLayout::Horizontal;
        let mut sections = Vec::new();
        for item in layout::sections(s) {
            if item == Item::Tabs && horizontal {
                continue;
            }
            sections.push(item);
        }
        let bar = |region| {
            layout::order(region, s)
                .into_iter()
                .filter(|i| scene.shows(*i))
                .collect()
        };
        Self {
            nav_top: layout::nav_order(NavPlace::SidebarTop, s),
            nav_pane: layout::nav_order(NavPlace::PaneBar, s),
            tabs: TabsAt::of(s),
            sections,
            foot: layout::foot(s),
            actions: bar(Region::PaneActions),
            tools: bar(Region::PaneTools),
            hidden: Item::ALL
                .into_iter()
                .filter(|i| layout::is_hidden(*i, s))
                .collect(),
            places: Vec::new(),
        }
    }

    fn is_hidden(&self, item: Item) -> bool {
        self.hidden.contains(&item)
    }

    /// Where Tab takes the keyboard, in order: the sidebar's column (its top row, its sections
    /// with the drives and folders in them), the pane bar, the preview's states, where the tabs go, Reset, Cancel and Done.
    fn stops(&self) -> Vec<Stop> {
        let mut stops: Vec<Stop> = self.nav_top.iter().map(|i| Stop::Piece(*i)).collect();
        stops.extend(places::with_places(&self.sections, &self.places));
        stops.extend(self.foot.iter().map(|i| Stop::Piece(*i)));
        // The sidebar's button (#948), which only hides: after the sections, so they keep
        // their places after the navigation group's.
        stops.push(Stop::Piece(Item::SidebarToggle));
        stops.extend(self.nav_pane.iter().map(|i| Stop::Piece(*i)));
        stops.extend(
            self.actions
                .iter()
                .chain(&self.tools)
                .map(|i| Stop::Piece(*i)),
        );
        stops.extend(Scene::ALL.map(Stop::Scene));
        stops.extend(TabsAt::ALL.map(Stop::Tabs));
        stops.extend([Stop::Reset, Stop::Cancel, Stop::Done]);
        stops
    }

    /// The stops that are drawn now: a page (Home) has no pane bar, and the collapsed sidebar
    /// neither its top row's buttons nor the sections' headings. On one of those the keyboard
    /// would be nowhere, with no ring and nothing read.
    fn drawn_stops(&self, drawn: &Drawn) -> Vec<Stop> {
        let mut stops = self.stops();
        stops.retain(|stop| match stop {
            Stop::Piece(item) if self.window_pieces().any(|piece| piece == *item) => {
                drawn.contains_key(&Mark::Item(*item))
            }
            // On the editor's own bar, drawn over the pane's.
            Stop::Piece(_) => drawn.contains_key(&Mark::PaneBar),
            Stop::Place(key) => drawn.contains_key(&Mark::Place(*key)),
            Stop::Scene(_) | Stop::Tabs(_) | Stop::Reset | Stop::Cancel | Stop::Done => true,
        });
        stops
    }

    /// The items the window draws itself, which the editor puts its handles over: the
    /// navigation group's and the sidebar's sections (the pane bar's are the editor's own).
    fn window_pieces(&self) -> impl Iterator<Item = Item> + '_ {
        self.nav_top
            .iter()
            .chain(&self.sections)
            .chain(&self.foot)
            .copied()
            .chain(std::iter::once(Item::SidebarToggle))
    }
}

/// Changes the settings with `f` (saved, and drawn in every window), and returns what it did.
fn change<R>(cx: &mut App, f: impl FnOnce(&mut Settings) -> R) -> Option<R> {
    let mut out = None;
    SettingsStore::global(cx).update(cx, |store, cx| store.update(|s| out = Some(f(s)), cx));
    out
}

/// What screen readers are told once `name` went to `place`: "Refresh, Pane bar", in the words
/// of an item moved in its region.
fn placed_text(name: &str, place: Cow<'static, str>) -> String {
    t!("layout.moved", name = name, position = place).into_owned()
}

/// The locale key of a place of the navigation group's name.
const fn nav_place_name(place: NavPlace) -> &'static str {
    match place {
        NavPlace::SidebarTop => "layout.place_sidebar_top",
        NavPlace::PaneBar => "layout.place_pane_bar",
    }
}

/// `item` of the navigation group goes to `place`, before `before` or at its end; what screen
/// readers are told, or `None` when nothing moved.
fn place_nav(
    s: &mut Settings,
    item: Item,
    place: NavPlace,
    before: Option<Item>,
) -> Option<String> {
    layout::move_nav(s, item, place, before)
        .then(|| placed_text(&item.name(), t!(nav_place_name(place))))
}

/// `item` goes to the sidebar's bottom row (`to_foot`) or back into its list. What screen readers
/// are told, or `None` when it is there already.
fn place_foot(s: &mut Settings, item: Item, to_foot: bool) -> Option<String> {
    layout::move_foot(s, item, to_foot).then(|| layout::foot_text(item, to_foot))
}

/// The tabs go to `at`: the sidebar, or on top with their strip in the title bar or a row of its
/// own (from the sidebar too, in one step). What screen readers are told, or `None` when they
/// are there already.
fn place_tabs(s: &mut Settings, at: TabsAt) -> Option<String> {
    if TabsAt::of(s) == at {
        return None;
    }
    match at {
        TabsAt::Sidebar => s.tab_layout = TabLayout::Vertical,
        TabsAt::TitleBar | TabsAt::OwnRow => {
            s.tab_layout = TabLayout::Horizontal;
            s.tab_strip_place = if at == TabsAt::TitleBar {
                TabStripPlace::TitleBar
            } else {
                TabStripPlace::OwnRow
            };
        }
    }
    Some(placed_text(&t!("sidebar.tabs"), t!(at.name())))
}

/// Shift+Alt with an arrow, Home or End on `item`: it moves among the items drawn beside it; a
/// button of the navigation group past an end goes on to the other place (the sidebar's top row
/// is before the panes' bars), and so does a section the sidebar's bottom row has room for, past
/// the last one of the list. What screen readers are told.
fn shift(s: &mut Settings, item: Item, to: KeyMove, scene: Scene) -> Option<String> {
    let shown = drawn_among(item, s, scene);
    if let Some((place, count)) = layout::move_among(s, item, &shown, to) {
        return Some(layout::moved_text(item, place, count));
    }
    if layout::fits_foot(item) {
        let down = !matches!(to, KeyMove::Earlier | KeyMove::Above | KeyMove::First);
        return place_foot(s, item, down);
    }
    if item.region() != Region::Nav {
        return None;
    }
    let earlier = matches!(to, KeyMove::Earlier | KeyMove::Above | KeyMove::First);
    match (layout::nav_item_place(item, s), earlier) {
        (NavPlace::PaneBar, true) => place_nav(s, item, NavPlace::SidebarTop, None),
        (NavPlace::SidebarTop, false) => {
            let first = layout::nav_order(NavPlace::PaneBar, s).first().copied();
            place_nav(s, item, NavPlace::PaneBar, first)
        }
        _ => None,
    }
}

/// Whether `item` can be hidden: not the tabs (what is open).
const fn hideable(item: Item) -> bool {
    item.hideable()
}

/// What the bin and screen readers say for `item`, which can't be hidden: "Tabs can't be
/// hidden".
fn cant_hide_text(item: Item) -> String {
    t!("layout.cant_hide", name = item.name()).into_owned()
}

/// The region `target` is in, when it is an item or a region.
const fn target_region(target: Target) -> Option<Region> {
    match target {
        Target::Item(item) => Some(item.region()),
        Target::Region(region) => Some(region),
        Target::Nav(_) | Target::Foot | Target::Tray => None,
    }
}

/// Whether `target` is on the pane bar (one of its buttons, or a segment): a button of the
/// navigation group let go there goes to the pane bar.
fn on_pane_bar(target: Target) -> bool {
    matches!(
        target_region(target),
        Some(Region::PaneActions | Region::PaneTools)
    )
}

/// Whether `target` takes `item`: what a drag over it lights up for.
fn takes(target: Target, item: Item) -> bool {
    // The sidebar's button stays where it is: only the bin takes it.
    let nav = item.region() == Region::Nav && item.orderable();
    if nav && on_pane_bar(target) {
        return true;
    }
    match target {
        Target::Tray => hideable(item),
        Target::Nav(_) => nav,
        Target::Foot => layout::fits_foot(item),
        Target::Region(region) => item.region() == region,
        Target::Item(other) => item.region() == other.region(),
    }
}

/// `item` is let go on `target`: to the bin it is hidden, a button of the navigation group goes
/// to the place it was let go on (before the button it was let go on); an item dragged in its
/// region is where the drag left it. What screen readers are told, or `None` when nothing
/// changed.
fn land(s: &mut Settings, target: Target, item: Item, scene: Scene) -> Option<String> {
    let nav = item.region() == Region::Nav && item.orderable();
    if nav && on_pane_bar(target) {
        return place_nav(s, item, NavPlace::PaneBar, None);
    }
    match target {
        Target::Tray => {
            if !hideable(item) || layout::is_hidden(item, s) {
                return None;
            }
            layout::set_hidden(s, item, true);
            Some(layout::hidden_text(item, true))
        }
        Target::Nav(place) if nav => place_nav(s, item, place, None),
        Target::Foot => place_foot(s, item, true),
        // Over the bottom row's own buttons, or from there onto the list.
        Target::Item(other) if layout::foot(s).contains(&other) => place_foot(s, item, true),
        Target::Item(_) | Target::Region(Region::Sidebar) if layout::foot(s).contains(&item) => {
            place_foot(s, item, false)
        }
        Target::Item(other)
            if nav
                && other.region() == Region::Nav
                && layout::nav_item_place(other, s) != layout::nav_item_place(item, s) =>
        {
            let place = layout::nav_item_place(other, s);
            place_nav(s, item, place, Some(other))
        }
        Target::Item(_) | Target::Region(_)
            if item.orderable() && target_region(target) == Some(item.region()) =>
        {
            // Moved as it was dragged: say where it is now.
            let shown = drawn_among(item, s, scene);
            let at = shown.iter().position(|i| *i == item)?;
            Some(layout::moved_text(item, at, shown.len()))
        }
        _ => None,
    }
}

/// The sidebar's rows sliding with their sections (`Sidebar::sections_flip`).
type SectionsFlip = crate::motion::Flip<super::sidebar::SectionRow>;

/// An item dragged over the slot of `target`, an item drawn beside it: it takes the item's
/// place once the pointer is past the item's middle in the direction it moves, the others
/// making room (as the favorites' tiles do).
fn over_slot(
    (target, bounds): (Item, Bounds<Pixels>),
    e: &DragMoveEvent<DraggedPiece>,
    (reorder, rows, scene, last): (&Reorder<Item>, &SectionsFlip, Scene, &LastSwap),
    cx: &mut App,
) {
    let item = e.drag(cx).item;
    if item == target
        || item.region() != target.region()
        || !item.orderable()
        || !target.orderable()
        || !bounds.contains(&e.event.position)
    {
        return;
    }
    // Just past `target`, the items still slide and are measured where they pass: passing it
    // back at once would rock them to and fro under a still pointer.
    if last
        .get()
        .is_some_and(|(i, t, at)| i == item && t == target && at.elapsed() < SETTLE)
    {
        return;
    }
    let Some(store) = SettingsStore::try_global(cx) else {
        return;
    };
    let shown = drawn_among(item, &store.read(cx).settings, scene);
    let (Some(from), Some(to)) = (
        shown.iter().position(|i| *i == item),
        shown.iter().position(|i| *i == target),
    ) else {
        // Not beside it (the other place of the navigation group): it goes there on the drop.
        return;
    };
    let (pointer, middle) = if item.region().across() {
        (e.event.position.x, bounds.center().x)
    } else {
        (e.event.position.y, bounds.center().y)
    };
    if !((to > from && pointer >= middle) || (to < from && pointer <= middle)) {
        return;
    }
    // The items that move slide from where they are, and the sidebar's rows with their
    // sections.
    reorder.moving();
    if item.region() == Region::Sidebar {
        rows.moved();
    }
    last.set(Some((item, target, std::time::Instant::now())));
    store.update(cx, |store, cx| {
        store.update(
            |s| {
                layout::move_to(s, item, &shown, to);
            },
            cx,
        );
    });
}

/// The last pass of a dragged item over another, and when: [`over_slot`] doesn't pass it back
/// until the slide is done ([`SETTLE`]).
type LastSwap = Cell<Option<(Item, Item, std::time::Instant)>>;

/// How long the items take to slide to their new places.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(260);

/// Where a dragged item would land: a line across the empty place it left, upright where the
/// items sit side by side (`across`).
fn insertion(across: bool) -> Div {
    let line = div().flex_none().rounded(theme::R_FULL).bg(theme::signal());
    let line = if across {
        line.w(theme::scaled_px(2.)).h_full()
    } else {
        line.h(theme::scaled_px(2.)).w_full()
    };
    div()
        .debug_selector(|| "layout-insertion".to_owned())
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .child(line)
}

/// `el` laid over `bounds` of the window (the editor's layer covers it all).
fn over<E: Styled>(el: E, bounds: Bounds<Pixels>) -> E {
    el.absolute()
        .left(bounds.origin.x)
        .top(bounds.origin.y)
        .w(bounds.size.width)
        .h(bounds.size.height)
}

/// The state a pane bar button shows in, when it shows only in some (a context button): the
/// locale key saying which.
const fn context(item: Item) -> Option<&'static str> {
    Some(match item {
        Item::Open | Item::Cut | Item::Copy | Item::Rename | Item::Delete => "layout.tag_selection",
        Item::Peer | Item::Sync | Item::Compare => "layout.tag_split",
        Item::Paste => "layout.tag_paste",
        _ => return None,
    })
}

/// The small icon that says which state a context button shows in (`tag`, from [`context`]),
/// or that an item is hidden: its words are in the item's name for screen readers.
fn tag_icon(tag: &str) -> Icon {
    match tag {
        "layout.tag_selection" => Icon::Check,
        "layout.tag_split" => Icon::Split,
        "layout.tag_paste" => Icon::Paste,
        _ => Icon::EyeOff,
    }
}

/// The state a button shows in (`tag`), at its corner: a small accent dot with the state's
/// icon.
fn badge(tag: &str) -> Div {
    div()
        .absolute()
        .top(-theme::s_2())
        .right(-theme::s_2())
        .size(theme::s_16())
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::R_FULL)
        .bg(theme::signal_tint())
        .child(
            svg()
                .path(tag_icon(tag).path())
                .size(theme::scaled_px(10.))
                .text_color(theme::signal()),
        )
}

/// Which edge of its outline a region's or a place's label sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TagEdge {
    /// Across the top edge.
    Top,
    /// Across the bottom edge.
    Bottom,
    /// Inside, at the top: both edges are taken or off the window.
    InsideTop,
    /// Inside, at the bottom: the top inside is taken too.
    InsideBottom,
}

/// Where a region's or a place's label sits on its outline: an edge, at its left corner or
/// its right one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TagAt {
    edge: TagEdge,
    right: bool,
}

/// About how wide a label for `label` is drawn (it isn't laid out yet): CJK characters a full
/// em, the rest about half, and its padding.
fn tag_width(label: &str) -> Pixels {
    let ems: f32 = label
        .chars()
        .map(|c| if c.is_ascii() { 0.6 } else { 1.0 })
        .sum();
    theme::fs_11() * ems + theme::s_6() * 2.
}

/// Where the label of an outline at `bounds` goes so it stays in the window (`viewport`) and
/// clear of the labels placed before it (`taken`, which it joins): its top edge, else its
/// bottom edge, else inside; at each, its left corner, else its right one. The first of them
/// that covers none of the `items` too, if there is one (#2881).
fn tag_spot(
    label: &str,
    bounds: Bounds<Pixels>,
    viewport: gpui::Size<Pixels>,
    items: &[Bounds<Pixels>],
    taken: &mut Vec<Bounds<Pixels>>,
) -> TagAt {
    let width = tag_width(label);
    let half = theme::s_8();
    let top_of = |edge| match edge {
        TagEdge::Top => bounds.top() - half,
        TagEdge::Bottom => bounds.bottom() - half,
        TagEdge::InsideTop => bounds.top() + theme::s_4(),
        TagEdge::InsideBottom => bounds.bottom() - theme::s_16() * 2.,
    };
    let spot = |at: TagAt| {
        let left = if at.right {
            bounds.right() - theme::s_8() - width
        } else {
            bounds.left() + theme::s_8()
        };
        Bounds {
            origin: point(left, top_of(at.edge)),
            size: size(width, theme::s_16()),
        }
    };
    let fits = |spot: &Bounds<Pixels>, taken: &[Bounds<Pixels>]| {
        spot.top() >= px(0.)
            && spot.bottom() <= viewport.height
            && !taken.iter().any(|other| other.intersects(spot))
    };
    let fallback = TagAt {
        edge: TagEdge::InsideTop,
        right: false,
    };
    let mut free = [
        TagEdge::Top,
        TagEdge::Bottom,
        TagEdge::InsideTop,
        TagEdge::InsideBottom,
    ]
    .into_iter()
    .flat_map(|edge| [false, true].map(|right| TagAt { edge, right }))
    .filter(|at| fits(&spot(*at), taken))
    .peekable();
    let first = free.peek().copied();
    let at = free
        .find(|at| !items.iter().any(|item| item.intersects(&spot(*at))))
        .or(first)
        .unwrap_or(fallback);
    taken.push(spot(at));
    at
}

/// A region's or a place's name, on a small accent label at its outline's corner (`at`); the
/// outline's `id` with "-tag" names it in tests.
fn region_tag(id: &'static str, label: SharedString, at: TagAt) -> Div {
    let tag = div()
        .debug_selector(move || format!("{id}-tag"))
        .absolute()
        .map(|d| {
            if at.right {
                d.right(theme::s_8())
            } else {
                d.left(theme::s_8())
            }
        })
        .h(theme::s_16())
        .px(theme::s_6())
        .flex()
        .items_center()
        .rounded(theme::R_FULL)
        .bg(theme::signal())
        .text_color(theme::on_signal())
        .text_size(theme::fs_11())
        .font_weight(theme::FW_STRONG)
        .whitespace_nowrap()
        .child(label);
    match at.edge {
        TagEdge::Top => tag.top(-theme::s_8()),
        TagEdge::Bottom => tag.bottom(-theme::s_8()),
        TagEdge::InsideTop => tag.top(theme::s_4()),
        TagEdge::InsideBottom => tag.bottom(theme::s_16()),
    }
}

/// A group of the dock: its name (`label`) over what it holds.
fn dock_group(label: SharedString, body: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(theme::s_6())
        .child(theme::type_panel_label(div()).child(label))
        .child(body)
}

/// A small choice of the dock, lit when chosen (`here`).
fn chip(id: SharedString, label: SharedString, here: bool) -> Stateful<Div> {
    let selector = id.to_string();
    div()
        .id(id)
        .debug_selector(move || selector)
        .a11y(gpui::Role::RadioButton, label.clone())
        .aria_toggled(crate::a11y::toggled(here))
        .h(theme::h_ctl_sm())
        .px(theme::s_12())
        .flex()
        .items_center()
        .rounded(theme::R_FULL)
        .border_1()
        .border_color(if here { theme::signal() } else { theme::line() })
        .when(here, |d| d.bg(theme::signal_tint()))
        .cursor_pointer()
        .hover(|s| s.bg(theme::wash_strong()))
        .text_size(theme::fs_12())
        .text_color(if here {
            theme::text()
        } else {
            theme::text_muted()
        })
        .child(label)
}

/// The pane bar's states to show it in, as chips.
fn scene_choices(paint: &Paint, now: Scene, cx: &Context<Workspace>) -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap(theme::s_6())
        .children(Scene::ALL.map(|scene| {
            let el = chip(
                format!("layout-scene-{}", scene.key()).into(),
                t!(scene.name()).into(),
                scene == now,
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.set_layout_scene(scene, cx);
            }));
            paint.mark(el, Stop::Scene(scene))
        }))
}

/// A small window with the tabs at `place`: in its title bar, in a row under it, or one under
/// another in a column at the left; lit in the accent when `here` is the place chosen.
fn tabs_picture(place: TabsAt, here: bool) -> Div {
    let tab = || {
        div()
            .w(theme::scaled_px(14.))
            .h(theme::scaled_px(5.))
            .rounded(theme::scaled_px(2.))
            .bg(if here {
                theme::signal()
            } else {
                theme::text_subtle()
            })
    };
    let tabs = || {
        div()
            .flex()
            .gap(theme::scaled_px(2.))
            .child(tab())
            .child(tab())
    };
    let row = || {
        div()
            .h(theme::scaled_px(9.))
            .px(theme::scaled_px(4.))
            .flex()
            .items_center()
            .border_b_1()
            .border_color(theme::line())
    };
    let column = || {
        div()
            .w(theme::scaled_px(20.))
            .h_full()
            .pt(theme::scaled_px(3.))
            .flex()
            .flex_col()
            .items_center()
            .gap(theme::scaled_px(2.))
            .border_r_1()
            .border_color(theme::line())
            .child(tab())
            .child(tab())
    };
    div()
        .w(theme::scaled_px(64.))
        .h(theme::scaled_px(40.))
        .rounded(theme::r_4())
        .border_1()
        .border_color(theme::line_strong())
        .bg(theme::card())
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(match place {
            TabsAt::TitleBar => row().child(tabs()),
            TabsAt::Sidebar | TabsAt::OwnRow => row(),
        })
        .when(place == TabsAt::OwnRow, |d| d.child(row().child(tabs())))
        .when(place == TabsAt::Sidebar, |d| {
            d.child(div().flex_1().flex().child(column()))
        })
}

/// The tabs' three places as pictures to choose from: the sidebar, or on top in the title bar or
/// a row of their own; `now` is outlined in the accent.
fn tabs_choices(paint: &Paint, now: TabsAt, cx: &Context<Workspace>) -> Div {
    let choice = |place: TabsAt| {
        let here = place == now;
        let picture = tabs_picture(place, here);
        let id = place.id();
        let label: SharedString = t!(place.name()).into();
        let el = div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .a11y(gpui::Role::RadioButton, label.clone())
            .aria_toggled(crate::a11y::toggled(here))
            .flex()
            .flex_col()
            .items_center()
            .gap(theme::s_4())
            .p(theme::s_6())
            .rounded(theme::r_8())
            .border_1()
            .border_color(if here {
                theme::signal()
            } else {
                theme::clear()
            })
            .when(here, |d| d.bg(theme::signal_tint()))
            .cursor_pointer()
            .hover(|s| s.bg(theme::wash_strong()))
            .child(picture)
            .child(
                div()
                    .text_size(theme::fs_11())
                    .text_color(if here {
                        theme::text()
                    } else {
                        theme::text_muted()
                    })
                    .child(label),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.point_layout_cursor(Stop::Tabs(place), cx);
                let said = change(cx, |s| place_tabs(s, place)).flatten();
                this.layout_said(said, cx);
            }));
        paint.mark(el, Stop::Tabs(place))
    };
    div()
        .flex()
        .gap(theme::s_8())
        .children(TabsAt::ALL.map(choice))
}

/// The bin at the dock's end, in the danger color: an item dragged to it is hidden (it stays in
/// its place, faded). It lights while an item it takes is over it; while one it can't hide is
/// dragged (Back and Forward, the tabs) it fades and says so.
fn layout_bin(dragging: Option<Item>, cx: &Context<Workspace>) -> Stateful<Div> {
    let refused = dragging.filter(|item| !hideable(*item)).map(cant_hide_text);
    div()
        .id("layout-tray")
        .debug_selector(|| "layout-tray".to_owned())
        .a11y(gpui::Role::Group, t!("layout.tray_empty"))
        .flex_none()
        .w(theme::scaled_px(132.))
        .h(theme::scaled_px(86.))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(theme::s_6())
        .p(theme::s_8())
        .rounded(theme::r_8())
        .border_1()
        .border_dashed()
        .border_color(theme::danger_line())
        .bg(theme::danger_wash(false))
        .child(
            svg()
                .path(Icon::Trash.path())
                .flex_none()
                .size(theme::scaled_px(24.))
                .text_color(theme::danger()),
        )
        .child(
            div()
                .debug_selector(|| "layout-bin-text".to_owned())
                .text_size(theme::fs_11())
                .text_color(theme::danger())
                .text_center()
                .child(
                    refused
                        .clone()
                        .unwrap_or_else(|| t!("layout.bin").into_owned()),
                ),
        )
        .when(refused.is_some(), |d| d.opacity(0.55))
        .drag_over::<DraggedPiece>(|style, dragged, _, _| {
            if takes(Target::Tray, dragged.item) {
                style
                    .border_color(theme::danger())
                    .bg(theme::danger_wash(true))
            } else {
                style.opacity(0.4)
            }
        })
        .on_drop(cx.listener(|this, dragged: &DraggedPiece, window, cx| {
            this.drop_layout_piece(Target::Tray, dragged.item, window, cx);
        }))
        .drag_over::<DraggedPlace>(|style, _, _, _| {
            style
                .border_color(theme::danger())
                .bg(theme::danger_wash(true))
        })
        .on_drop(cx.listener(|this, dragged: &DraggedPlace, _, cx| {
            this.drop_layout_place(dragged.key, true, cx);
        }))
}

/// A handle over one of the window's own controls, which shows through: under the pointer it
/// rises (a wash, the accent edge and a card's shadow); a `hidden` one has a dashed edge and its
/// badge; while it is dragged (`lifted`) its place stays empty (covering the control) with the
/// line where it lands, upright where the items sit side by side (`across`).
fn piece_look(el: Stateful<Div>, hidden: bool, lifted: bool, across: bool) -> Stateful<Div> {
    el.cursor_pointer()
        .rounded(theme::r_4())
        .border_1()
        .border_color(theme::clear())
        .hover(|s| {
            s.bg(theme::wash_strong())
                .border_color(theme::signal_line())
                .shadow(theme::elev_1())
        })
        .when(hidden, |d| {
            d.border_dashed()
                .border_color(theme::signal_line())
                .child(badge("hidden"))
        })
        .when(lifted, |d| {
            d.bg(theme::overlay())
                .border_dashed()
                .border_color(theme::signal())
                .child(insertion(across))
        })
}

/// What `item` is let go on as, where it is drawn: the navigation group's buttons take another
/// of theirs as their place (before it), the rest their own slot.
const fn own_target(item: Item) -> Target {
    Target::Item(item)
}

/// A place a dragged item is let go on (`target`): lit while an item it takes is dragged over
/// it, and named for screen readers.
fn target_box(
    id: &'static str,
    label: SharedString,
    target: Target,
    cx: &Context<Workspace>,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .a11y(gpui::Role::Group, label)
        .rounded(theme::r_8())
        .drag_over::<DraggedPiece>(move |style, dragged, _, _| {
            if takes(target, dragged.item) {
                style.border_color(theme::signal()).bg(theme::signal_wash())
            } else {
                style
            }
        })
        .on_drop(
            cx.listener(move |this, dragged: &DraggedPiece, window, cx| {
                this.drop_layout_piece(target, dragged.item, window, cx);
            }),
        )
}

/// A dashed outline in the accent on `el`: a place an item can go to.
fn dashed<E: Styled>(el: E) -> E {
    el.border_1().border_dashed().border_color(theme::signal())
}

/// A region's look: a faint accent wash with a solid accent edge, so it reads as arranged
/// (the places an item can go are dashed instead).
fn region<E: Styled>(el: E) -> E {
    el.border_1()
        .border_color(theme::signal_line())
        .bg(theme::signal_tint())
}

/// How long a region takes to appear as the editor opens.
const APPEAR: std::time::Duration = std::time::Duration::from_millis(520);

/// A region (`el`, named `id`) as the editor opens: it fades in, lit (`lit`, its wash
/// settling to the faint one) or as it is, so what can be arranged catches the eye once. Drawn
/// as it is with animations off.
fn appear(el: Stateful<Div>, id: &'static str, lit: bool) -> AnyElement {
    if !crate::motion::enabled() {
        return el.into_any_element();
    }
    gpui::AnimationExt::with_animation(
        el,
        SharedString::from(format!("{id}-appear")),
        gpui::Animation::new(APPEAR).with_easing(crate::motion::ease_out),
        move |el, t| {
            el.when(lit, |el| {
                el.bg(theme::blend(theme::signal_wash(), theme::signal_tint(), t))
            })
            .opacity((t * 2.5).min(1.))
        },
    )
    .into_any_element()
}

/// What the editor's parts are drawn with: where the keyboard is, the drag, the window, and
/// where the window drew what is arranged (in the last frame, `layout/marks.rs`).
struct Paint {
    cursor: Option<Stop>,
    /// The keyboard ring shows on the cursor's stop (the editor has the keys, from the keyboard).
    ring: bool,
    reorder: Rc<Reorder<Item>>,
    ws: WeakEntity<Workspace>,
    drawn: Drawn,
    /// The window's size: outlines and labels stay in it.
    viewport: gpui::Size<Pixels>,
    /// Where the labels placed so far this frame are ([`tag_spot`]).
    tags: RefCell<Vec<Bounds<Pixels>>>,
    /// The item being dragged, while a drag goes on.
    dragging: Option<Item>,
    /// The sidebar's rows, which slide with their sections.
    rows: Rc<SectionsFlip>,
    /// The last pass of the dragged item over another ([`over_slot`]).
    last_swap: Rc<LastSwap>,
    /// The state the pane bar is shown in.
    scene: Scene,
    /// The drive or folder being dragged, and its last pass over another.
    dragging_place: Option<u64>,
    last_place: Rc<LastPlace>,
}

impl Paint {
    /// Where the label `label` of an outline at `bounds` goes ([`tag_spot`]).
    fn tag_at(&self, label: &str, bounds: Bounds<Pixels>) -> TagAt {
        // Less the padding around what each shows, which a label may reach into.
        let items: Vec<Bounds<Pixels>> = self
            .drawn
            .iter()
            .filter(|(mark, _)| matches!(mark, Mark::Item(_) | Mark::Place(_)))
            .map(|(_, at)| at.inset(theme::s_6()))
            .collect();
        let mut taken = self.tags.borrow_mut();
        tag_spot(label, bounds, self.viewport, &items, &mut taken)
    }

    /// `bounds`, kept a hair inside the window, so a region running past its edge (a tall
    /// sidebar in a short window) still shows its whole outline.
    fn in_window(&self, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        let window = Bounds {
            origin: point(px(0.), px(0.)),
            size: self.viewport,
        }
        .inset(px(1.));
        bounds.intersect(&window)
    }

    /// `el` as stop `stop`: read by screen readers as focused while the keyboard is on it, with
    /// the ring when it came there by the keyboard.
    fn mark(&self, el: Stateful<Div>, stop: Stop) -> Stateful<Div> {
        let here = self.cursor == Some(stop);
        // An override rather than an active descendant: the dock is drawn outside the layer
        // that has the keys.
        el.when(here, gpui::StatefulInteractiveElement::a11y_focus_override)
            .when(here && self.ring, |d| d.shadow(theme::focus_ring()))
    }

    /// Where the window drew `item` in the last frame.
    fn bounds(&self, item: Item) -> Option<Bounds<Pixels>> {
        self.drawn.get(&Mark::Item(item)).copied()
    }

    /// Where the window drew `items` together, a little wider: their region's outline.
    fn around(&self, items: impl IntoIterator<Item = Item>) -> Option<Bounds<Pixels>> {
        items
            .into_iter()
            .filter_map(|item| self.bounds(item))
            .reduce(|all, one| all.union(&one))
            .map(|all| all.dilate(theme::s_4()))
    }

    /// What screen readers call `item` here: with the state it shows in on the pane bar, and
    /// "hidden" for a hidden one.
    fn label(item: Item, hidden: bool, scene: Scene) -> SharedString {
        let state = if hidden {
            Some(t!("layout.hidden_tag"))
        } else if scene == Scene::All {
            context(item).map(|tag| t!(tag))
        } else {
            None
        };
        match state {
            Some(state) => placed_text(&item.name(), state).into(),
            None => item.name().into(),
        }
    }

    /// `item` drawn as `base`: dragged by the pointer (a copy that looks like it follows), a
    /// stop of the keyboard, read by screen readers as `label`; under the pointer the dock's
    /// hint line names it; a click on a hidden one shows it again.
    fn handle(
        &self,
        base: Div,
        item: Item,
        hidden: bool,
        label: SharedString,
        cx: &Context<Workspace>,
    ) -> Stateful<Div> {
        let stop = Stop::Piece(item);
        let selector = format!("layout-piece-{}", item.key());
        let reorder = Rc::clone(&self.reorder);
        let ws = self.ws.clone();
        let el = base
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector)
            .a11y(gpui::Role::Button, label)
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    this.point_layout_cursor(stop, cx);
                }),
            )
            .when(hidden, |d| {
                d.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.show_layout_item(item, cx);
                }))
            })
            .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                this.hover_layout(stop, *over, cx);
            }))
            // The Shelf moves with the favorites (R-7): picked up, it went nowhere (#1027).
            .when(item.orderable(), |d| d.on_drag(
                DraggedPiece { item },
                move |dragged: &DraggedPiece, grab, _, cx| {
                    reorder.lift(dragged.item, grab);
                    let origin = SettingsStore::try_global(cx)
                        .map(|store| Snapshot::of(&store.read(cx).settings));
                    let item = dragged.item;
                    let _ = ws.update(cx, |this, cx| {
                        if let Some(editor) = this.edit.as_mut() {
                            editor.drag_origin = origin;
                            editor.cursor = Some(stop);
                            editor.dragging.set(Some(item));
                        }
                        cx.notify();
                    });
                    cx.new(|_| PieceGhost::of(item))
                },
            ));
        self.mark(el, stop)
    }

    /// `el`, an item, takes the drop as `target` and the place of an item beside it dragged
    /// over it.
    fn drops(
        &self,
        el: Stateful<Div>,
        item: Item,
        target: Target,
        cx: &Context<Workspace>,
    ) -> AnyElement {
        let reorder = Rc::clone(&self.reorder);
        let rows = Rc::clone(&self.rows);
        let last = Rc::clone(&self.last_swap);
        let scene = self.scene;
        el.on_drop(
            cx.listener(move |this, dragged: &DraggedPiece, window, cx| {
                this.drop_layout_piece(target, dragged.item, window, cx);
            }),
        )
        .on_drag_move(move |e: &DragMoveEvent<DraggedPiece>, _, cx| {
            over_slot((item, e.bounds), e, (&reorder, &rows, scene, &last), cx);
        })
        .into_any_element()
    }

    /// The sidebar's region takes the place of a section dragged anywhere over another one (its
    /// heading or its rows, down to the next heading), not only over its heading.
    fn over_sections(&self, el: Stateful<Div>, arrangement: &Arrangement) -> Stateful<Div> {
        // Each section from its heading down to the next one's.
        let mut spans: Vec<(Item, Bounds<Pixels>)> = Vec::new();
        let headings: Vec<(Item, Bounds<Pixels>)> = arrangement
            .sections
            .iter()
            .filter_map(|item| Some((*item, self.bounds(*item)?)))
            .collect();
        // The last one down to the end of the sidebar's rows.
        let end = self.drawn.get(&Mark::SidebarPlaces).map(Bounds::bottom);
        for (ix, (item, heading)) in headings.iter().enumerate() {
            let bottom = headings.get(ix + 1).map_or_else(
                || end.unwrap_or_else(|| heading.bottom()),
                |(_, next)| next.top(),
            );
            spans.push((
                *item,
                Bounds::from_corners(
                    heading.origin,
                    point(heading.right(), bottom.max(heading.bottom())),
                ),
            ));
        }
        let reorder = Rc::clone(&self.reorder);
        let rows = Rc::clone(&self.rows);
        let last = Rc::clone(&self.last_swap);
        let scene = self.scene;
        el.on_drag_move(move |e: &DragMoveEvent<DraggedPiece>, _, cx| {
            let at = e.event.position;
            if let Some(span) = spans.iter().find(|(_, b)| b.contains(&at)) {
                over_slot(*span, e, (&reorder, &rows, scene, &last), cx);
            }
        })
    }

    /// `item` over where the window draws it (`bounds`), as [`piece_look`] shows it.
    fn real(
        &self,
        item: Item,
        bounds: Bounds<Pixels>,
        hidden: bool,
        cx: &Context<Workspace>,
    ) -> AnyElement {
        let lifted = self.reorder.is_lifted(&item);
        let across = item.region().across();
        let el = over(
            self.handle(
                div(),
                item,
                hidden,
                Self::label(item, hidden, self.scene),
                cx,
            ),
            bounds,
        );
        let el = piece_look(el, hidden, lifted, across);
        self.drops(el, item, own_target(item), cx)
    }

    /// A pane bar button on the editor's own bar ([`Self::pane_bar`]): its icon as the bar
    /// draws it. One the bar draws only in some state has that state's badge (with every
    /// button shown); a hidden one is faded with its badge and shows again on a click. It rises
    /// under the pointer, and while it is dragged its place stays empty with a line.
    fn bar_tile(&self, item: Item, hidden: bool, cx: &Context<Workspace>) -> AnyElement {
        let lifted = self.reorder.is_lifted(&item);
        let tag = if hidden {
            Some("hidden")
        } else if self.scene == Scene::All {
            context(item)
        } else {
            None
        };
        let base = bar_button(item, hidden, tag.is_some() && !hidden);
        let el = self
            .handle(
                base,
                item,
                hidden,
                Self::label(item, hidden, self.scene),
                cx,
            )
            .hover(|s| {
                s.bg(theme::wash_strong())
                    .border_color(theme::signal_line())
                    .shadow(theme::elev_1())
            })
            .when_some(tag, |d, tag| d.child(badge(tag)))
            .when(lifted, |d| {
                d.bg(theme::clear())
                    .border_dashed()
                    .border_color(theme::signal())
                    .child(insertion(true))
            });
        // Where its label shows while the pointer is on it.
        let el = marks::mark(el, Mark::Tile(item));
        let el = self.drops(el, item, Target::Item(item), cx);
        self.reorder.item(item, el)
    }

    /// While a button of the navigation group is dragged, the places it can go that hold none
    /// of the group now: a dashed slot at the row's start ("Drop here"), the whole row taking
    /// the drop and lighting while it is over it. Nothing otherwise, so no empty box asks what
    /// it is for.
    fn places(&self, arrangement: &Arrangement, cx: &Context<Workspace>) -> Vec<AnyElement> {
        let dragging_nav = self
            .dragging
            .is_some_and(|item| item.region() == Region::Nav);
        if !dragging_nav || !arrangement.nav_top.is_empty() {
            return Vec::new();
        }
        // The sidebar's top row, after its mark (the pane bar's place is the editor's bar's own,
        // `Self::pane_bar`).
        let Some(row) = self.drawn.get(&Mark::SidebarTop) else {
            return Vec::new();
        };
        let id = "layout-place-sidebar-top";
        let slot = drop_slot()
            .absolute()
            .left(theme::s_12() + theme::s_32())
            .top((row.size.height - theme::h_ctl()) / 2.);
        let name: SharedString = t!(nav_place_name(NavPlace::SidebarTop)).into();
        vec![
            over(
                target_box(id, name, Target::Nav(NavPlace::SidebarTop), cx),
                *row,
            )
            .child(slot)
            .into_any_element(),
        ]
    }

    /// Each region's outline, around its items where the window draws them: what an item let
    /// go between its items lands on.
    fn outlines(&self, arrangement: &Arrangement, cx: &Context<Workspace>) -> Vec<AnyElement> {
        // The bottom row is named first: over its top edge is the one place clear of Settings and
        // the workspaces' button, and the sidebar's name has others.
        let foot_label: SharedString = t!("layout.region_foot").into();
        let foot = self
            .drawn
            .get(&Mark::SidebarFoot)
            .map(|at| at.dilate(theme::s_2()));
        let foot_at = foot.map(|at| self.tag_at(&foot_label, self.in_window(at)));
        [
            (
                "layout-region-nav",
                t!("layout.nav_group"),
                Target::Nav(NavPlace::SidebarTop),
                self.around(arrangement.nav_top.iter().copied()),
            ),
            (
                "layout-region-sidebar",
                t!("layout.region_sidebar"),
                Target::Region(Region::Sidebar),
                // Down to the rows under its last heading.
                self.around(arrangement.sections.iter().copied())
                    .map(|headings| match self.drawn.get(&Mark::SidebarPlaces) {
                        Some(rows) => headings.union(&rows.dilate(theme::s_4())),
                        None => headings,
                    }),
            ),
            (
                "layout-region-foot",
                t!("layout.region_foot"),
                Target::Foot,
                foot,
            ),
        ]
        .into_iter()
        .filter_map(|(id, label, target, bounds)| {
            let bounds = self.in_window(bounds?);
            let label: SharedString = label.into();
            // Named at a corner clear of the other names.
            let at = foot_at
                .filter(|_| target == Target::Foot)
                .unwrap_or_else(|| self.tag_at(&label, bounds));
            let el = region(over(target_box(id, label.clone(), target, cx), bounds))
                .child(region_tag(id, label, at));
            let el = if target == Target::Region(Region::Sidebar) {
                self.over_places(self.over_sections(el, arrangement), arrangement, cx)
            } else {
                el
            };
            Some(appear(el, id, true))
        })
        .collect()
    }

    /// The window's content the editor doesn't arrange (the file list, the status row), dimmed:
    /// from under the pane bar down to the dock, so what can be arranged stands out.
    fn scrim(&self) -> Option<AnyElement> {
        let bar = self.drawn.get(&Mark::PaneBar)?;
        let dock = self.drawn.get(&Mark::Dock)?;
        let top = bar.bottom();
        let height = dock.top() - top;
        if height <= px(0.) {
            return None;
        }
        let area = Bounds {
            origin: point(bar.left(), top),
            size: size(bar.size.width, height),
        };
        Some(
            over(div(), area)
                .debug_selector(|| "layout-scrim".to_owned())
                .rounded(theme::r_paper())
                .bg(theme::fade())
                .into_any_element(),
        )
    }

    /// What the item under the pointer is, on a label just under it (over it near the window's
    /// foot): its name and, for one the pane bar draws only in some state, that state, or that
    /// it is hidden and a click shows it. Not during a drag.
    fn hover_label(&self, hovered: Option<Stop>, arrangement: &Arrangement) -> Option<AnyElement> {
        if self.dragging.is_some() || self.dragging_place.is_some() {
            return None;
        }
        let (name, hidden, tag, at) = match hovered? {
            Stop::Piece(item) => (
                item.name().into_owned(),
                arrangement.is_hidden(item),
                context(item),
                self.drawn
                    .get(&Mark::Tile(item))
                    .or_else(|| self.drawn.get(&Mark::Item(item))),
            ),
            // One that shows says its name itself.
            Stop::Place(key) => {
                let place = arrangement
                    .places
                    .iter()
                    .find(|p| p.key == key && p.hidden)?;
                let at = self.drawn.get(&Mark::Place(key));
                (place.name.clone(), true, None, at)
            }
            _ => return None,
        };
        let at = *at?;
        let state = if hidden {
            Some(t!("layout.hidden_tag"))
        } else {
            tag.map(|tag| t!(tag))
        };
        let below = at.bottom() + theme::s_32() * 2. < self.viewport.height;
        let left = at
            .left()
            .min(self.viewport.width - theme::scaled_px(220.))
            .max(theme::s_4());
        let label = div()
            .debug_selector(|| "layout-hover-label".to_owned())
            .absolute()
            .left(left)
            .when(below, |d| d.top(at.bottom() + theme::s_6()))
            .when(!below, |d| {
                d.bottom(self.viewport.height - at.top() + theme::s_6())
            })
            .flex()
            .flex_col()
            .gap(theme::s_2())
            .px(theme::s_8())
            .py(theme::s_6())
            .rounded(theme::r_8())
            .bg(theme::overlay())
            .border_1()
            .border_color(theme::line_strong())
            .shadow(theme::elev_float())
            .whitespace_nowrap()
            .text_size(theme::fs_12())
            .text_color(theme::text())
            .child(name)
            .children(state.map(|state| {
                div()
                    .text_size(theme::fs_11())
                    .text_color(theme::signal())
                    .child(state)
            }));
        Some(label.into_any_element())
    }

    /// The handles over the window's own controls: the navigation group's and the sidebar's.
    fn pieces(&self, arrangement: &Arrangement, cx: &Context<Workspace>) -> Vec<AnyElement> {
        arrangement
            .window_pieces()
            .filter_map(|item| {
                let bounds = self.bounds(item)?;
                Some(self.real(item, bounds, arrangement.is_hidden(item), cx))
            })
            .chain(self.place_handles(arrangement, cx))
            .collect()
    }

    /// Where the editor's bar goes over a pane's bar at `bar`: the whole of it, a little in.
    fn bar_area(bar: Bounds<Pixels>) -> Bounds<Pixels> {
        let left = bar.left() + theme::s_4();
        let right = bar.right() - theme::s_4();
        Bounds {
            origin: point(left, bar.top() + theme::s_4()),
            size: size((right - left).max(px(0.)), theme::h_ctl() + theme::s_8()),
        }
    }

    /// The editor's own pane bar over the active pane's, laid out as the pane's: the navigation
    /// group's buttons put there (with "Drop here" while one is dragged and none are), Up and
    /// the path box as faded stand-ins, then every one of its buttons in the order arranged (as
    /// `scene` shows the bar), the actions, a divider, the view tools, hidden ones faded. It
    /// wraps under the bar when the pane is too narrow. Each segment takes a button let go on
    /// it.
    fn pane_bar(&self, arrangement: &Arrangement, cx: &Context<Workspace>) -> Option<AnyElement> {
        let area = Self::bar_area(*self.drawn.get(&Mark::PaneBar)?);
        let label: SharedString = t!("layout.place_pane_bar").into();
        let at = self.tag_at(&label, area);
        let tiles = |id: &'static str, name: SharedString, target: Target, items: &[Item]| {
            target_box(id, name, target, cx)
                .flex()
                .flex_none()
                .flex_wrap()
                .items_center()
                .gap(theme::s_2())
                .p(theme::s_2())
                .children(
                    items
                        .iter()
                        .map(|item| self.bar_tile(*item, arrangement.is_hidden(*item), cx)),
                )
        };
        let dragging_nav = self
            .dragging
            .is_some_and(|item| item.region() == Region::Nav);
        let nav = (!arrangement.nav_pane.is_empty() || dragging_nav).then(|| {
            tiles(
                "layout-region-nav-pane",
                t!("layout.nav_group").into(),
                Target::Nav(NavPlace::PaneBar),
                &arrangement.nav_pane,
            )
            .when(arrangement.nav_pane.is_empty(), |d| d.child(drop_slot()))
        });
        let el = bar_frame("layout-pane-bar", area)
            // Its height, which the pane's bar under it makes room for (`marks::bar_room`).
            .child(
                gpui::canvas(
                    |bounds, window, _| marks::note_bar_room(bounds.size.height, window),
                    |_, (), _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .children(nav)
            .child(bar_lead())
            .child(tiles(
                "layout-region-actions",
                t!("layout.region_actions").into(),
                Target::Region(Region::PaneActions),
                &arrangement.actions,
            ))
            .child(bar_divider())
            .child(tiles(
                "layout-region-tools",
                t!("layout.region_tools").into(),
                Target::Region(Region::PaneTools),
                &arrangement.tools,
            ))
            .child(region_tag("layout-region-pane-bar", label, at));
        Some(appear(el, "layout-region-pane-bar", false))
    }

    /// The other pane of a split tab: the same bar drawn over its own, following what is done
    /// on the active pane's (it takes no pointer of its own).
    fn other_pane_bar(&self, arrangement: &Arrangement) -> Option<AnyElement> {
        let area = Self::bar_area(*self.drawn.get(&Mark::OtherPaneBar)?);
        let tiles = |items: &[Item]| {
            div()
                .flex()
                .flex_none()
                .flex_wrap()
                .items_center()
                .gap(theme::s_2())
                .p(theme::s_2())
                .children(items.iter().map(|item| {
                    let hidden = arrangement.is_hidden(*item);
                    let tag = (!hidden && self.scene == Scene::All)
                        .then(|| context(*item))
                        .flatten();
                    bar_button(*item, hidden, tag.is_some())
                        .relative()
                        .when(hidden, |d| d.child(badge("hidden")))
                        .when_some(tag, |d, tag| d.child(badge(tag)))
                }))
        };
        Some(
            bar_frame("layout-pane-bar-other", area)
                .when(!arrangement.nav_pane.is_empty(), |d| {
                    d.child(tiles(&arrangement.nav_pane))
                })
                .child(bar_lead())
                .child(tiles(&arrangement.actions))
                .child(bar_divider())
                .child(tiles(&arrangement.tools))
                .into_any_element(),
        )
    }
}

/// Where a button of the navigation group can be let go while the place holds none: a dashed
/// slot saying so, as wide as two buttons.
fn drop_slot() -> Div {
    dashed(div())
        .debug_selector(|| "layout-drop-here".to_owned())
        .flex_none()
        .h(theme::h_ctl())
        .w(theme::h_ctl() * 2. + theme::s_16())
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::r_8())
        .bg(theme::signal_wash())
        .text_size(theme::fs_11())
        .text_color(theme::signal())
        .whitespace_nowrap()
        // Under the dragged button its words would show around it: lit instead, without them.
        .drag_over::<DraggedPiece>(|style, _, _, _| {
            style
                .border_color(theme::signal())
                .bg(theme::blend(theme::signal_wash(), theme::signal(), 0.25))
        })
        .child(
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .drag_over::<DraggedPiece>(|style, _, _, _| style.opacity(0.))
                .child(t!("layout.drop_here")),
        )
}

/// Up and the path box as the editor's bar shows them: faded stand-ins in their places, which
/// don't move.
fn bar_lead() -> Div {
    div()
        .flex()
        .flex_1()
        .min_w(theme::scaled_px(80.))
        .items_center()
        .gap(theme::s_4())
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(theme::h_ctl())
                .child(
                    svg()
                        .path(Icon::ArrowUp.path())
                        .size(theme::icon())
                        .text_color(theme::text_disabled()),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_w(theme::scaled_px(40.))
                .h(theme::h_ctl())
                .px(theme::s_8())
                .flex()
                .items_center()
                .rounded(theme::r_8())
                .border_1()
                .border_dashed()
                .border_color(theme::line_strong())
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .overflow_hidden()
                .whitespace_nowrap()
                .child(t!("layout.path_box")),
        )
}

/// A pane bar button as the editor's bar draws it: its icon in a button's box, faded when the
/// bar shows it only in some state (`state`) and more when hidden.
fn bar_button(item: Item, hidden: bool, state: bool) -> Div {
    div()
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(theme::h_ctl())
        .rounded(theme::r_4())
        .border_1()
        .border_color(theme::clear())
        .when(hidden, |d| {
            d.border_dashed().border_color(theme::signal_line())
        })
        .child(
            svg()
                .path(item_icon(item).path())
                .size(theme::icon())
                .text_color(if hidden {
                    theme::text_disabled()
                } else if state {
                    theme::text_subtle()
                } else {
                    theme::text()
                }),
        )
}

/// The editor's bar's frame over a pane's bar (`area`): the region's look on solid paper, so
/// the bar under it doesn't show through.
fn bar_frame(id: &'static str, area: Bounds<Pixels>) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .absolute()
        .left(area.left())
        .top(area.top())
        .w(area.size.width)
        .min_h(area.size.height)
        .flex()
        .flex_wrap()
        .items_center()
        .gap(theme::s_4())
        .px(theme::s_6())
        .py(theme::s_2())
        .rounded(theme::r_8())
        .bg(theme::blend(theme::surface(), theme::signal(), 0.08))
        .border_1()
        .border_color(theme::signal_line())
        .shadow(theme::elev_1())
}

/// The line between the editor's bar's actions and its view tools.
fn bar_divider() -> Div {
    div()
        .flex_none()
        .w(theme::scaled_px(1.))
        .h(theme::s_16() + theme::s_4())
        .bg(theme::line_strong())
}

impl Workspace {
    /// Opens the layout editor (see the module docs), the keyboard on its first item.
    pub(super) fn open_layout_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edit.is_some() {
            return;
        }
        let Some(store) = SettingsStore::try_global(cx) else {
            return;
        };
        // What's new, whose card offers the editor, has no pane bar to arrange: over a folder's
        // tab instead, when there is one.
        if self.whats_new_open()
            && let Some(folder) = self
                .tabs
                .iter()
                .position(|tab| self.page_title(tab.view().entity_id()).is_none())
        {
            self.activate(folder, window, cx);
        }
        let (before, tip, first) = {
            let s = &store.read(cx).settings;
            (
                Snapshot::of(s),
                !s.layout_tip_seen,
                Arrangement::of(s, Scene::All).stops().first().copied(),
            )
        };
        if tip {
            store.update(cx, |store, cx| {
                store.update(|s| s.layout_tip_seen = true, cx);
            });
        }
        self.menu = None;
        let back = self.keys_before_menu(window, cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.edit = Some(Editor {
            before,
            focus,
            back,
            cursor: first,
            said: None,
            reorder: Rc::default(),
            drag_origin: None,
            tip,
            marks: marks::start(window.window_handle()),
            dragging: Cell::new(None),
            dragging_place: Cell::new(None),
            hovered: None,
            scene: Scene::All,
            last_swap: Rc::default(),
            last_place: Rc::default(),
        });
        self.redraw_marked(cx);
    }

    /// The views that draw what the editor arranges draw again, noting where it is (or no
    /// longer, once the editor closed).
    fn redraw_marked(&self, cx: &mut Context<Self>) {
        // Both panes of a split tab: the other one draws the editor's bar too.
        for spot in self.drawn().spots() {
            self.view_at(spot).update(cx, |_, cx| cx.notify());
        }
        self.sidebar.update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    /// Closes the layout editor: Done keeps what changed (`keep`), Cancel and Esc put the
    /// arrangement back as the editor found it. The keyboard goes back where it was.
    pub(super) fn end_layout_edit(
        &mut self,
        keep: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.edit.take() else {
            return;
        };
        marks::stop(&editor.marks);
        if !keep {
            change(cx, |s| editor.before.restore(s));
        }
        match self.layout_back(editor.back.as_ref(), cx) {
            Some(back) => window.focus(&back, cx),
            None => self.focus_active(window, cx),
        }
        self.redraw_marked(cx);
    }

    /// Where the keyboard goes back to as the editor closes, `back` being what had it: the
    /// sidebar or the active pane's row, if it is still drawn. `None`: the tab, which is where it
    /// goes from a box or a menu too, as after the command palette.
    fn layout_back(
        &self,
        back: Option<&FocusHandle>,
        cx: &mut Context<Self>,
    ) -> Option<FocusHandle> {
        let back = back?;
        let sidebar = self.sidebar.read(cx).focus == *back;
        let row =
            self.page_focus(cx).is_none() && self.active_view().read(cx).toolbar_focus() == back;
        (row || (sidebar && self.sidebar_takes_keys())).then(|| back.clone())
    }

    /// Esc during a drag in the editor: the arrangement goes back to how it was when the drag
    /// started.
    pub(super) fn cancel_layout_drag(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.edit.as_mut() else {
            return;
        };
        let Some(origin) = editor.drag_origin.take() else {
            return;
        };
        editor.reorder.moving();
        change(cx, |s| origin.restore(s));
    }

    /// A key while the editor is open: it takes them all but the system's own (Alt+F4,
    /// Alt+Space), so nothing of the window under it runs. Whether it took `keys`.
    pub(super) fn layout_editor_key(
        &mut self,
        keys: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.edit.is_none() {
            return false;
        }
        let m = &keys.modifiers;
        let key = keys.key.as_str();
        if m.alt && !m.shift && !m.control && matches!(key, "f4" | "space") {
            return false;
        }
        if m.alt && m.shift && !m.control && !m.platform {
            let to = match key {
                "left" | "up" => Some(KeyMove::Earlier),
                "right" | "down" => Some(KeyMove::Later),
                "home" => Some(KeyMove::First),
                "end" => Some(KeyMove::Last),
                _ => None,
            };
            if let Some(to) = to {
                self.shift_layout_cursor(to, cx);
            }
        } else if !m.alt && !m.control && !m.platform {
            match (key, m.shift) {
                ("escape", false) => self.end_layout_edit(false, window, cx),
                ("tab", back) => self.step_layout_cursor(back, cx),
                ("right" | "down", false) => self.step_layout_cursor(false, cx),
                ("left" | "up", false) => self.step_layout_cursor(true, cx),
                ("home", false) => self.move_layout_cursor(|_, _| 0, cx),
                ("end", false) => self.move_layout_cursor(|_, count| count - 1, cx),
                ("delete", false) => self.hide_layout_cursor(cx),
                ("enter" | "space", false) => self.press_layout_cursor(window, cx),
                _ => {}
            }
        }
        true
    }

    /// The pointer pressed on an item: the keyboard goes there too.
    fn point_layout_cursor(&mut self, stop: Stop, cx: &mut Context<Self>) {
        if let Some(editor) = self.edit.as_mut() {
            editor.cursor = Some(stop);
            cx.notify();
        }
    }

    /// The state the editor's pane bar is shown in.
    fn layout_scene(&self) -> Scene {
        self.edit.as_ref().map_or(Scene::All, |e| e.scene)
    }

    /// Shows the pane bar in `scene`.
    fn set_layout_scene(&mut self, scene: Scene, cx: &mut Context<Self>) {
        if let Some(editor) = self.edit.as_mut() {
            editor.scene = scene;
            editor.cursor = Some(Stop::Scene(scene));
            editor.reorder.moving();
        }
        cx.notify();
    }

    /// The arrangement in the settings now, the pane bar as `scene` shows it.
    fn layout_arrangement(&self, scene: Scene, cx: &App) -> Arrangement {
        let mut arrangement = SettingsStore::try_global(cx).map_or_else(
            || Arrangement::of(&Settings::default(), scene),
            |store| Arrangement::of(&store.read(cx).settings, scene),
        );
        arrangement.places = self.layout_places(cx);
        arrangement
    }

    /// The stop the keyboard is on ([`Editor::cursor_in`]).
    fn layout_cursor(&self, cx: &App) -> Option<Stop> {
        let editor = self.edit.as_ref()?;
        editor.cursor_in(
            &self.layout_arrangement(editor.scene, cx),
            &editor.marks.seen(),
        )
    }

    /// Tab, Right or Down (or `back`, Shift+Tab, Left or Up): the next stop, round from the last
    /// to the first.
    fn step_layout_cursor(&mut self, back: bool, cx: &mut Context<Self>) {
        self.move_layout_cursor(
            |at, count| match (at, back) {
                (None, false) => 0,
                (None, true) => count - 1,
                (Some(at), false) => (at + 1) % count,
                (Some(at), true) => (at + count - 1) % count,
            },
            cx,
        );
    }

    /// The keyboard goes to the stop `pick` chooses from its place and how many are drawn; a
    /// section of the sidebar is scrolled into view.
    fn move_layout_cursor(
        &mut self,
        pick: impl FnOnce(Option<usize>, usize) -> usize,
        cx: &mut Context<Self>,
    ) {
        let now = self.layout_cursor(cx);
        let arrangement = self.layout_arrangement(self.layout_scene(), cx);
        let Some(editor) = self.edit.as_mut() else {
            return;
        };
        let drawn = editor.marks.seen();
        let stops = arrangement.drawn_stops(&drawn);
        // Never empty: the dock's are always there.
        let at = now.and_then(|now| stops.iter().position(|s| *s == now));
        editor.cursor = stops.get(pick(at, stops.len())).copied();
        // The row it is on, and the section that row is in.
        let row = match editor.cursor {
            Some(Stop::Piece(item)) => drawn.get(&Mark::Item(item)).map(|row| (row, item)),
            Some(Stop::Place(key)) => drawn.get(&Mark::Place(key)).and_then(|row| {
                let place = arrangement.places.iter().find(|p| p.key == key)?;
                Some((row, place.section))
            }),
            _ => None,
        };
        if let Some((row, item)) = row {
            let runs = super::sidebar::SectionRuns::of(Self::horizontal_tabs(cx), cx);
            let part = if runs.below.contains(&item) {
                Some(Part::Below)
            } else {
                runs.above.contains(&item).then_some(Part::Above)
            };
            if let Some(part) = part {
                self.sidebar.read(cx).reveal_row(*row, part);
            }
        }
        cx.notify();
    }

    /// Shift+Alt with an arrow, Home or End: the item the keyboard is on moves, the keyboard
    /// staying on it.
    fn shift_layout_cursor(&mut self, to: KeyMove, cx: &mut Context<Self>) {
        let item = match self.layout_cursor(cx) {
            Some(Stop::Piece(item)) => item,
            Some(Stop::Place(key)) => return self.shift_layout_place(key, to, cx),
            _ => return,
        };
        // What moves slides there, as under a drag.
        if let Some(editor) = self.edit.as_ref() {
            editor.reorder.moving();
        }
        if item.region() == Region::Sidebar {
            self.sidebar.read(cx).sections_flip.moved();
        }
        let scene = self.layout_scene();
        let said = change(cx, |s| shift(s, item, to, scene)).flatten();
        self.layout_said(said, cx);
    }

    /// Delete: the item the keyboard is on is hidden (if it can be), staying where it is,
    /// faded.
    fn hide_layout_cursor(&mut self, cx: &mut Context<Self>) {
        let item = match self.layout_cursor(cx) {
            Some(Stop::Piece(item)) => item,
            Some(Stop::Place(key)) => return self.hide_layout_place(key, true, cx),
            _ => return,
        };
        if !hideable(item) {
            self.layout_said(Some(cant_hide_text(item)), cx);
            return;
        }
        let said = change(cx, |s| {
            (!layout::is_hidden(item, s)).then(|| {
                layout::set_hidden(s, item, true);
                layout::hidden_text(item, true)
            })
        })
        .flatten();
        self.layout_said(said, cx);
    }

    /// A hidden item shows again (a click, or Enter on it).
    fn show_layout_item(&mut self, item: Item, cx: &mut Context<Self>) {
        let said = change(cx, |s| {
            layout::is_hidden(item, s).then(|| {
                layout::set_hidden(s, item, false);
                layout::hidden_text(item, false)
            })
        })
        .flatten();
        if let Some(editor) = self.edit.as_mut() {
            editor.cursor = Some(Stop::Piece(item));
        }
        self.layout_said(said, cx);
    }

    /// Enter or Space: a hidden item shows again, a state of the preview or a place of the tab
    /// strip is chosen, Reset puts the whole arrangement back as built, Cancel and Done close
    /// the editor.
    fn press_layout_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.layout_cursor(cx) {
            Some(Stop::Piece(item)) => self.show_layout_item(item, cx),
            Some(Stop::Place(key)) => self.hide_layout_place(key, false, cx),
            Some(Stop::Scene(scene)) => self.set_layout_scene(scene, cx),
            Some(Stop::Tabs(place)) => {
                let said = change(cx, |s| place_tabs(s, place)).flatten();
                self.layout_said(said, cx);
            }
            Some(Stop::Reset) => self.reset_layout_all(cx),
            Some(Stop::Cancel) => self.end_layout_edit(false, window, cx),
            Some(Stop::Done) => self.end_layout_edit(true, window, cx),
            None => {}
        }
    }

    /// `target` took the dragged item (see [`land`]); the keyboard goes to it.
    fn drop_layout_piece(
        &mut self,
        target: Target,
        item: Item,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.edit.as_mut() {
            editor.reorder.settle(item, window.mouse_position(), 1.);
            editor.drag_origin = None;
            editor.cursor = Some(Stop::Piece(item));
        }
        let scene = self.layout_scene();
        let said = change(cx, |s| land(s, target, item, scene)).flatten();
        // Let go on the bin, what can't be hidden says why.
        let said = said.or_else(|| {
            (target == Target::Tray && !takes(target, item)).then(|| cant_hide_text(item))
        });
        self.layout_said(said, cx);
    }

    /// "Reset all": the whole arrangement as built (Cancel still puts back what the editor found).
    fn reset_layout_all(&mut self, cx: &mut Context<Self>) {
        let changed = change(cx, |s| {
            let was = !layout::is_all_builtin(s);
            layout::reset_all(s);
            was
        })
        .unwrap_or(false);
        if changed {
            if let Some(editor) = self.edit.as_ref() {
                editor.reorder.moving();
            }
            self.layout_said(Some(t!("layout.reset_all_done").into_owned()), cx);
        }
    }

    /// Screen readers are told `said`, when something changed.
    fn layout_said(&mut self, said: Option<String>, cx: &mut Context<Self>) {
        if let Some(editor) = self.edit.as_mut()
            && said.is_some()
        {
            editor.said = said;
        }
        cx.notify();
    }

    /// Once a frame, before the window is built: the editor draws from where the window drew
    /// what it arranges in the last frame (`layout/marks.rs`), and its drag follows the
    /// window's. Nothing while it is closed.
    pub(super) fn begin_layout_frame(&self, cx: &App) {
        if let Some(editor) = self.edit.as_ref() {
            editor.marks.begin();
            let dragging = cx.has_active_drag();
            editor.reorder.frame(dragging);
            if !dragging {
                editor.dragging.set(None);
                editor.dragging_place.set(None);
            }
        }
    }

    /// What the editor's layer and its dock are drawn with this frame.
    fn layout_paint(&self, window: &Window, cx: &Context<Self>) -> Option<(Paint, Arrangement)> {
        let editor = self.edit.as_ref()?;
        let arrangement = self.layout_arrangement(editor.scene, cx);
        let drawn = editor.marks.seen();
        let paint = Paint {
            cursor: editor.cursor_in(&arrangement, &drawn),
            ring: editor.focus.is_focused(window) && window.last_input_was_keyboard(),
            reorder: Rc::clone(&editor.reorder),
            ws: cx.entity().downgrade(),
            drawn,
            viewport: window.viewport_size(),
            tags: RefCell::default(),
            dragging: editor.dragging.get(),
            rows: Rc::clone(&self.sidebar.read(cx).sections_flip),
            last_swap: Rc::clone(&editor.last_swap),
            dragging_place: editor.dragging_place.get(),
            last_place: Rc::clone(&editor.last_place),
            scene: editor.scene,
        };
        Some((paint, arrangement))
    }

    /// The editor, while it is open, as a layer over the window drawn as it is (the window's own
    /// controls take no pointer and no keys meanwhile): the content it doesn't arrange dimmed,
    /// each region's accent outline with its name, a handle over each item where the window
    /// draws it, the editor's own pane bar, and while a button of the navigation group is
    /// dragged, the places it can go. The dock is drawn apart, under the content
    /// ([`Self::render_layout_dock`]).
    pub(super) fn render_layout_editor(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let editor = self.edit.as_ref()?;
        let (paint, arrangement) = self.layout_paint(window, cx)?;
        let said = editor.said.clone();
        let scrim = paint.scrim();
        // The regions' names first: the places' go where those leave room.
        let outlines = paint.outlines(&arrangement, cx);
        let bar = paint.pane_bar(&arrangement, cx);
        let other = paint.other_pane_bar(&arrangement);
        let places = paint.places(&arrangement, cx);
        let real = paint.pieces(&arrangement, cx);
        let label = paint.hover_label(editor.hovered, &arrangement);
        Some(
            div()
                .id("layout-editor")
                .debug_selector(|| "layout-editor".to_owned())
                .track_focus(&editor.focus)
                .key_context("LayoutEditor")
                .a11y(gpui::Role::Group, t!("layout.edit"))
                .aria_description(t!("layout.keys"))
                .a11y_announce(move || said)
                .absolute()
                .inset_0()
                // The window under it shows, but takes no pointer.
                .occlude()
                .children(scrim)
                .children(outlines)
                .children(real)
                .children(other)
                .children(bar)
                // While a button of the navigation group is dragged, over everything.
                .children(places)
                .children(label)
                // The whole window says it is being edited: an accent edge along its border.
                .child(
                    div()
                        .debug_selector(|| "layout-edge".to_owned())
                        .absolute()
                        .inset_0()
                        .border_2()
                        .border_color(theme::signal_line())
                        .when(!window.is_maximized(), |d| d.rounded(theme::r_8())),
                )
                .into_any_element(),
        )
    }

    /// The dock, while the editor is open: under the window's content, which it pushes up
    /// rather than covers, and drawn over the editor's layer (deferred) so it takes the
    /// pointer. Its head has what the editor is, the hint (the tip the first time, with the
    /// accent and a close button; under the pointer, what the item is), Reset all, Cancel and
    /// Done; under it the preview of the pane bar's states, where the tabs go, and the bin at
    /// the end. It wraps at a narrow width and scrolls in a short window.
    pub(super) fn render_layout_dock(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let editor = self.edit.as_ref()?;
        let (paint, arrangement) = self.layout_paint(window, cx)?;
        let builtin = SettingsStore::try_global(cx)
            .is_none_or(|store| layout::is_all_builtin(&store.read(cx).settings));
        let preview = dock_group(
            t!("layout.scene").into(),
            scene_choices(&paint, editor.scene, cx),
        );
        let tabs = dock_group(
            t!("layout.strip_place").into(),
            tabs_choices(&paint, arrangement.tabs, cx),
        );
        let body = div()
            .flex()
            .items_start()
            .gap(theme::s_12())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .gap(theme::s_16())
                    .child(preview)
                    .child(tabs),
            )
            .child(layout_bin(paint.dragging, cx));
        let dock = div()
            .id("layout-dock")
            .debug_selector(|| "layout-dock".to_owned())
            .flex_none()
            .mt(theme::paper_gap())
            .mr(theme::paper_gap())
            .mb(theme::paper_gap())
            // A short window keeps most of its height for the content.
            .max_h(theme::scaled_px(260.).min(window.viewport_size().height * 0.36))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .px(theme::s_16())
            .py(theme::s_12())
            .rounded(theme::r_paper())
            .bg(theme::surface())
            .shadow(theme::elev_2())
            .text_size(theme::fs_13())
            .text_color(theme::text())
            .child(Self::layout_head(&paint, editor.tip, builtin, cx))
            .child(body);
        Some(gpui::deferred(marks::mark(dock, Mark::Dock)).into_any_element())
    }

    /// The dock's head: the pen and "Edit layout", the hint (the tip the first time, `tip`),
    /// Reset all (while something isn't as built), Cancel and Done on the right; it wraps when
    /// narrow.
    fn layout_head(paint: &Paint, tip: bool, builtin: bool, cx: &Context<Self>) -> Div {
        let hint = if tip {
            Self::layout_tip(cx)
        } else {
            // One line: where the row has no room it moves under the title whole, and cut
            // short only when the dock is narrower than it.
            div()
                .id("layout-hint")
                .debug_selector(|| "layout-hint".to_owned())
                .text_color(theme::text_muted())
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(t!("layout.tip"))
        };
        let reset = crate::components::Button::new("layout-reset", t!("layout.reset_all"))
            .size(crate::components::ButtonSize::Regular)
            .variant(crate::components::ButtonVariant::Subtle)
            .icon(Icon::Undo)
            .disabled(builtin)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.reset_layout_all(cx);
            }))
            .into_div();
        let cancel = crate::components::Button::new("layout-cancel", t!("confirm.cancel"))
            .size(crate::components::ButtonSize::Regular)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.end_layout_edit(false, window, cx);
            }))
            .into_div();
        let done = crate::components::Button::new("layout-done", t!("layout.done"))
            .variant(crate::components::ButtonVariant::Primary)
            .size(crate::components::ButtonSize::Regular)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.end_layout_edit(true, window, cx);
            }))
            .into_div();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme::s_8())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(theme::s_8())
                    .child(
                        svg()
                            .path(Icon::Rename.path())
                            .flex_none()
                            .size(theme::icon())
                            .text_color(theme::signal()),
                    )
                    .child(theme::type_dialog_title(div()).child(t!("layout.edit"))),
            )
            .child(hint.flex_1().min_w(theme::scaled_px(160.)))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(theme::s_8())
                    .child(paint.mark(reset, Stop::Reset))
                    .child(paint.mark(cancel, Stop::Cancel))
                    .child(paint.mark(done, Stop::Done)),
            )
    }

    /// The hint the first time the editor opens, until closed: with the accent and a close
    /// button; then it reads as the plain hint.
    fn layout_tip(cx: &Context<Self>) -> Stateful<Div> {
        let close = crate::components::IconButton::new(
            "layout-tip-close",
            Icon::Close,
            t!("palette.hint_close"),
        )
        .size(crate::components::IconButtonSize::Small)
        .quiet()
        .into_div()
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            if let Some(editor) = this.edit.as_mut() {
                editor.tip = false;
            }
            cx.notify();
        }));
        div()
            .id("layout-tip")
            .debug_selector(|| "layout-tip".to_owned())
            .a11y_live(gpui::Role::Status, t!("layout.tip"))
            .flex()
            .items_center()
            .gap(theme::s_6())
            .pl(theme::s_8())
            .pr(theme::s_2())
            .py(theme::s_2())
            .rounded(theme::r_8())
            .bg(theme::signal_tint())
            .text_color(theme::text())
            .child(
                svg()
                    .path(Icon::Info.path())
                    .flex_none()
                    .size(theme::icon())
                    .text_color(theme::signal()),
            )
            .child(div().flex_1().min_w_0().child(t!("layout.tip")))
            .child(close)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Let go on the bin an item is hidden, unless it can't be or is already; a button of the
    /// navigation group goes to the place it is let go on, before the button it is let go on.
    #[test]
    fn items_land_where_the_model_allows() {
        let mut s = Settings::default();
        let all = Scene::All;
        assert_eq!(
            land(&mut s, Target::Tray, Item::Cut, all),
            Some(layout::hidden_text(Item::Cut, true))
        );
        assert_eq!(s.pane_bar_hidden, ["cut"]);
        assert_eq!(land(&mut s, Target::Tray, Item::Cut, all), None, "already");
        // Back and Forward can be hidden too (#1046); the tabs can't.
        assert_eq!(
            land(&mut s, Target::Tray, Item::Back, all),
            Some(layout::hidden_text(Item::Back, true))
        );
        assert!(!s.nav_hidden.is_empty());
        s.nav_hidden.clear();
        assert_eq!(land(&mut s, Target::Tray, Item::Tabs, all), None);
        // Refresh goes alone; let go anywhere on the pane bar, it goes there.
        assert!(land(&mut s, Target::Item(Item::Sort), Item::Refresh, all).is_some());
        assert_eq!(layout::nav_order(NavPlace::PaneBar, &s), [Item::Refresh]);
        // Back let go on Refresh, at the other place: before it.
        assert!(land(&mut s, Target::Item(Item::Refresh), Item::Back, all).is_some());
        assert_eq!(
            layout::nav_order(NavPlace::PaneBar, &s),
            [Item::Back, Item::Refresh]
        );
        assert_eq!(
            layout::nav_order(NavPlace::SidebarTop, &s),
            [Item::Forward, Item::EditLayout]
        );
        // On a place, at its end.
        assert!(
            land(
                &mut s,
                Target::Nav(NavPlace::PaneBar),
                Item::EditLayout,
                all
            )
            .is_some()
        );
        assert_eq!(
            layout::nav_order(NavPlace::PaneBar, &s),
            [Item::Back, Item::Refresh, Item::EditLayout]
        );
        assert_eq!(
            land(&mut s, Target::Item(Item::Home), Item::Refresh, all),
            None
        );
    }

    /// The tabs' place is one choice of three: from the sidebar straight into the title bar
    /// (#388), into a row of their own, and back to the sidebar; the bin refuses what can't be
    /// hidden.
    #[test]
    fn the_tabs_place_is_chosen_and_the_bin_refuses() {
        let mut s = Settings::default();
        assert_eq!(TabsAt::of(&s), TabsAt::Sidebar);
        assert_eq!(place_tabs(&mut s, TabsAt::Sidebar), None);
        assert!(place_tabs(&mut s, TabsAt::TitleBar).is_some());
        assert_eq!(
            (s.tab_layout, s.tab_strip_place),
            (TabLayout::Horizontal, TabStripPlace::TitleBar)
        );
        assert_eq!(place_tabs(&mut s, TabsAt::TitleBar), None);
        assert!(place_tabs(&mut s, TabsAt::OwnRow).is_some());
        assert_eq!(s.tab_strip_place, TabStripPlace::OwnRow);
        assert!(place_tabs(&mut s, TabsAt::Sidebar).is_some());
        assert_eq!(s.tab_layout, TabLayout::Vertical);
        assert_eq!(
            s.tab_strip_place,
            TabStripPlace::OwnRow,
            "kept for the next time"
        );
        assert!(!takes(Target::Tray, Item::Tabs));
        for item in [Item::Back, Item::Forward, Item::EditLayout] {
            assert!(takes(Target::Tray, item), "{item:?}");
        }
    }

    /// Shift+Alt moves an item among the ones beside it; a button of the navigation group past
    /// an end goes on to the other place.
    #[test]
    fn shift_alt_moves_items_and_places() {
        let mut s = Settings::default();
        let all = Scene::All;
        assert_eq!(
            shift(&mut s, Item::Cut, KeyMove::Earlier, all),
            Some(layout::moved_text(Item::Cut, 3, 8))
        );
        assert_eq!(shift(&mut s, Item::Paste, KeyMove::Earlier, all), None);
        // Forward before Back in the sidebar's top row.
        assert!(shift(&mut s, Item::Forward, KeyMove::Earlier, all).is_some());
        assert_eq!(
            layout::nav_order(NavPlace::SidebarTop, &s)[..2],
            [Item::Forward, Item::Back]
        );
        // The pen, last there, on to the panes' bars.
        assert!(shift(&mut s, Item::EditLayout, KeyMove::Later, all).is_some());
        assert_eq!(layout::nav_order(NavPlace::PaneBar, &s), [Item::EditLayout]);
        assert!(shift(&mut s, Item::EditLayout, KeyMove::Earlier, all).is_some());
        assert!(layout::nav_order(NavPlace::PaneBar, &s).is_empty());
    }

    /// The preview shows the pane bar's buttons of one state only, in their order.
    #[test]
    fn a_scene_shows_the_bar_of_its_state() {
        let s = Settings::default();
        let plain = Arrangement::of(&s, Scene::Plain);
        assert_eq!(plain.actions, [Item::Paste, Item::NewFolder]);
        let selected = Arrangement::of(&s, Scene::Selected);
        assert_eq!(
            selected.actions,
            [
                Item::Open,
                Item::Cut,
                Item::Copy,
                Item::Rename,
                Item::Delete
            ]
        );
        assert!(!selected.tools.contains(&Item::Sync));
        let split = Arrangement::of(&s, Scene::Split);
        assert!(split.actions.contains(&Item::Peer) && split.tools.contains(&Item::Compare));
        assert_eq!(Arrangement::of(&s, Scene::All).actions.len(), 8);
    }

    /// Tab walks the sidebar's column first (its top row, its sections), the pane bar, the
    /// preview's states, the tabs' places, and the buttons; hidden items keep their place among
    /// them.
    #[test]
    fn the_keyboard_walks_the_window_in_reading_order() {
        let mut s = Settings::default();
        layout::set_hidden(&mut s, Item::Network, true);
        let stops = Arrangement::of(&s, Scene::All).stops();
        assert_eq!(stops[0], Stop::Piece(Item::Back));
        assert_eq!(stops[4], Stop::Piece(Item::Home));
        assert!(stops.contains(&Stop::Piece(Item::Shelf)));
        assert!(stops.contains(&Stop::Piece(Item::Network)), "in its place");
        assert!(
            stops.contains(&Stop::Tabs(TabsAt::TitleBar)),
            "with the tabs in the sidebar too"
        );
        assert_eq!(
            stops[stops.len() - 3..],
            [Stop::Reset, Stop::Cancel, Stop::Done]
        );
        layout::put_nav_at(&mut s, NavPlace::PaneBar);
        s.tab_layout = TabLayout::Horizontal;
        let stops = Arrangement::of(&s, Scene::All).stops();
        assert_eq!(stops[0], Stop::Piece(Item::Home));
        assert!(!stops.contains(&Stop::Piece(Item::Tabs)));
        let back = stops.iter().position(|s| *s == Stop::Piece(Item::Back));
        let paste = stops.iter().position(|s| *s == Stop::Piece(Item::Paste));
        let strip = stops
            .iter()
            .position(|s| *s == Stop::Tabs(TabsAt::TitleBar));
        assert!(back < paste && paste < strip, "{stops:?}");
    }
}
