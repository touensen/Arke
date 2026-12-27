// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The sidebar's menus (a folder's, a favorite's, a tab's, the window's, the back and
//! forward history's): their rows, and the panel they are drawn in.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use arke_core::archive_path::{in_archive, is_archive_root};
use arke_remote::mtp::Access as DeviceAccess;
use gpui::{
    AnimationExt, AnyElement, App, ClickEvent, Context, KeyDownEvent, MouseDownEvent,
    MouseMoveEvent, Pixels, Point, SharedString, Window, canvas, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::submenu::{HoverWait, RowBounds, opens_submenu};
use super::tree::place_default_name;
use super::{Root, SidebarAction, SidebarRow, folder_or_root, row};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::{
    Cues, MenuCommand, MenuConfirm, MenuDismiss, MenuDown, MenuEnd, MenuHome, MenuLeft, MenuRight,
    MenuUp, access_key_text, access_text, assign_access, fixed_by_path, glyph_for, submenu_chevron,
};
use crate::settings::{FAVORITES_MAX, Settings, SettingsStore};
use crate::shell::{Access, Place, PlaceKind};
use crate::theme::{self, UiFont as _};
use crate::workspace::{Tab, Workspace};

/// How many saved workspaces a tab's menu lists by name; the rest are in the list of them all.
const MENU_WORKSPACES: usize = 8;

/// Where a folder's menu was opened, for [`Workspace::folder_menu`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace) enum MenuFor {
    /// A row of the tree under This PC or Network, or a drive or network card on Home; `depth` 0
    /// is the place itself.
    Tree { depth: usize },
    /// A folder of the path bar, `depth` as in the tree. It has no Cut, Paste, Rename and Delete:
    /// the list is in it, and it has no row to type a name in.
    PathBar { depth: usize },
    /// A favorite in the sidebar: a tile, a row of a name too long for one, a pinned list row.
    Favorite,
    /// A favorite card on Home (Home shows the tiles only).
    HomeFavorite,
}

/// The command of the file list's menus that does what a row of the window's does, for a folder,
/// a drive or a file: the row is that one in the place's menu, with its icon, its switch in
/// Settings › Context menu, its place in the order there, and Windows' own row for it left out.
/// `None`: the window's own, which the list's menus don't have.
pub(super) const fn list_command(action: &SidebarAction) -> Option<MenuCommand> {
    use MenuCommand as C;
    use SidebarAction as A;
    Some(match action {
        A::OpenInNewTab(_) => C::OpenInNewTab,
        A::OpenInNewWindow(_) => C::OpenInNewWindow,
        A::OpenInSplit(_) => C::OpenInSplit,
        A::TogglePin(_) | A::TogglePinFile(_) => C::TogglePin,
        A::ToggleSearchNetwork(_) => C::ToggleSearchNetwork,
        A::OpenTerminal(_) => C::OpenTerminal,
        A::OpenInExplorer(_) => C::RevealInExplorer,
        A::CutItem(_) => C::Cut,
        A::CopyItem(_) => C::Copy,
        A::PasteInto(_) => C::PasteInto,
        A::RenameFolder(_) => C::Rename,
        A::DeleteFolder { .. } => C::Delete,
        A::CopyPath(_) => C::CopyPath,
        A::Properties(..) => C::Properties,
        A::MoreOptions(_) => C::MoreOptions,
        A::OpenFile(_) => C::Open,
        A::OpenAsFolder(_) => C::OpenAsFolder,
        A::RevealFile(_) => C::OpenFileLocation,
        _ => return None,
    })
}

/// The entry of Settings › Context menu (`menu_layout::ENTRIES`) of a row only a place's menu has:
/// each is moved and turned off on its own, as every row of the list's menus. A row that is
/// either of two (add or remove, move to the list or to the tiles) is one entry, as in the list.
/// `None`: a row of the window's own menus, which that page doesn't arrange.
pub(super) const fn place_entry(action: &SidebarAction) -> Option<&'static str> {
    use SidebarAction as A;
    Some(match action {
        A::MoveToList(_) | A::MoveToTiles(_) => "move_place",
        A::GroupsFor(_) => "move_group",
        // Its name and its icon: how it looks in the sidebar.
        A::RenamePlace(_) | A::RenameFavorite(_) | A::ChooseIcon(_) | A::ResetIcon(_) => {
            "rename_place"
        }
        A::HidePlace(_) => "hide_place",
        A::DisconnectDrive(_) => "disconnect",
        A::EjectDrive(_) => "eject",
        A::FormatDrive(_) => "format",
        A::DiskCleanup(_) => "cleanup",
        A::ForgetShare(_) | A::ForgetRemote(_) => "forget",
        A::RequireSecure(_) => "secure",
        A::RemoveRecent(_) => "remove_recent",
        _ => return None,
    })
}

/// The folder, drive or file a menu is of, and whether it is a folder: the one its "Copy path"
/// copies, which the menu of every place has and no other menu. `None`: one of the window's small
/// menus.
pub(super) fn menu_place(items: &[SidebarRow]) -> Option<(PathBuf, bool)> {
    let path = items.iter().find_map(|(_, action)| match action {
        SidebarAction::CopyPath(path) => Some(path.clone()),
        _ => None,
    })?;
    let file = |(_, action): &SidebarRow| matches!(action, SidebarAction::OpenFile(_));
    Some((path, !items.iter().any(file)))
}

/// The icon on the left of a menu row, as the file list's menu has one on each of Arke's own
/// rows. `None`: the row keeps the icon's room empty.
pub(super) const fn menu_glyph(action: &SidebarAction) -> Option<Icon> {
    use SidebarAction as A;
    if let Some(command) = list_command(action) {
        return glyph_for(command);
    }
    Some(match action {
        A::OpenRecycleInNewTab | A::SwitchToTab(_) | A::ShelfOpenTab => Icon::TabOpen,
        A::ShelfOpen(_) => Icon::Open,
        A::Unsplit(_)
        | A::TabToOtherSide(_)
        | A::TabBesideCurrent(_)
        | A::CopyTabToOtherSide(_) => Icon::Split,
        A::TogglePinTab(_) => Icon::Pin,
        A::MoveToList(_) => Icon::ViewList,
        A::MoveToTiles(_) => Icon::ViewGrid,
        A::HidePlace(_) | A::HideHomePart(_) => Icon::EyeOff,
        A::RenamePlace(_)
        | A::RenameFavorite(_)
        | A::RenameTab(_)
        | A::RenameWorkspace(_)
        | A::RenameGroup(_) => Icon::Rename,
        A::ChooseIcon(_) | A::WorkspaceIcon(_) => Icon::Image,
        A::ResetIcon(_) => Icon::Undo,
        A::ShelfToHere { is_move: false } => Icon::Copy,
        A::GroupsFor(_) | A::ShelfReveal(_) | A::HistoryJump { .. } | A::TimelineStep { .. } => {
            Icon::Folder
        }
        A::EjectDrive(_) => Icon::ArrowUp,
        A::FormatDrive(_) => Icon::Drive,
        A::DiskCleanup(_) | A::EmptyRecycleBin | A::DeleteWorkspace(_) | A::DeleteUnsavedTabs => {
            Icon::Trash
        }
        A::DisconnectDrive(_) => Icon::Power,
        A::MapDrive => Icon::NetDrive,
        A::RequireSecure(_) => Icon::Globe,
        A::ForgetShare(_)
        | A::ForgetRemote(_)
        | A::RemoveRecent(_)
        | A::ShelfRemove(_)
        | A::ShelfClear
        | A::CloseTab(_)
        | A::CloseSide(_)
        | A::DeleteGroup(_) => Icon::Close,
        A::DuplicateTab(_) => Icon::TabNew,
        A::NewTab | A::SaveWorkspace | A::NewGroup(_) => Icon::Plus,
        A::WorkspaceWindow(_) => Icon::External,
        A::UpdateWorkspace(_) => Icon::Refresh,
        A::OpenCommandPalette => Icon::Bolt,
        A::TabsToSide => Icon::TabsSide,
        A::ReopenClosedTab | A::RestoreAllRecycled => Icon::Restore,
        A::ShelfToHere { is_move: true } => Icon::Cut,
        A::WindowMinimize => Icon::WinMin,
        A::WindowMaximize => Icon::WinMax,
        A::WindowRestore => Icon::WinRestore,
        A::WindowClose => Icon::WinClose,
        A::OpenSettings | A::HomeSettings => Icon::Settings,
        A::SetSidebarPeek(_) => Icon::Sidebar,
        A::ToggleFollow(true)
        | A::FavoritesAsList(true)
        | A::WorkspaceAuto { on: true, .. }
        | A::WorkspaceFirst { on: true, .. } => Icon::Check,
        A::Layout(action) => return action.glyph(),
        // The file list's commands have theirs above. The saved workspaces have their own
        // pictures (`sidebar_menu_panel`).
        A::OpenInNewTab(_)
        | A::OpenInNewWindow(_)
        | A::OpenInSplit(_)
        | A::TogglePin(_)
        | A::TogglePinFile(_)
        | A::ToggleSearchNetwork(_)
        | A::OpenTerminal(_)
        | A::OpenInExplorer(_)
        | A::CutItem(_)
        | A::CopyItem(_)
        | A::PasteInto(_)
        | A::RenameFolder(_)
        | A::DeleteFolder { .. }
        | A::CopyPath(_)
        | A::Properties(..)
        | A::MoreOptions(_)
        | A::OpenFile(_)
        | A::OpenAsFolder(_)
        | A::RevealFile(_)
        | A::ToggleFollow(false)
        | A::FavoritesAsList(false)
        | A::CloseOtherTabs(_)
        | A::CloseAllTabs
        | A::CloseTabsAfter(_)
        | A::CloseDuplicateTabs
        | A::OpenWorkspace { .. }
        | A::OpenUnsavedTabs { .. }
        | A::MoveToGroup { .. }
        | A::WorkspaceAuto { on: false, .. }
        | A::WorkspaceFirst { on: false, .. }
        | A::MoreWorkspaces => return None,
    })
}

