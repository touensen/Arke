// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The commands of Arke: one list that the command palette (Ctrl+Shift+P) searches and the
//! Keyboard shortcuts settings edit.
//!
//! Each command is an action that already exists, plus its name (a locale key), where its keys are
//! bound and what they are by default. This list is what the defaults are bound from; only keys
//! that aren't a command's (the arrows, Escape, the dialogs' keys) are bound where their actions
//! are declared (`explorer.rs`, `workspace.rs`, ...).
//!
//! Changed shortcuts are stored in `Settings::shortcuts` (only the changes). Whenever they change
//! the key map is built again, with the new keys of a changed command in place of its defaults.
//! Keys of text boxes are bound deeper than any command, so they keep working whatever is
//! assigned.

use std::collections::BTreeMap;

use gpui::{
    Action, App, Entity, Global, KeyBinding, KeyBindingContextPredicate, KeybindingKeystroke,
    Keystroke, OperatingSystem,
};

use crate::custom_commands::CustomCommand;
use crate::settings::SettingsStore;

/// Where each kind of command is bound.
const WORKSPACE: &[&str] = &["Workspace"];
const EXPLORER: &[&str] = &["Explorer"];
/// The folder keys also work on the pages that cover a tab (Home, Settings, the Recycle Bin,
/// What's new), which step aside for the folder under them (#77).
const EXPLORER_PAGES: &[&str] = &[
    "Explorer",
    "HomePage",
    "SettingsPage",
    "RecycleBin",
    "WhatsNewPage",
];
/// Also where no file list has the keyboard but files can be deleted or restored; the window hands
/// undo and redo to its active pane there (`workspace/render.rs`).
const UNDO_CONTEXTS: &[&str] = &["Explorer", "Sidebar", "HomePage", "RecycleBin"];
/// The views the Recycle Bin has too (#1042): it takes their default keys, as a folder does.
const VIEW_DEFAULTS: &[&str] = &["Explorer", "RecycleBin"];
const LIST: &[&str] = &["FileList"];
/// Every list of items: the Recycle Bin's too.
const LISTS: &[&str] = &["FileList", "RecycleItems"];
/// A folder, and the items of the Recycle Bin, where deleting is for good and asks first (#2997).
const DELETES: &[&str] = &["Explorer", "RecycleItems"];
/// Where Tab walks the window's stops (`workspace/sidebar_keys.rs`).
const TAB_STOPS: &[&str] = &[
    "FileList",
    "Sidebar",
    "HomePage",
    "Toolbar",
    "PathBar",
    "FilterBar",
];
/// Where Tab itself does. Anywhere else it keeps its own meaning: menus, dialogs, a rename box, the
/// settings pages. The path bar and the search box use it themselves (completing a path, entering
/// the search panel) and hand it on when they have nothing to do with it, so they only take
/// Shift+Tab ([`PREV_STOP_DEFAULTS`]). A page's own search box (Home, the Recycle Bin) too: it has
/// no use for Tab, and it isn't always drawn inside one of the others (not with the sidebar
/// collapsed, #795).
const NEXT_STOP_DEFAULTS: &[&str] = &[
    "FileList",
    "Sidebar",
    "HomePage",
    "RecycleBin",
    "Toolbar",
    "PageSearch",
];
const PREV_STOP_DEFAULTS: &[&str] = &[
    "FileList",
    "Sidebar",
    "HomePage",
    "RecycleBin",
    "Toolbar",
    "PageSearch",
    "PathBar",
    "FilterBar",
];

/// Command palette rows for recently run commands.
const RECENT_MAX: usize = 8;

/// The system the keys are spelled for (Arke runs on Windows only).
const OS: OperatingSystem = OperatingSystem::Windows;

pub(crate) struct Command {
    /// Stable name, stored in settings.
    pub(crate) id: &'static str,
    /// Locale key of the name.
    name: &'static str,
    /// Key contexts the keys are bound in.
    contexts: &'static [&'static str],
    /// Default keys, the first one is shown.
    keys: &'static [&'static str],
    /// Where the default keys are bound: `contexts`, except where a page has a use of its own for
    /// one of them, or takes them but not the user's.
    default_contexts: &'static [&'static str],
    /// Keys that work in one place, each with it, left as they are when `keys` change.
    also: &'static [(&'static str, &'static str)],
    /// Changes files (paste, delete, new folder, undo...), or ends Arke or changes what Windows
    /// opens folders with: never run through the integration API (`api.rs`), which only lists and
    /// runs the others. Mark new commands like these too.
    pub(crate) changes_files: bool,
    /// Works in every program, not only in Arke's windows (`global_hotkey.rs`): its keys are
    /// registered with the system instead of bound in the key map, and it has none by default.
    pub(crate) global: bool,
    make: Make,
}

/// What a command runs.
enum Make {
    /// An action of Arke's.
    Action(fn() -> Box<dyn Action>),
    /// One of the user's own commands (`custom_commands.rs`), by its key: `Command::name` is what
    /// the user called it.
    Own(&'static str),
}

impl Command {
    pub(crate) fn action(&self) -> Box<dyn Action> {
        match self.make {
            Make::Action(make) => make(),
            Make::Own(key) => Box::new(crate::custom_commands::RunCustomCommand(key)),
        }
    }

    /// The name in the current language. Ctrl+T's is that of the "+" button, which does the same:
    /// what it does is chosen in Settings (#2397).
    pub(crate) fn label(&self, cx: &App) -> String {
        if self.id == "go_to_folder" {
            return crate::workspace::new_tab_label(cx);
        }
        self.plain_label()
    }

