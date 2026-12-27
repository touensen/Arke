// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The plain data the platform layer and the rest of Arke hand each other: file operations and
//! their progress, undo records, Recycle Bin items, the system's context menu, failures and
//! system errors. No behavior of its own beyond small helpers; the user-facing text for these
//! (failure reports, error messages) is the app's (`shell.rs`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use arke_core::failure::FailReason;

/// The window a dialog or an operation belongs to, so the system can parent its dialogs to it and
/// keep them in front: on Windows, its HWND. Shared code only gets one (`shell::window_ref` in the app) and
/// hands it on; the platform layer reads it ([`WindowRef::raw`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct WindowRef(isize);

impl WindowRef {
    /// A window the platform layer got from the system itself.
    pub const fn from_raw(raw: isize) -> Self {
        Self(raw)
    }

    /// The system's handle, for the platform layer.
    pub const fn raw(self) -> isize {
        self.0
    }
}

/// What a window's taskbar button shows of the work under way (#895): on Windows, the green bar
/// under its icon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TaskbarProgress {
    /// Nothing under way: the button is plain.
    #[default]
    Off,
    /// Under way, with no share to show yet.
    Indeterminate,
    /// A share of the work is done, in whole percent (0 to 100).
    Percent(u8),
    /// Held up until the user answers, at this share.
    Paused(u8),
}

/// An error the operating system reported: its code (on Windows, the HRESULT) and its text in
/// the user's language. Keeps the app's `ShellError` free of any one platform's error type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OsError {
    code: i32,
    message: String,
}

impl OsError {
    /// An error with `code` and `message`, for what a system call would have reported.
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// The system's code for it (on Windows, the HRESULT).
    pub const fn code(&self) -> i32 {
        self.code
    }

    /// "Class not registered" (`REGDB_E_CLASSNOTREG`, 0x80040154): what asking for a Windows
    /// component that isn't installed answers, as the PDF one is on a slimmed-down Windows.
    pub const fn is_class_not_registered(&self) -> bool {
        self.code == -2_147_221_164
    }

    /// The system's text for it, as given (it may be empty).
    pub fn message(&self) -> &str {
        &self.message
    }
}

/// The system's text, or the code in hex when there is none.
impl std::fmt::Display for OsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = self.message.trim();
        if message.is_empty() {
            write!(f, "{:#010x}", self.code)
        } else {
            f.write_str(message)
        }
    }
}

impl std::error::Error for OsError {}

#[cfg(windows)]
impl From<windows::core::Error> for OsError {
    fn from(e: windows::core::Error) -> Self {
        Self {
            code: e.code().0,
            message: e.message(),
        }
    }
}

/// The access key of a menu label (`&O` in Windows' text): the letter that picks the item while
/// the menu is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Access {
    /// The key as written; compared without regard to case.
    pub key: char,
    /// Where it sits in the clean label (byte offset). `None` for the CJK form, `Open(&O)`,
    /// where the label is kept without the key and it is shown after the text, as `(O)`.
    pub at: Option<usize>,
}

impl Access {
    /// Whether typing `typed` picks this key.
    pub fn matches(self, typed: char) -> bool {
        self.key.to_lowercase().eq(typed.to_lowercase())
    }

    /// Whether it can be `label`'s: a key read back from a file may be of another text.
    pub fn fits(self, label: &str) -> bool {
        (self.at).is_none_or(|at| at < label.len() && label.is_char_boundary(at))
    }
}

/// A program that has an item open, from the Restart Manager (`windows/inuse.rs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holder {
    /// Friendly name ("Microsoft Word"), or the program's file name when Windows has none.
    pub app: String,
    /// Its process id.
    pub pid: u32,
}

/// One item a file operation could not process, and why.
#[derive(Clone, Debug)]
pub struct ItemFailure {
    /// The item's full path (just its name when the copy engine gave no path).
    pub path: PathBuf,
    /// Why, from the user's point of view.
    pub reason: FailReason,
    /// Windows' own text for the error, shown when the reason has no message of its own.
    pub detail: String,
    /// Programs that have it open; looked up after the operation for in-use failures.
    pub holders: Vec<Holder>,
    /// The system's error code as it was given (a Win32 error, or an HRESULT), when there was
    /// one: what the operation's log line groups failures by ([`crate::op_summary`]).
    pub code: Option<u32>,
}

impl ItemFailure {
    /// A failure of `path` for `reason`, with the system's text for it (`detail`).
    pub const fn new(path: PathBuf, reason: FailReason, detail: String) -> Self {
        Self {
            path,
            reason,
            detail,
            holders: Vec::new(),
            code: None,
        }
    }

    /// This failure, with the system's error code (`code`, a Win32 error or an HRESULT) noted.
    #[must_use]
    pub fn with_code(mut self, code: u32) -> Self {
        self.code = Some(code);
        self
    }

    /// From an I/O error (permanent delete).
    #[cfg(windows)]
    pub(crate) fn io(path: PathBuf, error: &std::io::Error) -> Self {
        let text = error.to_string();
        // Without the trailing "(os error N)".
        let detail = text
            .rfind(" (os error")
            .map_or(text.as_str(), |at| text[..at].trim_end())
            .to_owned();
        let failure = Self::new(path, arke_core::failure::from_io(error), detail);
        match error.raw_os_error() {
            Some(code) => failure.with_code(code.cast_unsigned()),
            None => failure,
        }
    }

    /// File name shown in messages (the whole path when it has none, e.g. a drive).
    pub fn name(&self) -> String {
        self.path.file_name().map_or_else(
            || self.path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
    }
}

/// The "More options" menu read from the Windows context menu. Read in a separate process and sent back serialized.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ShellMenu {
    /// Which reading of the menu this is; items are invoked by it, and it is released when done.
    pub session: u64,
    /// The items, in order.
    pub entries: Vec<ShellMenuEntry>,
    /// Not everything was read: a submenu still filling when the wait ran out, one left to fill
    /// when it opens, or the item limit. A command missing from it may still be there, so it
    /// doesn't count as gone (#278).
    #[serde(default)]
    pub partial: bool,
    /// Submenus left still filling (their `lazy` number, label): not waited for while the menu
    /// was read, filled right after it (#278).
    #[serde(default)]
    pub filling: Vec<(u32, String)>,
}

