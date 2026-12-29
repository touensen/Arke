// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Sidebar: favorite tiles, pins, This PC (an expandable folder tree), and tabs.
//!
//! Tree children are listed on a background thread (`Fs::read_dir`); the UI thread only renders results.
//! The tree under This PC follows the active pane's folder (#241): the folders down to it expand
//! by themselves and close again once it moves elsewhere.
//! Favorites, the Windows folders, This PC and Network each collapse to their heading
//! (remembered); Home doesn't. Every section but the tabs can be hidden from its heading's menu
//! (Home's, the Recycle Bin's and the Shelf's from their rows'), and shown again from the menu of
//! the sidebar's empty space (#323). The Recycle Bin, the Shelf and the Windows folders are
//! sections of their own since 0.13 (#1026, #1028, #1081). The tiles belong to Favorites,
//! under its heading (#648): hiding Home leaves them, hiding or collapsing Favorites takes them
//! too (#463). Tiles drag like
//! app icons on a phone (`workspace/tabdrag.rs`). A favorite (tile or list entry) dragged out of
//! the sidebar and let go there leaves the favorites, like an app dragged off the macOS Dock, with
//! Undo on a toast.
//! The context menu is the sidebar's own small menu (open in new tab, pin, favorites, ...).

use std::path::{Path, PathBuf};
use std::rc::Rc;

use arke_core::filetype::FileKind;
use gpui::{
    AnyElement, App, Bounds, Context, Div, Entity, Pixels, Point, ScrollHandle, SharedString,
    Subscription, Window, div, prelude::*,
};

use super::pindrop;
use super::sidebar_keys::{NavRow, Part};
use super::{Tab, Workspace};
use crate::assets::{Icon, archive_type};
use crate::explorer::drop_policy::Target as DropTarget;
use crate::explorer::{Added, DropPlace, Explorer, TakesDrops as _, kind_icon};
use crate::redraw::Stores;
use crate::shell::{KnownFolder, Place, PlaceKind};
use crate::text_input::TextInput;
use crate::theme;

use favorites::FavoriteRename;
use tree::Tree;

#[cfg(test)]
use super::tabdrag::PlaceRow;
#[cfg(test)]
use gpui::px;

mod actions;
mod favorites;
mod foot;
mod groups;
mod layout;
mod menu;
mod pin_drag;
mod sections;
mod submenu;
mod tabs;
mod tiles;
mod tree;
mod tree_run;
mod tree_watch;

pub(super) use favorites::{favorite_label, home_favorites, recycle_menu};
pub(super) use foot::{Place as DrawnAt, Shape, noting};
pub(super) use layout::{SectionRuns, TABS_GIVE_WAY, scrolling};
pub(super) use menu::{MenuFor, SidebarMenu, file_menu};
pub(super) use sections::{section_hidden, section_label, section_menu};
pub(super) use submenu::{OpenPlaceMenu, SubMenu};
pub(super) use tabs::tab_layout_button;
pub(super) use tiles::TILE_LIFT;
pub(super) use tree::{in_network_section, in_this_pc, place_default_name};
pub(super) use tree_run::Run;
pub(in crate::workspace) use tree_watch::TreeWatch;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SidebarAction {
    OpenInNewTab(PathBuf),
    /// A folder in a window of its own (#940).
    OpenInNewWindow(PathBuf),
    /// A drive's Windows menu, for the tools Windows adds to it (#1056): the file list's menu for
    /// the drive, with those items in it, where this menu was.
    MoreOptions(PathBuf),
    /// A folder in the other side of the active tab, which is split first if it isn't (#1024).
    OpenInSplit(PathBuf),
    TogglePin(PathBuf),
    /// Adds a file to the favorites, or takes it out (#348).
    TogglePinFile(PathBuf),
    /// Move a tile down to the pinned list.
    MoveToList(PathBuf),
    /// Move a pinned list entry up to the tiles.
    MoveToTiles(PathBuf),
    /// "Move to group ›" of a favorite (#1272): its submenu has the groups, "No group" and
    /// "New group…".
    GroupsFor(PathBuf),
    /// Moves a favorite into the group of this name, or out of the one it is in (`None`); `now`:
    /// it is in that one, so the row is checked and does nothing.
    MoveToGroup {
        path: PathBuf,
        group: Option<String>,
        now: bool,
    },
    /// Makes a group with the favorite in it, its title at once a box to name it in.
    NewGroup(PathBuf),
    /// Names a group in place.
    RenameGroup(String),
    /// Takes a group apart: its favorites stay, in none.
    DeleteGroup(String),
    /// "Show all as list" in the Favorites heading's menu, checked while every favorite is a row
    /// of the list (`true`): picked, they all go to the list, or back to the tiles (#924).
    FavoritesAsList(bool),
    /// A folder picked in the back or forward button's menu: `steps` down that pane's history,
    /// where `loc` was when the menu opened.
    HistoryJump {
        pane: gpui::EntityId,
        back: bool,
        steps: usize,
        loc: arke_core::Location,
    },
    /// The top row of a back or forward menu when the button goes to another tab first: one
    /// step across tabs, to pane `to` (showing `loc`).
    TimelineStep {
        back: bool,
        to: gpui::EntityId,
        loc: arke_core::Location,
    },
    CloseTab(usize),
    DuplicateTab(usize),
    CloseOtherTabs(usize),
    CloseAllTabs,
    /// Closes the unpinned tabs after this one (to its right, or below it in the vertical list).
    CloseTabsAfter(usize),
    /// Closes the tabs showing a folder an earlier tab shows (#440).
    CloseDuplicateTabs,
    /// Names a pinned tab in place.
    RenameTab(usize),
    TogglePinTab(usize),
    ReopenClosedTab,
    /// The tab goes to the window's other side, or with one folder shown beside it (#2089).
    TabToOtherSide(usize),
    /// The tab is shown beside the active one (#2278).
    TabBesideCurrent(usize),
    /// The tab's folder opens on the other side too (#2089).
    CopyTabToOtherSide(usize),
    Unsplit(usize),
    /// Close a split tab's active side (Ctrl+W).
    CloseSide(usize),
    /// A tab picked in the title row's "All tabs" list (tabs in the title bar).
    SwitchToTab(usize),
    /// A new tab, from the "All tabs" list when the title row had no room for "+".
    NewTab,

    /// "Save tabs as workspace…" in a tab's menu and the Tabs heading's: the card for a new
    /// workspace, which offers a name made from the tabs.
    SaveWorkspace,
    /// A saved workspace listed in a tab's menu, opened in one step; `tabs`: how many it has,
    /// shown beside its name.
    OpenWorkspace {
        name: String,
        tabs: usize,
        /// The window shows it now.
        now: bool,
    },
    /// The kept tabs that are in no workspace, among the saved ones; `now`: the window's own tabs
    /// are in none, and this is them.
    OpenUnsavedTabs {
        tabs: usize,
        now: bool,
    },
    /// The rows of a workspace's own menu, by its name.
    WorkspaceWindow(String),
    /// "Remember tabs automatically", checked while it does (`on`): picked, the other way.
    WorkspaceAuto {
        name: String,
        on: bool,
    },
    UpdateWorkspace(String),
    /// "Open first when Arke starts", checked the same way.
    WorkspaceFirst {
        name: String,
        on: bool,
    },
    RenameWorkspace(String),
    WorkspaceIcon(String),
    DeleteWorkspace(String),
    DeleteUnsavedTabs,
    /// "More workspaces…" after the saved workspaces a tab's menu lists, when there are more:
    /// the list of them all.
    MoreWorkspaces,
    /// The command palette (Ctrl+Shift+P), from a tab's menu with the tabs in the title bar.
    OpenCommandPalette,
    /// The tabs go to the sidebar, from a tab's menu with the tabs in the title bar (the strip's
    /// own row has a button for it).
    TabsToSide,
    /// Windows "Map network drive" dialog.
    MapDrive,
    /// Windows "Disconnect network drive" dialog.
    DisconnectDrive(PathBuf),
    /// Eject a removable drive.
    EjectDrive(PathBuf),
    /// Rename a mapped drive or network place in place (the name is Arke's own).
    RenamePlace(PathBuf),
    /// Give a favorite a name of its own, shown on its tile or row (#259).
    RenameFavorite(PathBuf),
    /// Choose a picture as a favorite's icon, shown only where the favorite is (#1205).
    ChooseIcon(PathBuf),
    /// Back to the icon the favorite has without one chosen.
    ResetIcon(PathBuf),
    /// Take a place (a drive, the user folder, a cloud folder, a WSL distribution, a Windows
    /// folder) off the sidebar on its own (#670, #688, #855, #947, #376); "Show hidden items" in
    /// the sidebar's menus puts it back.
    HidePlace(PathBuf),
    /// Remove from the sidebar Network section.
    ForgetShare(PathBuf),
    /// Remove a saved SFTP/WebDAV location (and its saved password).
    ForgetRemote(PathBuf),
    /// Take back the plain-http sign-in allowed for a WebDAV location (#252).
    RequireSecure(PathBuf),
    /// Add to or remove from global search's network locations.
    ToggleSearchNetwork(PathBuf),
    /// Window menu (right click on the title bar).
    WindowMinimize,
    WindowMaximize,
    WindowRestore,
    WindowClose,
    OpenSettings,
    OpenRecycleInNewTab,
    /// "Empty Recycle Bin" from the Recycle Bin row's menu (#679): opens the page, which asks
    /// first as its own button does.
    EmptyRecycleBin,
    /// "Restore all" from the same menu, asked first the same way.
    RestoreAllRecycled,
    /// The collapsed sidebar opens over the content on hover (#122).
    SetSidebarPeek(bool),
    /// "Expand to open folder" in the menu of the sidebar's empty space, checked while the tree
    /// follows the current folder (`true`): picked, it is turned off or on (#416).
    ToggleFollow(bool),
    /// Copy or move the shelf's items, or the selected ones, into the active tab's folder.
    ShelfToHere {
        is_move: bool,
    },
    ShelfClear,
    /// Takes an item off the shelf, with the others selected with it.
    ShelfRemove(PathBuf),
    /// Open a shelf item: a folder in the active tab, a file with its program.
    ShelfOpen(PathBuf),
    /// The shelf's items in a tab of their own.
    ShelfOpenTab,
    /// Go to a shelf item's folder and select it.
    ShelfReveal(PathBuf),
    /// A file (a recent file on Home): open it, go to it in its folder, copy its path, show its
    /// properties.
    OpenFile(PathBuf),
    /// A file that is an archive: goes to this place, the top of it.
    OpenAsFolder(PathBuf),
    RevealFile(PathBuf),
    /// Takes a recent file off Windows' recent list and off Home at once (#696).
    RemoveRecent(PathBuf),
    CopyPath(PathBuf),
    /// Puts the folder itself on the clipboard, to be pasted as a copy of it, beside "Copy path"
    /// (D#774: only the path was offered, and pasting it made a text file).
    CopyItem(PathBuf),
    /// Pastes the clipboard's files into a folder, a drive or a share.
    PasteInto(PathBuf),
    /// A folder of the tree itself, as the file list's commands do to one of its folders: cut it,
    /// name it (in its row) and delete it, for good with `forever` (Shift held).
    CutItem(PathBuf),
    RenameFolder(PathBuf),
    DeleteFolder {
        path: PathBuf,
        forever: bool,
    },
    /// Properties of a folder (`true`: no need to ask the disk) or a file.
    Properties(PathBuf, bool),
    /// A drive (or any folder): Windows Terminal there, File Explorer there.
    OpenTerminal(PathBuf),
    OpenInExplorer(PathBuf),
    /// Windows' Format dialog for a drive.
    FormatDrive(PathBuf),
    /// Windows' Disk Cleanup for a drive.
    DiskCleanup(PathBuf),
    /// Arranging a region: a row of its menu (`workspace/arrange.rs`).
    Layout(super::arrange::LayoutAction),
    /// Takes a part off Home, as its switch in Settings does.
    HideHomePart(crate::settings::HomePart),
    /// Settings, at what Home shows: where a hidden part comes back.
    HomeSettings,
}

