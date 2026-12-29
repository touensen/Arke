// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke's own entries of the context menus, each with the commands whose rows are it: the one
//! place that says what an entry is called and looks like, what its rows' icons, keys and letters
//! are, and where they can be.
//!
//! A new entry is a row here, its place in `menu_layout::DEFAULT`, and the place where the menu is
//! built (`explorer/menu/build.rs`, and the sample Settings draws, `explorer/menu/sample.rs`). A
//! command of no entry of its own is among the `others`.
//!
//! A menu looks its commands up as it is built ([`command_def`]): that is a match, made from the
//! table, not a search in it.

use crate::assets::Icon;
use crate::explorer::MenuCommand;

/// Windows Terminal's "Open in Terminal" (its packaged command's class id): the same as Arke's
/// own row (#735).
pub(crate) const WINDOWS_TERMINAL: &str = "{9F156763-7844-4DC4-B2B1-901F640F5155}";

/// The locale key of the menu's row that shows an item in the system's file manager, as
/// `explorer::menu::reveal_in_file_manager_label` picks it: File Explorer's name on Windows.
const REVEAL: &str = if cfg!(target_os = "linux") {
    "menu.reveal_in_file_manager"
} else {
    "menu.reveal_in_explorer"
};

/// One of Arke's entries: a row of the menus, or a few that go together.
pub(crate) struct EntryDef {
    /// What `Settings::menu_layout` and `Settings::menu_hidden` know it by: never changed.
    pub(crate) key: &'static str,
    /// Its icon in Settings, and its rows' in the menus, except where one has another.
    pub(crate) icon: Icon,
    /// Locale keys of the menu's own labels for this entry, joined with " / " when one entry
    /// covers several rows of the menu (#655): the name reads as the menu does.
    pub(crate) labels: &'static [&'static str],
    /// It is no one button of the icon row: a submenu, a row without an icon, or several rows
    /// that go together.
    pub(crate) row_only: bool,
    /// It can be moved but not turned off.
    pub(crate) core: bool,
}

const fn entry(key: &'static str, icon: Icon, labels: &'static [&'static str]) -> EntryDef {
    EntryDef {
        key,
        icon,
        labels,
        row_only: false,
        core: false,
    }
}

impl EntryDef {
    const fn row_only(mut self) -> Self {
        self.row_only = true;
        self
    }

    const fn core(mut self) -> Self {
        self.core = true;
        self
    }
}

/// What the menus know of a command.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about one command"
)]
pub(crate) struct CommandDef {
    /// The key of the entry its row is.
    pub(crate) entry: Option<&'static str>,
    /// That entry can't be turned off.
    pub(crate) core: bool,
    pub(crate) glyph: Option<Icon>,
    /// `glyph` isn't the entry's.
    own_glyph: bool,
    /// The locale key of its row's text.
    pub(crate) label: &'static str,
    /// Which `access.*` letter its row takes.
    pub(crate) access: Option<&'static str>,
    /// The command (`commands.rs`) it does as well as its key does.
    pub(crate) id: Option<&'static str>,
    /// Its row shows that command's key, in the sample Settings draws as in the menu.
    pub(crate) keyed: bool,
    /// The verbs of Windows' items that do the same.
    pub(crate) verbs: &'static [&'static str],
    /// It needs a file on this PC (Windows shell, other apps, archives, search index).
    pub(crate) local: bool,
    /// It puts something into the folder.
    pub(crate) puts_in: bool,
    /// It takes items away from where they are.
    pub(crate) takes_away: bool,
}

/// A command whose row has no letter.
const fn plain() -> CommandDef {
    CommandDef {
        entry: None,
        core: false,
        glyph: None,
        own_glyph: false,
        label: "",
        access: None,
        id: None,
        keyed: false,
        verbs: &[],
        local: false,
        puts_in: false,
        takes_away: false,
    }
}

/// A command whose row takes the letter `access.<name>`.
const fn row(name: &'static str) -> CommandDef {
    CommandDef {
        access: Some(name),
        ..plain()
    }
}