/// An item of [`ShellMenu`].
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum ShellMenuEntry {
    /// A command.
    Item {
        /// Its number in the session, which invokes it.
        id: u32,
        /// Canonical verb ("open", "copy", ...). Most extension entries have none.
        #[serde(default)]
        verb: Option<String>,
        /// Its text, without the access key marker.
        label: String,
        /// Its access key (`&O` in Windows' text), kept apart from `label`.
        #[serde(default)]
        access: Option<Access>,
        /// Whether it can be chosen.
        enabled: bool,
        /// Whether it has a check mark.
        checked: bool,
        /// Default command (Windows draws it bold).
        default: bool,
        /// Its icon, if it has one.
        #[serde(with = "icon_wire")]
        icon: Option<arke_core::thumbs::Thumbnail>,
    },
    /// A submenu.
    Submenu {
        /// Its text, without the access key marker.
        label: String,
        /// Its access key, kept apart from `label`.
        #[serde(default)]
        access: Option<Access>,
        /// Whether it can be opened.
        enabled: bool,
        /// Its icon, if it has one.
        #[serde(with = "icon_wire")]
        icon: Option<arke_core::thumbs::Thumbnail>,
        /// Its items.
        children: Vec<Self>,
        /// Set when it was still empty: its extension may fill it only when it is opened, and
        /// the app's `Shell::fill_shell_submenu` reads it by this number then.
        #[serde(default)]
        lazy: Option<u32>,
    },
    /// A line between groups of items.
    Separator,
}

/// Collapses consecutive separators and drops leading and trailing ones.
pub fn tidy_separators(entries: Vec<ShellMenuEntry>) -> Vec<ShellMenuEntry> {
    let mut out: Vec<ShellMenuEntry> = Vec::with_capacity(entries.len());
    for e in entries {
        let sep = matches!(e, ShellMenuEntry::Separator);
        if sep
            && out
                .last()
                .is_none_or(|l| matches!(l, ShellMenuEntry::Separator))
        {
            continue;
        }
        out.push(e);
    }
    if matches!(out.last(), Some(ShellMenuEntry::Separator)) {
        out.pop();
    }
    out
}

/// Cross-process wire format for menu icons: (width, height, RGBA as hex).
mod icon_wire {
    use arke_core::thumbs::Thumbnail;
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    #[expect(
        clippy::ref_option,
        reason = "serde's `with` requires the first parameter to be &FieldType"
    )]
    pub(super) fn serialize<S: Serializer>(
        icon: &Option<Thumbnail>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        icon.as_ref()
            .map(|t| (t.width, t.height, arke_core::format::hex(&t.rgba)))
            .serialize(s)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Thumbnail>, D::Error> {
        let Some((width, height, hex)) = Option::<(u32, u32, String)>::deserialize(d)? else {
            return Ok(None);
        };
        let rgba = arke_core::format::from_hex(&hex)
            .filter(|v| v.len() as u64 == u64::from(width) * u64::from(height) * 4)
            .ok_or_else(|| D::Error::custom("bad icon"))?;
        Ok(Some(Thumbnail {
            width,
            height,
            rgba,
        }))
    }
}

/// File operations. On Windows these all go through `IFileOperation`, the same copy engine,
/// progress and conflict dialogs as Explorer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileOp {
    /// Copies `sources` into `dest`.
    Copy {
        /// The items copied.
        sources: Vec<PathBuf>,
        /// The folder they are copied into.
        dest: PathBuf,
    },
    /// Moves `sources` into `dest`.
    Move {
        /// The items moved.
        sources: Vec<PathBuf>,
        /// The folder they are moved into.
        dest: PathBuf,
    },
    /// `recycle` moves to the Recycle Bin; false deletes permanently. Permanent deletes do not prompt
    /// again, so the caller must confirm first (Arke's own dialog).
    Delete {
        /// The items deleted.
        paths: Vec<PathBuf>,
        /// To the Recycle Bin (`true`) or for good.
        recycle: bool,
    },
    /// Renames `path` to `new_name`.
    Rename {
        /// The item renamed.
        path: PathBuf,
        /// Its new name (no folder).
        new_name: String,
    },
    /// Renames several items at once (multi-select rename); done and undone as one operation.
    RenameMany {
        /// Each item and its new name (no folder).
        items: Vec<(PathBuf, String)>,
    },
    /// Makes a folder `name` in `parent`.
    NewFolder {
        /// Where it is made.
        parent: PathBuf,
        /// Its name.
        name: String,
    },
    /// Empty file ("New text document").
    NewFile {
        /// Where it is made.
        parent: PathBuf,
        /// Its name.
        name: String,
    },
}

impl FileOp {
    /// First item name and item count. Only for copy, move and delete.
    pub fn subject(&self) -> Option<(String, usize)> {
        let paths = match self {
            Self::Copy { sources, .. } | Self::Move { sources, .. } => sources,
            Self::Delete { paths, .. } => paths,
            _ => return None,
        };
        let first = paths.first()?.file_name()?.to_string_lossy().into_owned();
        Some((first, paths.len()))
    }

    /// Whether to list it in the progress center. Only potentially long operations; quick renames and creates would just add noise.
    pub const fn listed(&self) -> bool {
        matches!(
            self,
            Self::Copy { .. } | Self::Move { .. } | Self::Delete { .. }
        )
    }

    /// Verb locale key for notifications (`op.*` in the app's `locales/operations.yml`).
    pub const fn verb(&self) -> &'static str {
        match self {
            Self::Copy { .. } => "op.copy",
            Self::Move { .. } => "op.move",
            Self::Delete { recycle: true, .. } => "op.recycle",
            Self::Delete { recycle: false, .. } => "op.delete_permanently",
            Self::Rename { .. } | Self::RenameMany { .. } => "op.rename",
            Self::NewFolder { .. } => "op.new_folder",
            Self::NewFile { .. } => "op.new_file",
        }
    }

    /// The items it takes away from where they are: moved, renamed or deleted. Arke closes its
    /// own folder watches inside them first (`arke_core::watches::hold`, #1131).
    pub fn leaving(&self) -> Vec<&Path> {
        match self {
            Self::Move { sources, .. } => sources.iter().map(PathBuf::as_path).collect(),
            Self::Delete { paths, .. } => paths.iter().map(PathBuf::as_path).collect(),
            Self::Rename { path, .. } => vec![path.as_path()],
            Self::RenameMany { items } => items.iter().map(|(path, _)| path.as_path()).collect(),
            Self::Copy { .. } | Self::NewFolder { .. } | Self::NewFile { .. } => Vec::new(),
        }
    }
}

/// How to undo a file operation (Ctrl+Z). Built from the per-item results reported by the copy engine,
/// so auto-renamed copies and Recycle Bin locations are what actually happened, not guesses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Undo {
    /// Put back: current location (file path, or the Recycle Bin item's parsing name), original folder and name.
    /// Used for move, rename and recycle.
    PutBack(Vec<PutBack>),
    /// Items the operation created (copies, new folders and files): recycled, so still recoverable.
    Remove(Vec<PathBuf>),
}

/// One item to put back (see [`Undo::PutBack`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PutBack {
    /// Where it is now: its path, or the Recycle Bin item's parsing name.
    pub now: String,
    /// The folder it goes back to.
    pub parent: PathBuf,
    /// The name it gets back.
    pub name: String,
}

impl Undo {
    /// Whether the undo touches no item.
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of items the undo touches.
    pub const fn len(&self) -> usize {
        match self {
            Self::PutBack(items) => items.len(),
            Self::Remove(paths) => paths.len(),
        }
    }