/// The menu of a part's heading on Home, in the words the sidebar's headings use.
pub(super) fn home_part_menu(part: crate::settings::HomePart) -> Vec<SidebarRow> {
    use crate::settings::HomePart;
    let name = match part {
        HomePart::Favorites => t!("sidebar.favorites"),
        HomePart::Drives => t!("home.drives"),
        HomePart::Network => t!("home.network"),
        HomePart::Recent => t!("home.recent"),
    };
    vec![
        row(
            t!("layout.hide_item", name = name),
            SidebarAction::HideHomePart(part),
        ),
        row(t!("cmd.open_settings"), SidebarAction::HomeSettings),
    ]
}

/// One row of a sidebar or Home menu.
pub(super) type SidebarRow = (SharedString, SidebarAction);

fn row(label: std::borrow::Cow<'_, str>, action: SidebarAction) -> SidebarRow {
    (label.into_owned().into(), action)
}

/// How a dragged tile looks in its slot, for its copy under the pointer.
#[derive(Clone, Copy)]
struct TileLook {
    size: gpui::Size<Pixels>,
    large: bool,
    /// It is the current location (its icon in the accent color).
    here: bool,
}

/// A pinned folder being dragged, from the tiles or the list.
#[derive(Clone)]
pub(crate) struct DraggedPin {
    pub(super) path: PathBuf,
    label: SharedString,
    icon: Icon,
    /// Dragged from the tiles: reorders them live while over other tiles (`workspace/tabdrag.rs`).
    pub(super) from_tile: bool,
    /// From the tiles: how the tile looks, so the copy under the pointer is the tile itself.
    look: Option<TileLook>,
}

/// What the sidebar draws from the window's state, which the window keeps current
/// ([`Sidebar::set_props`]).
#[derive(Clone, Default, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each page flag mirrors one page the window can show; the sidebar compares them, not a state machine"
)]
pub(super) struct SidebarProps {
    /// Home is showing: a place being renamed is renamed there, not in the sidebar.
    pub(super) home_open: bool,
    /// The Recycle Bin is showing in the active tab: its row is marked like the current folder.
    pub(super) recycle_open: bool,
    /// Settings is showing in the active tab: its button is marked, and clicking it closes it.
    pub(super) settings_open: bool,
    /// What's New is showing in the active tab: Back closes it.
    pub(super) whats_new_open: bool,
    /// The welcome page is showing in the active tab: Back closes it, changing nothing.
    pub(super) welcome_open: bool,
    /// The window's active pane, whose places the sidebar lists and whose icons it draws.
    pub(super) view: Option<Entity<Explorer>>,
    /// Back's and Forward's tooltips, naming the folders they go to (`Workspace::nav_tip`).
    pub(super) nav_tips: (String, String),
    /// The saved workspace this window shows, named after the Tabs heading (#269).
    pub(super) workspace_name: Option<String>,
    /// The card for a new workspace is open: "+" stays marked, and closes it.
    pub(super) making_workspace: bool,
    /// The window's tabs.
    pub(super) tabs: TabsSnapshot,
}

impl SidebarProps {
    /// A page (Home, Settings, the Recycle Bin, What's New, the welcome page) covers the active
    /// tab: the folder under it isn't where the user is (#98).
    pub(super) const fn page_shown(&self) -> bool {
        self.home_open
            || self.settings_open
            || self.recycle_open
            || self.whats_new_open
            || self.welcome_open
    }
}