impl CommandDef {
    /// As a command of `entry`: with its icon and its first label where it has none of its own.
    const fn of(mut self, entry: &EntryDef) -> Self {
        self.entry = Some(entry.key);
        self.core = entry.core;
        if !self.own_glyph {
            self.glyph = Some(entry.icon);
        }
        if self.label.is_empty() {
            self.label = entry.labels[0];
        }
        self
    }

    const fn glyph(mut self, icon: Icon) -> Self {
        self.glyph = Some(icon);
        self.own_glyph = true;
        self
    }

    /// Without an icon, though its entry has one.
    const fn no_glyph(mut self) -> Self {
        self.own_glyph = true;
        self
    }

    const fn label(mut self, key: &'static str) -> Self {
        self.label = key;
        self
    }

    const fn id(mut self, id: &'static str) -> Self {
        self.id = Some(id);
        self
    }

    /// [`Self::id`], the key of which its row shows.
    const fn keyed(mut self, id: &'static str) -> Self {
        self.keyed = true;
        self.id(id)
    }

    const fn verbs(mut self, verbs: &'static [&'static str]) -> Self {
        self.verbs = verbs;
        self
    }

    const fn local(mut self) -> Self {
        self.local = true;
        self
    }

    const fn puts_in(mut self) -> Self {
        self.puts_in = true;
        self
    }

    const fn takes_away(mut self) -> Self {
        self.takes_away = true;
        self
    }
}

/// Makes [`ENTRY_DEFS`] and [`command_def`] from one table.
macro_rules! menu_entries {
    (
        entries { $( $entry:expr => { $( $command:pat => $def:expr ),* $(,)? } )* }
        others { $( $other:pat => $other_def:expr ),* $(,)? }
    ) => {
        /// The entries.
        pub(crate) const ENTRY_DEFS: &[EntryDef] = &[ $( $entry ),* ];

        /// What the menus know of `command`. A command left out of the table doesn't compile.
        pub(crate) const fn command_def(command: MenuCommand) -> &'static CommandDef {
            match command {
                $( $( $command => {
                    const DEF: &CommandDef = &$def.of(&$entry);
                    DEF
                } )* )*
                $( $other => {
                    const DEF: &CommandDef = &$other_def;
                    DEF
                } )*
            }
        }

        /// The commands of the entries.
        #[cfg(test)]
        pub(crate) const COMMAND_DEFS: &[CommandDef] = &[ $( $( $def.of(&$entry), )* )* ];
    };
}

use MenuCommand as C;