    /// Folder to show after undo (for selection): where items were put back.
    pub fn target_dir(&self) -> Option<&Path> {
        match self {
            Self::PutBack(items) => items.first().map(|i| i.parent.as_path()),
            Self::Remove(paths) => paths.first().and_then(|p| p.parent()),
        }
    }

    /// The items it moves (where they are now, and where they go back to) or recycles, as
    /// [`FileOp::leaving`]: a watch left closed where an item was is opened again once it is back.
    pub fn touched(&self) -> Vec<PathBuf> {
        match self {
            Self::PutBack(items) => items
                .iter()
                .flat_map(|item| [PathBuf::from(&item.now), item.parent.join(&item.name)])
                .collect(),
            Self::Remove(paths) => paths.clone(),
        }
    }
}

/// How a file operation ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpOutcome {
    /// It ran to the end (items may still have failed; those are the error).
    Done,
    /// User cancelled in the progress or confirmation dialog; part of the work may be done.
    Cancelled,
}

/// Where one item of a copy or move lands ([`SettledOp`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Landing {
    /// Under its own name, which nothing in its folder had.
    Free,
    /// Under this other name, which nothing in its folder had ("Keep both").
    Renamed(String),
    /// On the file of the same name, which it replaces: the user chose "Replace" for that file,
    /// as the list showed it ([`SettledOp::replaced`]).
    Replaces,
    /// A copy into the item's own folder, kept beside it under the name the system gives a copy
    /// there ("a - Copy.txt", in the system's language), as File Explorer does.
    Duplicate,
}

/// One item handed to the copy engine: a source, the folder it goes into and the name it lands
/// under. A folder that meets a folder of the same name is never handed over itself: its items
/// are, each into the folder it merges with, so every name inside it is settled too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placed {
    /// The item copied or moved.
    pub source: PathBuf,
    /// The destination, or a folder in it that a folder of the operation merges with.
    pub folder: PathBuf,
    /// The name it lands under there.
    pub landing: Landing,
}

impl Placed {
    /// The name it gets when it isn't its own.
    pub fn new_name(&self) -> Option<&str> {
        match &self.landing {
            Landing::Renamed(name) => Some(name),
            _ => None,
        }
    }

    /// Where it lands; `None` for a duplicate, whose name the system picks.
    pub fn target(&self) -> Option<PathBuf> {
        match &self.landing {
            Landing::Renamed(name) => Some(self.folder.join(name)),
            Landing::Free | Landing::Replaces => Some(self.folder.join(self.source.file_name()?)),
            Landing::Duplicate => None,
        }
    }
}

/// A file the user chose to replace, as the list showed it: replacing it is allowed only while it
/// is still that file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    /// Where it is.
    pub path: PathBuf,
    /// Its size then.
    pub size: u64,
    /// When it was last written then; without it, it can't be told apart and isn't replaced.
    pub modified: Option<SystemTime>,
}

/// What is at a target when the engine is about to write it ([`SettledOp::may_write`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    /// It is a folder.
    pub is_dir: bool,
    /// Its size.
    pub size: u64,
    /// When it was last written, when known.
    pub modified: Option<SystemTime>,
}

impl Found {
    /// Something that couldn't be read: it is there, but nothing about it is known.
    pub const UNKNOWN: Self = Self {
        is_dir: false,
        size: u64::MAX,
        modified: None,
    };
}

/// How far apart two readings of a file's modified time may be and still be the same file: a
/// folder listing and the file itself are read differently, and some file systems keep times in
/// 2-second steps.
const SEEN_SLACK: std::time::Duration = std::time::Duration::from_secs(2);

impl Seen {
    /// Whether `found` is still the file the user saw.
    pub fn is(&self, found: &Found) -> bool {
        let (Some(seen), Some(now)) = (self.modified, found.modified) else {
            return false;
        };
        let gap = seen
            .duration_since(now)
            .unwrap_or_else(|later| later.duration());
        !found.is_dir && found.size == self.size && gap <= SEEN_SLACK
    }

    /// Whether `found` is still the file the user saw where neither reading has a date: some
    /// devices, servers and zip programs give none, so a size that is still the same has to do.
    /// Never for a disk, whose files always have one ([`Seen::is`]).
    pub const fn is_undated(&self, found: &Found) -> bool {
        self.modified.is_none()
            && found.modified.is_none()
            && !found.is_dir
            && found.size == self.size
    }
}

/// A file operation whose name conflicts Arke has settled with the user before it runs, so the
/// copy engine never asks about one. For a copy or move, `items` says where every item lands;
/// skipped items are left out. Before each item the engine is about to write, the progress sink
/// refuses a target that is taken by anything but what the user chose to replace (`replaced`), so
/// a name taken after Arke looked is reported, never written over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettledOp {
    /// The operation as asked, without the top-level items the user skipped.
    pub op: FileOp,
    /// For a copy or move, what the engine is handed, in order; empty for the other operations.
    pub items: Vec<Placed>,
    /// The files the user chose to replace.
    pub replaced: Vec<Seen>,
    /// For a move: folders whose items were moved one by one into a folder of the same name.
    /// Each is removed afterwards if nothing is left in it (an item skipped stays, and so does
    /// its folder), deepest first.
    pub emptied: Vec<PathBuf>,
    /// Copy or move the items without the properties the destination can't keep (alternate data
    /// streams, extended attributes), as File Explorer does once the user agrees. Set only to run
    /// again the items that failed for that reason ([`FailReason::PropertiesLost`]), after the
    /// user said so.
    pub drop_properties: bool,
}

impl SettledOp {
    /// An operation that has no name conflicts to settle (delete, rename, new folder or file).
    pub const fn plain(op: FileOp) -> Self {
        Self {
            op,
            items: Vec::new(),
            replaced: Vec::new(),
            emptied: Vec::new(),
            drop_properties: false,
        }
    }

    /// A copy or move nobody settled: every item goes under its own name into the destination,
    /// and one whose name is taken there is refused, never replaced or asked about. A copy into
    /// the item's own folder is a duplicate; a move into it has nothing to do. Any other operation
    /// is [`SettledOp::plain`].
    pub fn unchecked(op: FileOp) -> Self {
        let (FileOp::Copy { sources, dest } | FileOp::Move { sources, dest }) = &op else {
            return Self::plain(op);
        };
        let is_copy = matches!(op, FileOp::Copy { .. });
        let home = arke_core::path::key(dest);
        let items = sources
            .iter()
            .filter_map(|source| {
                let own = source
                    .parent()
                    .is_some_and(|p| arke_core::path::key(p) == home);
                let landing = match (own, is_copy) {
                    (false, _) => Landing::Free,
                    (true, true) => Landing::Duplicate,
                    (true, false) => return None,
                };
                Some(Placed {
                    source: source.clone(),
                    folder: dest.clone(),
                    landing,
                })
            })
            .collect();
        Self {
            items,
            ..Self::plain(op)
        }
    }