/// The picture of the workspace a row opens.
fn workspace_picture(action: &SidebarAction, cx: &App) -> Option<AnyElement> {
    match action {
        SidebarAction::OpenWorkspace { name, .. } => {
            let store = crate::saved_workspaces::WorkspaceStore::try_global(cx)?;
            Some(store.read(cx).workspaces().get(name)?.draw(theme::icon()))
        }
        SidebarAction::OpenUnsavedTabs { .. } => {
            Some(crate::workspace_icon::draw_unsaved(theme::icon()))
        }
        _ => None,
    }
}

/// The control a menu opens at, where the window draws it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::workspace) enum MenuAt {
    /// Over it (a button at the sidebar's foot).
    Above(gpui::Bounds<Pixels>),
    /// Under it.
    Below(gpui::Bounds<Pixels>),
}

/// The `access.*` name of the letter that picks a row, the same as the file list's menu has for
/// the same command (#795). `None` for the rows that take none: a history folder, a section.
fn access_name(label: &str, action: &SidebarAction) -> Option<&'static str> {
    use SidebarAction as A;
    Some(match action {
        A::OpenInNewTab(_) | A::OpenRecycleInNewTab => "open_tab",
        // "Add" and "Remove" are one row with two texts, and each has its own letter.
        A::TogglePin(_) if label != t!("sidebar.remove_favorite") => "fav_add",
        A::TogglePin(_) => "fav_remove",
        // Clear of a file's own rows, as in the list.
        A::TogglePinFile(_) if label != t!("sidebar.remove_favorite") => "fav_file_add",
        A::TogglePinFile(_) => "fav_file_remove",
        A::EmptyRecycleBin => "empty_bin",
        A::RestoreAllRecycled => "restore_all",
        A::MoveToList(_) => "move_list",
        A::MoveToTiles(_) => "move_tiles",
        A::GroupsFor(_) => "move_group",
        A::RenamePlace(_) | A::RenameFavorite(_) | A::RenameWorkspace(_) | A::RenameGroup(_) => {
            "rename"
        }
        A::DisconnectDrive(_) => "disconnect",
        A::EjectDrive(_) => "eject",
        A::FormatDrive(_) => "format",
        A::DiskCleanup(_) => "cleanup",
        A::ToggleSearchNetwork(_) => "search_net",
        A::ForgetShare(_) | A::ForgetRemote(_) => "forget",
        A::RequireSecure(_) => "secure",
        A::OpenTerminal(_) => "terminal",
        A::OpenInExplorer(_) => "open_explorer",
        A::CopyPath(_) => "copy_path",
        A::CopyItem(_) => "copy_item",
        A::Properties(..) => "props",
        A::OpenFile(_) | A::ShelfOpen(_) => "open",
        A::RevealFile(_) => "file_location",
        A::TogglePinTab(_) => "pin_tab",
        A::DuplicateTab(_) => "dup_tab",
        A::CloseTab(_) => "close_tab",
        A::CloseOtherTabs(_) => "close_others",
        A::CloseAllTabs => "close_all",
        A::CloseTabsAfter(_) => "close_right",
        A::CloseDuplicateTabs => "close_dups",
        A::RenameTab(_) => "rename_tab",
        A::ReopenClosedTab => "reopen_tab",
        A::TabToOtherSide(_) => "tab_side",
        A::TabBesideCurrent(_) => "tab_beside",
        A::CopyTabToOtherSide(_) => "tab_copy_side",
        A::Unsplit(_) => "unsplit",
        A::CloseSide(_) => "close_side",
        A::SaveWorkspace => "save_ws",
        A::WindowMinimize => "win_min",
        A::WindowMaximize => "win_max",
        A::WindowRestore => "win_restore",
        A::WindowClose => "win_close",
        A::OpenSettings => "settings",
        A::OpenInNewWindow(_) | A::WorkspaceWindow(_) => "new_window",
        A::OpenInSplit(_) => "open_split",
        A::MoreOptions(_) => "more",
        A::HidePlace(_) => "hide_place",
        A::ChooseIcon(_) | A::WorkspaceIcon(_) => "change_icon",
        A::ResetIcon(_) => "reset_icon",
        // The icon buttons have the list's own letters (`explorer/menu/side.rs`), and Paste has
        // none, as in the menu of a folder in the list. Nor has "Open as a folder".
        A::OpenAsFolder(_)
        | A::CutItem(_)
        | A::RenameFolder(_)
        | A::DeleteFolder { .. }
        | A::PasteInto(_)
        | A::MoveToGroup { .. }
        | A::NewGroup(_)
        | A::DeleteGroup(_)
        | A::MapDrive
        | A::RemoveRecent(_)
        | A::SetSidebarPeek(_)
        | A::ToggleFollow(_)
        | A::FavoritesAsList(_)
        | A::ShelfToHere { .. }
        | A::ShelfClear
        | A::ShelfRemove(_)
        | A::ShelfReveal(_)
        | A::ShelfOpenTab
        | A::HistoryJump { .. }
        | A::TimelineStep { .. }
        | A::SwitchToTab(_)
        | A::NewTab
        | A::OpenWorkspace { .. }
        | A::OpenUnsavedTabs { .. }
        | A::WorkspaceAuto { .. }
        | A::WorkspaceFirst { .. }
        | A::UpdateWorkspace(_)
        | A::DeleteWorkspace(_)
        | A::DeleteUnsavedTabs
        | A::MoreWorkspaces
        | A::OpenCommandPalette
        | A::TabsToSide
        | A::HideHomePart(_)
        | A::HomeSettings
        | A::Layout(_) => return None,
    })
}

