//! The commands of Arke: one list that the command palette (Ctrl+Shift+P) searches and the
//! Keyboard shortcuts settings edit.
//!
//! Each command is an action that already exists, plus its name (a locale key), where its keys are
//! bound and what they are by default. The defaults are still bound where the actions are declared
//! (`explorer.rs`, `workspace.rs`, ...); a test checks that this list agrees with them.
//!
//! Changed shortcuts are stored in `Settings::shortcuts` (only the changes). Whenever they change
//! the key map is built again: the defaults of a changed command are dropped and its new keys are
//! bound in the same places. Keys of text boxes are bound deeper than any command, so they keep
//! working whatever is assigned.

use std::collections::BTreeMap;

use gpui::{
    Action, App, Entity, Global, KeyBinding, KeyBindingContextPredicate, KeybindingKeystroke,
    Keystroke, OperatingSystem,
};
use rust_i18n::t;

use crate::settings::SettingsStore;

/// Where each kind of command is bound.
const WORKSPACE: &[&str] = &["Workspace"];
const EXPLORER: &[&str] = &["Explorer"];
/// Also bound on the pages that cover a tab (`workspace.rs`).
const EXPLORER_PAGES: &[&str] = &[
    "Explorer",
    "HomePage",
    "SettingsPage",
    "RecycleBin",
    "WhatsNewPage",
];
const LIST: &[&str] = &["FileList"];
/// Where Tab walks the window's stops (`workspace/sidebar_keys.rs`).
const TAB_STOPS: &[&str] = &[
    "FileList",
    "Sidebar",
    "HomePage",
    "Toolbar",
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
    /// Keys bound only in the list, left as they are when `keys` change.
    also: &'static [&'static str],
    /// Changes files (paste, delete, new folder, undo...): never run through the integration API
    /// (`api.rs`), which only lists and runs the others. Mark new commands that change files too.
    pub(crate) changes_files: bool,
    /// Works in every program, not only in Arke's windows (`global_hotkey.rs`): its keys are
    /// registered with the system instead of bound in the key map, and it has none by default.
    pub(crate) global: bool,
    make: fn() -> Box<dyn Action>,
}

impl Command {
    pub(crate) fn action(&self) -> Box<dyn Action> {
        (self.make)()
    }

    /// The name in the current language.
    pub(crate) fn label(&self) -> String {
        t!(self.name).into_owned()
    }

    #[cfg(test)]
    pub(crate) const fn default_keys(&self) -> &'static [&'static str] {
        self.keys
    }

    #[cfg(test)]
    pub(crate) const fn also_keys(&self) -> &'static [&'static str] {
        self.also
    }
}