menu_entries! {
    entries {
        entry("open", Icon::Open, &["menu.open"]).core() => {
            C::Open => row("open").verbs(&["open", "explore"]),
        }
        entry("open_as_folder", Icon::Folder, &["menu.open_as_folder"]) => {
            C::OpenAsFolder => plain(),
        }
        entry("new_tab", Icon::TabOpen, &["menu.open_in_new_tab"]) => {
            C::OpenInNewTab => row("open_tab").keyed("open_in_new_tab").verbs(&["opennewtab"]),
        }
        entry("new_folder", Icon::FolderPlus, &["menu.new_folder"]) => {
            C::NewFolderIn => row("new_folder").puts_in(),
        }
        entry("new", Icon::Plus, &["menu.new"]).core().row_only() => {}
        // The empty space's and a folder's "Paste" are two actions built in other places, so two
        // entries.
        entry("paste", Icon::Paste, &["menu.paste"]) => {
            C::Paste => row("paste").keyed("paste").verbs(&["paste"]).puts_in(),
        }
        entry("paste_shortcut", Icon::External, &["menu.paste_shortcut"]) => {
            C::PasteShortcut => row("paste_shortcut")
                .keyed("paste_shortcut")
                .verbs(&["pastelink"])
                .local(),
        }
        // Redo is the same row as Undo.
        entry("undo", Icon::Undo, &["menu.undo"]) => {
            C::Undo => row("undo").keyed("undo"),
            C::Redo => plain().label("menu.redo_op").glyph(Icon::Redo).keyed("redo"),
        }
        entry("view", Icon::ViewList, &["menu.view", "settings.sort_by", "menu.refresh"])
            .row_only() => {
            C::ViewDetails => row("view_details").label("menu.view_details").keyed("view_details"),
            C::ViewList => row("view_list")
                .label("view.list")
                .glyph(Icon::ViewFlow)
                .keyed("view_list"),
            C::ViewIcons => row("view_icons").label("view.icons").glyph(Icon::ViewGrid),
            C::ViewColumns => row("view_columns")
                .label("settings.view_columns")
                .glyph(Icon::ViewColumns),
            C::ViewPhotos => row("view_photos")
                .label("view.photos")
                .glyph(Icon::ViewPhotos)
                .keyed("view_photos"),
            C::SortBy(_)
            | C::SortDirection(_)
            | C::FolderOrder(_)
            | C::GroupOff
            | C::GroupBy(_)
            | C::FoldersOwnGroup => plain().no_glyph(),
            C::Refresh => row("refresh")
                .label("menu.refresh")
                .glyph(Icon::Refresh)
                .keyed("refresh")
                .verbs(&["refresh"]),
        }
        entry("search_folder", Icon::Search, &["menu.search_in_folder"]) => {
            C::SearchInFolder => row("search_folder"),
        }
        // Its letter is one of two, by what the row says (`build::pin_label`).
        entry("pin", Icon::Pin, &["sidebar.add_favorite", "sidebar.remove_favorite"]) => {
            C::TogglePin => plain(),
        }
        // The rows only a place's menu has, which the window runs (`MenuCommand::Side`,
        // `workspace/sidebar/menu.rs`).
        entry("move_place", Icon::ViewList, &["sidebar.move_to_list", "sidebar.move_to_tiles"])
            .row_only() => {}
        entry("move_group", Icon::Folder, &["sidebar.move_to_group"]).row_only() => {}
        entry("rename_place", Icon::Rename, &["menu.rename", "sidebar.change_icon"])
            .row_only() => {}
        entry("hide_place", Icon::EyeOff, &["sidebar.hide_place"]).row_only() => {}
        entry("disconnect", Icon::Power, &["sidebar.disconnect_drive"]).row_only() => {}
        entry("eject", Icon::ArrowUp, &["sidebar.eject"]).row_only() => {}
        entry("format", Icon::Drive, &["menu.format_drive"]).row_only() => {}
        entry("cleanup", Icon::Trash, &["menu.disk_cleanup"]).row_only() => {}
        entry(
            "search_network",
            Icon::Search,
            &["sidebar.search_network", "sidebar.unsearch_network"],
        ) => {
            C::ToggleSearchNetwork => plain().local(),
        }
        entry("forget", Icon::Close, &["sidebar.forget_share"]).row_only() => {}
        entry("secure", Icon::Globe, &["sidebar.require_secure"]).row_only() => {}
        entry("terminal", Icon::Terminal, &["menu.open_terminal"]) => {
            C::OpenTerminal => row("terminal").verbs(&[WINDOWS_TERMINAL]).local(),
        }
        entry("extract", Icon::Zip, &["menu.extract_here"]).row_only() => {
            C::ExtractToFolder => row("extract_to").label("menu.extract_to").no_glyph().local(),
            C::ExtractHere => row("extract_here").no_glyph().local(),
            C::ExtractAll => plain().label("menu.extract_to"),
        }
        entry("archive", Icon::Zip, &["menu.compress"]) => {
            C::Compress => row("compress").local(),
        }
        entry("set_background", Icon::Image, &["menu.set_background"]) => {
            C::SetBackground => row("set_bg").local(),
        }
        entry("import_settings", Icon::Settings, &["menu.import_settings"]) => {
            C::ImportSettings => row("import").local(),
        }
        entry("move_new_folder", Icon::FolderPlus, &["menu.move_to_new_folder"]) => {
            C::MoveToNewFolder => row("move_new").puts_in().takes_away(),
        }
        entry("panes", Icon::Copy, &["menu.copy_to_other_pane", "menu.move_to_other_pane"])
            .row_only() => {
            C::CopyToPeer => plain().keyed("copy_to_peer"),
            C::MoveToPeer => plain()
                .label("menu.move_to_other_pane")
                .glyph(Icon::Cut)
                .keyed("move_to_peer")
                .takes_away(),
            C::ExtractToPeer => plain()
                .label("menu.extract_to_other_pane")
                .glyph(Icon::Zip)
                .local(),
            C::CompressToPeer => plain()
                .label("menu.compress_to_other_pane")
                .glyph(Icon::Zip)
                .local(),
        }
        entry("new_window", Icon::External, &["menu.open_new_window"]) => {
            C::OpenInNewWindow => row("new_window").verbs(&["opennewwindow"]).local(),
        }
        entry("open_split", Icon::Split, &["menu.open_in_split"]) => {
            C::OpenInSplit => plain(),
        }
        // The row reads "Paste", as the empty space's does: only the entry's name tells them apart.
        entry("paste_into", Icon::Paste, &["menu.paste_into"]) => {
            C::PasteInto => plain().label("menu.paste").verbs(&["paste"]).puts_in(),
        }
        entry("target", Icon::Folder, &["menu.go_to_link_target", "menu.open_file_location"])
            .row_only() => {
            C::GoToLinkTarget => row("link"),
            C::OpenFileLocation => row("file_location").label("menu.open_file_location").local(),
            C::OpenHitLocation => plain().label("menu.open_file_location"),
            C::OpenHitLocationInNewTab => plain()
                .label("menu.open_file_location_new_tab")
                .glyph(Icon::TabOpen),
        }
        entry("open_with", Icon::OpenWith, &["menu.open_with_menu"]).row_only() => {
            C::OpenWith(_) | C::OpenWithType(_) | C::ChooseApp => plain().local(),
        }
        entry("tags", Icon::Tag, &["tag.list"]).row_only() => {}
        entry("shelf", Icon::Shelf, &["menu.add_to_shelf"]) => {
            C::AddToShelf => row("shelf").keyed("add_to_shelf"),
            C::TakeOffShelf => plain().label("shelf.remove").glyph(Icon::Close).keyed("delete"),
        }
        entry("cloud", Icon::Cloud, &["menu.keep_on_device", "menu.free_up_space"])
            .row_only() => {
            C::KeepOnDevice => row("keep").glyph(Icon::Drive).local(),
            C::FreeUpSpace => row("free").label("menu.free_up_space").local(),
        }
        entry("copy_path", Icon::CopyPath, &["menu.copy_path"]) => {
            C::CopyPath => row("copy_path").id("copy_as_path").verbs(&["copyaspath"]),
        }
        entry("relative_path", Icon::CopyPath, &["menu.copy_relative_path"]) => {
            C::CopyRelativePath => row("copy_rel"),
        }
        entry("reveal", Icon::Explorer, &[REVEAL]) => {
            C::RevealInExplorer => row("reveal").local(),
        }
        entry("properties", Icon::Info, &["menu.properties"]) => {
            C::Properties => row("props").keyed("properties").verbs(&["properties"]).local(),
        }
        entry("more_options", Icon::Menu, &["menu.more_options"]).row_only() => {}
        entry("remove_recent", Icon::Close, &["menu.remove_recent"]).row_only() => {}
        entry("cut", Icon::Cut, &["menu.cut"]).core() => {
            C::Cut => row("cut").id("cut").verbs(&["cut"]).takes_away(),
        }
        entry("copy", Icon::Copy, &["menu.copy"]).core() => {
            C::Copy => row("copy").id("copy").verbs(&["copy"]),
        }
        entry("rename", Icon::Rename, &["menu.rename"]).core() => {
            C::Rename => row("rename").id("rename").verbs(&["rename"]),
        }
        entry("delete", Icon::Trash, &["menu.delete"]).core() => {
            C::Delete => row("delete").id("delete").verbs(&["delete"]).takes_away(),
        }
    }
    // Rows of other menus, of a submenu that goes as one, or with an entry of their own
    // (`build::command_entry`): what is theirs is in the command.
    others {
        C::DropMove => plain().glyph(Icon::Cut),
        C::DropCopy | C::CopyAddress | C::CopyText => plain().glyph(Icon::Copy),
        C::DropShortcut => plain().glyph(Icon::External),
        C::DropRecycle | C::DropDelete | C::ClearHistory => plain().glyph(Icon::Trash),
        C::DeleteForever => plain().glyph(Icon::Trash).takes_away(),
        C::NewFolder => plain().glyph(Icon::FolderPlus).id("new_folder").puts_in(),
        C::NewTextFile | C::NewFileIn => plain().glyph(Icon::Plus).puts_in(),
        C::NewShortcut => plain().glyph(Icon::External).local(),
        C::NewOfType(_) | C::Shell(_) => plain().local(),
        C::EditAddress => plain().glyph(Icon::Rename).id("focus_path_bar"),
        C::ToggleSync => plain().glyph(Icon::Link).id("toggle_sync_browsing"),
        C::ToggleCompare => plain().glyph(Icon::Compare).id("compare_folders"),
        C::Custom(_) => plain().glyph(Icon::Bolt),
        C::DropCancel
        | C::CollapseAllGroups
        | C::ExpandAllGroups
        | C::MoreOptions
        | C::ShellPart { .. }
        | C::PinPending(_)
        | C::Recalled(_)
        | C::ToggleColumn(_)
        | C::FitColumn(_)
        | C::FitColumns
        | C::ResetColumnOrder
        | C::ToggleTag(_)
        | C::MakeTag
        | C::TurnTags(_)
        | C::SelectAllText
        | C::Side(..) => plain(),
    }
}