    /// [`Self::label`] whatever is set, for other programs.
    pub(crate) fn plain_label(&self) -> String {
        match self.make {
            Make::Action(_) => t!(self.name).into_owned(),
            Make::Own(_) => self.name.to_owned(),
        }
    }

    /// The user's command `own`, as a command of the palette and the shortcuts: without a key
    /// until it is given one, and none for the integration API, as it can change files.
    fn of_own(own: &CustomCommand) -> Self {
        let key = own.key();
        Self {
            id: key,
            name: crate::custom_commands::intern(&own.name),
            contexts: EXPLORER,
            keys: &[],
            default_contexts: &[],
            also: &[],
            changes_files: true,
            global: false,
            make: Make::Own(key),
        }
    }

    #[cfg(test)]
    pub(crate) const fn default_keys(&self) -> &'static [&'static str] {
        self.keys
    }

    #[cfg(test)]
    pub(crate) fn also_keys(&self) -> impl Iterator<Item = &'static str> {
        self.also.iter().map(|(key, _)| *key)
    }

    /// Every key bound for the command while the user hasn't changed it, with where.
    #[cfg(test)]
    pub(crate) fn default_bindings(&self) -> Vec<(&'static str, &'static str)> {
        let keys = (self.keys.iter()).flat_map(|key| [Some(*key), with_alt_gr(key)]);
        keys.flatten()
            .flat_map(|key| self.default_contexts.iter().map(move |at| (key, *at)))
            .chain(self.also.iter().copied())
            .collect()
    }
}

macro_rules! command {
    (@make $files:expr, $id:literal, $contexts:expr, [$($key:literal),*], $defaults:expr, [$($also:expr),*], $action:expr) => {
        Command {
            id: $id,
            // Braces: the locale key check reads `t!(` at the end of `concat!(` as a lookup.
            name: concat! { "cmd.", $id },
            contexts: $contexts,
            keys: &[$($key),*],
            default_contexts: $defaults,
            also: &[$($also),*],
            changes_files: $files,
            global: false,
            make: Make::Action(|| Box::new($action)),
        }
    };
    // A command that changes files (`Command::changes_files`).
    (files $id:literal, $contexts:expr, [$($key:literal),*], $action:expr) => {
        command!(@make true, $id, $contexts, [$($key),*], $contexts, [], $action)
    };
    // One with keys that work in one place (`Command::also`).
    ($id:literal, $contexts:expr, [$($key:literal),*], also [$($also:expr),*], $action:expr) => {
        command!(@make false, $id, $contexts, [$($key),*], $contexts, [$($also),*], $action)
    };
    // One whose default keys have places of their own (`Command::default_contexts`).
    (defaults $defaults:expr, $id:literal, $contexts:expr, [$($key:literal),*], $action:expr) => {
        command!(@make false, $id, $contexts, [$($key),*], $defaults, [], $action)
    };
    ($id:literal, $contexts:expr, [$($key:literal),*], $action:expr) => {
        command!(@make false, $id, $contexts, [$($key),*], $contexts, [], $action)
    };
}