    /// The same operation with only `items` to hand the engine (a part run on its own).
    #[must_use]
    pub fn with_items(&self, items: Vec<Placed>) -> Self {
        Self {
            op: self.op.clone(),
            items,
            replaced: self.replaced.clone(),
            emptied: self.emptied.clone(),
            drop_properties: self.drop_properties,
        }
    }

    /// Whether it is a move.
    pub const fn is_move(&self) -> bool {
        matches!(self.op, FileOp::Move { .. })
    }

    /// Whether the engine may settle a name that turns out to be taken by renaming
    /// (`FOF_RENAMEONCOLLISION`): nothing is to replace anything. A rename keeps the name the
    /// user typed, so it is checked item by item instead (see [`SettledOp::may_write`]).
    pub fn renames_on_collision(&self) -> bool {
        match &self.op {
            FileOp::Copy { .. } | FileOp::Move { .. } => {
                !self.items.iter().any(|i| i.landing == Landing::Replaces)
            }
            FileOp::NewFolder { .. } | FileOp::NewFile { .. } => true,
            FileOp::Delete { .. } | FileOp::Rename { .. } | FileOp::RenameMany { .. } => false,
        }
    }

    /// Whether some item is a copy into its own folder, which the engine names.
    pub fn has_duplicates(&self) -> bool {
        self.items.iter().any(|i| i.landing == Landing::Duplicate)
    }

    /// Whether the engine may write `target` for `source`, knowing that it replaces whatever is
    /// there without asking: when nothing is there (`found` is `None`), when it is the item
    /// itself (a rename that only changes the case, a copy beside itself), or when it is a file
    /// the user chose to replace and still the one they saw. Anything else would be written over
    /// without a decision, so the item is refused instead.
    pub fn may_write(
        replaced: &[Seen],
        source: Option<&Path>,
        target: &Path,
        found: Option<&Found>,
    ) -> bool {
        use arke_core::path::key as path_key;
        let Some(found) = found else {
            return true;
        };
        let key = path_key(target);
        source.is_some_and(|source| path_key(source) == key)
            || replaced
                .iter()
                .any(|seen| path_key(&seen.path) == key && seen.is(found))
    }
}

/// File list on the clipboard, interoperable with Explorer (CF_HDROP + Preferred DropEffect).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardFiles {
    /// The files, in order.
    pub paths: Vec<PathBuf>,
    /// Cut (move on paste); false means copy.
    pub cut: bool,
}

/// What the clipboard holds when it has no files: a picture or text, which Arke pastes as a new
/// file (#675).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardData {
    /// A PNG file's bytes (the `PNG` format, which keeps a picture's transparency).
    Png(Vec<u8>),
    /// A device-independent bitmap (`CF_DIB`): a bitmap header, its colors, then the pixels.
    Dib(Vec<u8>),
    /// Text.
    Text(String),
}

/// An item in the Recycle Bin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecycledItem {
    /// Physical location inside the Recycle Bin; restore and purge identify the item by it.
    pub now: String,
    /// Original name.
    pub name: String,
    /// Original folder.
    pub from: PathBuf,
    /// When it was deleted.
    pub deleted: Option<SystemTime>,
    /// Size; for folders the total of their contents.
    pub size: u64,
    /// Whether it is a folder.
    pub is_dir: bool,
}

/// What a delete asks before anything of it moves: some of its items don't fit the Recycle Bin, and
/// could only be deleted for good (#1132).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BinQuestion {
    /// How many items the delete has in all.
    pub total: usize,
    /// The ones that don't fit, in the delete's order: each alone bigger than its drive's bin may
    /// hold, or past it together with the items before it.
    pub over: Vec<PathBuf>,
}

impl BinQuestion {
    /// How many items go to the Recycle Bin, unless the answer is [`BinAnswer::Cancel`].
    pub const fn fitting(&self) -> usize {
        self.total.saturating_sub(self.over.len())
    }
}

/// The answer to a [`BinQuestion`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinAnswer {
    /// Recycle what fits and delete the rest for good. The recycle itself never does the latter:
    /// whoever asked does it, once what fits is in the bin.
    All,
    /// Recycle what fits and leave the rest where it is.
    Fitting,
    /// Delete nothing.
    Cancel,
}

/// Asks a [`BinQuestion`] and waits for the answer, on the operation's own thread.
pub type AskBin = Arc<dyn Fn(BinQuestion) -> BinAnswer + Send + Sync>;

/// The shell's own IDs of Recycle Bin items, read in the background when a drag of them starts
/// so the drag can leave the window (see `drag_out_recycled`): plain bytes, so they can cross
/// threads. Empty (the default) when nothing could be read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecycleIds {
    /// The Recycle Bin folder's ID list.
    pub folder: Vec<u8>,
    /// Each dragged item's ID (a child of the folder), in the order of the items asked for.
    pub children: Vec<Vec<u8>>,
}

/// File operation progress. Arke draws its own progress instead of the Windows progress window.
/// Written by the background thread, read by the UI thread.
#[derive(Default)]
pub struct OpProgress {
    /// Cancel requested; stops before the next item starts.
    pub cancel: std::sync::atomic::AtomicBool,
    /// Items completed.
    pub done: std::sync::atomic::AtomicU64,
    /// Work done of the bar's total. Private: every producer goes through the `work` methods and
    /// every reader through [`Self::work`], so no operation counts or ends its own way.
    work_done: std::sync::atomic::AtomicU64,
    /// Work to do in all, in the same unit as `work_done`; 0 while still counting.
    work_total: std::sync::atomic::AtomicU64,
    /// `work_done` and `work_total` count bytes (or work weighted by bytes), not items: until
    /// some is done, the total is no count of items to show.
    work_in_bytes: std::sync::atomic::AtomicBool,
    /// Bytes of files finished copying or moving across volumes, for speed. Same-volume moves are renames and do not count.
    pub bytes: std::sync::atomic::AtomicU64,
    /// Total size to copy, computed in the background at start (0 if unknown or too many to count).
    /// Multiplied by progress it gives bytes done, so speed works mid-way through a single large file.
    pub bytes_total: std::sync::atomic::AtomicU64,
    /// Waiting in the operation queue for another job on the same drive (or a paused queue).
    pub queued: std::sync::atomic::AtomicBool,
    /// While `queued`: this job's place in the line (1 is next) and how many jobs wait in all;
    /// both 0 until the queue has counted.
    pub queue_place: std::sync::atomic::AtomicU32,
    /// How many jobs wait in the operation queue in all, this one included (see `queue_place`).
    pub queue_total: std::sync::atomic::AtomicU32,
    /// Copied; now reading the copies back to compare ("Verify after copy").
    pub verifying: std::sync::atomic::AtomicBool,
    /// Reading what is in the destination before a copy or move, to find the names taken there.
    pub checking: std::sync::atomic::AtomicBool,
    /// Waiting for the user to say what to do about the names taken in the destination.
    pub asking: std::sync::atomic::AtomicBool,
    /// Run as administrator (#586): the system's permission prompt was approved, and the
    /// operation runs.
    pub approved: std::sync::atomic::AtomicBool,
    /// Run as administrator: the user said no at the system's permission prompt, so nothing ran.
    pub refused: std::sync::atomic::AtomicBool,
    /// The work starts over from here (a paste copying what a virtual machine's tools brought
    /// over, #678): the time it took so far counts for neither the speed nor the time left. Taken
    /// back by whoever shows the progress.
    pub restart: std::sync::atomic::AtomicBool,
    /// Items on their way to the Recycle Bin were deleted for good instead: Windows asked, as
    /// they didn't fit, and the user agreed (#1132).
    pub deleted_for_good: std::sync::atomic::AtomicBool,
    /// Asks about items that don't fit the Recycle Bin before any item moves (#1132). Without it,
    /// what fits is recycled and the rest reported ([`FailReason::TooBigForBin`]).
    pub ask_bin: parking_lot::Mutex<Option<AskBin>>,
    /// Paused from its card: the operation starts no new work until resumed (see [`Pause`]).
    pub pause: Pause,
    /// What the operation did, for the one line it leaves in the log when it ends.
    pub log: crate::op_summary::OpLog,
    /// When [`Self::request_cancel`] was first called: the log says how long stopping took.
    cancelled_at: std::sync::OnceLock<std::time::Instant>,
}

