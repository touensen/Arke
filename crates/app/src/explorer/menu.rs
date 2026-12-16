//! Context menus: the rows they are made of and the state of an open menu.
//!
//! The menu is plain GPUI and draws on the same frame as the right-click, without waiting for
//! the Shell. In parallel a separate process (`shell_host.rs`, the only place third-party shell
//! extensions get loaded) reads the Windows context menu. Its items land in the "Show more
//! options" submenu with icons and nested submenus, and a chosen item is sent back to that
//! process to run. No native Windows menu is ever shown.
//!
//! Commands pinned from "Show more options" to the top (or whole submenus, #88) don't wait for
//! the whole Windows menu: their extensions are read on their own beside it
//! (`explorer/menu/parts.rs`). Windows submenus that are filled only when opened are filled then
//! (`explorer/menu/lazy.rs`).
//!
//! Extraction runs on a background thread (`arke_core::archive`) with cancellable progress in the
//! status bar. The extracted folder is selected when done.
//!
//! The parts, in `explorer/menu/`:
//! - `build.rs`: opening a menu and the rows it holds;
//! - `access.rs`: access keys;
//! - `keys.rs`: moving in an open menu with the keys and the pointer, and closing it;
//! - `render.rs`: drawing the levels, each in a popup window of its own;
//! - `commands.rs`: running what was picked;
//! - `windows_menu.rs`: the Windows menu under "Show more options" and pinned commands;
//! - `new_types.rs`: the file types under a folder's "New";
//! - `open_with.rs`: a file's "Open with" submenu and the apps it lists;
//! - `archive.rs`: compressing and extracting;
//! - `side.rs`: the menus of folders and files outside the file list (the sidebar, Home, the path
//!   bar), made as the list's are, and the submenus of the window's own menus.

use rust_i18n::t;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{
    AnyWindowHandle, App, Bounds, FocusHandle, KeyBinding, Pixels, Point, SharedString, Task,
    actions,
};

use crate::assets::Icon;
use crate::media::MenuIcon;
use crate::shell::{Access, ShellMenuEntry};

mod access;
mod archive;
mod build;
mod commands;
mod drop_parts;
mod keys;
mod lazy;
mod new_types;
mod open_with;
mod parts;
mod render;
mod side;
mod windows_menu;
use access::own_access;
pub(crate) use access::{Cues, assign_access};
#[cfg(test)]
use access::{button_key, button_text_access, drawn_text};
pub(crate) use archive::Archives;
pub(crate) use parts::ShellMenuEvent;
use render::footer_start;
pub(crate) use render::{access_key_text, access_text, submenu_chevron};
pub(crate) use side::{PlaceMenu, SideMenu, SideRow};
#[cfg(test)]
use windows_menu::entry_pin;
pub(crate) use windows_menu::pin_is_submenu;
use windows_menu::pin_key;

actions!(
    explorer,
    [
        OpenContextMenu,
        OpenExtendedContextMenu,
        MenuUp,
        MenuDown,
        MenuHome,
        MenuEnd,
        MenuLeft,
        MenuRight,
        MenuConfirm,
        MenuDismiss
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    let menu = Some("ContextMenu");
    cx.bind_keys([
        // Shift+F10 is the menu's own key, so its Shift doesn't ask for the extended menu: as
        // in File Explorer, which lists Windows' Shift-only commands only with Shift held (M-3).
        KeyBinding::new("shift-f10", OpenContextMenu, Some("FileList")),
        // The Menu key, which is what most keyboard and screen reader users press (#322).
        KeyBinding::new("menu", OpenContextMenu, Some("FileList")),
        // Shift+Menu, like a right click with Shift held: the extended menu. Without it the key
        // did nothing (#795).
        KeyBinding::new("shift-menu", OpenExtendedContextMenu, Some("FileList")),
        KeyBinding::new("up", MenuUp, menu),
        KeyBinding::new("down", MenuDown, menu),
        KeyBinding::new("home", MenuHome, menu),
        KeyBinding::new("end", MenuEnd, menu),
        KeyBinding::new("left", MenuLeft, menu),
        KeyBinding::new("right", MenuRight, menu),
        KeyBinding::new("enter", MenuConfirm, menu),
        KeyBinding::new("escape", MenuDismiss, menu),
    ]);
}

/// Row ids for submenu alignment are `level * LEVEL_STRIDE + row`.
const LEVEL_STRIDE: usize = 1000;
static NEXT_MENU: AtomicU64 = AtomicU64::new(1);

/// A new id for a read of Windows menus: the whole menu, or the menus read on their own for a
/// context menu or a drop menu. One count for all, since the menu host releases the menus of
/// every id older than the newest asked for.
fn next_request() -> u64 {
    static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);
    NEXT_REQUEST.fetch_add(1, Ordering::Relaxed)
}

/// The row that opens a folder in the system's file manager: File Explorer on Windows, the
/// desktop's own on Linux. Its access key stays File Explorer's (`access.open_explorer`).
pub(crate) fn open_in_file_manager_label() -> std::borrow::Cow<'static, str> {
    if cfg!(target_os = "linux") {
        t!("menu.open_in_file_manager")
    } else {
        t!("menu.open_in_explorer")
    }
}