pub(crate) static COMMANDS: &[Command] = &[
    command!(
        "command_palette",
        WORKSPACE,
        ["ctrl-shift-p"],
        crate::workspace::OpenCommandPalette
    ),
    command!(
        "go_to_folder",
        WORKSPACE,
        ["ctrl-t"],
        crate::workspace::OpenPalette
    ),
    command!("new_tab", WORKSPACE, [], crate::workspace::NewTab),
    command!(
        "duplicate_tab",
        WORKSPACE,
        [],
        crate::workspace::DuplicateTab
    ),
    command!(
        "open_terminal",
        WORKSPACE,
        [],
        crate::workspace::OpenTerminal
    ),
    command!(
        "new_window",
        WORKSPACE,
        ["ctrl-n"],
        crate::workspace::NewWindow
    ),
    command!(
        "close_tab",
        WORKSPACE,
        ["ctrl-w", "ctrl-f4"],
        crate::workspace::CloseTab
    ),
    command!(
        "reopen_closed_tab",
        WORKSPACE,
        ["ctrl-shift-t"],
        crate::workspace::ReopenClosedTab
    ),
    command!(
        "next_tab",
        WORKSPACE,
        ["ctrl-tab", "ctrl-pagedown"],
        crate::workspace::NextTab
    ),
    command!(
        "prev_tab",
        WORKSPACE,
        ["ctrl-shift-tab", "ctrl-pageup"],
        crate::workspace::PrevTab
    ),
    // No keys by default: which ones other file managers use for the split differs, and everyone
    // who asked wanted to choose their own (#1960, #2055, #2278).
    command!("toggle_split", WORKSPACE, [], crate::workspace::ToggleSplit),
    command!("swap_panes", WORKSPACE, [], crate::workspace::SwapPanes),
    command!(
        "same_folder_in_other_pane",
        WORKSPACE,
        [],
        crate::workspace::SameFolderInOtherPane
    ),
    command!(
        "toggle_sync_browsing",
        WORKSPACE,
        ["ctrl-shift-s"],
        crate::workspace::ToggleSyncBrowsing
    ),
    command!(
        "compare_folders",
        WORKSPACE,
        ["ctrl-shift-d"],
        crate::workspace::CompareFolders
    ),
    command!(
        "toggle_sidebar",
        WORKSPACE,
        ["ctrl-b"],
        crate::workspace::ToggleSidebar
    ),
    command!(
        "focus_next_region",
        WORKSPACE,
        ["f6"],
        crate::workspace::sidebar_keys::FocusNextRegion
    ),
    command!(
        "focus_prev_region",
        WORKSPACE,
        ["shift-f6"],
        crate::workspace::sidebar_keys::FocusPrevRegion
    ),
    command!(
        "open_workspaces",
        WORKSPACE,
        [],
        crate::workspace::OpenWorkspaces
    ),
    command!(
        "open_settings",
        WORKSPACE,
        ["ctrl-,"],
        crate::workspace::OpenSettings
    ),
    command!(
        "open_setup_guide",
        WORKSPACE,
        [],
        crate::workspace::OpenSetupGuide
    ),
    // The notification area icon's commands, for a PC that hides the icon (#2491). No keys by
    // default: quitting by a slip closes every window.
    command!(
        files "toggle_takeover",
        WORKSPACE,
        [],
        crate::workspace::ToggleTakeover
    ),
    command!(files "quit", WORKSPACE, [], crate::workspace::Quit),
    command!("edit_layout", WORKSPACE, [], crate::layout::EditLayout),
    // No key by default (#2206): there is no convention for screen reader commands, and Arke's
    // defaults stay off the keys screen readers use; it is in the palette and can be given one in
    // Settings.
    command!(
        "read_status_line",
        WORKSPACE,
        [],
        crate::workspace::ReadStatusLine
    ),
    // The shelf's buttons, for the keyboard (#2203); Ctrl+Shift+A, below, adds to it.
    command!("show_shelf", WORKSPACE, [], crate::workspace::ShowShelf),
    command!(
        files "shelf_copy_here",
        WORKSPACE,
        [],
        crate::workspace::ShelfCopyHere
    ),
    command!(
        files "shelf_move_here",
        WORKSPACE,
        [],
        crate::workspace::ShelfMoveHere
    ),
    command!("clear_shelf", WORKSPACE, [], crate::workspace::ClearShelf),
    command!(
        "go_up",
        EXPLORER_PAGES,
        ["alt-up"],
        also[("backspace", "FileList")],
        crate::explorer::GoUp
    ),
    // No key by default (#878): File Explorer on Windows 11 gives Alt+Home nothing, so neither
    // does Arke; it is in the palette and can be given one in Settings.
    command!("go_home", WORKSPACE, [], crate::workspace::GoHome),
    command!(
        "go_back",
        EXPLORER_PAGES,
        ["alt-left"],
        // The Browser Back / Forward keys, and what gesture software sends for them (#472).
        also[("back", "Explorer")],
        crate::explorer::GoBack
    ),
    command!(
        "go_forward",
        EXPLORER_PAGES,
        ["alt-right"],
        also[("forward", "Explorer")],
        crate::explorer::GoForward
    ),
    command!(
        "focus_path_bar",
        EXPLORER_PAGES,
        ["ctrl-l", "alt-d"],
        crate::explorer::FocusPathBar
    ),
    command!(
        "focus_filter",
        EXPLORER_PAGES,
        ["ctrl-f"],
        crate::explorer::FocusFilter
    ),
    command!(
        "focus_search",
        EXPLORER_PAGES,
        ["ctrl-shift-f"],
        crate::explorer::FocusSearch
    ),
    command!(
        "focus_computer_search",
        EXPLORER_PAGES,
        ["ctrl-k"],
        crate::explorer::FocusComputerSearch
    ),
    // From any program: no key by default, registered with the system (`global_hotkey.rs`, #293).
    // Run from the palette it does what Ctrl+K does.
    Command {
        id: crate::global_hotkey::COMMAND_ID,
        name: "cmd.global_search",
        contexts: &[],
        keys: &[],
        default_contexts: &[],
        also: &[],
        changes_files: false,
        global: true,
        make: Make::Action(|| Box::new(crate::explorer::FocusComputerSearch)),
    },
    command!(
        "refresh",
        EXPLORER,
        ["f5", "ctrl-r"],
        crate::explorer::Refresh
    ),
    command!(
        "toggle_search_mode",
        EXPLORER,
        ["alt-s"],
        crate::explorer::ToggleSearchMode
    ),
    command!(
        "toggle_hidden",
        EXPLORER,
        ["ctrl-h"],
        crate::explorer::ToggleHidden
    ),
    // No key by default (#880): it is in the palette and can be given one in Settings.
    command!(
        "toggle_extensions",
        EXPLORER,
        [],
        crate::explorer::ToggleExtensions
    ),
    // No key by default (#180): the button over the preview pane's details does the same.
    command!(
        "toggle_preview_details",
        EXPLORER,
        [],
        crate::explorer::TogglePreviewDetails
    ),
    // No key by default (#489): a group header's menu does the same.
    command!(
        "collapse_all_groups",
        EXPLORER,
        [],
        crate::explorer::CollapseAllGroups
    ),
    command!(
        "expand_all_groups",
        EXPLORER,
        [],
        crate::explorer::ExpandAllGroups
    ),
    command!(
        "copy_as_path",
        EXPLORER,
        ["ctrl-shift-c"],
        crate::explorer::CopyAsPath
    ),
    command!(
        "add_to_shelf",
        EXPLORER,
        ["ctrl-shift-a"],
        crate::explorer::AddToShelf
    ),
    command!(
        "copy",
        EXPLORER,
        // Ctrl+Insert and Shift+Insert as in File Explorer (#1425). Second, so the menus show the
        // keys that also work with a screen reader, whose own key Insert is.
        ["ctrl-c", "ctrl-insert"],
        crate::explorer::ops::CopyFiles
    ),
    command!("cut", EXPLORER, ["ctrl-x"], crate::explorer::ops::CutFiles),
    command!(
        files "paste",
        EXPLORER,
        ["ctrl-v", "shift-insert"],
        crate::explorer::ops::PasteFiles
    ),
    command!(
        files "paste_shortcut",
        EXPLORER,
        [],
        crate::explorer::ops::PasteShortcut
    ),
    command!(
        files "delete",
        DELETES,
        // Ctrl+D as in File Explorer.
        ["delete", "ctrl-d"],
        crate::explorer::ops::DeleteFiles
    ),
    command!(
        files "delete_permanently",
        DELETES,
        ["shift-delete"],
        crate::explorer::ops::DeletePermanently
    ),
    command!("rename", EXPLORER, ["f2"], crate::explorer::ops::RenameFile),
    command!(
        "properties",
        LIST,
        ["alt-enter"],
        crate::explorer::ShowProperties
    ),
    command!(
        files "new_folder",
        EXPLORER,
        ["ctrl-shift-n"],
        crate::explorer::ops::NewFolder
    ),
    command!(
        files "undo",
        UNDO_CONTEXTS,
        ["ctrl-z"],
        crate::explorer::ops::UndoFileOp
    ),
    command!(
        files "redo",
        UNDO_CONTEXTS,
        ["ctrl-y", "ctrl-shift-z"],
        crate::explorer::ops::RedoFileOp
    ),
    // Same as Explorer: Ctrl+Shift+6 details, Ctrl+Shift+1/2/3/4 extra large, large, medium and
    // small icons, Ctrl+Shift+5 list. The photo wall takes Ctrl+Shift+9, which Explorer leaves
    // free (its 7 and 8 are views Arke doesn't have, and a press there shouldn't land on the
    // wall).
    command!(
        defaults VIEW_DEFAULTS,
        "view_details",
        EXPLORER,
        ["ctrl-shift-6"],
        crate::explorer::ViewDetails
    ),
    command!(
        defaults VIEW_DEFAULTS,
        "view_icons_extra_large",
        EXPLORER,
        ["ctrl-shift-1"],
        crate::explorer::ViewIconsExtraLarge
    ),
    command!(
        defaults VIEW_DEFAULTS,
        "view_icons",
        EXPLORER,
        ["ctrl-shift-2"],
        crate::explorer::ViewIcons
    ),
    command!(
        defaults VIEW_DEFAULTS,
        "view_icons_medium",
        EXPLORER,
        ["ctrl-shift-3"],
        crate::explorer::ViewIconsMedium
    ),
    command!(
        defaults VIEW_DEFAULTS,
        "view_icons_small",
        EXPLORER,
        ["ctrl-shift-4"],
        crate::explorer::ViewIconsSmall
    ),
    command!(
        "view_list",
        EXPLORER,
        ["ctrl-shift-5"],
        crate::explorer::ViewList
    ),
    command!("view_columns", EXPLORER, [], crate::explorer::ViewColumns),
    command!(
        "view_photos",
        EXPLORER,
        ["ctrl-shift-9"],
        crate::explorer::ViewPhotos
    ),
    command!("toggle_tree", EXPLORER, [], crate::explorer::ToggleTree),
    command!("select_all", LISTS, ["ctrl-a"], crate::explorer::SelectAll),
    // Ctrl+numpad plus, as in Explorer: every Details column to fit its content. The numpad key
    // reports "+", and so does Ctrl+Shift+= (the shift is taken up by producing the character).
    command!(
        "fit_columns",
        LISTS,
        ["ctrl-+"],
        crate::explorer::FitColumns
    ),
    command!(
        "invert_selection",
        LISTS,
        [],
        crate::explorer::InvertSelection
    ),
    command!(
        "quick_look",
        LIST,
        ["space", "shift-space"],
        crate::explorer::SpacePreview
    ),
    command!(
        "open_in_new_tab",
        LIST,
        ["ctrl-enter"],
        crate::explorer::OpenInNewTab
    ),
    // No key by default: Shift+Enter is "open location" in search results.
    command!("open_in_split", LIST, [], crate::explorer::OpenInSplit),
    command!(
        "open_location",
        LIST,
        ["shift-enter"],
        crate::explorer::OpenLocation
    ),
    // No key by default: Tab and Shift+Tab reach the other pane as the next and previous stop.
    command!(
        "focus_other_pane",
        LIST,
        [],
        crate::explorer::FocusOtherPane
    ),
    command!(
        defaults NEXT_STOP_DEFAULTS,
        "focus_next_stop",
        TAB_STOPS,
        ["tab"],
        crate::workspace::sidebar_keys::FocusNextStop
    ),
    command!(
        defaults PREV_STOP_DEFAULTS,
        "focus_prev_stop",
        TAB_STOPS,
        ["shift-tab"],
        crate::workspace::sidebar_keys::FocusPrevStop
    ),
    // Not F5 and F6, which some two-pane file managers use: F5 is refresh on Windows, and a slip
    // would copy files. Without a split these keys fall through to other handlers.
    command!(
        files "copy_to_peer",
        LIST,
        ["alt-c"],
        crate::explorer::CopyToPeer
    ),
    command!(
        files "move_to_peer",
        LIST,
        ["alt-m"],
        crate::explorer::MoveToPeer
    ),
];