/// One tab as the sidebar's list, the column of icons and the strip on top draw it.
#[derive(Clone, PartialEq)]
pub(super) struct TabRow {
    /// The tab's identity: its row, its slide and its countdown are keyed by it.
    pub(super) id: u64,
    /// Each pane's title: the page's name over it (Home, Settings...) or its folder's.
    pub(super) titles: Vec<SharedString>,
    /// The icon of each pane that is on an archive opened as a folder, by the order of `titles`.
    pub(super) archives: Vec<Option<String>>,
    /// The drive, server or known folder (Downloads...) each pane is on; `None` in any other
    /// folder and under a page.
    pub(super) roots: Vec<Option<Root>>,
    /// Each pane's folder, whose own icon the tab shows (#1176); `None` under a page.
    pub(super) folders: Vec<Option<PathBuf>>,
    /// The page over the active pane, whose icon the tab shows instead of a folder's.
    pub(super) page: Option<Icon>,
    pub(super) pinned: bool,
    /// The side of a split tab that has the keyboard.
    pub(super) active_pane: usize,
    /// The full path of its folders, on hover (`Workspace::tip_of`).
    pub(super) tip: Option<String>,
    /// The serial of the flash it plays when asked for again in the background.
    pub(super) flash: Option<u32>,
    /// Where files dropped on it go: its active side's folder; none under a page.
    pub(super) drop_folder: Option<PathBuf>,
    /// Its active pane, which a drag resting on the tab brings forward.
    pub(super) view: gpui::WeakEntity<Explorer>,
}

impl TabRow {
    /// Two panes side by side.
    pub(super) const fn is_split(&self) -> bool {
        self.titles.len() > 1
    }

    /// What the folder of pane `pane` is drawn as: a folder, an archive opened as one, with the
    /// icon its file has in the list, or a drive, a server or a known folder, with the sidebar's.
    pub(super) fn folder_icon(&self, pane: usize) -> AnyElement {
        match self.archives.get(pane) {
            Some(Some(ext)) => crate::assets::archive_visual(ext, theme::icon()),
            _ => folder_or_root(self.root(pane)),
        }
    }

    /// The drive, server or known folder pane `pane` is on.
    pub(super) fn root(&self, pane: usize) -> Option<&Root> {
        self.roots.get(pane)?.as_ref()
    }

    /// The tab's whole name, as the drag card and the "All tabs" list give it: each side of a
    /// split tab, joined as `a | b`.
    pub(super) fn full_title(&self) -> SharedString {
        self.titles
            .iter()
            .map(SharedString::as_ref)
            .collect::<Vec<_>>()
            .join(" | ")
            .into()
    }

    /// What hovering the tab shows. A pinned tab is drawn narrow and may carry a name of its
    /// own, so it starts with its full title, then the full paths where they say more; the
    /// others show the paths alone.
    pub(super) fn hover_text(&self) -> Option<String> {
        if !self.pinned {
            return self.tip.clone();
        }
        let title = self.full_title();
        Some(match &self.tip {
            Some(tip) if tip.as_str() != title.as_ref() => format!("{title}\n{tip}"),
            _ => title.to_string(),
        })
    }

    /// What a screen reader adds to the tab's name: that it is pinned, then the paths.
    pub(super) fn description(&self) -> Option<String> {
        if !self.pinned {
            return self.tip.clone();
        }
        let pinned = t!("sidebar.tab_pinned");
        Some(match &self.tip {
            Some(tip) => format!("{pinned}\n{tip}"),
            None => pinned.into_owned(),
        })
    }
}

/// The window's tabs as the sidebar draws them (`Workspace::sidebar_props`). The drag of a tab
/// and the layout the tabs report stay with the window, which the strip on top shares: the
/// sidebar reaches them through the handles here.
#[derive(Clone, Default)]
pub(super) struct TabsSnapshot {
    pub(super) rows: Vec<TabRow>,
    /// The active tab.
    pub(super) active: usize,
    /// The tab the other side shows, with a strip over each side.
    pub(super) beside: Option<usize>,
    /// The tab being dragged (`TabDrag::tab`).
    pub(super) dragged: Option<usize>,
    /// The tabs' slides (`TabDrag::tabs`).
    pub(super) reorder: Rc<crate::reorder::Reorder<u64>>,
    /// Where the tabs are drawn (`Workspace::tab_layout`).
    pub(super) layout: Rc<std::cell::RefCell<super::tabmove::TabLayoutCache>>,
}

impl PartialEq for TabsSnapshot {
    fn eq(&self, other: &Self) -> bool {
        self.rows == other.rows
            && self.active == other.active
            && self.beside == other.beside
            && self.dragged == other.dragged
            && Rc::ptr_eq(&self.reorder, &other.reorder)
            && Rc::ptr_eq(&self.layout, &other.layout)
    }
}

/// A row of the places' lists, as it is known while the layout editor moves them: its section, the
/// `layout::marks::place_key` of the drive or folder it belongs to (0: none), and its place from
/// there.
pub(super) type SectionRow = (crate::layout::Item, u64, usize);