/// What the progress bar shows, read at one moment: how much of how much is done, and in which
/// unit. The one place that turns the counters into a fraction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Work {
    /// Work done so far (may run past `total` while a producer under-counts).
    pub done: u64,
    /// Work to do in all; 0 while still counting.
    pub total: u64,
    /// `done` and `total` count bytes, not items.
    pub in_bytes: bool,
}

impl Work {
    /// `done`, never more than `total`.
    pub fn done_clamped(&self) -> u64 {
        self.done.min(self.total)
    }

    /// How far it got, 0 to 1; `None` until a total is known and some of it is done.
    pub fn fraction(&self) -> Option<f32> {
        (self.total > 0 && self.done > 0).then(|| self.done_clamped() as f32 / self.total as f32)
    }

    /// All of the work is done (a total is known and reached).
    pub fn is_complete(&self) -> bool {
        self.total > 0 && self.done >= self.total
    }
}

impl OpProgress {
    /// What the bar shows now; the one way to read the work counters.
    pub fn work(&self) -> Work {
        use std::sync::atomic::Ordering;
        Work {
            done: self.work_done.load(Ordering::Relaxed),
            total: self.work_total.load(Ordering::Relaxed),
            in_bytes: self.work_in_bytes.load(Ordering::Relaxed),
        }
    }

    /// Starts the bar over: nothing done, no total yet, counting items.
    pub fn reset_work(&self) {
        self.set_work(Work::default());
    }

    /// Sets all three at once, for a producer that reports absolute numbers (a recorder of the
    /// system's own progress, a restored snapshot).
    pub fn set_work(&self, work: Work) {
        use std::sync::atomic::Ordering;
        self.work_in_bytes.store(work.in_bytes, Ordering::Relaxed);
        self.work_total.store(work.total, Ordering::Relaxed);
        self.work_done.store(work.done, Ordering::Relaxed);
    }

    /// Declares the unit and sets the total (items, or bytes when `in_bytes`).
    pub fn set_work_total(&self, total: u64, in_bytes: bool) {
        use std::sync::atomic::Ordering;
        self.work_in_bytes.store(in_bytes, Ordering::Relaxed);
        self.work_total.store(total, Ordering::Relaxed);
    }

    /// Adds `more` to the total, for a total that is found as the work goes (folders listed as
    /// they are reached).
    pub fn grow_work_total(&self, more: u64, in_bytes: bool) {
        use std::sync::atomic::Ordering;
        self.work_in_bytes.store(in_bytes, Ordering::Relaxed);
        self.work_total.fetch_add(more, Ordering::Relaxed);
    }

    /// `n` more of the work is done.
    pub fn add_work_done(&self, n: u64) {
        self.work_done
            .fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    }

    /// Everything but `outstanding` of the total counts as done. For work counted by items whose
    /// parts could not all be counted (already gone, failed): once the item is dealt with, only the
    /// items still to come are outstanding. Never takes work back.
    pub fn settle_work(&self, outstanding: u64) {
        use std::sync::atomic::Ordering;
        let total = self.work_total.load(Ordering::Relaxed);
        self.work_done
            .fetch_max(total.saturating_sub(outstanding), Ordering::Relaxed);
    }

    /// The operation is over: all of the work counts as done, whatever the producer reported (one
    /// that under-counted must not leave the bar short). With no total known, the work done is the
    /// total, and at least one, so it reads as complete.
    pub fn finish_work(&self) {
        use std::sync::atomic::Ordering;
        let total = self
            .work_total
            .load(Ordering::Relaxed)
            .max(self.work_done.load(Ordering::Relaxed))
            .max(1);
        self.work_total.store(total, Ordering::Relaxed);
        self.work_done.store(total, Ordering::Relaxed);
    }

    /// When the operation was cancelled through [`Self::request_cancel`], if it was.
    pub fn cancelled_at(&self) -> Option<std::time::Instant> {
        self.cancelled_at.get().copied()
    }

    /// Waits here while the operation is paused, until it is resumed or cancelled. Called where
    /// the operation already looks at `cancel` (before each item, between the chunks of a big
    /// file), and costs one atomic load when it isn't paused. Background thread.
    pub fn wait_if_paused(&self) {
        self.pause.wait(&self.cancel);
    }

    /// Cancels the operation: it stops before its next item, and a paused one wakes up to stop.
    pub fn request_cancel(&self) {
        use std::sync::atomic::Ordering;
        let _ = self.cancelled_at.set(std::time::Instant::now());
        self.cancel.store(true, Ordering::Relaxed);
        self.pause.set(false);
    }
}

/// Pause and resume of a running operation (from its card in the operation center or its toast).
/// The operation's threads wait in [`Self::wait`] where they look at its cancel, so a paused one
/// starts no new item and, inside a big file, no new chunk; what it has open stays open. No thread
/// polls: they sleep until [`Self::set`] resumes them or the operation is cancelled
/// ([`OpProgress::request_cancel`]).
#[derive(Default)]
pub struct Pause {
    /// Paused, read without the lock on every look ([`Self::wait`] while running).
    fast: std::sync::atomic::AtomicBool,
    /// Paused, under the lock the waiting threads sleep on.
    on: parking_lot::Mutex<bool>,
    resumed: parking_lot::Condvar,
}