/// The access keys of a menu's rows, one key to one row (`assign_access`).
pub(super) fn menu_access(items: &[SidebarRow]) -> Vec<Option<Access>> {
    let rows: Vec<(Option<&'static str>, &str)> = items
        .iter()
        .map(|(label, action)| (access_name(label, action), &**label))
        .collect();
    assign_access(&rows)
}

/// A line goes above row `ix`: it starts another group than the row above. "Save tabs as
/// workspace…" heads the saved ones in a tab's menu (#829); below them, in the list over the
/// sidebar's bottom row, it is parted from them.
pub(super) fn line_before(items: &[SidebarRow], ix: usize) -> bool {
    ix.checked_sub(1)
        .and_then(|above| items.get(above))
        .zip(items.get(ix))
        .is_some_and(|((_, a), (_, b))| {
            let heads = matches!(a, SidebarAction::SaveWorkspace)
                && matches!(b, SidebarAction::OpenWorkspace { .. });
            menu_group(a) != menu_group(b) && !heads
        })
}

/// Rows of one group stay together and a line parts the groups, as in the file list's menu: a
/// menu is built in this order, so the lines fall where the kind of action changes.
const fn menu_group(action: &SidebarAction) -> u8 {
    use SidebarAction as A;
    match action {
        A::OpenInNewTab(_)
        | A::OpenInNewWindow(_)
        | A::OpenInSplit(_)
        | A::OpenRecycleInNewTab
        | A::OpenFile(_)
        | A::OpenAsFolder(_)
        | A::RevealFile(_)
        | A::ShelfOpen(_)
        | A::ShelfOpenTab
        | A::ShelfReveal(_) => 0,
        A::TogglePin(_)
        | A::TogglePinFile(_)
        | A::MoveToList(_)
        | A::MoveToTiles(_)
        | A::GroupsFor(_)
        | A::MoveToGroup { .. }
        | A::RenamePlace(_)
        | A::RenameFavorite(_)
        | A::ChooseIcon(_)
        | A::ResetIcon(_)
        | A::HidePlace(_)
        | A::HideHomePart(_) => 1,
        // Below the groups a favorite can go to.
        A::NewGroup(_) => 33,
        // A group's own menu.
        A::RenameGroup(_) | A::DeleteGroup(_) => 34,
        // The Recycle Bin row's own commands, a group of their own between opening and the
        // favorites' rows; a recent file's own row, after its properties (in another menu).
        A::EmptyRecycleBin | A::RestoreAllRecycled | A::RemoveRecent(_) => 13,
        A::DisconnectDrive(_)
        | A::EjectDrive(_)
        | A::FormatDrive(_)
        | A::DiskCleanup(_)
        | A::ToggleSearchNetwork(_)
        | A::ForgetShare(_)
        | A::ForgetRemote(_)
        | A::RequireSecure(_)
        | A::MapDrive => 2,
        A::OpenTerminal(_)
        | A::OpenInExplorer(_)
        | A::CutItem(_)
        | A::CopyItem(_)
        | A::PasteInto(_)
        | A::RenameFolder(_)
        | A::DeleteFolder { .. }
        | A::CopyPath(_)
        | A::Properties(..)
        | A::MoreOptions(_) => 3,
        A::TogglePinTab(_) | A::RenameTab(_) | A::DuplicateTab(_) => 4,
        A::CloseTab(_)
        | A::CloseOtherTabs(_)
        | A::CloseTabsAfter(_)
        | A::CloseDuplicateTabs
        | A::CloseAllTabs
        | A::ReopenClosedTab => 5,
        A::TabToOtherSide(_)
        | A::TabBesideCurrent(_)
        | A::CopyTabToOtherSide(_)
        | A::Unsplit(_)
        | A::CloseSide(_) => 6,
        A::WindowMinimize | A::WindowMaximize | A::WindowRestore | A::WindowClose => 7,
        A::OpenSettings | A::HomeSettings => 8,
        A::ShelfToHere { .. } => 9,
        A::ShelfClear | A::ShelfRemove(_) => 10,
        A::HistoryJump { .. } | A::TimelineStep { .. } => 11,
        A::SetSidebarPeek(_) => 12,
        A::ToggleFollow(_) => 14,
        A::FavoritesAsList(_) => 15,
        // The "All tabs" list: the tabs, then what the title row had no room for.
        A::SwitchToTab(_) => 16,
        A::NewTab => 17,
        // A tab's menu with the tabs in the title bar: what the strip's own row has buttons for.
        A::OpenCommandPalette | A::TabsToSide => 18,
        // Saving the tabs as a workspace, and the saved ones to open.
        A::SaveWorkspace => 29,
        A::OpenWorkspace { .. } | A::OpenUnsavedTabs { .. } | A::MoreWorkspaces => 19,
        // A workspace's own menu.
        A::WorkspaceWindow(_) => 30,
        A::WorkspaceAuto { .. } | A::UpdateWorkspace(_) | A::WorkspaceFirst { .. } => 31,
        A::RenameWorkspace(_)
        | A::WorkspaceIcon(_)
        | A::DeleteWorkspace(_)
        | A::DeleteUnsavedTabs => 32,
        A::Layout(action) => 20 + action.group(),
    }
}

/// Whether a row shows a check: a setting the row turns off, which is on.
pub(super) const fn menu_checked(action: &SidebarAction) -> bool {
    matches!(
        action,
        SidebarAction::ToggleFollow(true)
            | SidebarAction::FavoritesAsList(true)
            | SidebarAction::WorkspaceAuto { on: true, .. }
            | SidebarAction::WorkspaceFirst { on: true, .. }
            | SidebarAction::OpenWorkspace { now: true, .. }
            | SidebarAction::OpenUnsavedTabs { now: true, .. }
            | SidebarAction::MoveToGroup { now: true, .. }
    )
}

/// The rows that delete something, drawn in the danger color.
const fn deletes(action: &SidebarAction) -> bool {
    matches!(
        action,
        SidebarAction::DeleteWorkspace(_) | SidebarAction::DeleteUnsavedTabs
    )
}

/// Whether `path` is the drive Windows runs from (`%SystemDrive%`).
fn is_system_drive(path: &Path) -> bool {
    std::env::var("SystemDrive").is_ok_and(|d| {
        path.to_string_lossy()
            .trim_end_matches('\\')
            .eq_ignore_ascii_case(d.trim_end_matches('\\'))
    })
}

/// Whether files can go into `path`, for Paste in its menu: any folder, drive or share, also one
/// that can't be deleted ([`is_plain_folder`]). Not a server, which only lists its shares, a
/// phone's top, which holds only its storages (what a device takes in a storage, it says: see
/// `can_paste_into`), a disc (`is_optical` says of a drive's root, without asking the disk), a
/// drive's Recycle Bin or a folder in an archive that can't be changed.
fn takes_files(path: &Path, places: &[Place], is_optical: impl Fn(&Path) -> bool) -> bool {
    if in_archive(path) {
        return fixed_by_path(path).is_none();
    }
    let phone = arke_core::remote::RemoteUrl::from_path(path)
        .is_some_and(|u| u.scheme.is_mtp() && u.is_root());
    let disc = || {
        places.iter().any(|p| {
            matches!(p.kind, PlaceKind::Drive { remote: false, .. })
                && path.starts_with(&p.path)
                && is_optical(&p.path)
        })
    };
    arke_core::net::bare_server(path).is_none() && !phone && !in_recycle_bin(path) && !disc()
}

/// Whether `path` is a drive's Recycle Bin or in it.
fn in_recycle_bin(path: &Path) -> bool {
    (path.components()).any(|c| c.as_os_str().eq_ignore_ascii_case("$Recycle.Bin"))
}

/// Whether the folder `path` of the sidebar's tree can be cut, renamed and deleted from its menu.
/// Not a drive, a server or a share of one, a place the sidebar or Windows keeps (the user's own
/// folders such as Documents, a cloud folder, a saved location), a phone's storage, or a folder
/// on a phone that said it doesn't let its folders be renamed or deleted (`device`, what it
/// allows there; #737), an archive or what is in one that can't be changed, nor what is in a
/// drive's Recycle Bin, which has its page.
fn is_plain_folder(
    path: &Path,
    places: &[Place],
    settings: &Settings,
    shares: &[PathBuf],
    device: Option<DeviceAccess>,
) -> bool {
    use arke_core::path::key;
    // A drive's root and a share have no parent.
    if path.parent().is_none() || arke_core::net::bare_server(path).is_some() {
        return false;
    }
    let changes = |url: &arke_core::remote::RemoteUrl| {
        let in_storage = arke_remote::mtp::segments(&url.path).len() > 1;
        in_storage && device.is_none_or(|device| device.rename && device.delete)
    };
    if arke_core::remote::RemoteUrl::from_path(path)
        .is_some_and(|url| url.is_root() || (url.scheme.is_mtp() && !changes(&url)))
    {
        return false;
    }
    let fixed = || is_archive_root(path) || fixed_by_path(path).is_some();
    if (in_archive(path) && fixed()) || in_recycle_bin(path) {
        return false;
    }
    let mine = key(path);
    let is_it = |place: &PathBuf| key(place) == mine;
    !(places.iter().any(|p| is_it(&p.path))
        || shares.iter().any(is_it)
        || settings.remote_places.iter().any(|p| is_it(&p.url)))
}

/// Whether the favorite `path` is the location the pane failed to open (its error page says
/// "not found" and the like). That is known from the pane's own background listing, so nothing
/// here touches the disk; a favorite not opened since it broke keeps its whole menu.
fn folder_is_gone(path: &Path, failed: Option<&crate::explorer::FailedNav>) -> bool {
    failed.is_some_and(|failed| arke_core::path::same(&failed.path, path))
}

/// The rows of a favorite's menu that still make sense with its folder gone: taking it off the
/// favorites, where it sits, its name, and copying its path.
const fn works_without_folder(action: &SidebarAction) -> bool {
    matches!(
        action,
        SidebarAction::TogglePin(_)
            | SidebarAction::MoveToList(_)
            | SidebarAction::MoveToTiles(_)
            | SidebarAction::GroupsFor(_)
            | SidebarAction::RenameFavorite(_)
            | SidebarAction::ChooseIcon(_)
            | SidebarAction::ResetIcon(_)
            | SidebarAction::CopyPath(_)
    )
}

/// How the favorite at `path` looks: the name (#259) and the icon (#1205) it shows, not the
/// place's own.
fn look_rows(path: &Path, settings: &Settings) -> Vec<SidebarRow> {
    let path = path.to_path_buf();
    let mut rows = vec![
        row(
            t!("menu.rename"),
            SidebarAction::RenameFavorite(path.clone()),
        ),
        row(
            t!("sidebar.change_icon"),
            SidebarAction::ChooseIcon(path.clone()),
        ),
    ];
    if settings.favorite_icon(&path).is_some() {
        rows.push(row(
            t!("sidebar.reset_icon"),
            SidebarAction::ResetIcon(path),
        ));
    }
    rows
}

/// "Move to group ›" of the favorite at `path` (#1272), in the sidebar, which shows the groups:
/// Home's cards don't have it.
fn group_row(path: &Path, at: MenuFor) -> Option<SidebarRow> {
    (at == MenuFor::Favorite).then(|| {
        row(
            t!("sidebar.move_to_group"),
            SidebarAction::GroupsFor(path.to_path_buf()),
        )
    })
}

/// The menu of a file outside the file list: a recent file on Home, or (`favorite`, where it was
/// opened) a favorite that is a file (#348), each with a row only it has. "Open file location"
/// goes to the file in Arke, as the same row does for a shortcut in the file list (File Explorer's
/// rows say "Windows File Explorer").
pub(in crate::workspace) fn file_menu(
    path: &Path,
    favorite: Option<MenuFor>,
    settings: &Settings,
) -> Vec<SidebarRow> {
    let path = path.to_path_buf();
    let mut items = vec![row(t!("menu.open"), SidebarAction::OpenFile(path.clone()))];
    if let Some(folder) = crate::explorer::enter::as_folder(&path) {
        items.push(row(
            t!("menu.open_as_folder"),
            SidebarAction::OpenAsFolder(folder),
        ));
    }
    items.extend([
        row(
            t!("menu.open_file_location"),
            SidebarAction::RevealFile(path.clone()),
        ),
        row(
            if settings.is_favorite_file(&path) {
                t!("sidebar.remove_favorite")
            } else {
                t!("sidebar.add_favorite")
            },
            SidebarAction::TogglePinFile(path.clone()),
        ),
    ]);
    if let Some(at) = favorite {
        items.extend(group_row(&path, at));
        items.extend(look_rows(&path, settings));
    }
    items.extend([
        row(t!("menu.copy"), SidebarAction::CopyItem(path.clone())),
        row(t!("menu.copy_path"), SidebarAction::CopyPath(path.clone())),
        row(
            t!("menu.properties"),
            SidebarAction::Properties(path.clone(), false),
        ),
        row(
            t!("menu.more_options"),
            SidebarAction::MoreOptions(path.clone()),
        ),
    ]);
    if favorite.is_none() {
        items.push(row(
            t!("menu.remove_recent"),
            SidebarAction::RemoveRecent(path),
        ));
    }
    items
}

pub(in crate::workspace) struct SidebarMenu {
    /// Where it was opened.
    pub(super) position: Point<Pixels>,
    /// The control it belongs to, if it isn't a right click's.
    from: Option<MenuAt>,
    pub(super) items: Vec<(SharedString, SidebarAction)>,
    /// The tabs when it opened: rows name tabs by index, so a tab opened or closed meanwhile
    /// would make them act on the wrong one; the menu closes instead.
    tabs: Vec<u64>,
    /// The window it is drawn in (`popup.rs`).
    pub(super) popup: crate::popup::Single,
    /// Where its rows that open a submenu were drawn.
    pub(super) rows: RowBounds,
    /// The keys while it is open: its element in the window takes the keyboard when it is first
    /// drawn, so the arrow keys, Enter and Esc work and a screen reader is in the menu (#795).
    pub(super) focus: gpui::FocusHandle,
    /// Whether it has taken the keyboard yet.
    has_keys: bool,
    /// The row the arrow keys are on.
    pub(super) highlighted: Option<usize>,
    /// The letter that picks each row (#795), and whether the underlines are drawn.
    access: Vec<Option<Access>>,
    pub(super) cues: Cues,
    /// While the pointer rests on a row: the short wait before a submenu opens or closes.
    pub(super) hover_wait: Option<HoverWait>,
    /// Where the menu opened on the screen (physical pixels), and whether the pointer has left that
    /// spot: Windows tells a window that opens under a resting pointer that it moved, which must
    /// not open a submenu by itself (as for the file list's menu, #601).
    at: (i32, i32),
    pointer_moved: bool,
}

/// How far (physical pixels) the pointer may drift from where a menu opened and still count as
/// resting there.
const SPAWN_SLACK: i32 = 2;

/// The second, dimmer text of a menu row: the folder a history entry is in.
fn menu_detail(action: &SidebarAction) -> Option<SharedString> {
    match action {
        SidebarAction::HistoryJump { loc, .. } | SidebarAction::TimelineStep { loc, .. } => loc
            .as_folder()
            .and_then(arke_core::path::parent)
            .map(|p| arke_core::path::shown_text(&p).into()),
        // How many tabs a saved workspace opens.
        SidebarAction::OpenWorkspace { tabs, .. } | SidebarAction::OpenUnsavedTabs { tabs, .. } => {
            Some(tn!("workspaces.tabs", *tabs).into_owned().into())
        }
        _ => None,
    }
}

impl Workspace {
    /// The menu of a favorite in the sidebar, on a tile or in the list.
    pub(super) fn favorite_menu(&self, path: &Path, cx: &mut Context<Self>) -> Vec<SidebarRow> {
        self.folder_menu(path, MenuFor::Favorite, cx)
    }

    /// The menu of a folder, wherever it is: the tree, a favorite (tile, list row or card on
    /// Home), a drive or network card on Home. One builder, so the same folder has the same rows
    /// in the same order everywhere, and drives only add their own:
    /// open in a new tab | favorites (add or remove, move, rename) | drive or network place
    /// (disconnect, eject, format, cleanup, search, forget) | Terminal, File Explorer, copy path,
    /// properties.
    /// Built when the menu opens, not each time the row is drawn.
    #[expect(clippy::too_many_lines, reason = "the groups of rows, top to bottom")]
    pub(in crate::workspace) fn folder_menu(
        &self,
        path: &Path,
        at: MenuFor,
        cx: &mut Context<Self>,
    ) -> Vec<SidebarRow> {
        let place = path.to_path_buf();
        let store = SettingsStore::global(cx);
        let view = self.active_view().read(cx);
        let places = &view.places;
        let settings = &store.read(cx).settings;
        // The Network list (the session's), copied once as the menu opens.
        let shares = store.read(cx).state.get().net_places.clone();
        let favorite = matches!(at, MenuFor::Favorite | MenuFor::HomeFavorite);
        if favorite && settings.is_favorite_file(path) {
            return file_menu(path, Some(at), settings);
        }
        // The place itself (a drive, a network place, a favorite), not a folder in its tree.
        let depth = match at {
            MenuFor::Tree { depth } | MenuFor::PathBar { depth } => depth,
            MenuFor::Favorite | MenuFor::HomeFavorite => 0,
        };
        let top = depth == 0;
        // A folder of the tree is there itself; a favorite is only a link to its folder.
        let device = crate::remote_shell::device_allows(&view.services.remotes, path);
        let own = matches!(at, MenuFor::Tree { .. })
            && !top
            && is_plain_folder(path, places, settings, &shares, device);
        let mut items = vec![row(
            t!("sidebar.open_in_new_tab"),
            SidebarAction::OpenInNewTab(place.clone()),
        )];
        // Windows and split panes show folders. A SFTP or WebDAV location is one too, as for
        // "Open in new tab".
        items.push(row(
            t!("menu.open_new_window"),
            SidebarAction::OpenInNewWindow(place.clone()),
        ));
        items.push(row(
            t!("menu.open_in_split"),
            SidebarAction::OpenInSplit(place.clone()),
        ));

        // Favorites. "Add" and "Remove" take the same row, so it stays put either way.
        items.push(row(
            // A favorite's own menu always offers to remove it, whatever the folder it points at
            // is doing (gone, slow, unreadable).
            if favorite || settings.is_pinned(path, places) {
                t!("sidebar.remove_favorite")
            } else {
                t!("sidebar.add_favorite")
            },
            SidebarAction::TogglePin(place.clone()),
        ));
        let on_tiles = settings.tiles(places).iter().any(|p| p == path);
        let in_list = settings.pinned.iter().any(|p| p == path);
        if on_tiles && favorite {
            items.push(row(
                // Home shows the tiles only: there is no list below them there.
                if at == MenuFor::HomeFavorite {
                    t!("home.move_to_sidebar_list")
                } else {
                    t!("sidebar.move_to_list")
                },
                SidebarAction::MoveToList(place.clone()),
            ));
        // Not from Home's card of one in the list: the others' cards would go, as the list would
        // no longer be all there is.
        } else if in_list
            && top
            && at != MenuFor::HomeFavorite
            && settings.tiles(places).len() < FAVORITES_MAX
        {
            items.push(row(
                t!("sidebar.move_to_tiles"),
                SidebarAction::MoveToTiles(place.clone()),
            ));
        }
        items.extend(group_row(path, at));
        if favorite {
            items.extend(look_rows(path, settings));
        } else if top && place_default_name(settings, &shares, places, path).is_some() {
            items.push(row(
                t!("menu.rename"),
                SidebarAction::RenamePlace(place.clone()),
            ));
        }
        // A drive or a folder of This PC on its own off the sidebar (#670); Home and the path
        // bar still list it.
        if top && !favorite && places.iter().any(|p| p.path == path) {
            items.push(row(
                t!("sidebar.hide_place"),
                SidebarAction::HidePlace(place.clone()),
            ));
        }

        // A drive's or network place's own rows.
        if top {
            let kind = places.iter().find(|p| p.path == path).map(|p| p.kind);
            let mapped = matches!(kind, Some(PlaceKind::Drive { remote: true, .. }));
            let drive = matches!(kind, Some(PlaceKind::Drive { remote: false, .. }));
            let net_place = shares.iter().any(|p| p == path);
            if mapped {
                items.push(row(
                    t!("sidebar.disconnect_drive"),
                    SidebarAction::DisconnectDrive(place.clone()),
                ));
            }
            if drive && view.services.shell.is_ejectable(path) {
                items.push(row(
                    t!("sidebar.eject"),
                    SidebarAction::EjectDrive(place.clone()),
                ));
            }
            // A disc can't be formatted or cleaned up here: File Explorer doesn't offer either.
            if drive && !view.services.shell.is_optical(path) {
                if !is_system_drive(path) {
                    items.push(row(
                        t!("menu.format_drive"),
                        SidebarAction::FormatDrive(place.clone()),
                    ));
                }
                items.push(row(
                    t!("menu.disk_cleanup"),
                    SidebarAction::DiskCleanup(place.clone()),
                ));
            }
            if mapped || net_place {
                items.push(row(
                    if crate::global_search::is_searched(settings, &shares, path) {
                        t!("sidebar.unsearch_network")
                    } else {
                        t!("sidebar.search_network")
                    },
                    SidebarAction::ToggleSearchNetwork(place.clone()),
                ));
            }
            if net_place {
                items.push(row(
                    t!("sidebar.forget_share"),
                    SidebarAction::ForgetShare(place.clone()),
                ));
            }
            if settings.remote_places.iter().any(|p| p.url == path) {
                // Only offered once plain http was allowed for it, so the choice stays visible
                // and can be taken back (#252).
                if crate::remote_shell::insecure_http_allowed(&self.services.remotes, path) {
                    items.push(row(
                        t!("sidebar.require_secure"),
                        SidebarAction::RequireSecure(place.clone()),
                    ));
                }
                items.push(row(
                    t!("sidebar.forget_share"),
                    SidebarAction::ForgetRemote(place.clone()),
                ));
            }
        }

        // What the file list's menu has for a folder. An SFTP or WebDAV location or one in an
        // archive is no folder Windows can open; a bare `\\server` only lists its shares (no
        // Terminal or Properties).
        let remote = arke_core::site::off_disk(path);
        let server = arke_core::net::bare_server(path).is_some();
        if !remote && !server {
            items.push(row(
                t!("menu.open_terminal"),
                SidebarAction::OpenTerminal(place.clone()),
            ));
        }
        if !remote {
            items.push(row(
                crate::explorer::open_in_file_manager_label(),
                SidebarAction::OpenInExplorer(place.clone()),
            ));
        }
        // Into the place itself (for a favorite, the folder it points at), while the clipboard has
        // something to paste (a format check only).
        let pastes = !matches!(at, MenuFor::PathBar { .. })
            && view.can_paste_into(path)
            && takes_files(path, places, |root| view.services.shell.is_optical(root));
        if pastes {
            items.push(row(
                t!("menu.paste"),
                SidebarAction::PasteInto(place.clone()),
            ));
        }
        // The folder itself, to paste a copy of it (D#774). Not a whole drive or share, which
        // File Explorer doesn't offer to copy either, nor a server, which has no folder to copy.
        if !own && !remote && !server && path.parent().is_some() {
            items.push(row(t!("menu.copy"), SidebarAction::CopyItem(place.clone())));
        }
        items.push(row(
            t!("menu.copy_path"),
            SidebarAction::CopyPath(place.clone()),
        ));
        // An archive says itself what is in it.
        if (!remote && !server) || in_archive(path) {
            items.push(row(
                t!("menu.properties"),
                SidebarAction::Properties(place.clone(), true),
            ));
        }
        // The Windows menu, after the rows above, as the file list's menu ends with it (#1056):
        // for a drive or a folder of This PC (the user's folder, a cloud folder), and for a folder
        // of the tree or a favorite, so it isn't needed to open the parent folder first. Not for
        // places Windows has no menu for (remote, a bare server) or a share at the top.
        let local_place = places.iter().any(|p| {
            p.path == path
                && matches!(
                    p.kind,
                    PlaceKind::Drive { .. } | PlaceKind::Folder(_) | PlaceKind::Cloud
                )
        });
        if !remote && !server && (local_place || !top || favorite) {
            items.push(row(
                t!("menu.more_options"),
                SidebarAction::MoreOptions(place.clone()),
            ));
        }
        // The row of icon buttons the list's menu has: last, as there.
        if own {
            items.extend([
                row(t!("menu.cut"), SidebarAction::CutItem(place.clone())),
                row(t!("menu.copy"), SidebarAction::CopyItem(place.clone())),
                row(
                    t!("menu.rename"),
                    SidebarAction::RenameFolder(place.clone()),
                ),
                row(
                    t!("menu.delete"),
                    SidebarAction::DeleteFolder {
                        path: place,
                        forever: false,
                    },
                ),
            ]);
        }
        // A favorite whose folder is gone (renamed or deleted elsewhere) keeps the rows that don't
        // need the folder, so it can still be taken off the list.
        if favorite && folder_is_gone(path, view.failed.as_ref()) {
            items.retain(|(_, action)| works_without_folder(action));
        }
        items
    }

    /// The menu of a place's row in the tree (`depth` 0) or of a folder in its tree, and of a
    /// drive or network card on Home.
    pub(in crate::workspace) fn tree_menu(
        &self,
        path: &Path,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> Vec<SidebarRow> {
        self.folder_menu(path, MenuFor::Tree { depth }, cx)
    }

    // --- Context menu ---

    /// Row `ix` of the open menu, held to be chosen later (`run_menu_row_for_test`): a click
    /// that arrives after the menu closed under it, which a test can't time through the window.
    #[cfg(test)]
    pub(crate) fn menu_row_for_test(&self, ix: usize) -> Option<crate::workspace::nav::MenuRow> {
        let tabs = self.tab_ids();
        self.menu
            .as_ref()
            .filter(|m| m.tabs == tabs)?
            .items
            .get(ix)
            .map(|(_, a)| crate::workspace::nav::MenuRow(a.clone()))
    }

    pub(in crate::workspace) fn open_sidebar_menu(
        &mut self,
        position: Point<Pixels>,
        items: Vec<(SharedString, SidebarAction)>,
        cx: &mut Context<Self>,
    ) {
        let tabs = self.tab_ids();
        // The menu of a place open before this one is gone: its rows are not this one's.
        self.place_menu = None;
        // As a Windows menu: the underlines come with the first key, unless it is set to show
        // them always or the menu was opened from the keyboard (`show_menu_cues`).
        let mut cues = Cues::default();
        if crate::platform::sys::keyboard_cues_always() {
            cues.pressed();
        }
        self.menu = Some(SidebarMenu {
            position,
            from: None,
            access: menu_access(&items),
            cues,
            items,
            tabs,
            popup: crate::popup::Single::new(),
            rows: RowBounds::default(),
            focus: cx.focus_handle(),
            has_keys: false,
            highlighted: None,
            hover_wait: None,
            at: (i32::MIN, i32::MIN),
            pointer_moved: false,
        });
        cx.stop_propagation();
        cx.notify();
    }

    /// Opens the menu `items` of a control, over or under it.
    pub(in crate::workspace) fn open_sidebar_menu_at(
        &mut self,
        from: MenuAt,
        items: Vec<(SharedString, SidebarAction)>,
        cx: &mut Context<Self>,
    ) {
        let (MenuAt::Above(control) | MenuAt::Below(control)) = from;
        self.open_sidebar_menu(control.origin, items, cx);
        if let Some(menu) = self.menu.as_mut() {
            menu.from = Some(from);
        }
    }

    /// The pointer moved over row `ix` of the open menu: its submenu opens after a short wait
    /// (`hover_sub_menu`). Only a real move counts, so a menu that opens with the pointer resting
    /// on that row doesn't open it by itself.
    pub(in crate::workspace) fn hover_menu_row(
        &mut self,
        ix: usize,
        screen: (i32, i32),
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        if !menu.pointer_moved {
            menu.pointer_moved = (screen.0 - menu.at.0).abs() > SPAWN_SLACK
                || (screen.1 - menu.at.1).abs() > SPAWN_SLACK;
        }
        if menu.pointer_moved {
            self.hover_sub_menu(ix, window, cx);
        }
    }

    /// The open menu was opened from the keyboard: its access keys are underlined from the start.
    pub(in crate::workspace) fn show_menu_cues(&mut self) {
        if let Some(menu) = self.menu.as_mut() {
            menu.cues.pressed();
        }
    }

    /// The open menu is a back or forward menu with `pane`'s folders.
    pub(in crate::workspace) fn menu_lists_history_of(&self, pane: gpui::EntityId) -> bool {
        self.menu.as_ref().is_some_and(|m| {
            m.items
                .iter()
                .any(|(_, a)| matches!(a, SidebarAction::HistoryJump { pane: p, .. } if *p == pane))
        })
    }

    /// The labels of the open menu (a tab's, a place's, the back or forward history).
    #[cfg(test)]
    pub(crate) fn menu_labels(&self) -> Option<Vec<String>> {
        let menu = self.menu.as_ref()?;
        Some(menu.items.iter().map(|(l, _)| l.to_string()).collect())
    }

    /// The second line of each row of the open menu ("" for none).
    #[cfg(test)]
    pub(crate) fn menu_details(&self) -> Option<Vec<String>> {
        let menu = self.menu.as_ref()?;
        Some(
            menu.items
                .iter()
                .map(|(_, a)| menu_detail(a).map_or_default(|d| d.to_string()))
                .collect(),
        )
    }

    /// Which rows of the open menu have a check.
    #[cfg(test)]
    pub(crate) fn menu_checks(&self) -> Option<Vec<bool>> {
        let menu = self.menu.as_ref()?;
        Some(menu.items.iter().map(|(_, a)| menu_checked(a)).collect())
    }

    /// The window the open menu is drawn in.
    #[cfg(test)]
    pub(crate) fn menu_window(&self) -> Option<gpui::AnyWindowHandle> {
        self.menu.as_ref()?.popup.window()
    }

    fn tab_ids(&self) -> Vec<u64> {
        self.tabs.iter().map(|t| t.id).collect()
    }

    /// Closes the open menu if tabs were opened or closed since it opened (before paint, and
    /// before running a row).
    pub(in crate::workspace) fn drop_stale_menu(&mut self) {
        // Once a frame: the tabs are only listed while a menu is open.
        if self.menu.is_some() {
            let tabs = self.tab_ids();
            if self.menu.as_ref().is_some_and(|m| m.tabs != tabs) {
                self.menu = None;
            }
        }
    }

    /// The open menu takes the keyboard the first time it is drawn, wherever it was opened from
    /// (a click, Shift+F10 on Home), and gives it back once it closes: to where it was, unless
    /// what the menu ran put it somewhere else (#795). The window's popups never take the focus,
    /// so the keys and what a screen reader reads stay in this window (`popup.rs`).
    fn sync_menu_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.menu.as_mut() {
            Some(menu) if !menu.has_keys => {
                menu.has_keys = true;
                let mine = menu.focus.clone();
                match (self.menu_return.as_mut(), window.focused(cx)) {
                    // From another menu: still back to where the keyboard was before that one.
                    (Some((_, was)), now) if now.as_ref().is_none_or(|now| now == was) => {
                        *was = mine;
                    }
                    (_, Some(now)) => self.menu_return = Some((now, mine)),
                    (_, None) => {}
                }
                window.focus(&menu.focus, cx);
            }
            Some(_) => {}
            None => {
                if let Some((back, menu)) = self.menu_return.take()
                    && window.focused(cx).is_none_or(|now| now == menu)
                {
                    window.focus(&back, cx);
                }
            }
        }
    }

    /// What has the keyboard, for the menu of a place or the layout editor to give it back to once
    /// it closes: what one of the window's small menus would have, while that is still open or
    /// just closed.
    pub(in crate::workspace) fn keys_before_menu(
        &mut self,
        window: &Window,
        cx: &App,
    ) -> Option<gpui::FocusHandle> {
        let now = window.focused(cx);
        match self.menu_return.take() {
            Some((back, menu)) if now.as_ref().is_none_or(|now| *now == menu) => Some(back),
            _ => now,
        }
    }

    /// Whether the open menu, or its submenu, has the keyboard.
    pub(in crate::workspace) fn menu_has_keys(&self, window: &Window, cx: &App) -> bool {
        self.menu
            .as_ref()
            .is_some_and(|m| m.has_keys && m.focus.is_focused(window))
            || self.sub_menu_has_keys(window, cx)
    }

    /// Up and Down: the row before or after, round the ends, as in a Windows menu.
    fn sidebar_menu_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        let count = menu.items.len();
        if count == 0 {
            return;
        }
        menu.highlighted = Some(match (menu.highlighted, forward) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(ix), true) => (ix + 1) % count,
            (Some(ix), false) => (ix + count - 1) % count,
        });
        cx.notify();
    }

    /// Home and End: the first or the last row.
    fn sidebar_menu_edge(&mut self, last: bool, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        let Some(end) = menu.items.len().checked_sub(1) else {
            return;
        };
        menu.highlighted = Some(if last { end } else { 0 });
        cx.notify();
    }

    /// Enter: runs the highlighted row, as its click does (nothing when it can't run now).
    fn sidebar_menu_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_stale_menu();
        let Some((ix, action)) = self
            .menu
            .as_ref()
            .and_then(|m| m.highlighted.and_then(|ix| Some((ix, m.items.get(ix)?))))
            .map(|(ix, (_, action))| (ix, action.clone()))
        else {
            return;
        };
        if opens_submenu(&action) {
            self.open_sub_menu(ix, true, window, cx);
        } else if self.menu_row_enabled(&action) {
            self.run_sidebar_action(action, window, cx);
        }
        cx.notify();
    }

    /// A letter or digit: runs the row with that access key (#795), as Windows does. Any key
    /// shows the underlines. Ctrl and Alt make it a shortcut of something else.
    fn sidebar_menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = event.keystroke.modifiers;
        if mods.control || mods.alt || mods.platform || mods.function {
            return;
        }
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        menu.cues.pressed();
        cx.notify();
        let mut chars = event
            .keystroke
            .key_char
            .as_deref()
            .unwrap_or_default()
            .chars();
        let (Some(typed), None) = (chars.next(), chars.next()) else {
            return;
        };
        if !typed.is_alphanumeric() {
            return;
        }
        cx.stop_propagation();
        // One row has a key (`assign_access`); a row that can't run now doesn't answer to it.
        let hit = self.menu.as_ref().and_then(|menu| {
            menu.access.iter().enumerate().find_map(|(ix, access)| {
                let (_, action) = menu.items.get(ix)?;
                (access.is_some_and(|a| a.matches(typed)) && self.menu_row_enabled(action))
                    .then_some(ix)
            })
        });
        if let Some(ix) = hit {
            if let Some(menu) = self.menu.as_mut() {
                menu.highlighted = Some(ix);
            }
            self.sidebar_menu_confirm(window, cx);
        }
    }

    /// The open menu's rows as a screen reader is told them, under the element that has the keys,
    /// the highlighted one read as focused: a screen reader follows the active window only, and
    /// the menu's own window never is (#322, #795). Only while one is attached.
    fn told_menu_rows(&self, cx: &App) -> Vec<AnyElement> {
        let Some(menu) = self.menu.as_ref().filter(|_| crate::a11y::active()) else {
            return Vec::new();
        };
        menu.items
            .iter()
            .enumerate()
            .map(|(ix, (label, action))| {
                let checked = menu_checked(action);
                div()
                    .id(("sidebar-menu-a11y", ix))
                    .a11y_menu_item(
                        label.clone(),
                        self.menu_row_enabled(action),
                        checked,
                        menu.highlighted == Some(ix),
                    )
                    .when(opens_submenu(action), |d| d.aria_expanded(false))
                    .when_some(
                        self.menu_shortcut(action, cx),
                        gpui::StatefulInteractiveElement::aria_keyshortcuts,
                    )
                    .when_some(menu.access.get(ix).copied().flatten(), |d, access| {
                        gpui::StatefulInteractiveElement::aria_access_key(
                            d,
                            access_key_text(access),
                        )
                    })
                    .into_any_element()
            })
            .collect()
    }

    /// While the tab, sidebar or history menu is open, what stays in the window: its keys, the
    /// rows as a screen reader is told them, and closing it on a press anywhere in the window. The
    /// menu is drawn in a window of its own (`popup.rs`).
    pub(in crate::workspace) fn render_sidebar_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.sync_sub_menu(window, cx);
        self.sync_menu_keys(window, cx);
        let told = self.told_menu_rows(cx);
        let sub_menu = self.render_sub_menu(cx);
        let menu = self.menu.as_mut()?;
        let focus = menu.focus.clone();
        let at = crate::popup::to_screen(window, menu.position);
        menu.at = at;
        let anchor = match menu.from {
            None => crate::popup::Anchor::At(at.0, at.1),
            Some(MenuAt::Above(control)) => crate::popup::Anchor::Above {
                control: crate::popup::rect_to_screen(window, control),
            },
            Some(MenuAt::Below(control)) => crate::popup::Anchor::Below {
                control: crate::popup::rect_to_screen(window, control),
                align_right: false,
            },
        };
        menu.popup.ensure(
            || anchor,
            |this: &mut Self| this.menu.as_mut().map(|m| &mut m.popup),
            Self::sidebar_menu_panel,
            |this, _, cx| {
                this.menu = None;
                cx.notify();
            },
            window,
            cx,
        );
        Some(
            div()
                .absolute()
                .size_0()
                // Beside the menu's own, not in it: each answers its keys.
                .children(sub_menu)
                .child(
            div()
                .id("sidebar-menu-keys")
                .role(gpui::Role::Menu)
                .when(crate::a11y::active(), |d| {
                    d.aria_label(t!("a11y.context_menu").into_owned())
                })
                .children(told)
                .absolute()
                .size_0()
                // The same keys as the file list's menu (`explorer/menu.rs`).
                .key_context("ContextMenu")
                .track_focus(&focus)
                .on_action(cx.listener(|this, _: &MenuUp, _, cx| {
                    this.sidebar_menu_step(false, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuDown, _, cx| {
                    this.sidebar_menu_step(true, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuHome, _, cx| {
                    this.sidebar_menu_edge(false, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuEnd, _, cx| {
                    this.sidebar_menu_edge(true, cx);
                }))
                // Right opens the row's submenu, which answers Left; otherwise they do nothing (and
                // don't reach what is behind).
                .on_action(cx.listener(|_, _: &MenuLeft, _, _| {}))
                .on_action(cx.listener(|this, _: &MenuRight, window, cx| {
                    let row = this.menu.as_ref().and_then(|m| {
                        let ix = m.highlighted?;
                        opens_submenu(&m.items.get(ix)?.1).then_some(ix)
                    });
                    if let Some(ix) = row {
                        this.open_sub_menu(ix, true, window, cx);
                    }
                }))
                .on_action(cx.listener(|this, _: &MenuConfirm, window, cx| {
                    this.sidebar_menu_confirm(window, cx);
                }))
                .on_action(cx.listener(|this, _: &MenuDismiss, _, cx| {
                    this.menu = None;
                    cx.notify();
                }))
                .on_key_down(cx.listener(Self::sidebar_menu_key))
                .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.menu = None;
                    cx.notify();
                })),
                )
                .into_any_element(),
        )
    }

    /// The key or click shown on the right of a menu row, as the file list's menu shows its
    /// keys: Ctrl+click for "Open in new tab" (nothing else tells it), and the tab and window
    /// keys as they are set in Settings.
    pub(super) fn menu_shortcut(&self, action: &SidebarAction, cx: &App) -> Option<SharedString> {
        use SidebarAction as A;
        let store = SettingsStore::try_global(cx);
        let key = |id: &str| {
            let overrides = store
                .as_ref()
                .map_or_else(Default::default, |s| s.read(cx).settings.shortcuts.clone());
            crate::commands::find(id)
                .and_then(|c| crate::commands::shown_key(c, &overrides, cx))
                .map(SharedString::from)
        };
        match action {
            A::OpenInNewTab(_) | A::OpenRecycleInNewTab => {
                Some(t!("menu.ctrl_click").into_owned().into())
            }
            // The key works on the active tab: the whole tab unless it is split, else its active
            // side.
            A::CloseTab(ix)
                if *ix == self.active && !self.tabs.get(*ix).is_some_and(Tab::is_split) =>
            {
                key("close_tab")
            }
            A::CloseSide(ix) if *ix == self.active => key("close_tab"),
            A::ReopenClosedTab => key("reopen_closed_tab"),
            A::OpenSettings => key("open_settings"),
            A::OpenCommandPalette => key("command_palette"),
            A::NewTab => key(crate::workspace::palette_overlay::new_tab_button_hint(cx).1),
            A::WindowClose => Some("Alt+F4".into()),
            A::Layout(action) => action.shortcut(),
            _ => None,
        }
    }

    /// Whether a menu row can run now; one that can't is shown gray (Reopen closed tab with none
    /// closed).
    fn menu_row_enabled(&self, action: &SidebarAction) -> bool {
        !matches!(action, SidebarAction::ReopenClosedTab) || !self.closed.is_empty()
    }

    /// The tab, sidebar or history menu's panel, drawn in its own window. It looks like the file
    /// list's menu: an icon on each row, the key on the right, lines between groups of rows.
    #[expect(
        clippy::too_many_lines,
        reason = "one row builder, shared by every sidebar menu"
    )]
    fn sidebar_menu_panel(
        &mut self,
        max_h: Pixels,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.menu.as_ref()?;
        let owner = menu.popup.owner();
        let open = self.open_sub_menu_row(cx);
        let active = self.active_view().read(cx);
        let (places, known) = (Arc::clone(&active.places), Arc::clone(&active.known));
        let mut rows: Vec<AnyElement> = Vec::with_capacity(menu.items.len() * 2);
        for (ix, (label, action)) in menu.items.iter().enumerate() {
            if line_before(&menu.items, ix) {
                rows.push(
                    div()
                        // A screen reader tells the groups apart by the line, as the eye does.
                        .id(("sidebar-menu-line", ix))
                        .role(gpui::Role::Splitter)
                        .h(px(1.))
                        .my(theme::s_4())
                        .mx(theme::s_8())
                        .bg(theme::line())
                        .into_any_element(),
                );
            }
            let action = action.clone();
            let history = match &action {
                SidebarAction::HistoryJump { loc, .. }
                | SidebarAction::TimelineStep { loc, .. } => Some(
                    loc.as_folder()
                        .and_then(|path| Root::of(path, &places, &known)),
                ),
                _ => None,
            };
            // Where a history folder is, so two folders of the same name tell apart.
            let detail = menu_detail(&action);
            let shortcut = self.menu_shortcut(&action, cx);
            let enabled = self.menu_row_enabled(&action);
            // "Expand to open folder" in the menu of the sidebar's empty space has its check, and
            // "Show all as list" in the Favorites heading's.
            let checked = menu_checked(&action);
            // A history folder is drawn as a folder, or as the drive, server or known folder it is;
            // the other rows get their command's icon.
            let glyph = if history.is_some() {
                None
            } else {
                menu_glyph(&action)
            };
            let mark = div()
                .size(theme::icon())
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .children(history.as_ref().map(|root| folder_or_root(root.as_ref())))
                .children(workspace_picture(&action, cx))
                .children(glyph.map(|glyph| {
                    svg()
                        .path(glyph.path())
                        .size(theme::icon())
                        .text_color(if deletes(&action) {
                            theme::danger()
                        } else if enabled {
                            theme::text_muted()
                        } else {
                            theme::text_disabled()
                        })
                }));
            // The workspace shown now has its check at the right: its picture is on the left.
            let shown_now = matches!(
                action,
                SidebarAction::OpenWorkspace { now: true, .. }
                    | SidebarAction::OpenUnsavedTabs { now: true, .. }
            );
            let submenu = opens_submenu(&action);
            let opens_left = open.is_some_and(|(_, left)| left);
            let highlighted =
                menu.highlighted == Some(ix) || open.is_some_and(|(from, _)| from == ix);
            let access = menu.access.get(ix).copied().flatten();
            rows.push(
                div()
                    .id(("sidebar-menu-item", ix))
                    .debug_selector(move || format!("sidebar-menu-item-{ix}"))
                    .a11y_menu_item(label.clone(), enabled, checked, false)
                    .when_some(
                        shortcut.clone(),
                        gpui::StatefulInteractiveElement::aria_keyshortcuts,
                    )
                    .when_some(access, |d, access| {
                        gpui::StatefulInteractiveElement::aria_access_key(
                            d,
                            access_key_text(access),
                        )
                    })
                    .h(theme::h_ctl_sm() + theme::s_4())
                    .mx(theme::s_4())
                    .px(theme::s_8())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .rounded(theme::r_8())
                    .when(enabled, |d| {
                        d.cursor_pointer().hover(|s| s.bg(theme::wash()))
                    })
                    // The row the arrow keys are on, as the file list's menu shows it.
                    .when(highlighted, |d| d.bg(theme::wash()))
                    .when(!enabled, |d| d.text_color(theme::text_disabled()))
                    .when(deletes(&action), |d| d.text_color(theme::danger()))
                    .child(mark)
                    .child(
                        div()
                            .when(history.is_some(), gpui::Styled::flex_none)
                            .when(history.is_none(), |d| d.flex_1().min_w_0().truncate())
                            .child(access_text(label.clone(), access, menu.cues)),
                    )
                    .when_some(detail, |d, detail| {
                        d.child(
                            div()
                                .min_w_0()
                                .max_w(crate::theme::width_for_text(320.))
                                .truncate()
                                .text_size(theme::fs_12())
                                .text_color(theme::text_muted())
                                .child(detail),
                        )
                    })
                    .when_some(shortcut, |d, s| {
                        d.child(
                            div()
                                .flex_none()
                                .pl(theme::s_16())
                                .text_size(theme::fs_12())
                                .text_color(theme::text_subtle())
                                .child(s),
                        )
                    })
                    .when(matches!(menu_group(&action), 19), |d| {
                        d.child(
                            div()
                                .size(theme::icon_sm())
                                .flex_none()
                                .children(shown_now.then(|| {
                                    svg()
                                        .path(Icon::Check.path())
                                        .size(theme::icon_sm())
                                        .text_color(theme::text())
                                })),
                        )
                    })
                    .when(submenu, |d| d.child(submenu_chevron(opens_left)).relative())
                    // Where its submenu goes.
                    .when(submenu, |d| {
                        let rows = Rc::clone(&menu.rows);
                        d.child(
                            canvas(
                                move |bounds, _, _| {
                                    rows.borrow_mut().insert(ix, bounds);
                                },
                                |_, (), _, _| {},
                            )
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                        )
                    })
                    .on_mouse_move({
                        let hover = crate::popup::listener_in(
                            owner,
                            cx,
                            move |this, at: &(i32, i32), window, cx| {
                                this.hover_menu_row(ix, *at, window, cx);
                            },
                        );
                        // The pointer's place on the screen: the popup is its own window.
                        move |event: &MouseMoveEvent, window, cx| {
                            hover(&crate::popup::to_screen(window, event.position), window, cx);
                        }
                    })
                    .on_click(crate::popup::listener_in(
                        owner,
                        cx,
                        move |this, _: &ClickEvent, window, cx| {
                            this.drop_stale_menu();
                            if submenu {
                                this.open_sub_menu(ix, false, window, cx);
                            } else if this.menu.is_some() && enabled {
                                this.run_sidebar_action(action.clone(), window, cx);
                            }
                            cx.notify();
                        },
                    ))
                    .into_any_element(),
            );
        }
        Some(
            div()
                .id("sidebar-menu")
                .role(gpui::Role::Menu)
                .occlude()
                // As wide as the file list's menu at least.
                .min_w(theme::menu_min_w())
                .max_h(max_h)
                .overflow_y_scroll()
                .py(theme::s_4())
                .rounded(theme::r_12())
                .bg(theme::overlay())
                .shadow(theme::elev_menu())
                .ui_font()
                .text_size(theme::fs_14())
                .text_color(theme::text())
                .children(rows)
                // Like the list's context menu: fades in, again for each new menu.
                .with_animation(
                    gpui::ElementId::Name(format!("sidebar-menu-{:?}", menu.position).into()),
                    crate::motion::menu_enter(),
                    crate::motion::fade_in,
                )
                .into_any_element(),
        )
    }

    /// Right click on the draggable title bar area: Arke's window menu instead of the Windows system menu.
    pub(crate) fn open_window_menu(
        &mut self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let items = Self::window_menu_rows(window);
        self.open_sidebar_menu(position, items, cx);
    }

    /// Right click on the tab strip's own row after its tabs: the window menu, then "Edit
    /// layout…", which can't be hidden away from here.
    pub(crate) fn open_strip_menu(
        &mut self,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let mut items = Self::window_menu_rows(window);
        items.push(super::super::arrange::edit_row());
        self.open_sidebar_menu(position, items, cx);
    }

    /// The rows of the window menu.
    fn window_menu_rows(window: &Window) -> Vec<(SharedString, SidebarAction)> {
        let size = if window.is_maximized() {
            (t!("window.restore"), SidebarAction::WindowRestore)
        } else {
            (t!("window.maximize"), SidebarAction::WindowMaximize)
        };
        vec![
            // As in a browser's menu on the tab bar's empty space (#668).
            (
                t!("sidebar.reopen_closed_tab").to_string().into(),
                SidebarAction::ReopenClosedTab,
            ),
            (
                t!("window.minimize").to_string().into(),
                SidebarAction::WindowMinimize,
            ),
            (size.0.to_string().into(), size.1),
            (
                t!("window.close").to_string().into(),
                SidebarAction::WindowClose,
            ),
            (
                t!("settings.menu").to_string().into(),
                SidebarAction::OpenSettings,
            ),
        ]
    }

    // --- Tabs ---

    /// The Tabs heading's menu in the sidebar: saving the tabs as a workspace and the saved ones
    /// to open, then where the heading goes and the sidebar's own rows.
    pub(super) fn tabs_heading_menu(&self, cx: &App) -> Vec<SidebarRow> {
        let mut items = self.workspace_menu_rows(cx);
        items.extend(super::sections::item_menu(crate::layout::Item::Tabs, cx));
        items
    }

    /// "Save tabs as workspace…", then the saved workspaces by name, each opened with one click
    /// (#829): the first [`MENU_WORKSPACES`] of them, and "More workspaces…" for the rest.
    fn workspace_menu_rows(&self, cx: &App) -> Vec<SidebarRow> {
        let mut items = vec![row(
            t!("workspaces.save_tabs"),
            SidebarAction::SaveWorkspace,
        )];
        let Some(store) = crate::saved_workspaces::WorkspaceStore::try_global(cx) else {
            return items;
        };
        items.extend(
            self.saved_workspace_rows(MENU_WORKSPACES, cx)
                .into_iter()
                .filter(|(_, action)| matches!(action, SidebarAction::OpenWorkspace { .. })),
        );
        if store.read(cx).workspaces().list().len() > MENU_WORKSPACES {
            items.push(row(t!("workspaces.more"), SidebarAction::MoreWorkspaces));
        }
        items
    }

    /// The rows of tab `ix`'s menu that put it, or its folder, on the other side (#2089, #2278).
    fn tab_side_rows(&self, ix: usize, cx: &App) -> Vec<(SharedString, SidebarAction)> {
        let Some(tab) = self.tabs.get(ix).filter(|t| !t.is_split()) else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        let two = self.sides.is_some();
        if !two && !self.can_be_beside(ix) {
            // A page that takes the whole width: neither would be seen beside the other.
        } else if two || (ix == self.active && Self::horizontal_tabs(cx)) {
            // Its side would be empty without it, and gone.
            if self.side_range(self.is_right(ix)).len() > 1 {
                rows.push(row(
                    t!("sidebar.tab_side"),
                    SidebarAction::TabToOtherSide(ix),
                ));
            }
        } else if ix != self.active && self.tabs.get(self.active).is_some_and(|t| !t.is_split()) {
            rows.push(row(
                t!("sidebar.tab_beside"),
                SidebarAction::TabBesideCurrent(ix),
            ));
        }
        let view = tab.view();
        if self.page_title(view.entity_id()).is_none() && view.read(cx).display_path().is_some() {
            rows.push(row(
                t!("sidebar.tab_copy_side"),
                SidebarAction::CopyTabToOtherSide(ix),
            ));
        }
        rows
    }

    #[expect(
        clippy::too_many_lines,
        reason = "a tab's menu rows in order, each with when it shows"
    )]
    pub(super) fn tab_menu(&self, ix: usize, cx: &App) -> Vec<(SharedString, SidebarAction)> {
        let pinned = self.tabs.get(ix).is_some_and(|t| t.pinned);
        let split = self.tabs.get(ix).is_some_and(Tab::is_split);
        // The tab's folder can go in the sidebar's favorites (the same as a folder's own menu:
        // the tiles, then the list below once they are full).
        let folder = self
            .tabs
            .get(ix)
            .map(Tab::view)
            .filter(|view| self.page_title(view.entity_id()).is_none())
            .and_then(|view| view.read(cx).display_path().map(Path::to_path_buf))
            .map(|path| {
                let places = &self.active_view().read(cx).places;
                let favorite = SettingsStore::try_global(cx)
                    .is_some_and(|s| s.read(cx).settings.is_pinned(&path, places));
                (
                    if favorite {
                        t!("sidebar.remove_favorite")
                    } else {
                        t!("sidebar.add_favorite")
                    }
                    .to_string()
                    .into(),
                    SidebarAction::TogglePin(path),
                )
            });
        let mut items = vec![(
            if pinned {
                t!("sidebar.unpin_tab")
            } else {
                t!("sidebar.pin_tab")
            }
            .to_string()
            .into(),
            SidebarAction::TogglePinTab(ix),
        )];
        // Only a pinned tab with one folder can be named; the name goes with the pin.
        let nameable = pinned
            && !split
            && self
                .tabs
                .get(ix)
                .is_some_and(|t| self.page_title(t.view().entity_id()).is_none());
        if nameable {
            items.push(row(t!("menu.rename"), SidebarAction::RenameTab(ix)));
        }
        items.push((
            t!("sidebar.duplicate_tab").to_string().into(),
            SidebarAction::DuplicateTab(ix),
        ));
        items.extend(folder);
        // Its key (Ctrl+W) is on the right of the row (`menu_shortcut`).
        items.push(row(t!("sidebar.close_tab"), SidebarAction::CloseTab(ix)));
        // Pinned tabs are spared by both, so offer them only when they would close something.
        // With two sides they are about the tab's own one.
        let side = self.side_range(self.is_right(ix));
        let closes = |mut range: std::ops::Range<usize>| {
            range.any(|i| i != ix && self.tabs.get(i).is_some_and(|t| !t.pinned))
        };
        if closes(side.clone()) {
            items.push((
                t!("sidebar.close_other_tabs").to_string().into(),
                SidebarAction::CloseOtherTabs(ix),
            ));
        }
        if closes(ix + 1..side.end) {
            // The vertical list has them below the tab, the strip to its right.
            let label = if Self::horizontal_tabs(cx) {
                t!("sidebar.close_tabs_right")
            } else {
                t!("sidebar.close_tabs_below")
            };
            items.push((label.to_string().into(), SidebarAction::CloseTabsAfter(ix)));
        }
        if !self.duplicate_tabs(cx).is_empty() {
            items.push((
                t!("sidebar.close_duplicate_tabs").to_string().into(),
                SidebarAction::CloseDuplicateTabs,
            ));
        }
        if self.tabs.iter().any(|t| !t.pinned) && self.tabs.len() > 1 {
            items.push((
                t!("sidebar.close_all_tabs").to_string().into(),
                SidebarAction::CloseAllTabs,
            ));
        }
        // Always there, gray with nothing to reopen, so the command is found before it is needed
        // (#668).
        items.push((
            t!("sidebar.reopen_closed_tab").to_string().into(),
            SidebarAction::ReopenClosedTab,
        ));
        items.extend(self.tab_side_rows(ix, cx));
        if split || self.sides.is_some() {
            items.push((
                t!("sidebar.unsplit").to_string().into(),
                SidebarAction::Unsplit(ix),
            ));
        }
        if split {
            items.push((
                t!("sidebar.close_side").to_string().into(),
                SidebarAction::CloseSide(ix),
            ));
        }
        // Saving the tabs as a workspace, then the saved ones, each opened in one step.
        items.extend(self.workspace_menu_rows(cx));
        // Tabs in the title bar: what the strip's own row has buttons for (U-2-2).
        if crate::explorer::tabs_in_title_bar(cx) {
            items.push((
                t!("cmd.command_palette").to_string().into(),
                SidebarAction::OpenCommandPalette,
            ));
            items.push((
                t!("sidebar.tabs_to_side").to_string().into(),
                SidebarAction::TabsToSide,
            ));
        }
        items
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::RemotePlace;
    use crate::shell::KnownFolder;

    /// Delete, Cut and Rename are offered for a folder that is just a folder: no drive, server,
    /// share, place of the sidebar's or Windows', saved location, phone storage or Recycle Bin.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn only_a_plain_folder_can_be_cut_renamed_and_deleted() {
        let place = |path: &str, kind| Place {
            label: String::new(),
            path: path.into(),
            kind,
        };
        let places = [
            place(
                r"C:\",
                PlaceKind::Drive {
                    remote: false,
                    space: None,
                },
            ),
            place(r"C:\Users\me", PlaceKind::Folder(KnownFolder::Profile)),
            place(r"D:\Papers", PlaceKind::Folder(KnownFolder::Documents)),
            place(r"C:\Users\me\Cloud", PlaceKind::Cloud),
            place(r"\\wsl.localhost\Ubuntu", PlaceKind::Wsl),
        ];
        let settings = Settings {
            remote_places: vec![RemotePlace {
                url: "sftp://me@box/srv".into(),
                key_file: None,
                other: serde_json::Map::new(),
            }],
            ..Settings::default()
        };
        let shares = [PathBuf::from(r"\\nas\docs\team")];
        let can = |path: &str| is_plain_folder(Path::new(path), &places, &settings, &shares, None);
        for path in [
            r"C:\",
            r"E:\",
            r"\\nas",
            r"\\nas\docs",
            r"\\nas\docs\team",
            r"\\wsl.localhost\Ubuntu",
            r"c:\users\ME",
            r"D:\Papers",
            r"C:\Users\me\Cloud",
            r"C:\$Recycle.Bin",
            r"C:\$RECYCLE.BIN\S-1-5-21",
            "sftp://me@box/",
            "sftp://me@box/srv",
            "mtp://phone",
            "mtp://phone/Storage",
            "archive://D:/old/pack.zip!",
            "archive://D:/old/pack.7z!/photos",
        ] {
            assert!(!can(path), "{path}");
        }
        for path in [
            r"C:\Users\me\Projects",
            r"D:\Papers\2026",
            r"\\nas\docs\old",
            r"\\nas\docs\team\old",
            r"\\wsl.localhost\Ubuntu\srv",
            "sftp://me@box/srv/old",
            "mtp://phone/Storage/DCIM",
            "archive://D:/old/pack.zip!/photos",
        ] {
            assert!(can(path), "{path}");
        }
        // A folder on a phone, as far as the phone lets its folders be renamed and deleted.
        let dcim = Path::new("mtp://phone/Storage/DCIM");
        let device = |access| is_plain_folder(dcim, &places, &settings, &shares, Some(access));
        assert!(device(DeviceAccess::ALL));
        assert!(!device(DeviceAccess::default()));
        let deletes_only = DeviceAccess {
            delete: true,
            ..DeviceAccess::default()
        };
        assert!(!device(deletes_only));
    }

    /// A favorite is gone when it is the location the pane failed to open, and only then.
    #[test]
    fn a_favorite_is_gone_when_the_pane_failed_to_open_it() {
        let failed = crate::explorer::FailedNav {
            path: PathBuf::from("renamed"),
            reason: "not found".into(),
        };
        assert!(folder_is_gone(Path::new("renamed"), Some(&failed)));
        assert!(!folder_is_gone(Path::new("here"), Some(&failed)));
        assert!(!folder_is_gone(Path::new("renamed"), None));
    }

    /// With its folder gone a favorite keeps taking itself off the list, moving and renaming, and
    /// nothing that opens or reads the folder.
    #[test]
    fn a_missing_folders_favorite_keeps_only_what_needs_no_folder() {
        let path = || PathBuf::from("gone");
        for keeps in [
            SidebarAction::TogglePin(path()),
            SidebarAction::MoveToList(path()),
            SidebarAction::MoveToTiles(path()),
            SidebarAction::GroupsFor(path()),
            SidebarAction::RenameFavorite(path()),
            SidebarAction::ChooseIcon(path()),
            SidebarAction::ResetIcon(path()),
            SidebarAction::CopyPath(path()),
        ] {
            assert!(works_without_folder(&keeps));
        }
        for needs in [
            SidebarAction::OpenInNewTab(path()),
            SidebarAction::OpenInNewWindow(path()),
            SidebarAction::OpenInSplit(path()),
            SidebarAction::OpenTerminal(path()),
            SidebarAction::OpenInExplorer(path()),
            SidebarAction::PasteInto(path()),
            SidebarAction::CopyItem(path()),
            SidebarAction::Properties(path(), true),
            SidebarAction::MoreOptions(path()),
        ] {
            assert!(!works_without_folder(&needs));
        }
    }

    /// Paste needs only a place files can go into: the ones above too, but no server, phone's top,
    /// disc or Recycle Bin. A phone's folder takes what the phone says (`can_paste_into`).
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn files_are_pasted_into_anything_but_what_takes_none() {
        let drive = |path: &str| Place {
            label: String::new(),
            path: path.into(),
            kind: PlaceKind::Drive {
                remote: false,
                space: None,
            },
        };
        let places = [drive(r"C:\"), drive(r"E:\")];
        let takes =
            |path: &str| takes_files(Path::new(path), &places, |root| root == Path::new(r"E:\"));
        for path in [
            r"C:\",
            r"C:\Users\me",
            r"\\nas\docs",
            r"\\nas\docs\old",
            "sftp://me@box/srv",
            "mtp://phone/Storage/DCIM",
            "archive://D:/old/pack.zip!",
            "archive://D:/old/pack.zip!/photos",
        ] {
            assert!(takes(path), "{path}");
        }
        for path in [
            r"E:\",
            r"E:\photos",
            r"\\nas",
            r"C:\$Recycle.Bin",
            "mtp://phone",
            "archive://D:/old/pack.7z!/photos",
        ] {
            assert!(!takes(path), "{path}");
        }
    }
}