/// The sidebar's own state: its folder trees, scroll positions, keyboard, renames, highlights,
/// the favorites' drag and the collapsed sidebar's peek, apart from the window's tabs and panes.
/// A view of its own, which the workspace holds and puts in its left column: it draws from
/// [`SidebarProps`], and what it asks of the window comes as [`SidebarEvent`]s or runs on the
/// window ([`Sidebar::on_window`]).
pub(crate) struct Sidebar {
    /// The window this sidebar is in: drops and the rows' keyboard actions go to it.
    pub(super) workspace: gpui::WeakEntity<Workspace>,
    /// What the sidebar draws from the window's state, kept current by the window.
    pub(super) props: SidebarProps,
    /// The active pane, which the sidebar draws from (its places, its folder, Back and
    /// Forward): the sidebar redraws when it changes.
    view_watch: Option<(gpui::EntityId, Subscription)>,
    /// The same for the shared state it draws from: the settings, the shelf, the saved
    /// workspaces and the update badge.
    _stores_watch: Vec<Subscription>,
    /// The folder trees: open folders and listed children.
    pub(super) tree: Tree,
    /// The full sidebar open over the collapsed one (`rail.rs` keeps it).
    pub(super) peek: super::rail::Peek,
    /// The sidebar has the keyboard (F6, `sidebar_keys`).
    pub(super) focus: gpui::FocusHandle,
    /// Where dragged folders would be added to the sidebar, as of this frame (`pindrop.rs` keeps
    /// it).
    pub(super) pin_target: pindrop::PinTarget,
    /// The line between the places and the tabs is dragged: where the pointer took it and how
    /// tall the places were then (pixels), and how tall they are now.
    pub(super) places_divider: Option<(Pixels, Pixels, Pixels)>,
    /// The favorite being dragged, and the animation and hit testing that reorder the tiles and
    /// the list (`tabdrag.rs` keeps it).
    pub(super) favorite_drag: super::tabdrag::FavoriteDrag,
    /// The shelf's items are shown in the sidebar.
    pub(super) shelf_open: bool,
    /// The card that shows them: which are selected, and how far it is scrolled.
    pub(super) shelf: super::shelf_view::ShelfPanel,
    /// Ctrl+B or the button just expanded the sidebar: it slides out from the column of icons
    /// (see `Sidebar::render_full_sidebar`).
    pub(super) expand_cue: crate::motion::Cue,
    /// The lists that scroll on their own: places (pins, This PC, Network) and tabs, in the full
    /// sidebar and in the column of icons.
    pub(super) places_scroll: gpui::ScrollHandle,
    pub(super) tabs_scroll: gpui::ScrollHandle,
    /// The places list's scrollbar (#427): the tab list's, on the list above it.
    pub(super) places_bar: crate::scrollbar::ScrollbarDrag,
    /// The sections arranged below the tabs (`layout.rs`): their list and its scrollbar.
    pub(super) places_below_scroll: gpui::ScrollHandle,
    pub(super) places_below_bar: crate::scrollbar::ScrollbarDrag,
    /// Whether the favorites were drawn below the tabs last frame: the list their tiles scroll in.
    pub(super) tiles_below: std::cell::Cell<bool>,
    /// The vertical tab list's scrollbar (#323), and the tab last scrolled into view there (the
    /// active one, once each time it changes or the list changes height).
    pub(super) tabs_bar: crate::scrollbar::ScrollbarDrag,
    pub(super) tabs_revealed: std::cell::Cell<Option<(usize, gpui::Pixels)>>,
    /// The vertical tabs were drawn as a stack last time (`render_tab_stack`, #318).
    pub(super) tabs_stacked: std::cell::Cell<bool>,
    /// The tab the stack shows while the wheel turns its cards; `None` is the active tab.
    pub(super) tab_peek: std::cell::Cell<Option<usize>>,
    /// Each turn of the stack's cards (counted, so its animation plays once) and whether the
    /// new card comes from below (a later tab).
    pub(super) tab_turn: std::cell::Cell<(u64, bool)>,
    /// What the wheel has moved over the stack short of a whole card (smooth scrolling).
    pub(super) tab_wheel: std::cell::Cell<gpui::Pixels>,
    /// The column of icons' workspaces.
    pub(super) rail_foot_scroll: gpui::ScrollHandle,
    pub(super) rail_places_scroll: gpui::ScrollHandle,
    pub(super) rail_tabs_scroll: gpui::ScrollHandle,
    /// The column of icons' buttons for the sections arranged below the tabs.
    pub(super) rail_below_scroll: gpui::ScrollHandle,
    /// The mapped drive or network place being renamed in place.
    pub(super) place_rename: Option<super::place_rename::PlaceRename>,
    /// The favorite, or the group of them, being renamed in place (#259, #1272).
    pub(super) favorite_rename: Option<FavoriteRename>,
    /// The pinned tab being renamed in place.
    pub(super) tab_rename: Option<super::tab_rename::TabRename>,
    /// The folder the tree last followed, and how many places This PC had then.
    pub(super) followed: Option<(PathBuf, usize)>,
    /// A follow is already scheduled for after this frame (the sidebar draws from `&self`).
    pub(super) follow_pending: std::cell::Cell<bool>,
    /// Set to stop the previous follow's listing when the current folder changes again.
    pub(super) follow_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// The current folder's row is to be scrolled into view the next time it is drawn.
    pub(super) reveal: std::cell::Cell<bool>,
    /// The current folder is a favorite shown in the sidebar (a tile or a row of the list), drawn
    /// last frame: that favorite is the selected one, not the folder's row under This PC, which
    /// the tree still opens to (#424, #1486).
    pub(super) fav_here: std::cell::Cell<bool>,
    /// The window's scale factor as of the last frame: what a favorite's icon is asked for at
    /// (#761). The active view's own is only set while it draws a list, which a page hides.
    pub(super) window_scale: std::cell::Cell<f32>,
    /// The window's height as of the last frame: how many of a folder's rows can be in view.
    window_height: std::cell::Cell<Pixels>,
    /// The current folder's row in the tree (under This PC or Network) as drawn last: the list it
    /// is in and its index there. A favorite's own row isn't one.
    pub(super) here_row: std::cell::Cell<Option<(Part, usize)>>,
    /// The places were just scrolled to the current folder's row: next frame, a row of tiles cut
    /// in half at the top is scrolled on to a whole one (`Workspace::snap_tile_rows`).
    pub(super) snap_tiles: std::cell::Cell<bool>,
    /// Rows of favorite tiles drawn last frame.
    pub(super) tile_rows: std::cell::Cell<usize>,
    /// Index among the places of the tiles' grid drawn last frame: under the Favorites heading
    /// (and the rule above it), not first (#648).
    pub(super) tiles_item: std::cell::Cell<usize>,
    /// Height of the tile grid drawn last frame, with the "Move to the tiles" slot
    /// (`Workspace::keep_rows_under_tiles_still`).
    pub(super) grid_height: std::cell::Cell<Option<f32>>,
    /// A section heading was just clicked: its chevron turns and, expanding, its rows drop in.
    pub(super) section_cue: (Option<crate::settings::SidebarSection>, crate::motion::Cue),
    /// A group's title was just clicked (its name): the same for its favorites.
    pub(super) group_cue: (Option<String>, crate::motion::Cue),
    /// The Shelf row was just clicked: the same for its items.
    pub(super) shelf_cue: crate::motion::Cue,
    /// The icons a drag is over, which grow while it would be let go on them.
    pub(super) swell: crate::motion::Swell,
    /// The workspace just made, whose icon springs in.
    arrived: (Option<String>, crate::motion::Cue),
    /// The workspaces' icons in the bottom row, and the one it last scrolled to: the current one,
    /// once each time it changes.
    pub(super) foot_scroll: gpui::ScrollHandle,
    foot_revealed: std::cell::RefCell<Option<(Option<String>, usize)>>,
    /// Where the current workspace's icon and the tabs' heading are: their list opens there. The
    /// bottom row (the full sidebar's only) and its "+": a workspace's card does.
    foot_here: foot::Place,
    heading_at: foot::Place,
    pub(super) foot_row: foot::Place,
    pub(super) foot_plus: foot::Place,
    /// A cue drawn in the sidebar is still playing: the sidebar's `render` asks for the next
    /// frame once it is drawn (the functions that draw its rows have no `Window`; see
    /// `Sidebar::cue_progress`).
    pub(super) frame_wanted: std::cell::Cell<bool>,
    /// The keyboard in the sidebar (`sidebar_keys`).
    pub(super) keys: super::sidebar_keys::SidebarKeys,
    /// The highlight of the current folder among the places (a tile or a row) travels to the
    /// new one when it changes (#605).
    pub(super) places_glide: crate::motion::Glide<PathBuf>,
    /// The highlight of the active tab, in the sidebar's list or on the strip, the same way; the
    /// second one for the right side's strip.
    pub(super) tabs_glide: [crate::motion::Glide<u64>; 2],
    /// While the layout editor is open, the rows of the places' lists slide to their new places
    /// as its sections, or the drives and folders in them, change order (`edit_layout.rs`).
    pub(super) sections_flip: std::rc::Rc<crate::motion::Flip<SectionRow>>,
    /// Where each drive's or folder's rows start among the rows being drawn, with its
    /// `layout::marks::place_key`; only while the layout editor is open.
    pub(super) place_starts: std::cell::RefCell<Vec<(usize, u64)>>,
    /// Whether [`Self::sections_flip`] notes where the rows are (the editor is open).
    pub(super) sections_flip_on: std::cell::Cell<bool>,
}

impl Sidebar {
    pub(super) fn new(workspace: gpui::WeakEntity<Workspace>, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        Self {
            workspace,
            props: SidebarProps::default(),
            view_watch: None,
            _stores_watch: crate::redraw::follow(
                Stores::SETTINGS
                    | Stores::SHELF
                    | Stores::WORKSPACES
                    | Stores::UPDATE
                    | Stores::BIN
                    | Stores::DRIVES,
                cx,
            ),
            tree: Tree::default(),
            peek: super::rail::Peek::default(),
            focus,
            pin_target: pindrop::PinTarget::default(),
            places_divider: None,
            favorite_drag: super::tabdrag::FavoriteDrag::default(),
            shelf_open: false,
            shelf: super::shelf_view::ShelfPanel::new(cx),
            expand_cue: crate::motion::Cue::default(),
            places_scroll: ScrollHandle::new(),
            tabs_scroll: ScrollHandle::new(),
            places_bar: crate::scrollbar::ScrollbarDrag::default(),
            places_below_scroll: ScrollHandle::new(),
            places_below_bar: crate::scrollbar::ScrollbarDrag::default(),
            tiles_below: std::cell::Cell::new(false),
            tabs_bar: crate::scrollbar::ScrollbarDrag::default(),
            tabs_revealed: std::cell::Cell::new(None),
            tabs_stacked: std::cell::Cell::new(false),
            tab_peek: std::cell::Cell::new(None),
            tab_turn: std::cell::Cell::new((0, true)),
            tab_wheel: std::cell::Cell::new(gpui::px(0.)),
            rail_foot_scroll: ScrollHandle::new(),
            rail_places_scroll: ScrollHandle::new(),
            rail_tabs_scroll: ScrollHandle::new(),
            rail_below_scroll: ScrollHandle::new(),
            place_rename: None,
            favorite_rename: None,
            tab_rename: None,
            followed: None,
            follow_pending: std::cell::Cell::new(false),
            follow_cancel: None,
            reveal: std::cell::Cell::new(false),
            fav_here: std::cell::Cell::new(false),
            window_scale: std::cell::Cell::new(1.),
            window_height: std::cell::Cell::default(),
            here_row: std::cell::Cell::new(None),
            snap_tiles: std::cell::Cell::new(false),
            tile_rows: std::cell::Cell::new(0),
            tiles_item: std::cell::Cell::new(0),
            grid_height: std::cell::Cell::new(None),
            section_cue: (None, crate::motion::Cue::default()),
            group_cue: (None, crate::motion::Cue::default()),
            shelf_cue: crate::motion::Cue::default(),
            swell: crate::motion::Swell::default(),
            arrived: (None, crate::motion::Cue::default()),
            foot_scroll: ScrollHandle::new(),
            foot_revealed: std::cell::RefCell::default(),
            foot_here: foot::Place::default(),
            heading_at: foot::Place::default(),
            foot_row: foot::Place::default(),
            foot_plus: foot::Place::default(),
            frame_wanted: std::cell::Cell::new(false),
            keys: super::sidebar_keys::SidebarKeys::default(),
            places_glide: crate::motion::Glide::default(),
            tabs_glide: Default::default(),
            sections_flip: std::rc::Rc::default(),
            place_starts: std::cell::RefCell::default(),
            sections_flip_on: std::cell::Cell::new(false),
        }
    }