impl Pause {
    /// Whether the operation is paused.
    pub fn is_on(&self) -> bool {
        self.fast.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Pauses (`true`) or resumes the operation; resuming wakes its waiting threads.
    pub fn set(&self, paused: bool) {
        let mut on = self.on.lock();
        self.fast
            .store(paused, std::sync::atomic::Ordering::Release);
        *on = paused;
        drop(on);
        if !paused {
            self.resumed.notify_all();
        }
    }

    /// Blocks the calling thread while paused, until resumed or `cancel` is set (a cancel resumes
    /// it too, see [`OpProgress::request_cancel`]). Returns at once when not paused.
    pub fn wait(&self, cancel: &std::sync::atomic::AtomicBool) {
        if !self.is_on() {
            return;
        }
        let mut on = self.on.lock();
        while *on && !cancel.load(std::sync::atomic::Ordering::Relaxed) {
            self.resumed.wait(&mut on);
        }
    }
}

/// Parameters for connecting to a share, collected by Arke's dialog.
#[derive(Clone, PartialEq, Eq)]
pub struct NetConnect {
    /// `\\server\share`
    pub share: PathBuf,
    /// Drive letter to map; `None` only logs in without taking a letter.
    pub drive: Option<char>,
    /// User name and password; `None` uses the current Windows identity.
    pub credentials: Option<(String, String)>,
    /// Save the credentials in Windows Credential Manager.
    pub remember: bool,
}

// Passwords must never appear in logs or test failure messages.
impl std::fmt::Debug for NetConnect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetConnect")
            .field("share", &self.share)
            .field("drive", &self.drive)
            .field("user", &self.credentials.as_ref().map(|(user, _)| user))
            .field("remember", &self.remember)
            .finish()
    }
}

/// What the program a drag of files ends in may do with them (the effects the drag offers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DragOffers {
    /// Copy them.
    pub copy: bool,
    /// Move them.
    pub moves: bool,
    /// Make shortcuts to them.
    pub links: bool,
}

impl DragOffers {
    /// Copy, move and shortcuts.
    pub const ALL: Self = Self {
        copy: true,
        moves: true,
        links: true,
    };
}

/// Image under the cursor when dragging into other programs: BGRA, premultiplied alpha, top-down (Windows bitmap layout).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DragImage {
    /// Its width in pixels.
    pub width: u32,
    /// Its height in pixels.
    pub height: u32,
    /// The pixels, row by row from the top: blue, green, red, alpha.
    pub bgra: Vec<u8>,
}

/// What to build the drag image from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DragImageRequest {
    /// Item under the cursor.
    pub path: PathBuf,
    /// Whether it is a folder.
    pub is_dir: bool,
    /// `.exe`/`.lnk`/`.ico` use the file's own icon (reads the file, local disks only).
    pub own_icon: bool,
    /// Number of dragged items; above 1 a count badge is added.
    pub count: usize,
    /// Count badge color (RGB).
    pub badge: [u8; 3],
}

/// What a program or library says of itself. A text it doesn't have is empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgramVersion {
    /// The file's version, "10.0.26100.1".
    pub version: String,
    /// What it is, "Notepad".
    pub description: String,
    /// Who made it.
    pub company: String,
}

/// What a Properties window shows that a folder listing does not have.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileDetails {
    /// Last access time.
    pub accessed: Option<SystemTime>,
    /// Space the file takes on disk (compressed or sparse files take less than their size, cloud
    /// files that are not on this device none). `None` when unknown.
    pub size_on_disk: Option<u64>,
}

/// A drive's label, file system and allocation unit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VolumeInfo {
    /// Volume label; empty when it has none.
    pub label: String,
    /// "NTFS", "exFAT", ...
    pub file_system: String,
    /// Bytes per cluster; 0 when unknown.
    pub cluster: u64,
}

/// What a problem report says about the security software (Settings > About > Report a problem).
/// Read when the report is prepared, never kept.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecurityReport {
    /// The antivirus products the system's security center knows. `None` when it couldn't be
    /// asked (a server edition has none, or its service is stopped).
    pub antivirus: Option<Vec<SecurityProduct>>,
    /// File system filter drivers in the antivirus range, by service name.
    pub filters: Vec<FilterDriver>,
}

/// An antivirus product as the system's security center lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecurityProduct {
    /// Its name, as the product registered it.
    pub name: String,
    /// Whether it is on.
    pub state: ProductState,
}

/// Whether a security product is on, as the system's security center reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProductState {
    /// Protecting.
    On,
    /// Turned off.
    Off,
    /// Paused for a while.
    Snoozed,
    /// Its license ran out.
    Expired,
    /// A state this version doesn't know.
    Unknown,
}

/// A file system filter driver that loads where antivirus filters do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterDriver {
    /// Its service name.
    pub name: String,
    /// Its service is set not to start.
    pub disabled: bool,
}

/// A drive letter, as a problem report describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveReport {
    /// `C` for `C:`.
    pub letter: char,
    /// What kind of drive it is.
    pub kind: DriveKind,
    /// "NTFS", "ReFS", "exFAT"...; `None` when it wasn't read (locked, no medium, a network or
    /// optical drive).
    pub file_system: Option<String>,
    /// Volume label; empty when it has none or it wasn't read.
    pub label: String,
    /// A Dev Drive (a ReFS volume Windows trusts for development work).
    pub dev_drive: bool,
    /// A BitLocker drive that is locked now.
    pub locked: bool,
    /// Total and free bytes; `None` when they weren't read.
    pub space: Option<(u64, u64)>,
    /// For a network drive, the network provider that connected it ("Microsoft Windows Network").
    pub provider: Option<String>,
}

/// The kind of a drive letter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    /// A disk inside the PC.
    Fixed,
    /// A USB stick, a memory card.
    Removable,
    /// A mapped network share.
    Network,
    /// A disc drive.
    Optical,
    /// A mounted virtual hard disk file (VHD, VHDX).
    VirtualDisk,
    /// A drive in memory.
    RamDisk,
    /// What the system doesn't say.
    Unknown,
}

/// The Windows version as Windows words it, for a problem report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsEdition {
    /// "Windows 11 Pro".
    pub product: String,
    /// The release, "25H2", when Windows names one.
    pub release: Option<String>,
    /// The build number, 26200.
    pub build: u32,
    /// The build's revision (the part after the dot of `26200.7019`).
    pub revision: Option<u32>,
}

/// A library loaded in Arke's process that Microsoft didn't publish.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedModule {
    /// Its file name, without a folder.
    pub name: String,
    /// The company its version information names, when it has any.
    pub publisher: Option<String>,
}

/// What this process holds of the system's limited resources at one moment. A count the system
/// doesn't give (GDI and USER objects exist on Windows only) is `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResourceCounts {
    /// Open handles (file descriptors on Linux).
    pub handles: Option<u32>,
    /// GDI objects.
    pub gdi: Option<u32>,
    /// USER objects (windows, menus, cursors, hooks).
    pub user: Option<u32>,
    /// Threads.
    pub threads: Option<u32>,
}

/// One monitor as a problem report describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorReport {
    /// Its resolution in pixels, as the display is set to (not as a program that doesn't know
    /// about scaling is told).
    pub size: (u32, u32),
    /// Its scale in whole percent (200 for 192 dpi).
    pub scale: u32,
    /// The main monitor.
    pub primary: bool,
}