pub(crate) fn find(id: &str) -> Option<&'static Command> {
    if crate::custom_commands::is_key(id) {
        return OWN.read().iter().copied().find(|c| c.id == id);
    }
    COMMANDS.iter().find(|c| c.id == id)
}

/// Commands that move keyboard focus into Arke's window (a box, the palette, a page). When one is
/// run through the integration API the window comes to the front, so typing goes where the
/// caller expects; the others leave the foreground alone.
const MOVES_FOCUS: &[&str] = &[
    "command_palette",
    "go_to_folder",
    "open_workspaces",
    "open_settings",
    "edit_layout",
    "focus_next_region",
    "focus_prev_region",
    "focus_path_bar",
    "focus_filter",
    "focus_search",
    "focus_computer_search",
    "global_search",
    "focus_other_pane",
    "show_shelf",
];

/// Whether running command `id` moves keyboard focus into Arke's window.
pub(crate) fn moves_focus(id: &str) -> bool {
    MOVES_FOCUS.contains(&id)
}

/// The commands the integration API may run (`api.rs`): all but the ones that change files.
pub(crate) fn runnable() -> impl Iterator<Item = &'static Command> {
    COMMANDS.iter().filter(|c| !c.changes_files)
}

/// Stored shortcut changes: command id to keys.
pub(crate) type Overrides = BTreeMap<String, Vec<String>>;