    /// The input of the rename in progress, if it is for `path`.
    pub(crate) fn place_rename_input(&self, path: &Path) -> Option<Entity<TextInput>> {
        self.place_rename
            .as_ref()
            .filter(|r| crate::place_names::key(&r.path) == crate::place_names::key(path))
            .map(|r| r.input.clone())
    }

    /// The box of the rename in progress, if it is for the tab `id`.
    pub(crate) fn tab_rename_input(&self, id: u64) -> Option<Entity<TextInput>> {
        self.tab_rename
            .as_ref()
            .filter(|r| r.id == id)
            .map(|r| r.input.clone())
    }

    /// The list the favorites' tiles scroll in: the places above the tabs, or the ones below.
    pub(super) fn tiles_scroll(&self) -> &ScrollHandle {
        self.list_scroll(if self.tiles_below.get() {
            Part::Below
        } else {
            Part::Above
        })
    }

    /// The list the places arranged in `part` scroll in: above the tabs, or below.
    pub(super) fn list_scroll(&self, part: Part) -> &ScrollHandle {
        if part == Part::Below {
            &self.places_below_scroll
        } else {
            &self.places_scroll
        }
    }

    /// The tree just opened to the current folder: scrolls its row into view if needed, once every
    /// section is drawn. It may be under Network, which is drawn on its own (#2477).
    pub(super) fn reveal_here(&self) {
        if self.reveal.replace(false)
            && let Some((part, ix)) = self.here_row.get()
        {
            self.list_scroll(part).scroll_to_item(ix);
            // Once it has scrolled: not leaving the tiles cut in half at the top.
            self.snap_tiles.set(true);
            self.frame_wanted.set(true);
        }
    }

    /// Scrolls the `part` of the sidebar the cursor's row is in, so the row (drawn at `row` last
    /// frame) is in view.
    pub(super) fn reveal_row(&self, row: Bounds<Pixels>, part: Part) {
        let scroll = match part {
            Part::Above => &self.places_scroll,
            Part::Below => &self.places_below_scroll,
            Part::Foot => {
                self.reveal_in_foot(row);
                return;
            }
        };
        let view = scroll.bounds();
        let offset = scroll.offset();
        let shift = if row.top() < view.top() {
            view.top() - row.top()
        } else if row.bottom() > view.bottom() {
            view.bottom() - row.bottom()
        } else {
            return;
        };
        let y = (offset.y + shift)
            .min(Pixels::ZERO)
            .max(-scroll.max_offset().y);
        scroll.set_offset(gpui::point(offset.x, y));
    }

    /// The row under the cursor, if it is still there.
    pub(super) fn cursor_row(&self) -> Option<NavRow> {
        let keys = &self.keys;
        let cursor = keys.cursor.borrow().clone()?;
        // Just moved to one that isn't drawn (`tree_run`), it is known all the same.
        keys.row(&cursor).or_else(|| self.run_row(&cursor))
    }

    /// Linear progress of `cue` for the sidebar's drawing code, which has no `Window`: while it
    /// plays, the frame being drawn asks for the next one (see the sidebar's `render`).
    pub(super) fn cue_progress(&self, cue: &crate::motion::Cue) -> Option<f32> {
        let t = cue.progress();
        if t.is_some() {
            self.frame_wanted.set(true);
        }
        t
    }

    /// A listener that runs on the window, as `cx.listener` does in the window's own drawing:
    /// what is dragged over or dropped on a favorite reorders the window's favorites and tabs.
    pub(super) fn on_window<E: ?Sized>(
        &self,
        listener: impl Fn(&mut Workspace, &E, &mut Window, &mut Context<Workspace>) + 'static,
    ) -> impl Fn(&E, &mut Window, &mut App) + 'static {
        let ws = self.workspace.clone();
        move |event: &E, window: &mut Window, cx: &mut App| {
            let _ = ws.update(cx, |this, cx| listener(this, event, window, cx));
        }
    }

    /// The window's state the sidebar draws from changed, or may have: redraws only if it did.
    pub(super) fn set_props(&mut self, props: SidebarProps, cx: &mut Context<Self>) {
        let view = props.view.as_ref().map(Entity::entity_id);
        if self.view_watch.as_ref().map(|(id, _)| *id) != view {
            self.view_watch = props
                .view
                .as_ref()
                .map(|v| (v.entity_id(), cx.observe(v, |_, _, cx| cx.notify())));
        }
        if self.props != props {
            self.props = props;
            cx.notify();
        }
    }

    /// The box to draw in the tree for `path`, while it is the place being renamed (Home draws
    /// it instead when it shows) or the folder (which only the tree has a row for).
    fn place_rename_box(&self, path: &Path) -> Option<Entity<TextInput>> {
        let folder = self.place_rename.as_ref().is_some_and(|r| r.folder);
        if self.props.home_open && !folder {
            return None;
        }
        self.place_rename_input(path)
    }
}

/// What tests read of the sidebar, as they would read it of the sidebar's view.
#[cfg(test)]
impl Sidebar {
    /// The sidebar's folder trees.
    pub(crate) const fn tree(&self) -> &Tree {
        &self.tree
    }

    /// The current folder's row under the favorites is the one drawn selected (the one under This
    /// PC isn't).
    pub(crate) fn favorite_selected(&self) -> bool {
        self.fav_here.get()
    }

    /// How far the places scroll past what is shown.
    pub(crate) fn places_overflow(&self) -> Pixels {
        self.places_scroll.max_offset().y
    }

    /// How far the places are scrolled.
    pub(crate) fn places_offset(&self) -> Pixels {
        self.places_scroll.offset().y
    }

    /// How far the vertical tab list scrolls past what is shown, and how far it is scrolled.
    pub(crate) fn tabs_scroll(&self) -> (Pixels, Pixels) {
        (self.tabs_scroll.max_offset().y, self.tabs_scroll.offset().y)
    }

    /// Key of the row under the sidebar's cursor.
    pub(crate) fn cursor(&self) -> Option<String> {
        self.keys.cursor.borrow().as_ref().map(ToString::to_string)
    }

    /// Where the tile at `path` slides in from (its offset from its slot), while it slides.
    pub(crate) fn tile_slide_from(&self, path: &Path) -> Option<(f32, f32)> {
        self.favorite_drag.tiles.sliding_from(&path.to_path_buf())
    }

    /// Where the pinned folder `path`'s row slides in from (its offset from where it is laid
    /// out, down), while it slides; `None` for the first row after the favorites (the Recycle
    /// Bin's, as built).
    pub(crate) fn list_row_slide_from(&self, path: Option<&Path>) -> Option<f32> {
        let key = path.map_or(PlaceRow::After(0), |p| PlaceRow::Pinned(p.to_path_buf(), 0));
        self.favorite_drag.rows.sliding_from(&key).map(|(_, dy)| dy)
    }

    /// The favorite tiles sliding from their old slots after a reorder, sorted.
    pub(crate) fn tiles_sliding(&self) -> Vec<PathBuf> {
        let mut sliding = self.favorite_drag.tiles.sliding();
        sliding.sort();
        sliding
    }