/// What Windows says of how a window is shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowDisplay {
    /// The size of the window's drawing area in pixels, as Windows has it.
    pub size: (u32, u32),
    /// The scale Windows uses for it, in whole percent.
    pub scale: u32,
    /// How the window's program is said to handle scaling ("per-monitor v2", "unaware"...).
    pub awareness: &'static str,
}

/// The monitors, and how Arke handles their scaling, for a problem report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayReport {
    /// Each monitor.
    pub monitors: Vec<MonitorReport>,
    /// How the process handles scaling, as Windows has it ("per-monitor v2", "unaware"...).
    pub awareness: Option<&'static str>,
    /// The window asked about.
    pub window: Option<WindowDisplay>,
}

/// An app Windows offers for a file's type under "Open with" (#821), as the menu host reads it
/// (`windows::open_with::recommended_apps`) and sends it to Arke.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AssocApp {
    /// What Windows names it by (its program's path, or a packaged app's id).
    pub id: String,
    /// Its name as Windows shows it ("Notepad").
    pub name: String,
    /// Where its icon is: a file of icons or a program, and the icon's index in it (a negative
    /// one is a resource id). `None` for a packaged app, whose icon is in its package.
    pub icon: Option<(String, i32)>,
}

/// An app Windows offers for a file's type under "Open with" (#821), as File Explorer's submenu
/// lists it, with its icon read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeApp {
    /// What Windows names it by (its program's path, or a packaged app's id): the file is opened
    /// with the app of this name.
    pub id: String,
    /// Its name as Windows shows it ("Notepad").
    pub name: String,
    /// Its icon, when it is in a file (a packaged app's comes from its package: none here).
    pub icon: Option<arke_core::thumbs::Thumbnail>,
}

/// A folder a pane shows, for the app's `Shell::folder_visit`. The callbacks run on another thread.
pub struct FolderVisit {
    /// The pane's window; `None` when it has none (tests).
    pub window: Option<WindowRef>,
    /// The folder.
    pub dir: PathBuf,
    /// Something hints that the folder's items changed (a sync client may have added
    /// placeholders without a watcher event): list it again.
    pub changed: Box<dyn Fn() + Send>,
    /// A "Show in folder" caller that found the announcement selected these items of the folder
    /// (all of them so far, in order).
    pub select: Box<dyn Fn(Vec<Arc<str>>) + Send>,
}

/// A rendered PDF page.
#[derive(Clone, Debug)]
pub struct PdfRender {
    /// Pages in the document.
    pub pages: u32,
    /// The page.
    pub image: arke_core::thumbs::Thumbnail,
}

/// What there is of an online-only cloud file's thumbnail.
#[derive(Clone, Debug, Default)]
pub struct CloudThumb {
    /// The picture; a smaller one than asked for if it is still `pending`.
    pub picture: Option<arke_core::thumbs::Thumbnail>,
    /// The sync client is getting it from its server: there may be one when asked again.
    pub pending: bool,
    /// Why there is none (or not yet), for the log.
    pub why: Option<String>,
}

impl From<Option<arke_core::thumbs::Thumbnail>> for CloudThumb {
    fn from(picture: Option<arke_core::thumbs::Thumbnail>) -> Self {
        Self {
            picture,
            ..Self::default()
        }
    }
}

/// What the app's `Shell::cloud_scan` found for a folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloudScan {
    /// The folder is inside a Cloud Files sync root (any provider, listed in the sidebar or not).
    pub sync_root: bool,
    /// Items the sync client reports as not in sync.
    pub syncing: Vec<Arc<str>>,
    /// Plain files the sync client hasn't taken over (filled in by the explorer from the
    /// attributes it already has).
    pub not_synced: Vec<Arc<str>>,
}