/// The keys of `command`, as changed in `overrides` or else its defaults.
pub(crate) fn keys_of(command: &Command, overrides: &Overrides) -> Vec<String> {
    match overrides.get(command.id) {
        Some(keys) => keys.clone(),
        None => command.keys.iter().map(|k| (*k).to_owned()).collect(),
    }
}

/// The key shown for `command`: its first one.
pub(crate) fn shown_key(command: &Command, overrides: &Overrides, cx: &App) -> Option<String> {
    keys_of(command, overrides).first().map(|k| display(k, cx))
}

/// The key command `id` has now, as shown, for a text that names it (`None`: the user cleared
/// its keys, or there is no such command). Costs a lookup and no copy of the changes.
pub(crate) fn key_now(id: &str, cx: &App) -> Option<String> {
    let command = find(id)?;
    match SettingsStore::try_global(cx) {
        Some(store) => shown_key(command, &store.read(cx).settings.shortcuts, cx),
        None => shown_key(command, &Overrides::new(), cx),
    }
}

/// [`key_now`] as a text that lives for good, for the rows of a menu (their shortcut column holds
/// `&'static str`). Each distinct key is kept once, so what leaks is the few keys a user ever gave.
pub(crate) fn key_static(id: &str, cx: &App) -> Option<&'static str> {
    static KEPT: parking_lot::Mutex<std::collections::BTreeSet<&'static str>> =
        parking_lot::Mutex::new(std::collections::BTreeSet::new());
    let shown = key_now(id, cx)?;
    let text = {
        let mut kept = KEPT.lock();
        if let Some(text) = kept.get(shown.as_str()) {
            *text
        } else {
            let text: &'static str = Box::leak(shown.into_boxed_str());
            kept.insert(text);
            text
        }
    };
    Some(text)
}

/// `label` followed by the key command `id` has now, in the brackets the language uses ("Back
/// (Alt+Left)"); the label alone when the user cleared its keys.
pub(crate) fn with_key(label: impl std::fmt::Display, id: &str, cx: &App) -> String {
    with_key_in(label, id, &rust_i18n::locale(), cx)
}

/// [`with_key`] with the brackets of `locale`, for a text made in another language than the one
/// shown.
pub(crate) fn with_key_in(
    label: impl std::fmt::Display,
    id: &str,
    locale: &str,
    cx: &App,
) -> String {
    let label = label.to_string();
    match key_now(id, cx) {
        Some(shortcut) => t!(
            "key.with",
            locale = locale,
            label = label,
            shortcut = shortcut
        )
        .into_owned(),
        None => label,
    }
}

/// `ctrl-shift-p` as `Ctrl+Shift+P`. A key Windows reports as the shifted symbol (`ctrl-_`, which
/// is what recording Ctrl+Shift+- stores and what older settings hold) is shown as the keys
/// pressed, `Ctrl+Shift+-`, using the current keyboard layout (#883).
pub(crate) fn display(chord: &str, cx: &App) -> String {
    let mapper = cx.keyboard_mapper();
    display_with(chord, |key| {
        KeybindingKeystroke::new_with_mapper(key, false, mapper.as_ref())
    })
}

/// [`display`] with `map` standing for the keyboard layout.
fn display_with(chord: &str, map: impl FnOnce(Keystroke) -> KeybindingKeystroke) -> String {
    let Ok(key) = Keystroke::parse_with_os(chord, OS) else {
        return chord.to_owned();
    };
    // The layout turns `ctrl-_` into Ctrl+Shift with the key `-`, the way the keymap matches it.
    let key = map(key);
    let mut out = String::new();
    let m = *key.modifiers();
    for (on, name) in [
        (m.control, "Ctrl+"),
        (m.alt, "Alt+"),
        (m.platform, "Win+"),
        (m.shift, "Shift+"),
    ] {
        if on {
            out.push_str(name);
        }
    }
    let mut chars = key.key().chars();
    if let Some(first) = chars.next() {
        out.extend(first.to_uppercase());
        out.push_str(chars.as_str());
    }
    out
}

/// A key written the one way every key is stored in (modifier order, spelling), or `None` when it
/// is not a single keystroke.
pub(crate) fn canonical(chord: &str) -> Option<String> {
    let mut parts = chord.split_whitespace();
    let (Some(one), None) = (parts.next(), parts.next()) else {
        return None;
    };
    Keystroke::parse_with_os(one, OS)
        .ok()
        .map(|k| k.unparse(OS))
}