    /// Whether the full sidebar is open over the collapsed one.
    pub(crate) const fn peek_open(&self) -> bool {
        self.peek.is_open()
    }

    /// Sets the cue of the section heading last clicked playing or not.
    pub(crate) fn set_section_cue_playing(&mut self, playing: bool) {
        self.section_cue.1.set_playing_for_test(playing);
    }

    /// Changes each time expanding the sidebar plays its slide.
    pub(crate) const fn expand_serial(&self) -> u64 {
        self.expand_cue.serial()
    }

    /// Where the active tab's highlight is travelling from, while it travels (#605).
    pub(crate) fn tab_glide(&self) -> Option<Bounds<Pixels>> {
        self.tabs_glide[0].moving_from()
    }

    /// Scrolls the places `y` down from the top.
    pub(crate) fn scroll_places(&mut self, y: Pixels, cx: &mut Context<Self>) {
        self.places_scroll.set_offset(gpui::point(px(0.), -y));
        cx.notify();
    }
}

/// What the sidebar asks of the window it is in: it can't open tabs, navigate, expand a folder
/// (which lists it with the window's services) or build a menu that names tabs itself. The
/// workspace subscribes to these. More come as more of the sidebar draws itself.
pub(super) enum SidebarEvent {
    /// A row of `path` was clicked (`modifiers`: Ctrl opens it in a new tab).
    Open {
        path: PathBuf,
        modifiers: gpui::Modifiers,
    },
    /// A row of `path` was middle clicked: it opens in a new tab, or flashes the one it is in.
    OpenMiddle {
        path: PathBuf,
        modifiers: gpui::Modifiers,
    },
    /// The folder `path` of the tree under the favorites (`favorite`) or This PC is to expand
    /// or collapse.
    ToggleFolder { path: PathBuf, favorite: bool },
    /// One of the sidebar's actions, as a menu row would run it.
    Action(SidebarAction),
    /// A menu the sidebar built (a heading's) opens at `position`.
    OpenMenu {
        position: Point<Pixels>,
        items: Vec<SidebarRow>,
    },
    /// A tree row was right clicked at `position`: its menu (a favorite's at depth 0 under the
    /// favorites, a folder's otherwise).
    FolderMenu {
        path: PathBuf,
        depth: usize,
        favorite: bool,
        position: Point<Pixels>,
    },
}

impl gpui::EventEmitter<SidebarEvent> for Sidebar {}

/// Display name: the folder name (an archive's is its file's), or the full path for a drive root
/// (C:\).
pub(super) fn display_name(path: &Path) -> String {
    crate::place_names::folder_name(path)
}

/// Name of a history entry: its folder's name, or the page's title.
pub(super) fn location_name(loc: &arke_core::Location) -> String {
    match loc {
        arke_core::Location::Folder(path) => display_name(path),
        arke_core::Location::Page(arke_core::NavPage::Home) => t!("home.title").into_owned(),
        arke_core::Location::Page(arke_core::NavPage::RecycleBin) => {
            t!("recycle.title").into_owned()
        }
    }
}

/// Icon for known folders and drives, shared by the sidebar and Ctrl+T.
pub(crate) const fn place_icon(kind: PlaceKind) -> Icon {
    match kind {
        PlaceKind::Folder(kf) => known_icon(kf),
        PlaceKind::Drive { remote: true, .. } => Icon::NetDrive,
        PlaceKind::Drive { .. } => Icon::Drive,
        PlaceKind::Wsl => Icon::Terminal,
        PlaceKind::Phone => Icon::Phone,
        PlaceKind::Cloud => Icon::Cloud,
    }
}

/// The icon of `path` where it is a root, which is in no other folder: a drive, a phone or a Linux
/// distribution as its place in the sidebar has it (`places`), and a server or one of its shares.
/// `None` for any other folder. From the places known and the path's text alone: it is asked while
/// drawing, and touches neither the disk nor the network.
pub(crate) fn root_icon(path: &Path, places: &[Place]) -> Option<Icon> {
    // Only roots are compared, so this stays a look at a few bytes for each place.
    let listed = places.iter().find(|place| {
        matches!(
            place.kind,
            PlaceKind::Drive { .. } | PlaceKind::Wsl | PlaceKind::Phone
        ) && bare_text(&place.path).eq_ignore_ascii_case(bare_text(path))
    });
    if let Some(place) = listed {
        return Some(place_icon(place.kind));
    }
    if let Some(url) = arke_core::remote::RemoteUrl::from_path(path) {
        // A phone that was just unplugged is still one.
        let icon = if url.scheme.is_mtp() {
            Icon::Phone
        } else {
            Icon::NetDrive
        };
        return url.is_root().then_some(icon);
    }
    let share = arke_core::net::is_share_root(path);
    if arke_core::net::is_wsl(path) {
        return share.then_some(Icon::Terminal);
    }
    if share || arke_core::net::bare_server(path).is_some() {
        return Some(Icon::NetDrive);
    }
    // A drive that isn't listed, such as a stick that was just taken out.
    (path.has_root() && path.parent().is_none()).then_some(Icon::Drive)
}

/// A drive, a phone, a distribution or a server, or one of the user's own folders (Downloads...),
/// for showing where something is: its icon and what tells it apart from the others
/// ([`crate::assets::place_visual`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Root {
    icon: Icon,
    path: PathBuf,
}

impl Root {
    /// `path` if it is one: a root ([`root_icon`]), or a folder `known` has, wherever it was moved
    /// to, with the icon it has in the sidebar (#2622).
    pub(super) fn of(
        path: &Path,
        places: &[Place],
        known: &crate::known_places::KnownMap,
    ) -> Option<Self> {
        let icon = root_icon(path, places).or_else(|| known.kind_of(path).map(known_icon))?;
        Some(Self {
            icon,
            path: path.to_path_buf(),
        })
    }
}

/// What a dragged tab is drawn with: the icon of the page it shows (Home, Settings), else what
/// [`folder_or_root`] draws.
pub(super) fn page_or_root(page: Option<Icon>, root: Option<&Root>) -> AnyElement {
    page.map_or_else(|| folder_or_root(root), page_visual)
}

/// A page's icon as its tab has it.
pub(super) fn page_visual(icon: Icon) -> AnyElement {
    gpui::svg()
        .path(icon.path())
        .size(theme::icon())
        .flex_none()
        .text_color(theme::text_muted())
        .into_any_element()
}

/// The icon of the root or the known folder a folder is, or of an ordinary folder.
pub(super) fn folder_or_root(root: Option<&Root>) -> AnyElement {
    match root {
        Some(Root { icon, path }) => {
            crate::assets::place_visual(path, *icon, theme::icon(), theme::text_muted())
        }
        None => kind_icon(FileKind::Folder, theme::icon()),
    }
}

/// `path`'s text without separators at its end (`C:\` and `C:` are one drive).
fn bare_text(path: &Path) -> &[u8] {
    let mut text = path.as_os_str().as_encoded_bytes();
    while let [rest @ .., b'\\' | b'/'] = text {
        text = rest;
    }
    text
}

pub(super) const fn known_icon(kf: KnownFolder) -> Icon {
    match kf {
        // A person, not the house: the house is the Home page.
        KnownFolder::Profile => Icon::KfUser,
        KnownFolder::Desktop => Icon::KfDesktop,
        KnownFolder::Downloads => Icon::KfDownload,
        KnownFolder::Documents => Icon::KfDocuments,
        KnownFolder::Pictures => Icon::KfPictures,
        KnownFolder::Music => Icon::KfMusic,
        KnownFolder::Videos => Icon::KfVideos,
    }
}

/// Lets sidebar items take dropped files, from Arke or from Windows Explorer, as the drop policy
/// says for `place`, with its countdown's bar.
trait FileDropTarget: Sized {
    fn with_file_drop(self, place: DropPlace, cx: &App) -> Self;
}

impl FileDropTarget for gpui::Stateful<gpui::Div> {
    fn with_file_drop(self, place: DropPlace, cx: &App) -> Self {
        self.relative()
            .children(place.spring_bar(cx))
            .drop_target(place)
    }
}