/// The entry `key`; `None` for what is none of Arke's (a command of the user's, a submenu).
pub(crate) fn entry_def(key: &str) -> Option<&'static EntryDef> {
    ENTRY_DEFS.iter().find(|def| def.key == key)
}

/// Whether `key` is an entry that can be moved but not turned off.
pub(crate) fn is_core(key: &str) -> bool {
    entry_def(key).is_some_and(|def| def.core)
}

#[cfg(test)]
mod tests {
    use super::{COMMAND_DEFS, ENTRY_DEFS};

    /// Layouts and hidden entries of every version are kept by these keys: one that changed or
    /// went would lose what the user set.
    #[test]
    fn the_keys_of_earlier_versions_are_known() {
        let keys: Vec<&str> = ENTRY_DEFS.iter().map(|def| def.key).collect();
        for (ix, key) in keys.iter().enumerate() {
            assert!(!keys[..ix].contains(key), "{key} twice");
        }
        for key in "open open_as_folder new_tab new_folder new paste paste_shortcut undo view \
                    search_folder pin move_place move_group rename_place hide_place disconnect \
                    eject format cleanup search_network forget secure terminal extract archive \
                    set_background import_settings move_new_folder panes new_window open_split \
                    paste_into target open_with tags shelf cloud copy_path relative_path reveal \
                    properties more_options remove_recent cut copy rename delete"
            .split_whitespace()
        {
            assert!(keys.contains(&key), "{key}");
        }
        let core: Vec<&str> = (ENTRY_DEFS.iter().filter(|def| def.core))
            .map(|def| def.key)
            .collect();
        assert_eq!(core, ["open", "new", "cut", "copy", "rename", "delete"]);
    }

    /// A row that shows the key of a command names one there is (`commands.rs`).
    #[test]
    fn every_key_shown_is_a_commands() {
        for def in COMMAND_DEFS {
            if let Some(id) = def.id {
                let known = crate::commands::COMMANDS.iter().any(|c| c.id == id);
                assert!(known, "{id}");
            }
            assert!(!def.keyed || def.id.is_some(), "{}", def.label);
        }
    }
}