/// A pressed keystroke in the form shortcuts are stored in.
pub(crate) fn chord_of(key: &Keystroke) -> Option<String> {
    canonical(&key.unparse(OS))
}

/// Whether a recorded keystroke can be a shortcut: not a bare key that a text box would take as
/// typing. Control, Alt or Win with a key, a function key, Delete or Backspace (#881 #891; text
/// boxes bind both deeper, so they keep deleting), or Tab with or without Shift, which are a
/// command's own keys and could otherwise not be given back to it (#2768).
pub(crate) fn assignable(key: &Keystroke) -> bool {
    if key.is_modifier_key() {
        return false;
    }
    let m = key.modifiers;
    let function_key = key
        .key
        .strip_prefix('f')
        .is_some_and(|n| n.parse::<u8>().is_ok_and(|n| (1..=24).contains(&n)));
    let deleting = key.key == "delete" || (key.key == "backspace" && !m.shift);
    m.control || m.alt || m.platform || function_key || deleting || key.key == "tab"
}

/// [`assignable`], and for a command that works in every program also a key the system can
/// register for it: with Control, Alt or Win, so it doesn't take a key from every text box.
pub(crate) fn assignable_to(command: &Command, key: &Keystroke) -> bool {
    assignable(key)
        && (!command.global
            || chord_of(key)
                .and_then(|c| crate::platform::hotkey::Chord::parse(&c))
                .is_some_and(|c| c.has_command_modifier()))
}

/// The command whose keys include `chord`, other than `except`.
pub(crate) fn holder(chord: &str, except: &str, overrides: &Overrides) -> Option<&'static Command> {
    all().into_iter().find(|c| {
        c.id != except
            && keys_of(c, overrides)
                .iter()
                .any(|k| canonical(k).as_deref() == Some(chord))
    })
}

/// Gives `chord` to `id`: in the place of its key `at`, or as one more key (#2399). With `take`
/// the command that had it loses it, and gets the key it takes the place of. Stores only what
/// differs from the defaults.
pub(crate) fn assign(
    overrides: &mut Overrides,
    id: &str,
    at: Option<usize>,
    chord: &str,
    take: bool,
) {
    let Some(command) = find(id) else {
        return;
    };
    let mut keys = keys_of(command, overrides);
    let given_up = at.and_then(|at| keys.get(at)).cloned();
    if take && let Some(other) = holder(chord, id, overrides) {
        let mut left = without(keys_of(other, overrides), chord);
        left.extend(given_up);
        set(overrides, other, left);
    }
    match at.and_then(|at| keys.get_mut(at)) {
        Some(key) => chord.clone_into(key),
        None => keys.push(chord.to_owned()),
    }
    // Once, where it was first: a key the command has already is not added again.
    let mut seen = std::collections::HashSet::new();
    keys.retain(|k| seen.insert(canonical(k)));
    set(overrides, command, keys);
}

/// `keys` but `chord`.
fn without(mut keys: Vec<String>, chord: &str) -> Vec<String> {
    keys.retain(|k| canonical(k).as_deref() != Some(chord));
    keys
}

/// Takes the key `at` away from `id`, and leaves it the others.
pub(crate) fn remove_key(overrides: &mut Overrides, id: &str, at: usize) {
    if let Some(command) = find(id) {
        let mut keys = keys_of(command, overrides);
        if at < keys.len() {
            keys.remove(at);
            set(overrides, command, keys);
        }
    }
}

/// The default keys of `id` that other commands have been given since, each with the command that
/// has it now: what [`reset`] takes back from them (#2415).
pub(crate) fn taken_defaults(id: &str, overrides: &Overrides) -> Vec<(String, &'static Command)> {
    let Some(command) = find(id) else {
        return Vec::new();
    };
    command
        .keys
        .iter()
        .filter_map(|key| {
            let chord = canonical(key)?;
            let other = holder(&chord, id, overrides)?;
            Some((chord, other))
        })
        .collect()
}

/// Gives `id` its default keys back; a command that was given one of them loses it.
pub(crate) fn reset(overrides: &mut Overrides, id: &str) {
    for (chord, other) in taken_defaults(id, overrides) {
        let left = without(keys_of(other, overrides), &chord);
        set(overrides, other, left);
    }
    overrides.remove(id);
}

/// Takes every key away from `id`: stored as an empty list, which is a change like any other
/// (a command without keys by default has nothing to store). Resetting brings the defaults back.
pub(crate) fn clear(overrides: &mut Overrides, id: &str) {
    if let Some(command) = find(id) {
        set(overrides, command, Vec::new());
    }
}

/// Keeps `keys` for `command` unless they are its defaults.
fn set(overrides: &mut Overrides, command: &Command, keys: Vec<String>) {
    if keys
        .iter()
        .map(String::as_str)
        .eq(command.keys.iter().copied())
    {
        overrides.remove(command.id);
    } else {
        overrides.insert(command.id.to_owned(), keys);
    }
}

/// Remembers that `id` was just run.
pub(crate) fn remember(recent: &mut Vec<String>, id: &str) {
    recent.retain(|r| r != id);
    recent.insert(0, id.to_owned());
    recent.truncate(RECENT_MAX);
}

/// Commands for the palette: the ones run lately first, then the rest in list order.
pub(crate) fn palette_order(recent: &[String]) -> Vec<&'static Command> {
    let mut out: Vec<&Command> = recent.iter().filter_map(|id| find(id)).collect();
    for command in all() {
        if !out.iter().any(|c| c.id == command.id) {
            out.push(command);
        }
    }
    out
}