/// The row that shows an item in the system's file manager, as
/// [`open_in_file_manager_label`].
pub(crate) fn reveal_in_file_manager_label() -> std::borrow::Cow<'static, str> {
    if cfg!(target_os = "linux") {
        t!("menu.reveal_in_file_manager")
    } else {
        t!("menu.reveal_in_explorer")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuCommand {
    /// The drop menu (Alt, or a right drag): on a folder move, copy, create shortcut; on the
    /// Recycle Bin recycle, delete permanently; and cancel.
    DropMove,
    DropCopy,
    DropShortcut,
    DropRecycle,
    DropDelete,
    DropCancel,
    Open,
    OpenInNewTab,
    /// Folder: open it in the other side of a split tab, splitting the tab when it isn't.
    OpenInSplit,
    ExtractToFolder,
    ExtractHere,
    Cut,
    Copy,
    Paste,
    Rename,
    Delete,
    /// Delete's key with Shift: no Recycle Bin, after asking (Shift+Delete).
    DeleteForever,
    CopyPath,
    /// Details tree: the item's path below the folder shown (`src\ui\view.rs`).
    CopyRelativePath,
    NewFolder,
    NewTextFile,
    /// A folder's "New" › "Shortcut": an empty shortcut given to Windows' wizard (#735).
    NewShortcut,
    /// A folder's "New": the file type at this place in the menu's list (`new_types.rs`, #735).
    NewOfType(usize),
    /// Folder item: a new folder inside it.
    NewFolderIn,
    /// Folder item: a new file inside it, its whole name ready to type.
    NewFileIn,
    /// Folder item: a subfolder search rooted at it, like VS Code's "Find in Folder".
    SearchInFolder,
    /// Undo the last file operation (Ctrl+Z).
    Undo,
    /// Redo the last undone file operation (Ctrl+Y).
    Redo,
    /// Open in terminal (the selected folder, or the current one).
    OpenTerminal,
    /// Compress the selection into one zip.
    Compress,
    /// Move the selection into a new folder.
    MoveToNewFolder,
    /// Split view: copy the selection to the other pane's folder (Alt+C).
    CopyToPeer,
    /// Split view: move the selection to the other pane's folder (Alt+M).
    MoveToPeer,
    /// Use this image as the Arke background.
    SetBackground,
    /// Import this `.json` as an Arke settings backup.
    ImportSettings,
    /// Path bar: copy the address as plain text, without quotes.
    CopyAddress,
    /// Path bar: switch to typing a path.
    EditAddress,
    /// Path bar: clear visited-folder history (used by Ctrl+T and path autocomplete).
    ClearHistory,
    Refresh,
    ViewDetails,
    /// The List view (#364).
    ViewList,
    /// Icons view at the folder's icon size.
    ViewIcons,
    ViewColumns,
    /// The photo wall (#289).
    ViewPhotos,
    /// Background menu "Sort by": sort by this column, as the Sort button's flyout does.
    SortBy(arke_core::SortColumn),
    /// Background menu "Sort by": ascending (`true`) or descending.
    SortDirection(bool),
    /// "Sort by": where folders go in this folder (#309).
    FolderOrder(crate::settings::FolderOrder),
    /// "Group by": not grouped.
    GroupOff,
    /// "Group by": grouped by this column, or by the sort's (`None`, #402).
    GroupBy(Option<arke_core::SortColumn>),
    /// "Group by": folders as a group of their own, on or off (#995).
    FoldersOwnGroup,
    /// A group's header: collapse every group (#489).
    CollapseAllGroups,
    /// A group's header: expand every group (#489).
    ExpandAllGroups,
    RevealInExplorer,
    MoreOptions,
    /// Pin or unpin (the current folder if nothing is selected). Goes to the tiles if one is free,
    /// else the list below.
    TogglePin,
    /// Open this folder in a new window.
    OpenInNewWindow,
    /// Windows Properties dialog, opened in the menu process so third-party property sheets stay
    /// out of Arke.
    Properties,
    /// Open with the nth app the user added (see [`open_with_list`]).
    OpenWith(usize),
    /// A file's "Open with" submenu: open with the nth app Windows offers for its type, as read
    /// when the submenu opened (`explorer/menu/open_with.rs`, #821).
    OpenWithType(usize),
    /// Windows menu item read for "Show more options".
    Shell(u32),
    /// Item of one extension's menu, read on its own for a pinned command (its own session).
    ShellPart {
        session: u64,
        id: u32,
    },
    /// A pinned Windows command known to show here, drawn before its source has answered
    /// (#278), by index in the menu's `coming` list. Clicked, it runs once the source is in.
    PinPending(usize),
    /// Cloud files: toggle "Always keep on this device".
    KeepOnDevice,
    /// Windows "Open with" dialog.
    ChooseApp,
    /// Shortcut: go to its target and select it.
    OpenFileLocation,
    /// Search result: go to the folder it is in and select it (#487, #695).
    OpenHitLocation,
    /// Search results: open the folder of each selected hit in a tab of its own, with the hits
    /// selected there.
    OpenHitLocationInNewTab,
    /// Symlink or junction: go to the folder its target is in and select the target.
    GoToLinkTarget,
    /// Column header menu: show or hide a Details column.
    ToggleColumn(crate::prefs::Col),
    /// Column header menu: size the column right-clicked to fit its content (#1398).
    FitColumn(crate::prefs::Col),
    /// Column header menu: size every column to fit its content.
    FitColumns,
    /// Column header menu: put the columns back in their default order.
    ResetColumnOrder,
    /// Folder on the network: add to or remove from whole-PC search. Local folder: exclude or
    /// re-include.
    ToggleSearchNetwork,
    /// Cloud files: free up space (online-only).
    FreeUpSpace,
    /// Put the targets on the shelf.
    AddToShelf,
    /// Split view, from the pane row's "⋯": synchronized browsing on or off.
    ToggleSync,
    /// Split view, from the pane row's "⋯": compare the two folders, or stop.
    ToggleCompare,
    /// The preview's text menu: copy the selected text (#273).
    CopyText,
    /// The preview's text menu: select all of the text.
    SelectAllText,
    /// A row of the window's that the file list's menus have no command for, by its place among
    /// the rows given (`side.rs`); the window runs it.
    Side(usize),
}

/// An app listed under "Open with": one the user added in Settings › Context menu.
pub(crate) struct OpenWithApp {
    pub(crate) name: String,
    pub(crate) exe: PathBuf,
}

/// The apps listed under "Open with", in the order they were added.
pub(crate) fn open_with_list(settings: &crate::settings::Settings) -> Vec<OpenWithApp> {
    settings
        .open_with_extra
        .iter()
        .map(|exe| OpenWithApp {
            name: app_name(exe),
            exe: exe.clone(),
        })
        .collect()
}

/// Display name for a user-added app: the exe file stem.
pub(crate) fn app_name(exe: &std::path::Path) -> String {
    exe.file_stem().map_or_else(
        || exe.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// Icons for Arke's own commands (every item has one, like the Windows 11 menu), in the menus
/// outside the file list too.
pub(crate) const fn glyph_for(command: MenuCommand) -> Option<Icon> {
    use MenuCommand as C;
    Some(match command {
        C::Open => Icon::Open,
        C::OpenInNewTab | C::OpenHitLocationInNewTab => Icon::TabOpen,
        C::OpenInSplit => Icon::Split,
        C::OpenInNewWindow | C::DropShortcut | C::NewShortcut => Icon::External,
        C::Cut | C::DropMove | C::MoveToPeer => Icon::Cut,
        C::Copy | C::CopyAddress | C::DropCopy | C::CopyToPeer | C::CopyText => Icon::Copy,
        C::Paste => Icon::Paste,
        C::Rename | C::EditAddress => Icon::Rename,
        C::Delete | C::DeleteForever | C::ClearHistory | C::DropRecycle | C::DropDelete => {
            Icon::Trash
        }
        C::CopyPath | C::CopyRelativePath => Icon::CopyPath,
        C::NewFolder | C::NewFolderIn | C::MoveToNewFolder => Icon::FolderPlus,
        C::Undo => Icon::Undo,
        C::Redo => Icon::Redo,
        C::OpenTerminal => Icon::Terminal,
        C::Compress => Icon::Zip,
        C::Refresh => Icon::Refresh,
        C::ViewDetails => Icon::ViewList,
        C::ViewList => Icon::ViewFlow,
        C::ViewIcons => Icon::ViewGrid,
        C::ViewColumns => Icon::ViewColumns,
        C::ViewPhotos => Icon::ViewPhotos,
        C::RevealInExplorer => Icon::Explorer,
        C::TogglePin => Icon::Pin,
        C::NewTextFile | C::NewFileIn => Icon::Plus,
        C::Properties => Icon::Info,
        C::OpenWith(_) | C::OpenWithType(_) | C::ChooseApp => Icon::OpenWith,
        C::ImportSettings => Icon::Settings,
        C::SetBackground => Icon::Image,
        C::KeepOnDevice => Icon::Drive,
        C::OpenFileLocation | C::OpenHitLocation | C::GoToLinkTarget => Icon::Folder,
        C::ToggleSearchNetwork | C::SearchInFolder => Icon::Search,
        C::FreeUpSpace => Icon::Cloud,
        C::AddToShelf => Icon::Shelf,
        C::ToggleSync => Icon::Link,
        C::ToggleCompare => Icon::Compare,
        _ => return None,
    })
}

/// Adds icons to Arke's own items; items read from Windows bring their own.
/// A top-row button whose letter an enabled row of the same menu has keeps no letter: the key only
/// highlights the row (`access_hit`), so underlining it on the button would promise too much.
fn drop_shadowed_button_keys(entries: &mut [MenuEntry]) {
    let rows: Vec<Access> = entries
        .iter()
        .filter_map(|entry| match entry {
            MenuEntry::Item(i) if i.enabled => i.access,
            MenuEntry::Submenu {
                enabled: true,
                access,
                ..
            } => *access,
            _ => None,
        })
        .collect();
    for entry in entries {
        if let MenuEntry::Actions(items) = entry {
            for item in items {
                if item
                    .access
                    .is_some_and(|a| rows.iter().any(|r| r.matches(a.key)))
                {
                    item.access = None;
                }
            }
        }
    }
}

fn decorate(entries: &mut [MenuEntry]) {
    drop_shadowed_button_keys(entries);
    for entry in entries {
        match entry {
            MenuEntry::Item(item) if item.icon.is_none() => item.glyph = glyph_for(item.command),
            MenuEntry::Actions(items) => {
                for item in items {
                    item.glyph = glyph_for(item.command);
                }
            }
            _ => {}
        }
    }
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "Each bool is an independent row style (enabled, checked, bold, danger); an enum would read worse"
)]
#[derive(Clone)]
pub(crate) struct MenuItem {
    pub(crate) label: SharedString,
    /// The key that picks it while the menu is open (`&O` in its text).
    access: Option<Access>,
    shortcut: Option<&'static str>,
    pub(crate) command: MenuCommand,
    pub(crate) enabled: bool,
    icon: Option<MenuIcon>,
    /// Arke's own icon (`icon` is the one carried by Windows menu items).
    glyph: Option<Icon>,
    checked: bool,
    /// Default command, drawn bold.
    bold: bool,
    /// Error message, drawn in the danger color rather than the faint disabled gray.
    danger: bool,
    /// Windows menu items: key used to pin it to the main menu (see [`pin_key`]).
    pin: Option<String>,
    /// Windows menu items: the canonical verb, which says where it comes from (a registry
    /// command's verb, a packaged app's command's `{CLSID}`; most extensions' items have none).
    verb: Option<String>,
}

#[derive(Clone)]
pub(crate) enum MenuEntry {
    Item(MenuItem),
    Submenu {
        label: SharedString,
        access: Option<Access>,
        enabled: bool,
        icon: Option<MenuIcon>,
        /// Arke's own icon for its own submenus (`icon` is the one Windows gives its submenus).
        glyph: Option<Icon>,
        children: Vec<Self>,
        /// "Show more options" and the submenus read from Windows inside it; `false` for Arke's
        /// own View and New submenus.
        shell: bool,
        /// A Windows submenu filled only when it is opened (`explorer/menu/lazy.rs`).
        lazy: Option<lazy::LazySubmenu>,
        /// Arke's own submenus: which entry of Settings › Context menu it is (`view`, `new`).
        key: Option<&'static str>,
        /// Windows submenus: key used to pin the whole submenu to the main menu (see
        /// [`pin_key`]), as for an item (#88).
        pin: Option<String>,
    },
    /// Row of icon buttons (a folder's new folder, cut, copy, rename, delete) at the bottom, as in
    /// the Windows 11 menu.
    Actions(Vec<MenuItem>),
    Separator,
}

impl MenuEntry {
    const fn selectable(&self) -> bool {
        match self {
            Self::Item(i) => i.enabled,
            Self::Submenu { enabled, .. } => *enabled,
            // Not a row Home, End or a submenu starts on: Up and Down reach its buttons one by
            // one (`move_highlight`), and Left and Right move along it.
            Self::Actions(_) | Self::Separator => false,
        }
    }

    const fn has_mark(&self) -> bool {
        match self {
            Self::Item(i) => i.icon.is_some() || i.glyph.is_some() || i.checked,
            Self::Submenu { icon, glyph, .. } => icon.is_some() || glyph.is_some(),
            Self::Actions(_) | Self::Separator => false,
        }
    }

    /// Converts a Windows menu entry (icons become GPUI images). `parent` holds enclosing submenu
    /// names, for the pin key.
    /// `session` is set for an item from one extension's menu (read on its own), which runs in
    /// that menu rather than the whole Windows menu.
    fn from_shell_in(entry: ShellMenuEntry, parent: &[&str], session: Option<u64>) -> Self {
        let icon = |t: Option<arke_core::thumbs::Thumbnail>| {
            t.and_then(crate::media::to_render_image).map(MenuIcon::new)
        };
        match entry {
            ShellMenuEntry::Item {
                id,
                verb,
                label,
                access,
                enabled,
                checked,
                default,
                icon: i,
            } => {
                let mut path = parent.to_vec();
                path.push(&label);
                let pin = Some(pin_key(&path));
                Self::Item(MenuItem {
                    label: label.into(),
                    access,
                    shortcut: None,
                    command: match session {
                        Some(session) => MenuCommand::ShellPart { session, id },
                        None => MenuCommand::Shell(id),
                    },
                    enabled,
                    icon: icon(i),
                    glyph: None,
                    checked,
                    bold: default,
                    danger: false,
                    pin,
                    verb,
                })
            }
            ShellMenuEntry::Submenu {
                label,
                access,
                enabled,
                icon: i,
                children,
                lazy: index,
            } => {
                let mut path = parent.to_vec();
                path.push(&label);
                let pin = Some(pin_key(&path));
                let lazy = index.map(|index| lazy::LazySubmenu::new(session, index));
                let children = if lazy.is_some() && children.is_empty() {
                    vec![placeholder(t!("menu.loading"))]
                } else {
                    children
                        .into_iter()
                        .map(|c| Self::from_shell_in(c, &path, session))
                        .collect()
                };
                Self::Submenu {
                    label: label.into(),
                    access,
                    enabled,
                    icon: icon(i),
                    glyph: None,
                    children,
                    shell: true,
                    lazy,
                    key: None,
                    pin,
                }
            }
            ShellMenuEntry::Separator => Self::Separator,
        }
    }
}

/// The text of one of Arke's own menu rows, and which `access.*` letter it takes (none for text that
/// isn't ours to key, like "Loading…" or an app's name).
pub(crate) struct Label {
    text: SharedString,
    name: Option<&'static str>,
    /// Text put into the label from outside (a file name): not searched for the key.
    skip: Option<String>,
}

impl<T: Into<SharedString>> From<T> for Label {
    fn from(text: T) -> Self {
        Self {
            text: text.into(),
            name: None,
            skip: None,
        }
    }
}

impl Label {
    /// Its access key, if it takes one.
    fn access(&self) -> Option<Access> {
        let name = self.name?;
        own_access(name, &self.text, self.skip.as_deref())
    }
}

/// `text` as the row `name` of the `access.*` letters.
fn lab(name: &'static str, text: impl Into<SharedString>) -> Label {
    Label {
        text: text.into(),
        name: Some(name),
        skip: None,
    }
}

/// [`lab`] for a label with `put_in` (a name) inside it, which is not searched for the key.
fn lab_with(name: &'static str, text: impl Into<SharedString>, put_in: &str) -> Label {
    Label {
        skip: Some(put_in.to_owned()),
        ..lab(name, text)
    }
}

fn plain(
    label: Label,
    shortcut: Option<&'static str>,
    command: MenuCommand,
    enabled: bool,
) -> MenuEntry {
    MenuEntry::Item(MenuItem {
        access: label.access(),
        ..text_row(label.text, shortcut, command, enabled)
    })
}

/// A row that is only text, with no access key (a placeholder, an error).
const fn text_row(
    label: SharedString,
    shortcut: Option<&'static str>,
    command: MenuCommand,
    enabled: bool,
) -> MenuItem {
    MenuItem {
        label,
        access: None,
        shortcut,
        command,
        enabled,
        icon: None,
        glyph: None,
        checked: false,
        bold: false,
        danger: false,
        pin: None,
        verb: None,
    }
}

/// One button in the icon row.
fn action(label: impl Into<Label>, command: MenuCommand, enabled: bool) -> MenuItem {
    let label = label.into();
    MenuItem {
        access: label.access(),
        ..text_row(label.text, None, command, enabled)
    }
}

fn item(
    label: impl Into<Label>,
    shortcut: Option<&'static str>,
    command: MenuCommand,
) -> MenuEntry {
    plain(label.into(), shortcut, command, true)
}

/// Row with a check mark when `checked` (the current view, an option that is on).
fn checked_item(
    label: impl Into<Label>,
    shortcut: Option<&'static str>,
    command: MenuCommand,
    checked: bool,
) -> MenuEntry {
    match plain(label.into(), shortcut, command, true) {
        MenuEntry::Item(item) => MenuEntry::Item(MenuItem { checked, ..item }),
        other => other,
    }
}

/// Disabled text-only row ("Loading...", "No other options").
fn placeholder(label: impl Into<SharedString>) -> MenuEntry {
    MenuEntry::Item(text_row(
        label.into(),
        None,
        MenuCommand::MoreOptions,
        false,
    ))
}

/// Error row, e.g. failed to load. Not clickable, but drawn in the danger color since disabled gray
/// is too faint.
fn error_line(label: impl Into<SharedString>) -> MenuEntry {
    MenuEntry::Item(MenuItem {
        danger: true,
        ..text_row(label.into(), None, MenuCommand::MoreOptions, false)
    })
}

fn item_if(
    enabled: bool,
    label: impl Into<Label>,
    shortcut: Option<&'static str>,
    command: MenuCommand,
) -> MenuEntry {
    plain(label.into(), shortcut, command, enabled)
}

/// Positions known only after paint: bounds of every row and menu level, each in the window of
/// its own level. Submenus are placed beside their row.
#[derive(Default)]
struct MenuGeometry {
    rows: HashMap<usize, Bounds<Pixels>>,
    panels: HashMap<usize, Bounds<Pixels>>,
}

/// The window a menu level is drawn in (`popup.rs`), and the open submenus that lead to it.
struct LevelPopup {
    path: Vec<usize>,
    state: Rc<crate::popup::PopupState>,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about one open menu"
)]
pub(crate) struct ContextMenu {
    position: Point<Pixels>,
    /// The window the menu belongs to; its levels are popups owned by it.
    owner: Option<AnyWindowHandle>,
    /// `position` on the screen (physical pixels), where the top level opens.
    at: (i32, i32),
    /// The levels' windows, top level first.
    popups: Vec<LevelPopup>,
    group: crate::popup::Group,
    /// Levels are being opened (after this update).
    opening: bool,
    /// A level's window could not be made: not tried again for this menu.
    popup_failed: bool,
    /// Closes the menu when its window stops being the active one, or moves.
    watch: Vec<gpui::Subscription>,
    pub(crate) entries: Vec<MenuEntry>,
    /// Open submenus: the parent row index at each level.
    open: Vec<usize>,
    /// Keyboard-highlighted row in the innermost level.
    highlighted: Option<usize>,
    /// While `highlighted` is the icon row: which of its buttons.
    action: usize,
    focus: FocusHandle,
    /// Menu targets and whether each is a folder (empty means the folder background).
    targets: Vec<(PathBuf, bool)>,
    /// "Show more options": Windows menu still held by the menu process.
    shell_session: Option<u64>,
    /// "Show more options" still loading: id of this request.
    shell_request: Option<u64>,
    /// The request the whole Windows menu came in for, once it is in: a command pinned from it
    /// learns its source at once (`toggle_shell_pin`).
    whole_request: Option<u64>,
    /// The whole Windows menu came in only partly read ([`ShellMenu::partial`]): a pinned command
    /// missing from it may still be there, so it doesn't decide which pinned rows go (#278).
    ///
    /// [`ShellMenu::partial`]: crate::shell::ShellMenu::partial
    whole_partial: bool,
    /// "Send to" as the menu host lists it (label, targets), put in place of Windows' own under
    /// "Show more options", which fills slowly and was often cut short (#278).
    send_to: Option<(SharedString, Vec<MenuEntry>)>,
    /// Submenus of the whole Windows menu left still filling ([`ShellMenu::filling`]), by number:
    /// one that comes back with nothing to show goes (#278).
    ///
    /// [`ShellMenu::filling`]: crate::shell::ShellMenu::filling
    left_filling: Vec<u32>,
    /// Top-level row index of the "Show more options" submenu.
    shell_slot: Option<usize>,
    /// The Windows menu's items are in the main menu instead of under "More options": its rows
    /// are kept in `source`, and `entries[shell_slot..][..inline_len]` are copies of them
    /// (`refresh_inline`).
    expanded: bool,
    /// While `expanded`: the Windows menu's rows as read (what "More options" would hold).
    source: Vec<MenuEntry>,
    /// While `expanded`: how many rows of `entries`, from `shell_slot`, stand for the items.
    inline_len: usize,
    /// While `expanded` and still being read: how many empty rows hold their place.
    loading_rows: usize,
    /// While `expanded`: the pinned keys last synced, whose rows are drawn at the top instead.
    pinned_keys: Vec<String>,
    /// Expanded for the first time: a strip at the top says the items can be pinned, and the
    /// first pin flashes.
    pin_tip: bool,
    /// The first pin among the items flashes, once (with `pin_tip`).
    pin_flash: bool,
    /// "More options" ends with the one-time line about its pins; set once it has been shown.
    pin_hint: bool,
    pin_hint_shown: std::cell::Cell<bool>,
    /// Number of pinned Windows commands placed directly above "Show more options".
    pinned_rows: usize,
    /// Single extensions' menus read for pinned commands, by session, while they are held.
    parts: Vec<(u64, Vec<MenuEntry>)>,
    /// Id those were asked for with (the whole menu's request).
    parts_request: Option<u64>,
    /// A drop menu: id its folder's drag-and-drop handlers were asked for with
    /// (`explorer/menu/drop_parts.rs`).
    drop_request: Option<u64>,
    /// A drop menu: the drag-and-drop handlers' rows shown, as (the handler's place in the
    /// folder's list, how many rows), in that order.
    drop_rows: Vec<(usize, usize)>,
    /// Opened with Shift held: the Windows menu includes its Shift-only commands (#272).
    pub(super) extended: bool,
    /// A folder's menu on this PC: the file types its "New" lists, by place (`NewOfType`), kept
    /// as they were when it opened, or taken from a read that came while it was open.
    new_list: Option<new_types::NewList>,
    /// Packaged apps' commands for these items read on their own (#809): their class id and
    /// rows, put under "More options" once the whole Windows menu is in, unless it had them.
    packaged: Vec<(String, Vec<MenuEntry>)>,
    /// Pinned commands known to show here (registry and packaged-app commands), drawn as soon
    /// as that is known, before their sources answer, so the menu doesn't move (#278).
    pub(super) coming: Vec<String>,
    /// A pinned row clicked before its source answered: run when it is in.
    pending: Option<String>,
    /// A file's "Open with" submenu (#821): the apps Windows offers for its type, by place
    /// (`OpenWithType`), once read; read when the submenu first opens.
    type_apps: Vec<crate::shell::TypeApp>,
    /// Those apps were asked for.
    type_apps_asked: bool,
    /// Differs per menu open; used as the animation id so only a new menu replays the entrance.
    serial: u64,
    /// Last input was keyboard: when submenu items arrive late, keyboard users get the first item
    /// selected.
    keyboard: bool,
    /// Whether the access keys are drawn underlined.
    cues: Cues,
    geometry: Rc<RefCell<MenuGeometry>>,
    /// Scroll position of each level: a level taller than the window scrolls (#114).
    scrolls: RefCell<Vec<gpui::ScrollHandle>>,
    hover_task: Option<Task<()>>,
    /// The pointer has left the spot the menu opened at. Until then a row under it is not
    /// hovered: a menu that opens over the pointer (one too tall to flip, or one that grows as
    /// the Windows menu comes in) is told of a hover that nobody made, and "More options" opened
    /// by itself (#601).
    pointer_moved: bool,
    /// A submenu of one of the window's own menus, whose first level is drawn there (`side.rs`).
    side: Option<SideMenu>,
    /// Arke commands whose rows of Windows' are left out although the menu may not have them
    /// itself, as for the ones in `entries` (`side.rs`).
    covers: Vec<MenuCommand>,
    /// A menu of a place outside the file list (`side.rs`): the window runs its rows and keeps its
    /// keys, since this pane may be under a page.
    by_window: bool,
    /// What had the keyboard when such a menu opened: it goes back there.
    back: Option<FocusHandle>,
}

/// A pane's context menu through its life: made on a right press, shown on the release, and
/// fading out once dismissed.
#[derive(Default)]
pub(crate) struct Menus {
    /// The menu shown.
    pub(crate) open: Option<ContextMenu>,
    /// The menu for a right press on an item, made on the press so the Windows menu is read
    /// while the button is still down; shown on release (#278).
    pub(crate) early: Option<EarlyMenu>,
    /// A dismissed context menu fading out (drawn inert, see `motion::Leaving`).
    pub(crate) closing: Option<crate::motion::Leaving<ContextMenu>>,
}

/// A menu made on a right press, before it shows on release: what comes back for it meanwhile
/// waits here (#278).
pub(crate) struct EarlyMenu {
    menu: ContextMenu,
    events: Vec<ShellMenuEvent>,
    made: std::time::Instant,
}

impl EarlyMenu {
    /// Whether `event` is for this menu's Windows menu or its sources.
    fn wants(&self, event: &ShellMenuEvent) -> bool {
        match event {
            ShellMenuEvent::Whole { request, .. } | ShellMenuEvent::Packaged { request, .. } => {
                self.menu.shell_request == Some(*request)
            }
            ShellMenuEvent::Coming { request, .. } | ShellMenuEvent::Part { request, .. } => {
                self.menu.parts_request == Some(*request)
            }
            _ => false,
        }
    }
}

impl ContextMenu {
    fn new(
        position: Point<Pixels>,
        mut entries: Vec<MenuEntry>,
        focus: FocusHandle,
        targets: Vec<(PathBuf, bool)>,
    ) -> Self {
        // Every menu variant (single, multi, background) gets icons.
        decorate(&mut entries);
        Self {
            position,
            owner: None,
            at: (0, 0),
            popups: Vec::new(),
            group: crate::popup::Group::default(),
            opening: false,
            popup_failed: false,
            watch: Vec::new(),
            entries,
            open: Vec::new(),
            highlighted: None,
            action: 0,
            focus,
            targets,
            shell_session: None,
            shell_request: None,
            whole_partial: false,
            send_to: None,
            left_filling: Vec::new(),
            shell_slot: None,
            expanded: false,
            source: Vec::new(),
            inline_len: 0,
            loading_rows: 1,
            pinned_keys: Vec::new(),
            pin_tip: false,
            pin_flash: false,
            pin_hint: false,
            pin_hint_shown: std::cell::Cell::new(false),
            pinned_rows: 0,
            parts: Vec::new(),
            parts_request: None,
            drop_request: None,
            drop_rows: Vec::new(),
            whole_request: None,
            extended: false,
            new_list: None,
            packaged: Vec::new(),
            coming: Vec::new(),
            pending: None,
            type_apps: Vec::new(),
            type_apps_asked: false,
            serial: NEXT_MENU.fetch_add(1, Ordering::Relaxed),
            keyboard: false,
            cues: Cues::default(),
            geometry: Rc::default(),
            scrolls: RefCell::default(),
            hover_task: None,
            pointer_moved: false,
            side: None,
            covers: Vec::new(),
            by_window: false,
            back: None,
        }
    }

    /// The scroll handle of `level`, made on first use.
    fn scroll(&self, level: usize) -> gpui::ScrollHandle {
        let mut scrolls = self.scrolls.borrow_mut();
        if scrolls.len() <= level {
            scrolls.resize_with(level + 1, gpui::ScrollHandle::new);
        }
        scrolls[level].clone()
    }

    /// Scrolls row `ix` of `level` into view when next drawn. The rows of the pinned footer
    /// ([`footer_start`]) are always in view; the others are the children of the level's scroll
    /// area, one per entry.
    fn scroll_row_into_view(&self, level: usize, ix: usize) {
        if ix < footer_start(self.level(level)) {
            self.scroll(level).scroll_to_item(ix);
        }
    }

    /// Row `ix` of the innermost level highlighted from the keyboard, scrolled into view.
    fn highlight_by_key(&mut self, ix: usize) {
        self.highlighted = Some(ix);
        self.keyboard = true;
        self.cues.pressed();
        self.scroll_row_into_view(self.open.len(), ix);
    }

    /// The icon row's button highlighted from the keyboard: its command, when it can run.
    fn highlighted_action(&self) -> Option<MenuCommand> {
        match self.level(self.open.len()).get(self.highlighted?)? {
            MenuEntry::Actions(items) => items.get(self.action).filter(|i| i.enabled),
            _ => None,
        }
        .map(|i| i.command)
    }

    /// Whether `level` draws its row of icon buttons first (#671). As in File Explorer, the top
    /// level has it at the top when it opened down from the pointer, and at the bottom, next to
    /// the pointer still, when it had to open upward; the other rows keep their order. Decided
    /// when the level is first placed (`PopupState::opened_up`), so it stays put as rows come in
    /// later; on top until then. Submenus have no icon row, and keep it last if one ever does.
    pub(crate) fn icon_row_on_top(&self, level: usize) -> bool {
        level == 0
            && !self
                .popups
                .first()
                .and_then(|p| p.state.opened_up())
                .unwrap_or(false)
    }

    /// Entries at `level` (0 is the top level).
    fn level(&self, level: usize) -> &[MenuEntry] {
        let mut entries = self.entries.as_slice();
        for &ix in self.open.iter().take(level) {
            match entries.get(ix) {
                Some(MenuEntry::Submenu { children, .. }) => entries = children,
                _ => return &[],
            }
        }
        entries
    }

    /// Test helper: the shortcut shown on the top-level item labeled `label`.
    #[cfg(test)]
    pub(crate) fn shortcut_of(&self, label: &str) -> Option<&'static str> {
        self.entries.iter().find_map(|e| match e {
            MenuEntry::Item(i) if i.label.as_ref() == label => i.shortcut,
            _ => None,
        })
    }

    /// Test helper: the shortcut shown on row `ix` of `level`.
    #[cfg(test)]
    pub(crate) fn shortcut_at(&self, level: usize, ix: usize) -> Option<&'static str> {
        match self.level(level).get(ix)? {
            MenuEntry::Item(i) => i.shortcut,
            _ => None,
        }
    }

    /// Test helper: the pin key of row `ix` of `level`, an item's or a whole submenu's (the row
    /// has a pin button).
    #[cfg(test)]
    pub(crate) fn pin_at(&self, level: usize, ix: usize) -> Option<String> {
        self.level(level)
            .get(ix)
            .and_then(entry_pin)
            .map(str::to_owned)
    }

    /// Test helper: how the top level's rows and icon buttons look beside their text: each one's
    /// label, icon and the key on its right.
    #[cfg(test)]
    pub(crate) fn looks(&self) -> Vec<(String, Option<Icon>, Option<&'static str>)> {
        let item = |i: &MenuItem| (i.label.to_string(), i.glyph, i.shortcut);
        self.entries
            .iter()
            .flat_map(|e| match e {
                MenuEntry::Item(i) => vec![item(i)],
                MenuEntry::Submenu { label, glyph, .. } => vec![(label.to_string(), *glyph, None)],
                MenuEntry::Actions(items) => items.iter().map(item).collect(),
                MenuEntry::Separator => Vec::new(),
            })
            .collect()
    }

    /// Test helper: checked items at the top level.
    #[cfg(test)]
    pub(crate) fn checked_labels(&self) -> Vec<String> {
        self.checked_labels_at(0)
    }

    /// Test helper: checked items at `level`.
    #[cfg(test)]
    pub(crate) fn checked_labels_at(&self, level: usize) -> Vec<String> {
        self.level(level)
            .iter()
            .filter_map(|e| match e {
                MenuEntry::Item(i) if i.checked => Some(i.label.to_string()),
                _ => None,
            })
            .collect()
    }

    /// Test helper: the access key of the top-level row `label` (upper case), and its text as
    /// drawn (the CJK form with the key after it, as `(N)`).
    #[cfg(test)]
    pub(crate) fn key_of(&self, label: &str) -> Option<(char, String)> {
        self.level(0).iter().find_map(|entry| match entry {
            MenuEntry::Item(row) if row.label.as_ref() == label => row.access.map(|access| {
                let text = drawn_text(row.label.clone(), access).0;
                (access.key.to_ascii_uppercase(), text.to_string())
            }),
            _ => None,
        })
    }

    /// Test helper: labels at the top level (separators as `—`).
    #[cfg(test)]
    pub(crate) fn labels(&self) -> Vec<String> {
        self.labels_at(0)
    }

    /// Test helper: the commands of the items at the top level, in order.
    #[cfg(test)]
    pub(crate) fn commands(&self) -> Vec<MenuCommand> {
        self.level(0)
            .iter()
            .filter_map(|e| match e {
                MenuEntry::Item(i) => Some(i.command),
                _ => None,
            })
            .collect()
    }

    /// Test helper: how many sources read on their own are in (pinned and packaged commands').
    #[cfg(test)]
    pub(crate) const fn parts_read(&self) -> usize {
        self.parts.len()
    }

    /// Test helper: the rows under "Show more options" (submenus with ` ›`, separators as `—`),
    /// whether or not it is open.
    #[cfg(test)]
    pub(crate) fn more_options_labels(&self) -> Vec<String> {
        let Some(children) = self.shell_children() else {
            return Vec::new();
        };
        children
            .iter()
            .map(|e| match e {
                MenuEntry::Item(i) => i.label.to_string(),
                MenuEntry::Submenu { label, .. } => format!("{label} ›"),
                MenuEntry::Actions(_) => "[…]".into(),
                MenuEntry::Separator => "—".into(),
            })
            .collect()
    }

    /// Test helper: the command of the row labelled `label` under "Show more options".
    #[cfg(test)]
    pub(crate) fn more_options_command(&self, label: &str) -> Option<MenuCommand> {
        self.shell_children()?.iter().find_map(|e| match e {
            MenuEntry::Item(i) if &*i.label == label => Some(i.command),
            _ => None,
        })
    }

    /// Test helper: the items of Windows submenu `label` under "Show more options", and whether
    /// it is still left to fill when opened.
    #[cfg(test)]
    pub(crate) fn shell_submenu_for_test(&self, label: &str) -> Option<(Vec<String>, bool)> {
        self.shell_children()?.iter().find_map(|e| match e {
            MenuEntry::Submenu {
                label: l,
                children,
                lazy,
                ..
            } if l.as_ref() == label => Some((
                children
                    .iter()
                    .filter_map(|c| match c {
                        MenuEntry::Item(i) => Some(i.label.to_string()),
                        _ => None,
                    })
                    .collect(),
                lazy.is_some(),
            )),
            _ => None,
        })
    }

    /// Test helper: labels at `level`.
    #[cfg(test)]
    pub(crate) fn labels_at(&self, level: usize) -> Vec<String> {
        self.level(level)
            .iter()
            .map(|e| match e {
                MenuEntry::Item(i) => i.label.to_string(),
                MenuEntry::Submenu { label, .. } => format!("{label} ›"),
                MenuEntry::Actions(items) => format!(
                    "[{}]",
                    items
                        .iter()
                        .map(|i| i.label.to_string())
                        .collect::<Vec<_>>()
                        .join(" ")
                ),
                MenuEntry::Separator => "—".into(),
            })
            .collect()
    }

    /// Test helper: whether "Show more options" has loaded, and the menu process session.
    #[cfg(test)]
    pub(crate) const fn shell_state(&self) -> (bool, Option<u64>) {
        (self.shell_request.is_none(), self.shell_session)
    }

    /// Test helper: number of open submenu levels.
    #[cfg(test)]
    pub(crate) const fn depth(&self) -> usize {
        self.open.len()
    }

    /// Test helper: whether the access keys are drawn underlined.
    #[cfg(test)]
    pub(crate) const fn cues_shown_for_test(&self) -> bool {
        self.cues.shown()
    }

    /// Test helper: the icon buttons of the innermost level, each with the text it draws and the
    /// key shown beside its icon.
    #[cfg(test)]
    pub(crate) fn icon_row_for_test(&self) -> Vec<(String, Option<char>)> {
        self.level(self.open.len())
            .iter()
            .filter_map(|e| match e {
                MenuEntry::Actions(items) => Some(items),
                _ => None,
            })
            .flatten()
            .map(|i| {
                let text = button_text_access(i.access)
                    .map_or_else(|| i.label.clone(), |a| drawn_text(i.label.clone(), a).0);
                (text.to_string(), button_key(i.access, self.cues))
            })
            .collect()
    }

    /// Test helper: where `level` was drawn, and how far it is scrolled.
    #[cfg(test)]
    pub(crate) fn panel_for_test(&self, level: usize) -> (Option<Bounds<Pixels>>, Pixels) {
        (
            self.geometry.borrow().panels.get(&level).copied(),
            self.scroll(level).offset().y,
        )
    }

    /// Test helper: how far the rows of `level` are scrolled, how far they can be, and the box
    /// they scroll in (in that level's window).
    #[cfg(test)]
    pub(crate) fn rows_scroll_for_test(&self, level: usize) -> (Pixels, Pixels, Bounds<Pixels>) {
        let scroll = self.scroll(level);
        (scroll.offset().y, scroll.max_offset().y, scroll.bounds())
    }

    /// Test helper: where row `ix` of `level` is drawn now, as scrolled (in that level's window).
    /// `None` for the buttons kept below the rows, or before it is drawn.
    #[cfg(test)]
    pub(crate) fn row_drawn_for_test(&self, level: usize, ix: usize) -> Option<Bounds<Pixels>> {
        let scroll = self.scroll(level);
        let mut bounds = scroll.bounds_for_item(ix)?;
        bounds.origin.y += scroll.offset().y;
        Some(bounds)
    }

    /// Test helper: the rows of `level` the keys can highlight, and the first entry of the part
    /// kept in view below the rows.
    #[cfg(test)]
    pub(crate) fn rows_for_test(&self, level: usize) -> (Vec<usize>, usize) {
        let entries = self.level(level);
        let selectable = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.selectable())
            .map(|(ix, _)| ix)
            .collect();
        (selectable, footer_start(entries))
    }

    /// Test helper: where submenu row `ix` of `level` was drawn (in that level's window).
    #[cfg(test)]
    pub(crate) fn submenu_row_for_test(&self, level: usize, ix: usize) -> Option<Bounds<Pixels>> {
        self.geometry
            .borrow()
            .rows
            .get(&(level * LEVEL_STRIDE + ix))
            .copied()
    }

    /// Test helper: the menu opened where the pointer rests now (physical screen pixels).
    #[cfg(test)]
    pub(crate) fn opened_at_for_test(&mut self, at: (i32, i32)) {
        self.at = at;
        self.pointer_moved = false;
    }

    /// Test helper: whether `level` opened to the left of the level before it.
    #[cfg(test)]
    pub(crate) fn opens_left_for_test(&self, level: usize) -> bool {
        self.popups.get(level).is_some_and(|p| p.state.opens_left())
    }

    /// Test helper: the window `level` is drawn in, and where its panel was placed on the screen.
    #[cfg(test)]
    pub(crate) fn popup_for_test(
        &self,
        level: usize,
    ) -> Option<(AnyWindowHandle, Option<crate::popup::ScreenRect>)> {
        let popup = self.popups.get(level)?;
        Some((popup.state.window()?, popup.state.placed()))
    }
}