macro_rules! command {
    (@make $files:expr, $id:literal, $contexts:expr, [$($key:literal),*], also [$($also:literal),*], $action:expr) => {
        Command {
            id: $id,
            // Braces: the locale key check reads `t!(` at the end of `concat!(` as a lookup.
            name: concat! { "cmd.", $id },
            contexts: $contexts,
            keys: &[$($key),*],
            also: &[$($also),*],
            changes_files: $files,
            global: false,
            make: || Box::new($action),
        }
    };
    // A command that changes files (`Command::changes_files`).
    (files $id:literal, $contexts:expr, [$($key:literal),*], $action:expr) => {
        command!(@make true, $id, $contexts, [$($key),*], also [], $action)
    };
    ($id:literal, $contexts:expr, [$($key:literal),*], also [$($also:literal),*], $action:expr) => {
        command!(@make false, $id, $contexts, [$($key),*], also [$($also),*], $action)
    };
    ($id:literal, $contexts:expr, [$($key:literal),*], $action:expr) => {
        command!(@make false, $id, $contexts, [$($key),*], also [], $action)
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
    command!("edit_layout", WORKSPACE, [], crate::layout::EditLayout),
    command!(
        "go_up",
        EXPLORER_PAGES,
        ["alt-up"],
        also["backspace"],
        crate::explorer::GoUp
    ),
    // No key by default (#878): File Explorer on Windows 11 gives Alt+Home nothing, so neither
    // does Arke; it is in the palette and can be given one in Settings.
    command!("go_home", WORKSPACE, [], crate::workspace::GoHome),
    command!(
        "go_back",
        EXPLORER_PAGES,
        ["alt-left"],
        also["back"],
        crate::explorer::GoBack
    ),
    command!(
        "go_forward",
        EXPLORER_PAGES,
        ["alt-right"],
        also["forward"],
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
        also: &[],
        changes_files: false,
        global: true,
        make: || Box::new(crate::explorer::FocusComputerSearch),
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
        ["ctrl-c"],
        crate::explorer::ops::CopyFiles
    ),
    command!("cut", EXPLORER, ["ctrl-x"], crate::explorer::ops::CutFiles),
    command!(
        files "paste",
        EXPLORER,
        ["ctrl-v"],
        crate::explorer::ops::PasteFiles
    ),
    command!(
        files "delete",
        EXPLORER,
        // Ctrl+D as in File Explorer.
        ["delete", "ctrl-d"],
        crate::explorer::ops::DeleteFiles
    ),
    command!(
        files "delete_permanently",
        EXPLORER,
        ["shift-delete"],
        crate::explorer::ops::DeletePermanently
    ),
    command!("rename", EXPLORER, ["f2"], crate::explorer::ops::RenameFile),
    command!(
        files "new_folder",
        EXPLORER,
        ["ctrl-shift-n"],
        crate::explorer::ops::NewFolder
    ),
    command!(
        files "undo",
        crate::explorer::ops::UNDO_CONTEXTS,
        ["ctrl-z"],
        crate::explorer::ops::UndoFileOp
    ),
    command!(
        files "redo",
        crate::explorer::ops::UNDO_CONTEXTS,
        ["ctrl-y", "ctrl-shift-z"],
        crate::explorer::ops::RedoFileOp
    ),
    command!(
        "view_details",
        EXPLORER,
        ["ctrl-shift-6"],
        crate::explorer::ViewDetails
    ),
    command!(
        "view_icons_extra_large",
        EXPLORER,
        ["ctrl-shift-1"],
        crate::explorer::ViewIconsExtraLarge
    ),
    command!(
        "view_icons",
        EXPLORER,
        ["ctrl-shift-2"],
        crate::explorer::ViewIcons
    ),
    command!(
        "view_icons_medium",
        EXPLORER,
        ["ctrl-shift-3"],
        crate::explorer::ViewIconsMedium
    ),
    command!(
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
    command!("select_all", LIST, ["ctrl-a"], crate::explorer::SelectAll),
    // Ctrl+numpad plus, as in Explorer: every Details column to fit its content.
    command!("fit_columns", LIST, ["ctrl-+"], crate::explorer::FitColumns),
    command!(
        "invert_selection",
        LIST,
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
    command!(
        "focus_other_pane",
        LIST,
        [],
        crate::explorer::FocusOtherPane
    ),
    command!(
        "focus_next_stop",
        TAB_STOPS,
        ["tab"],
        crate::workspace::sidebar_keys::FocusNextStop
    ),
    command!(
        "focus_prev_stop",
        TAB_STOPS,
        ["shift-tab"],
        crate::workspace::sidebar_keys::FocusPrevStop
    ),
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
/// typing. Control, Alt or Win with a key, a function key, or Delete or Backspace (#881 #891; text
/// boxes bind both deeper, so they keep deleting).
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
    m.control || m.alt || m.platform || function_key || deleting
}

/// Whether `binding` is a list-only key (`Command::also`) that another command has been given in
/// Settings: Backspace goes up in the list unless it was given to something else (#881 #891).
fn shadowed_also(binding: &KeyBinding, overrides: &Overrides) -> bool {
    let [key] = binding.keystrokes() else {
        return false;
    };
    let chord = key.unparse(OS);
    COMMANDS.iter().any(|c| {
        c.also
            .iter()
            .any(|a| canonical(a).as_deref() == Some(chord.as_str()))
            && binding.action().partial_eq(&*c.action())
            && holder(&chord, c.id, overrides).is_some()
    })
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
    COMMANDS.iter().find(|c| {
        c.id != except
            && keys_of(c, overrides)
                .iter()
                .any(|k| canonical(k).as_deref() == Some(chord))
    })
}

/// Gives `chord` to `id` and nothing else; with `swap` the command that had it takes the key
/// `id` gave up. Stores only what differs from the defaults.
pub(crate) fn assign(overrides: &mut Overrides, id: &str, chord: &str, swap: bool) {
    let Some(command) = find(id) else {
        return;
    };
    let before = keys_of(command, overrides);
    if swap && let Some(other) = holder(chord, id, overrides) {
        let mut keys: Vec<String> = keys_of(other, overrides)
            .into_iter()
            .filter(|k| canonical(k).as_deref() != Some(chord))
            .collect();
        keys.extend(before.first().cloned());
        set(overrides, other, keys);
    }
    set(overrides, command, vec![chord.to_owned()]);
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
    for command in COMMANDS {
        if !out.iter().any(|c| c.id == command.id) {
            out.push(command);
        }
    }
    out
}

// --- Key map ---

/// Every default binding.
pub(crate) fn bind_defaults(cx: &mut App) {
    crate::text_input::bind_keys(cx);
    crate::explorer::bind_keys(cx);
    crate::workspace::bind_keys(cx);
    crate::palette::bind_keys(cx);
}

/// Whether `binding` is one of the default keys of `command`, which new keys replace.
fn replaces(command: &Command, binding: &KeyBinding) -> bool {
    let [key] = binding.keystrokes() else {
        return false;
    };
    binding.action().partial_eq(&*command.action())
        && command
            .keys
            .iter()
            .any(|k| canonical(k).is_some_and(|k| k == key.unparse(OS)))
}

/// The key map with `overrides` applied: bindings of changed commands are replaced.
fn rebuild(overrides: &Overrides, cx: &mut App) {
    cx.clear_key_bindings();
    bind_defaults(cx);
    if overrides.is_empty() {
        return;
    }
    let changed: Vec<&Command> = COMMANDS
        .iter()
        .filter(|c| overrides.contains_key(c.id))
        .collect();
    let map = cx.key_bindings();
    let kept: Vec<KeyBinding> = map
        .borrow()
        .bindings()
        .filter(|b| !changed.iter().any(|c| replaces(c, b)) && !shadowed_also(b, overrides))
        .cloned()
        .collect();
    let mut bindings = Vec::new();
    for command in &changed {
        for context in command.contexts {
            let Ok(predicate) = KeyBindingContextPredicate::parse(context) else {
                continue;
            };
            let predicate = std::rc::Rc::new(predicate);
            for key in keys_of(command, overrides) {
                // `load` maps keys like Shift+2 the way the keyboard produces them.
                if let Ok(binding) = KeyBinding::load(
                    &key,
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
    {
        let mut map = map.borrow_mut();
        map.clear();
        map.add_bindings(kept);
    }
    cx.bind_keys(bindings);
}

/// The shortcuts last applied.
struct Applied(Overrides);

impl Global for Applied {}

/// Binds the keys and keeps them in step with the settings: a change of shortcuts rebinds at once.
pub(crate) fn init(store: &Entity<SettingsStore>, cx: &mut App) {
    apply(store, cx);
    cx.observe(store, |store, cx| apply(&store, cx)).detach();
}

fn apply(store: &Entity<SettingsStore>, cx: &mut App) {
    let overrides = store.read(cx).settings.shortcuts.clone();
    if cx.try_global::<Applied>().is_some_and(|a| a.0 == overrides) {
        return;
    }
    rebuild(&overrides, cx);
    cx.set_global(Applied(overrides));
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