// --- Key map ---

/// The keys that aren't a command's: they are the same whatever the user changes.
fn bind_fixed(cx: &mut App) {
    crate::text_input::bind_keys(cx);
    crate::explorer::bind_keys(cx);
    crate::workspace::bind_keys(cx);
    crate::palette::bind_keys(cx);
}

/// What `key` is with the right Alt where that is AltGr, which presses Ctrl as well, if it is to
/// work there too. Only Alt+Enter does in File Explorer; AltGr with a letter types a character.
fn with_alt_gr(key: &str) -> Option<&'static str> {
    (key == "alt-enter").then_some("ctrl-alt-enter")
}

/// Adds what binds `keys` to `command` in each of `contexts`.
fn bind(
    command: &Command,
    keys: &[&str],
    contexts: &[&str],
    bindings: &mut Vec<KeyBinding>,
    cx: &App,
) {
    if keys.is_empty() {
        return;
    }
    for context in contexts {
        let Ok(predicate) = KeyBindingContextPredicate::parse(context) else {
            continue;
        };
        let predicate = std::rc::Rc::new(predicate);
        let keys = keys.iter().flat_map(|key| [Some(*key), with_alt_gr(key)]);
        for key in keys.flatten() {
            // `load` maps keys like Shift+2 the way the keyboard produces them (@ on Windows);
            // `KeyBinding::new` doesn't, and such a key would never match.
            if let Ok(binding) = KeyBinding::load(
                key,
                command.action(),
                Some(std::rc::Rc::clone(&predicate)),
                false,
                None,
                cx,
            ) {
                bindings.push(binding);
            }
        }
    }
}

/// The key map with `overrides` applied: a changed command has its new keys instead of its
/// defaults.
fn rebuild(overrides: &Overrides, cx: &mut App) {
    cx.clear_key_bindings();
    // The order among these and the defaults doesn't matter: no default key is also a fixed one in
    // the same place (`every_default_key_runs_its_command` checks it).
    bind_fixed(cx);
    let mut bindings = Vec::new();
    let mut changed = Vec::new();
    for command in all() {
        if let Some(keys) = overrides.get(command.id) {
            let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
            bind(command, &keys, command.contexts, &mut changed, cx);
        } else {
            let places = command.default_contexts;
            bind(command, command.keys, places, &mut bindings, cx);
        }
        for (key, place) in command.also {
            // Backspace goes up in the list unless it was given to something else (#881 #891).
            if overrides.is_empty() || holder(key, command.id, overrides).is_none() {
                bind(command, &[*key], &[*place], &mut bindings, cx);
            }
        }
    }
    // Last, so a key the user chose wins over one bound in the same place.
    bindings.append(&mut changed);
    cx.bind_keys(bindings);
}

/// The key map as it is until the user changes a shortcut, without a [`SettingsStore`].
#[cfg(test)]
pub(crate) fn bind_defaults(cx: &mut App) {
    rebuild(&Overrides::new(), cx);
}

/// The shortcuts last applied, and the user's commands they were applied with.
struct Applied(Overrides, Vec<&'static str>);

impl Global for Applied {}

/// Binds the keys and keeps them in step with the settings: a change of shortcuts rebinds at once.
pub(crate) fn init(store: &Entity<SettingsStore>, cx: &mut App) {
    apply(store, cx);
    cx.observe(store, |store, cx| apply(&store, cx)).detach();
    cx.on_keyboard_layout_change(rebind).detach();
}

/// Another keyboard layout: the same keys bound again. Shift with a digit types another character
/// there (Shift+6 is `^` on an English keyboard and `:` on a Russian one), and a binding keeps the
/// character of the layout it was loaded with.
pub(crate) fn rebind(cx: &mut App) {
    if let Some(overrides) = cx.try_global::<Applied>().map(|a| a.0.clone()) {
        rebuild(&overrides, cx);
    }
}

fn apply(store: &Entity<SettingsStore>, cx: &mut App) {
    let settings = &store.read(cx).settings;
    set_own(&settings.commands);
    let same = cx.try_global::<Applied>().is_some_and(|a| {
        a.0 == settings.shortcuts
            && (a.1.iter().copied()).eq(settings.commands.iter().map(CustomCommand::key))
    });
    if same {
        return;
    }
    let own = crate::custom_commands::keys(&settings.commands);
    let overrides = settings.shortcuts.clone();
    rebuild(&overrides, cx);
    cx.set_global(Applied(overrides, own));
}

/// The user's own commands, as commands: they follow [`COMMANDS`] in the palette and in Settings.
static OWN: parking_lot::RwLock<Vec<&'static Command>> = parking_lot::RwLock::new(Vec::new());

/// Takes `commands` as the user's own. One that was there with the same name is kept as it was;
/// each other is made once and stays for as long as Arke runs, as the ones built in do.
fn set_own(commands: &[CustomCommand]) {
    let is = |have: &&'static Command, own: &CustomCommand| {
        have.id == own.key() && have.name == own.name
    };
    let mut kept = OWN.write();
    if kept.len() == commands.len() && kept.iter().zip(commands).all(|(have, own)| is(have, own)) {
        return;
    }
    *kept = commands
        .iter()
        .map(|own| {
            let have = kept.iter().copied().find(|have| is(have, own));
            have.unwrap_or_else(|| Box::leak(Box::new(Command::of_own(own))))
        })
        .collect();
}

/// Every command: Arke's, then the user's own.
pub(crate) fn all() -> Vec<&'static Command> {
    let own = OWN.read();
    COMMANDS.iter().chain(own.iter().copied()).collect()
}