/// What a file dialog asks for (Settings' Browse buttons).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PickRequest {
    /// Asks for a folder; the filter says nothing then.
    pub folders: bool,
    /// Dialog title.
    pub title: String,
    /// Name of the file type filter ("Images").
    pub filter_name: String,
    /// Its patterns, `;`-separated (`*.png;*.jpg`).
    pub patterns: String,
    /// Folder to open in (that of the current choice), or the dialog's own default.
    pub folder: Option<PathBuf>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Nothing is a fraction until a total is known and some of it is done.
    #[test]
    fn work_has_no_fraction_before_it_has_a_total_and_progress() {
        let progress = OpProgress::default();
        assert_eq!(progress.work(), Work::default());
        assert_eq!(progress.work().fraction(), None);
        progress.set_work_total(4, false);
        assert_eq!(progress.work().fraction(), None);
        progress.add_work_done(1);
        assert_eq!(progress.work().fraction(), Some(0.25));
        assert!(!progress.work().in_bytes);
        progress.set_work_total(100, true);
        assert!(progress.work().in_bytes);
        progress.reset_work();
        assert_eq!(progress.work(), Work::default());
    }

    /// A total found as the work goes only grows, and the fraction never passes 1, also while a
    /// producer reports more done than the total says.
    #[test]
    fn work_totals_grow_and_the_fraction_stays_within_one() {
        let progress = OpProgress::default();
        progress.set_work_total(2, false);
        progress.grow_work_total(8, false);
        assert_eq!(progress.work().total, 10);
        let mut last = 0.;
        for _ in 0..10 {
            progress.add_work_done(1);
            let fraction = progress.work().fraction().unwrap();
            assert!(
                fraction >= last && fraction <= 1.,
                "{fraction} after {last}"
            );
            last = fraction;
        }
        assert!(progress.work().is_complete());
        progress.add_work_done(5);
        assert_eq!(progress.work().fraction(), Some(1.));
        assert_eq!(progress.work().done_clamped(), 10);
    }

    /// Work counted by items, whose parts could not all be counted, settles to the items still to
    /// come, and never takes work back.
    #[test]
    fn settling_leaves_only_the_items_to_come() {
        let progress = OpProgress::default();
        progress.set_work_total(3, false);
        progress.settle_work(2);
        assert_eq!(progress.work().done, 1);
        progress.add_work_done(1);
        progress.settle_work(2);
        assert_eq!(progress.work().done, 2, "work done stays done");
        progress.settle_work(0);
        assert_eq!(progress.work().done, 3);
    }

    /// Finishing counts all of the work as done: a short count is made whole, and an operation that
    /// never reported reads as complete.
    #[test]
    fn finishing_completes_the_work_however_it_was_counted() {
        let short = OpProgress::default();
        short.set_work_total(10, true);
        short.add_work_done(3);
        short.finish_work();
        let work = short.work();
        assert_eq!((work.done, work.total, work.in_bytes), (10, 10, true));

        let over = OpProgress::default();
        over.set_work_total(2, false);
        over.add_work_done(5);
        over.finish_work();
        assert_eq!(over.work().total, 5, "never less than what was done");
        assert!(over.work().is_complete());

        let silent = OpProgress::default();
        silent.finish_work();
        assert!(silent.work().is_complete());
        assert_eq!(silent.work().fraction(), Some(1.));
    }

    /// A paused operation's thread sleeps where it looks at the pause until it is resumed, and a
    /// cancel wakes it too; not paused, it goes straight on.
    #[test]
    fn a_paused_operation_waits_until_resumed_or_cancelled() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let progress = Arc::new(OpProgress::default());
        progress.wait_if_paused();

        for cancel in [false, true] {
            progress.pause.set(true);
            assert!(progress.pause.is_on());
            let passed = Arc::new(AtomicBool::new(false));
            let worker = {
                let (progress, passed) = (Arc::clone(&progress), Arc::clone(&passed));
                std::thread::spawn(move || {
                    progress.wait_if_paused();
                    passed.store(true, Ordering::Relaxed);
                })
            };
            std::thread::sleep(Duration::from_millis(100));
            assert!(!passed.load(Ordering::Relaxed), "held while paused");
            if cancel {
                progress.request_cancel();
            } else {
                progress.pause.set(false);
            }
            worker.join().unwrap();
            assert!(passed.load(Ordering::Relaxed));
            assert!(!progress.pause.is_on(), "running again (or stopping)");
        }
        assert!(progress.cancel.load(Ordering::Relaxed));
    }

    fn placed(source: &str, folder: &str, landing: Landing) -> Placed {
        Placed {
            source: PathBuf::from(source),
            folder: PathBuf::from(folder),
            landing,
        }
    }

    fn copy(sources: &[&str], dest: &str) -> FileOp {
        FileOp::Copy {
            sources: sources.iter().map(PathBuf::from).collect(),
            dest: PathBuf::from(dest),
        }
    }

    /// Only a copy or move where nothing replaces anything lets the engine rename what turns out
    /// to be taken; a rename keeps the name the user typed. (Forward slashes: the paths read the
    /// same on every system.)
    #[test]
    fn the_engine_renames_on_collision_only_when_nothing_is_replaced() {
        let free = SettledOp {
            items: vec![placed("C:/s/a.txt", "C:/pf", Landing::Free)],
            ..SettledOp::plain(copy(&["C:/s/a.txt"], "C:/pf"))
        };
        assert!(free.renames_on_collision());
        let replacing = free.with_items(vec![
            placed("C:/s/a.txt", "C:/pf", Landing::Free),
            placed("C:/s/b.txt", "C:/pf", Landing::Replaces),
        ]);
        assert!(!replacing.renames_on_collision());
        let rename = SettledOp::plain(FileOp::Rename {
            path: PathBuf::from("C:/pf/a.txt"),
            new_name: "b.txt".into(),
        });
        assert!(!rename.renames_on_collision());
        let renamed = placed(
            "C:/s/a.txt",
            "C:/pf/sub",
            Landing::Renamed("a (2).txt".into()),
        );
        assert_eq!(renamed.new_name(), Some("a (2).txt"));
        assert_eq!(renamed.target(), Some(PathBuf::from("C:/pf/sub/a (2).txt")));
        assert_eq!(
            placed("C:/s/a.txt", "C:/pf", Landing::Free).new_name(),
            None
        );
        assert_eq!(
            placed("C:/s/a.txt", "C:/s", Landing::Duplicate).target(),
            None,
            "the system names a duplicate"
        );
    }

    /// A copy or move nobody settled goes under its own names, a copy into its own folder is a
    /// duplicate, and a move into its own folder has nothing to do.
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
    fn an_unchecked_operation_lands_every_item_under_its_own_name() {
        let op = copy(&["C:/s/a.txt", "C:/pf/b.txt"], "C:/PF");
        assert_eq!(
            SettledOp::unchecked(op).items,
            [
                placed("C:/s/a.txt", "C:/PF", Landing::Free),
                placed("C:/pf/b.txt", "C:/PF", Landing::Duplicate),
            ]
        );
        let moved = FileOp::Move {
            sources: vec![PathBuf::from("C:/s/a.txt"), PathBuf::from("C:/pf/b.txt")],
            dest: PathBuf::from("C:/pf"),
        };
        let settled = SettledOp::unchecked(moved.clone());
        assert_eq!(settled.op, moved);
        assert_eq!(
            settled.items,
            [placed("C:/s/a.txt", "C:/pf", Landing::Free)]
        );
        assert!(settled.is_move());
        let delete = FileOp::Delete {
            paths: vec![PathBuf::from("C:/pf/a.txt")],
            recycle: true,
        };
        assert_eq!(
            SettledOp::unchecked(delete.clone()),
            SettledOp::plain(delete)
        );
    }

    /// The engine never writes over an item nobody decided about: only a free target, the item
    /// itself, or a file the user chose to replace that is still the one they saw.
    #[test]
    #[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
    fn nothing_is_written_over_without_a_decision() {
        let then = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let seen = Seen {
            path: PathBuf::from("C:/pf/data/a.txt"),
            size: 10,
            modified: Some(then),
        };
        let replaced = [seen];
        let file = |size: u64, modified: SystemTime| Found {
            is_dir: false,
            size,
            modified: Some(modified),
        };
        let source = Path::new("C:/s/a.txt");
        let target = Path::new("C:/pf/a.txt");
        assert!(SettledOp::may_write(&replaced, Some(source), target, None));
        assert!(
            !SettledOp::may_write(&replaced, Some(source), target, Some(&file(10, then))),
            "taken after Arke looked"
        );
        assert!(!SettledOp::may_write(
            &[],
            None,
            target,
            Some(&Found::UNKNOWN)
        ));
        let chosen = Path::new("C:/PF/Data/A.txt");
        assert!(
            SettledOp::may_write(&replaced, None, chosen, Some(&file(10, then))),
            "the file the user chose to replace"
        );
        assert!(
            SettledOp::may_write(
                &replaced,
                None,
                chosen,
                Some(&file(10, then + Duration::from_secs(1)))
            ),
            "read a little differently"
        );
        assert!(
            !SettledOp::may_write(&replaced, None, chosen, Some(&file(11, then))),
            "changed since: another size"
        );
        assert!(
            !SettledOp::may_write(
                &replaced,
                None,
                chosen,
                Some(&file(10, then + Duration::from_secs(60)))
            ),
            "changed since: written again"
        );
        let folder = Found {
            is_dir: true,
            ..file(10, then)
        };
        assert!(
            !SettledOp::may_write(&replaced, None, chosen, Some(&folder)),
            "a folder took its place"
        );
        assert!(
            !SettledOp::may_write(
                &replaced,
                None,
                Path::new("C:/pf/data/inner/a.txt"),
                Some(&file(10, then))
            ),
            "only that file, nothing inside a folder of that name"
        );
        assert!(
            SettledOp::may_write(
                &[],
                Some(Path::new("C:/pf/a.txt")),
                Path::new("C:/pf/A.txt"),
                Some(&file(1, then))
            ),
            "a rename that only changes case"
        );
    }
}
