// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Where the commands of the system's context menu come from, one source at a time (#129,
//! #278): what Arke remembers of a pinned command and hands back to the platform to run it.
//! The fields are Windows' (a registry key, a COM class); finding the sources that apply to
//! an item is the platform's (`platform::context_menu::handlers`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// One source of Windows menu commands that applies to an item, read on its own (#129, #278).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MenuHandler {
    /// Key under `HKEY_CLASSES_ROOT` it is registered under; handed to an extension, which
    /// may read its settings there. For a registry command, the class key holding its `shell`.
    pub key: String,
    /// Its COM class, `{...}` (an extension, or the object that runs a command); empty for a
    /// registry command run by its command line.
    pub clsid: String,
    /// Registered name, for logs (a registry command's verb).
    pub name: String,
    /// Which kind of source it is.
    #[serde(default)]
    pub kind: HandlerKind,
    /// A registry command in a cascading menu (`ExtendedSubCommandsKey`, as context menu
    /// managers make them): the registry path of the verb that opens that menu
    /// (`*\shell\Tools`), under whose label it is shown, so its pinned key matches (#278).
    #[serde(default)]
    pub parent: Option<String>,
}

/// Where a menu command comes from. Each item of the whole Windows menu says which with its
/// canonical verb (`GCS_VERBW`): a registry command's verb, a packaged app's command's `{CLSID}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HandlerKind {
    /// A `shellex\ContextMenuHandlers` extension (a DLL that adds any number of items).
    #[default]
    Extension,
    /// A command in the registry, `<class>\shell\<verb>`: run by Windows on its own
    /// (`ShellExecuteEx` with the class key), or by its `ExplorerCommandHandler` (`clsid`).
    Verb {
        /// Shown only with Shift held (`Extended`).
        extended: bool,
    },
    /// A packaged app's command (`desktop5:ItemType` in its manifest): an `IExplorerCommand`.
    Command,
}

impl MenuHandler {
    /// How a pinned command remembers its source (`Settings::menu_pin_owners`): the extension's
    /// class id, `verb:<verb>` or `command:{CLSID}`.
    pub fn owner(&self) -> String {
        match self.kind {
            HandlerKind::Extension => self.clsid.clone(),
            HandlerKind::Verb { .. } => format!("{VERB_OWNER}{}", self.name),
            HandlerKind::Command => format!("{COMMAND_OWNER}{}", self.clsid),
        }
    }

    /// Windows' Send To extension, which the menu host lists from its folder itself (#278).
    pub fn send_to() -> Self {
        Self {
            key: "AllFilesystemObjects".into(),
            clsid: SEND_TO.into(),
            name: "SendTo".into(),
            kind: HandlerKind::Extension,
            parent: None,
        }
    }

    /// Whether this is Windows' Send To extension.
    pub fn is_send_to(&self) -> bool {
        self.kind == HandlerKind::Extension && self.clsid.eq_ignore_ascii_case(SEND_TO)
    }

    /// A packaged app's command, `clsid` `{...}`.
    pub fn command(clsid: &str) -> Self {
        Self {
            key: String::new(),
            clsid: clsid.to_string(),
            name: clsid.to_string(),
            kind: HandlerKind::Command,
            parent: None,
        }
    }
}

/// Windows' Send To extension's class.
pub const SEND_TO: &str = "{7BA4C740-9E81-11CF-99D3-00AA004AE837}";

/// Owner prefix of a registry command (see [`MenuHandler::owner`]).
pub const VERB_OWNER: &str = "verb:";
/// Owner prefix of a packaged app's command (see [`MenuHandler::owner`]).
pub const COMMAND_OWNER: &str = "command:";

/// The kind `item_kind` in `windows/menu_parts.rs` gives, from what the list already
/// knows of the first item (its path, whether it is a folder), reading nothing: for drawing
/// pinned rows the moment the menu opens. `None` on a server and in an archive, where the Windows
/// menu isn't read.
pub fn item_kind_known(first: Option<&(PathBuf, bool)>, background: bool) -> Option<String> {
    if background {
        return Some(BACKGROUND_KIND.to_string());
    }
    let (path, folder) = first?;
    if arke_core::site::off_disk(path) {
        return None;
    }
    Some(if path.parent().is_none() {
        DRIVE_KIND.into()
    } else if *folder {
        FOLDER_KIND.into()
    } else {
        file_ext(path).unwrap_or_else(|| BARE_KIND.into())
    })
}

/// The kind ([`item_kind_known`]) of a folder's empty space.
pub const BACKGROUND_KIND: &str = r"Directory\Background";
/// The kind of a folder.
pub const FOLDER_KIND: &str = "Directory";
/// The kind of a drive.
pub const DRIVE_KIND: &str = "Drive";
/// The kind of a file without an extension.
pub const BARE_KIND: &str = "*";

/// Whether `kind` ([`item_kind_known`]) may be written to disk, as one Arke has seen: a folder, a
/// drive, or a file type. What follows the last dot of a name isn't always one ("notes.for Anna"),
/// and that is the user's own.
pub fn is_plain_kind(kind: &str) -> bool {
    /// Longer than the extensions programs register.
    const LONGEST: usize = 16;
    if let Some(ext) = kind.strip_prefix('.') {
        return (1..=LONGEST).contains(&ext.len())
            && ext
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'));
    }
    [BACKGROUND_KIND, FOLDER_KIND, DRIVE_KIND, BARE_KIND].contains(&kind)
}

/// `.txt`, lowercased.
pub(crate) fn file_ext(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_lowercase()))
}

/// Whether a command registered for `types` (item types from a manifest, or the kinds it was
/// seen on) applies to an item of `kind`: `*` covers every file.
pub fn kind_matches(types: &[String], kind: &str) -> bool {
    let file = kind.starts_with('.') || kind == "*";
    types
        .iter()
        .any(|t| t.eq_ignore_ascii_case(kind) || (file && t == "*"))
}