impl Workspace {
    /// The spring-loading target for a drag resting on a place of window `ws`: its current tab.
    pub(super) fn tab_target(ws: &gpui::WeakEntity<Self>) -> crate::spring::Target {
        crate::spring::Target::Workspace(ws.clone())
    }

    /// The shelf (its sidebar row, the rail's button) as a place that takes file drags: they join
    /// it.
    pub(super) fn shelf_drop_place(key: &str, ws: gpui::WeakEntity<Self>) -> DropPlace {
        DropPlace::new(DropTarget::Shelf, Self::tab_target(&ws))
            .key(key.to_owned())
            .on_add(move |added, _, cx| {
                if let Added::Shelf(items) = added {
                    let _ = ws.update(cx, |ws, cx| ws.add_to_shelf_from_drop(items, cx));
                }
            })
    }
}

impl Workspace {
    /// A tab row's element id, keyed by the tab's identity rather than its place: GPUI keeps the
    /// hover and tooltip state per id, so a place-based id left a moved tab with the tooltip of
    /// the tab that used to sit there.
    #[cfg(test)]
    pub(crate) fn tab_row_id(&self, ix: usize) -> gpui::ElementId {
        ("tab", self.tabs.get(ix).map_or(u64::MAX, |t| t.id)).into()
    }

    /// What a tab shows on hover: the full path of its folder (one line per side of a split
    /// tab); a page's own name for Home, Settings and the like.
    #[cfg(test)]
    pub(crate) fn tab_tip(&self, ix: usize, cx: &App) -> Option<String> {
        let tab = self.tabs.get(ix)?;
        Self::tip_of(tab, &self.pane_pages(tab), cx)
    }

    /// The page over each of `tab`'s panes, as [`Self::page_title`] gives it. A tab's row asks
    /// for them once, for its titles, its tooltip and its icon.
    fn pane_pages(&self, tab: &Tab) -> Vec<Option<(String, Icon)>> {
        tab.panes
            .iter()
            .map(|p| self.page_title(p.view.entity_id()))
            .collect()
    }

    /// [`Self::tab_tip`] from `pages`, the [`Self::pane_pages`] of `tab`.
    fn tip_of(tab: &Tab, pages: &[Option<(String, Icon)>], cx: &App) -> Option<String> {
        let lines: Vec<String> = tab
            .panes
            .iter()
            .zip(pages)
            .filter_map(|(p, page)| match page {
                Some((title, _)) => Some(title.clone()),
                None => p
                    .view
                    .read(cx)
                    .display_path()
                    .map(arke_core::path::shown_text),
            })
            .collect();
        (!lines.is_empty()).then(|| {
            lines.join(
                "
",
            )
        })
    }
}

impl Workspace {
    /// The name a pinned tab was given (`tab_rename.rs`), if it has one.
    pub(super) fn own_name(tab: &Tab) -> Option<&str> {
        tab.name.as_deref().filter(|_| tab.pinned)
    }

    /// What the sidebar draws from the window's state this frame: the pages over the active tab,
    /// the active pane, the tabs. The sidebar redraws only when it changed.
    pub(super) fn sidebar_props(&self, cx: &mut App) -> SidebarProps {
        let mut rows = Vec::with_capacity(self.tabs.len());
        let active = self.active_view().read(cx);
        let places = std::sync::Arc::clone(&active.places);
        let known = std::sync::Arc::clone(&active.known);
        for (ix, tab) in self.tabs.iter().enumerate() {
            // Tabs showing Home, Settings or the Recycle Bin use that page's name and icon.
            let pages = self.pane_pages(tab);
            let mut titles: Vec<SharedString> = tab
                .panes
                .iter()
                .zip(&pages)
                .map(|(p, page)| {
                    page.as_ref().map_or_else(
                        || p.view.read(cx).tab_title(),
                        |(title, _)| title.clone().into(),
                    )
                })
                .collect();
            // A pinned tab's own name takes the place of its folder's.
            if let Some(name) = Self::own_name(tab)
                && let [only] = titles.as_mut_slice()
                && pages.first().is_some_and(Option::is_none)
            {
                *only = name.to_owned().into();
            }
            rows.push(TabRow {
                id: tab.id,
                page: pages
                    .get(tab.active_pane)
                    .and_then(Option::as_ref)
                    .map(|&(_, icon)| icon)
                    .or_else(|| (tab.view().read(cx).shows_shelf()).then_some(Icon::Shelf)),
                tip: Self::tip_of(tab, &pages, cx),
                archives: tab
                    .panes
                    .iter()
                    .map(|p| p.view.read(cx).display_path().and_then(archive_type))
                    .collect(),
                roots: tab
                    .panes
                    .iter()
                    .zip(&pages)
                    .map(|(p, page)| {
                        let folder = p.view.read(cx).display_path();
                        let folder = folder.filter(|_| page.is_none());
                        folder.and_then(|path| Root::of(path, &places, &known))
                    })
                    .collect(),
                folders: tab
                    .panes
                    .iter()
                    .zip(&pages)
                    .map(|(p, page)| {
                        let folder = p.view.read(cx).display_path();
                        folder.filter(|_| page.is_none()).map(Path::to_path_buf)
                    })
                    .collect(),
                titles,
                pinned: tab.pinned,
                active_pane: tab.active_pane,
                flash: self.tab_flash(ix),
                drop_folder: self.tab_drop_folder(ix, cx),
                view: tab.view().downgrade(),
            });
        }
        let tabs = TabsSnapshot {
            rows,
            active: self.active,
            beside: self.beside_tab().filter(|_| self.two_strips()),
            dragged: self.tab_drag.tab,
            reorder: Rc::clone(&self.tab_drag.tabs),
            layout: Rc::clone(&self.tab_layout),
        };
        SidebarProps {
            home_open: self.home_open(),
            recycle_open: self.recycle_open(),
            settings_open: self.settings_open(),
            whats_new_open: self.whats_new_open(),
            welcome_open: self.welcome_open(),
            view: Some(self.active_view().clone()),
            nav_tips: (self.nav_tip(true, cx), self.nav_tip(false, cx)),
            workspace_name: self.shown_workspace_name(cx),
            making_workspace: self.making_workspace(cx),
            tabs,
        }
    }
}

/// The sidebar draws itself: the places, the tabs, the rows above and below them. What it does
/// to the window's tabs and panes goes through [`Sidebar::on_window`].
impl Sidebar {
    /// The folder the sidebar marks as the current location: none while a page (Home,
    /// Settings...) covers the active tab, as the folder under it isn't where the user is (#98).
    pub(super) fn here(&self, cx: &App) -> Option<PathBuf> {
        if self.props.page_shown() {
            return None;
        }
        self.props
            .view
            .as_ref()?
            .read(cx)
            .display_path()
            .map(Path::to_path_buf)
    }

    /// The full sidebar in its column. Just expanded, it slides out from behind where the column of
    /// icons was (its right edge starting at the column's) while it fades in; it is in place and
    /// takes clicks from the first frame.
    fn render_full_sidebar(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let body = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .children(self.render_brand_row(cx))
            // Above the places while it is the first section (R-10); among them otherwise.
            .children(
                Self::home_sticky(cx)
                    .then(|| self.render_home_button(false, cx))
                    .flatten(),
            )
            .child(self.render_places_and_tabs(cx));
        self.expand_cue.slide(
            body,
            window,
            crate::motion::ease_out_soft,
            -Workspace::drawer_travel(),
            0.,
        )
    }
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::redraw::drawing(cx.entity_id());
        self.window_scale.set(window.scale_factor());
        self.window_height.set(window.viewport_size().height);
        // Each is noted again where it is drawn, if it still is.
        for place in [
            &self.foot_here,
            &self.heading_at,
            &self.foot_row,
            &self.foot_plus,
        ] {
            place.forget();
        }
        // The layout editor open: the places' rows note where they are, to slide when the
        // sections change order.
        let editing = crate::layout::marks::on();
        if editing != self.sections_flip_on.get() {
            if editing {
                self.sections_flip.start();
            } else {
                self.sections_flip.stop();
            }
            self.sections_flip_on.set(editing);
        }
        self.sections_flip.frame();
        let collapsed = theme::sidebar_collapsed();
        // The column takes its new width at once (see `Workspace::slide_sidebar`): only the full
        // sidebar slides, so the panes are laid out once, at their new size.
        let column = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .when(collapsed, |d| d.child(self.render_rail(window, cx)))
            .children(self.render_peek(cx))
            .when(!collapsed, |d| {
                d.child(self.render_full_sidebar(window, cx))
            });
        // A transition drawn in the sidebar (rows dropping in, a tab just opened to scroll to) is
        // still playing.
        if self.frame_wanted.take() {
            window.request_animation_frame();
        }
        column
    }
}