#[cfg(test)]
mod focus_tests {
    use super::*;

    #[test]
    fn focus_moving_commands_are_real_and_runnable() {
        for id in MOVES_FOCUS {
            let command = find(id).unwrap_or_else(|| panic!("no command {id}"));
            assert!(!command.changes_files, "{id} changes files");
        }
        assert!(moves_focus("focus_search"));
        assert!(!moves_focus("refresh"));
        assert!(!moves_focus("copy_as_path"));
        assert!(!moves_focus("toggle_hidden"));
    }
}

#[cfg(test)]
mod global_tests {
    use super::*;

    fn key(text: &str) -> Keystroke {
        Keystroke::parse_with_os(text, OS).unwrap()
    }

    #[test]
    fn the_global_command_has_no_key_and_needs_a_modifier() {
        let global = find("global_search").unwrap();
        assert!(global.global && global.keys.is_empty());
        assert_eq!(COMMANDS.iter().filter(|c| c.global).count(), 1);
        // A function key is a fine shortcut in Arke, but not for every program.
        let refresh = find("refresh").unwrap();
        assert!(assignable_to(refresh, &key("f9")));
        assert!(!assignable_to(global, &key("f9")));
        assert!(!assignable_to(global, &key("shift-delete")));
        // Tab goes between controls everywhere; in Arke it can be given to a command (#2768).
        for tab in ["tab", "shift-tab"] {
            assert!(assignable_to(refresh, &key(tab)), "{tab}");
            assert!(!assignable_to(global, &key(tab)), "{tab}");
        }
        assert!(assignable_to(global, &key("ctrl-alt-f")));
        assert!(assignable_to(global, &key("win-space")));
    }

    /// #1688: Windows hands over the character Shift made (`>`) with Shift gone, so Alt+Shift+.
    /// arrives as `alt->`. It has to be a key the system can register, like Ctrl+Alt+. is.
    #[test]
    fn the_global_command_takes_alt_shift_with_punctuation() {
        let global = find("global_search").unwrap();
        for pressed in [
            "alt->", "alt-<", "alt-\"", "alt-?", "alt-:", "alt-_", "alt-+",
        ] {
            assert!(assignable_to(global, &key(pressed)), "{pressed}");
        }
        assert!(assignable_to(global, &key("ctrl-alt-.")));
    }
}

/// #883: Shift with a symbol key is shown as the keys pressed, not as the symbol Windows reports.
/// Windows only: GPUI makes a keystroke shown apart from the one pressed only there.
#[cfg(all(test, windows))]
mod shifted_symbol_tests {
    use super::*;

    /// The shifted symbols of a US keyboard's number and punctuation rows, and their keys.
    const US_ROW: &[(&str, &str)] = &[
        ("~", "`"),
        ("!", "1"),
        ("@", "2"),
        ("#", "3"),
        ("$", "4"),
        ("%", "5"),
        ("^", "6"),
        ("&", "7"),
        ("*", "8"),
        ("(", "9"),
        (")", "0"),
        ("_", "-"),
        ("+", "="),
        ("{", "["),
        ("}", "]"),
        ("|", "\\"),
        (":", ";"),
        ("\"", "'"),
        ("<", ","),
        (">", "."),
        ("?", "/"),
    ];

    /// What the Windows keyboard mapper does on a US layout: `ctrl-_` and `ctrl-shift--` both
    /// become Control and Shift on the key `-`.
    fn us_layout(mut key: Keystroke) -> KeybindingKeystroke {
        let mut shown = key.modifiers;
        if let Some((_, base)) = US_ROW.iter().find(|(symbol, _)| *symbol == key.key) {
            shown.shift = true;
            key.modifiers.shift = false;
            return KeybindingKeystroke::new(key, shown, (*base).to_owned());
        }
        if key.modifiers.shift
            && let Some((symbol, base)) = US_ROW.iter().find(|(_, base)| *base == key.key)
        {
            let base = (*base).to_owned();
            (*symbol).clone_into(&mut key.key);
            key.modifiers.shift = false;
            return KeybindingKeystroke::new(key, shown, base);
        }
        KeybindingKeystroke::from_keystroke(key)
    }

    fn shown(chord: &str) -> String {
        display_with(chord, us_layout)
    }

    #[test]
    fn a_shifted_symbol_is_shown_as_the_keys_pressed() {
        assert_eq!(shown("ctrl-_"), "Ctrl+Shift+-");
        // The way a hand-written or default binding spells it.
        assert_eq!(shown("ctrl-shift--"), "Ctrl+Shift+-");
        for (symbol, base) in US_ROW {
            assert_eq!(
                shown(&format!("ctrl-{symbol}")),
                format!("Ctrl+Shift+{base}")
            );
            assert_eq!(
                shown(&format!("ctrl-alt-shift-{base}")),
                format!("Ctrl+Alt+Shift+{base}")
            );
        }
        assert_eq!(shown("ctrl-@"), "Ctrl+Shift+2");
    }

    #[test]
    fn letters_and_plain_keys_are_unchanged() {
        assert_eq!(shown("ctrl-shift-n"), "Ctrl+Shift+N");
        assert_eq!(shown("ctrl-n"), "Ctrl+N");
        assert_eq!(shown("alt-up"), "Alt+Up");
        assert_eq!(shown("ctrl--"), "Ctrl+-");
        assert_eq!(shown("ctrl-2"), "Ctrl+2");
        assert_eq!(shown("f5"), "F5");
    }
}