#[cfg(test)]
impl Workspace {
    /// The sidebar, which tests read and drive as a view of its own.
    pub(crate) const fn sidebar(&self) -> &Entity<Sidebar> {
        &self.sidebar
    }
}

/// Highlight for the active tab: a paper surface, lifted a little in the dark theme so it stands
/// out from the frame (#1150); the selection's wash when the frame is the paper already (#576).
/// Background and border are drawn on this layer, text above it. The tab changes at once; the
/// highlight travels to it (`motion::Glide`, see [`here_look`]) and this layer is drawn once it
/// is there.
fn here_layer() -> AnyElement {
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .rounded(theme::r_8())
        .bg(theme::here_fill())
        // The outline goes inside: a shadow outside is cut off where a tile or a row touches the
        // edge of the scrolling sidebar (#220).
        .border_1()
        .border_color(theme::here_line())
        .into_any_element()
}

/// How the tab the other side shows looks on its strip: there, but not in use.
fn beside_look() -> crate::motion::Look {
    crate::motion::Look {
        fill: theme::wash_strong(),
        line: None,
        radius: theme::r_8(),
    }
}

/// How [`here_layer`] looks, for its highlight travelling between tiles and tabs.
fn here_look() -> crate::motion::Look {
    crate::motion::Look {
        fill: theme::here_fill(),
        line: Some(theme::here_line()),
        radius: theme::r_8(),
    }
}

/// A drive came or went: every window's sidebar reads its drives again (#330), the drives read
/// once and the list shared by all panes of all windows.
pub(crate) fn reload_places_everywhere(cx: &mut App) {
    let mut targets = Vec::new();
    for window in cx.windows() {
        if let Some(workspace) = window.downcast::<Workspace>() {
            let _ = workspace.update(cx, |ws, _, cx| targets.extend(ws.places_targets(cx)));
        }
    }
    crate::explorer::reload_places_of(targets);
}

/// A remote folder changed outside Arke's own operations (a program moved cut items out of it,
/// #529): the panes showing it, in every window, relist.
pub(crate) fn reload_remote_everywhere(folder: &Path, cx: &mut App) {
    for window in cx.windows() {
        if let Some(workspace) = window.downcast::<Workspace>() {
            let _ = workspace.update(cx, |ws, _, cx| ws.reload_remote(folder, None, cx));
        }
    }
}

/// Windows is removing or dismounting `drive` (from the taskbar or another app): every window moves
/// its tabs off it.
pub(crate) fn leave_drive_everywhere(drive: &Path, cx: &mut App) {
    for window in cx.windows() {
        if let Some(workspace) = window.downcast::<Workspace>() {
            let _ = workspace.update(cx, |ws, _, cx| ws.leave_drive(drive, cx));
        }
    }
}

#[cfg(test)]
mod tab_row_tests {
    use super::*;

    fn row(titles: &[&str], pinned: bool, tip: Option<&str>) -> TabRow {
        TabRow {
            id: 1,
            titles: titles
                .iter()
                .map(|t| SharedString::from((*t).to_owned()))
                .collect(),
            archives: Vec::new(),
            roots: Vec::new(),
            folders: Vec::new(),
            page: None,
            pinned,
            active_pane: 0,
            tip: tip.map(str::to_owned),
            flash: None,
            drop_folder: None,
            view: gpui::WeakEntity::new_invalid(),
        }
    }

    /// A drive, a share, a server, a phone and a Linux distribution have their place's icon
    /// wherever a folder is shown by its path (a tab, a history menu), however the path is
    /// written; a folder in them doesn't.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_root_has_the_icon_of_its_place() {
        let drive = |remote| PlaceKind::Drive {
            remote,
            space: None,
        };
        let places: Vec<Place> = [
            (r"C:\", drive(false)),
            (r"R:\", drive(true)),
            (r"C:\Users\me\Cloud", PlaceKind::Cloud),
            (r"\\wsl.localhost\Ubuntu", PlaceKind::Wsl),
            ("mtp://phone1", PlaceKind::Phone),
        ]
        .into_iter()
        .map(|(path, kind)| Place {
            label: String::new(),
            path: path.into(),
            kind,
        })
        .collect();
        for (path, icon) in [
            (r"C:\", Some(Icon::Drive)),
            (r"c:\", Some(Icon::Drive)),
            (r"R:\", Some(Icon::NetDrive)),
            // Taken out since: it was a drive all the same.
            (r"E:\", Some(Icon::Drive)),
            (r"C:\Users", None),
            (r"R:\media", None),
            (r"C:\Users\me\Cloud", None),
            (r"\\nas", Some(Icon::NetDrive)),
            (r"\\nas\media", Some(Icon::NetDrive)),
            (r"\\nas\media\", Some(Icon::NetDrive)),
            (r"\\nas\media\films", None),
            (r"\\wsl.localhost\Ubuntu\", Some(Icon::Terminal)),
            (r"\\wsl.localhost\Ubuntu\home", None),
            ("mtp://phone1", Some(Icon::Phone)),
            ("mtp://phone1/Internal storage", None),
            ("mtp://phone2/", Some(Icon::Phone)),
            ("ftp://nas/", Some(Icon::NetDrive)),
            ("sftp://me@nas/", Some(Icon::NetDrive)),
            ("sftp://me@nas/srv", None),
            ("https://nas/", Some(Icon::NetDrive)),
        ] {
            assert_eq!(root_icon(Path::new(path), &places), icon, "{path}");
        }
    }

    /// A tab on Downloads has the sidebar's icon for it, where Windows made the folder and where
    /// the user moved it (#2622); the folder left behind, and one in Downloads, are ordinary ones.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_known_folder_has_its_sidebar_icon_wherever_it_is() {
        let places = |downloads: &str| -> Vec<Place> {
            [
                (r"C:\Users\me", KnownFolder::Profile),
                (downloads, KnownFolder::Downloads),
            ]
            .into_iter()
            .map(|(path, kind)| Place {
                label: String::new(),
                path: path.into(),
                kind: PlaceKind::Folder(kind),
            })
            .collect()
        };
        let default = r"C:\Users\me\Downloads";
        for at in [default, r"D:\Mine\Downloads"] {
            let places = places(at);
            let known = crate::known_places::KnownMap::of(&places);
            let icon = |path: &str| Root::of(Path::new(path), &places, &known).map(|r| r.icon);
            assert_eq!(icon(at), Some(Icon::KfDownload), "{at}");
            assert_eq!(icon(&format!(r"{at}\new")), None, "{at}");
            if at != default {
                assert_eq!(icon(default), None);
            }
        }
    }

    /// #873: a pinned tab's hover starts with its full title (both sides of a split tab); the
    /// other tabs keep showing the paths alone.
    #[test]
    fn a_pinned_tab_hover_starts_with_its_full_title() {
        let pinned = row(&["Work", "Docs"], true, Some("C:\\a\nC:\\b"));
        assert_eq!(
            pinned.hover_text().as_deref(),
            Some("Work | Docs\nC:\\a\nC:\\b")
        );
        let plain = row(&["Work"], false, Some("C:\\a"));
        assert_eq!(plain.hover_text().as_deref(), Some("C:\\a"));
        let page = row(&["Home"], true, Some("Home"));
        assert_eq!(page.hover_text().as_deref(), Some("Home"));
        let no_tip = row(&["Work"], true, None);
        assert_eq!(no_tip.hover_text().as_deref(), Some("Work"));
    }
}
