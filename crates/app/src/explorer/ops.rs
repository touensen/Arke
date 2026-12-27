// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! File operations: copy, cut, paste, delete, rename, new folder.
//!
//! The UI thread only decides what to do and handles the result. The work itself
//! (IFileOperation, system clipboard) always runs on a background thread through `Shell`.
//! The list updates through the directory watcher, and selection is tracked by name, so new
//! items get selected as they appear.

use rust_i18n::t;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use arke_core::Selection;
use arke_core::archive_path::{holding_file, in_archive};
use arke_core::failure::FailReason;
use arke_core::path::NameError;
use arke_core::site::off_disk;
use gpui::{
    App, AppContext, Context, Entity, Focusable, Global, KeyBinding, ScrollStrategy, Subscription,
    Window, actions,
};

use super::dnd::Writable;
use super::extract_undo::Made;
use super::restore_undo::{RestoreUndo, Restoring};
use super::{AppEvent, Explorer, spawn_thread};
use crate::finish_first::deliver;
use crate::shell::WindowRef;
use crate::shell::{
    BinAnswer, ClipboardFiles, FileOp, ItemFailure, Landing, OpOutcome, OpProgress, Placed,
    SettledOp, ShellError, Undo,
};
use crate::tags::TagUndo;
use crate::text_input::{InputEvent, TextInput};

mod batch_names;
mod taken_name;

use batch_names::BatchRename;
use taken_name::Instead;
pub(crate) use taken_name::TakenName;

actions!(
    explorer,
    [
        CopyFiles,
        CutFiles,
        PasteFiles,
        /// Shortcuts to the clipboard's files (`menu/commands.rs`).
        PasteShortcut,
        DeleteFiles,
        DeletePermanently,
        RenameFile,
        /// Tab in the rename box: commits and renames the next item.
        RenameNext,
        /// Shift+Tab in the rename box: commits and renames the previous item.
        RenamePrev,
        NewFolder,
        UndoFileOp,
        RedoFileOp,
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    // Bound at the Explorer level so text inputs (filter, path bar) handle their own Ctrl+C/V and
    // Delete first; deeper contexts take precedence.
    let root = Some("Explorer");
    cx.bind_keys([
        KeyBinding::new("ctrl-c", CopyFiles, root),
        KeyBinding::new("ctrl-insert", CopyFiles, root),
        KeyBinding::new("ctrl-x", CutFiles, root),
        KeyBinding::new("ctrl-v", PasteFiles, root),
        KeyBinding::new("shift-insert", PasteFiles, root),
        KeyBinding::new("delete", DeleteFiles, root),
        KeyBinding::new("ctrl-d", DeleteFiles, root),
        KeyBinding::new("shift-delete", DeletePermanently, root),
        KeyBinding::new("f2", RenameFile, root),
        KeyBinding::new("ctrl-shift-n", NewFolder, root),
        // Ctrl+Z inside a text input undoes the typing (`text_input.rs`), not a file operation; Ctrl+Y
        // redoes nothing there either.
        KeyBinding::new("ctrl-y", gpui::NoAction, Some("TextInput")),
        KeyBinding::new("ctrl-shift-z", gpui::NoAction, Some("TextInput")),
        // In the rename box they go on to the next or previous item as in File Explorer, instead of
        // the list's Tab, which switches panes (#310).
        KeyBinding::new("tab", RenameNext, Some("RenameBox")),
        KeyBinding::new("shift-tab", RenamePrev, Some("RenameBox")),
    ]);
    // Also where no file list has the keyboard but files can be deleted or restored; the window
    // hands them to its active pane there (`workspace/render.rs`).
    for place in UNDO_CONTEXTS {
        let place = Some(*place);
        cx.bind_keys([
            KeyBinding::new("ctrl-z", UndoFileOp, place),
            KeyBinding::new("ctrl-y", RedoFileOp, place),
            KeyBinding::new("ctrl-shift-z", RedoFileOp, place),
        ]);
    }
}

/// Where Ctrl+Z and Ctrl+Y undo and redo file operations.
pub(crate) const UNDO_CONTEXTS: &[&str] = &["Explorer", "Sidebar", "HomePage", "RecycleBin"];

/// Undo history for file operations, global across windows and tabs like Explorer. Holds up to
/// `UNDO_MAX`.
#[derive(Default)]
pub(crate) struct UndoHistory {
    entries: Vec<UndoEntry>,
    /// Id for the next entry; ids are never reused, so a stale "Undo" button can't undo
    /// something else.
    next_id: u64,
}

pub(crate) struct UndoEntry {
    /// Lets an "Undo" button (notice, progress center) undo exactly this operation, even after
    /// newer ones were recorded.
    pub(crate) id: u64,
    /// Original operation (locale key, `op.*`).
    pub(crate) verb: &'static str,
    pub(crate) undo: Undo,
    /// What redoes it once undone (see [`crate::shell::redo_of`]); `None` if it can't be redone.
    redo: Option<FileOp>,
    /// An extraction: undone only while what it made is as it left it.
    made: Option<Arc<Made>>,
    /// See [`OpFollowUp::into_new`].
    into_new: Option<PathBuf>,
    /// See [`OpFollowUp::merged`].
    merged: Option<PathBuf>,
    /// It changed tags, no files (#312): undone and redone by this instead of `undo`.
    tags: Option<TagUndo>,
    /// It can't be undone. It stays in the history so that Ctrl+Z says so, instead of undoing
    /// the operation before it.
    blocked: bool,
}

impl UndoEntry {
    const fn blocked(id: u64, verb: &'static str) -> Self {
        Self {
            id,
            verb,
            undo: Undo::Remove(Vec::new()),
            redo: None,
            made: None,
            into_new: None,
            merged: None,
            tags: None,
            blocked: true,
        }
    }
}

/// What a change of tags is called in the undo history (locale key).
const TAGS_VERB: &str = "op.tags";

const UNDO_MAX: usize = 30;

impl Global for UndoHistory {}

impl UndoHistory {
    /// Records an operation for Ctrl+Z and returns its id. A new operation (`fresh`, anything but
    /// a redo) clears what Ctrl+Y could redo, like every editor.
    pub(crate) fn push(
        cx: &mut App,
        verb: &'static str,
        undo: Undo,
        redo: Option<FileOp>,
        fresh: bool,
    ) -> u64 {
        if fresh {
            RedoStack::clear(cx);
        }
        Self::add(
            cx,
            UndoEntry {
                id: 0,
                verb,
                undo,
                redo,
                made: None,
                into_new: None,
                merged: None,
                tags: None,
                blocked: false,
            },
        )
    }

    /// Records a change of tags, undone by `tags`; `fresh` as for [`Self::push`].
    pub(crate) fn push_tags(cx: &mut App, tags: TagUndo, fresh: bool) -> u64 {
        let id = Self::push(cx, TAGS_VERB, Undo::Remove(Vec::new()), None, fresh);
        if let Some(entry) = cx.global_mut::<Self>().entries.last_mut() {
            entry.tags = Some(tags);
        }
        id
    }

    /// The operation just recorded moved items into a folder made for them, or took away the one
    /// they were in: see [`OpFollowUp::into_new`] and [`OpFollowUp::merged`].
    fn last_moved(cx: &mut App, into_new: Option<PathBuf>, merged: Option<PathBuf>) {
        if let Some(entry) = cx.default_global::<Self>().entries.last_mut() {
            entry.into_new = into_new;
            entry.merged = merged;
        }
    }

    /// [`Self::push`] for an operation undone only while what it `made` is as it left it.
    pub(super) fn push_checked(
        cx: &mut App,
        verb: &'static str,
        undo: Undo,
        made: Arc<Made>,
    ) -> u64 {
        let id = Self::push(cx, verb, undo, None, true);
        if let Some(entry) = cx.global_mut::<Self>().entries.last_mut() {
            entry.made = Some(made);
        }
        id
    }

    /// Records an operation that can't be undone: until a newer one is recorded, Ctrl+Z says so
    /// and undoes nothing older.
    pub(super) fn push_blocked(cx: &mut App, verb: &'static str) {
        RedoStack::clear(cx);
        Self::add(cx, UndoEntry::blocked(0, verb));
    }

    /// The operation `id`, taken to be undone, turned out not to be: it is back in its place, as
    /// one that can't be.
    fn block(cx: &mut App, id: u64, verb: &'static str) {
        let entries = &mut cx.default_global::<Self>().entries;
        let at = entries.partition_point(|e| e.id < id);
        entries.insert(at, UndoEntry::blocked(id, verb));
    }

    /// Adds `entry` as the newest, with an id of its own.
    fn add(cx: &mut App, mut entry: UndoEntry) -> u64 {
        let history = cx.default_global::<Self>();
        history.next_id += 1;
        let id = history.next_id;
        entry.id = id;
        history.entries.push(entry);
        if history.entries.len() > UNDO_MAX {
            history.entries.remove(0);
        }
        id
    }

    /// Whether this operation can still be undone (not undone yet, not dropped as too old).
    pub(crate) fn has(cx: &App, id: u64) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|h| h.entries.iter().any(|e| e.id == id && !e.blocked))
    }

    /// Whether this operation is there only to say that it can't be undone.
    fn is_blocked(cx: &App, id: u64) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|h| h.entries.iter().any(|e| e.id == id && e.blocked))
    }

    /// Removes and returns this operation's entry, wherever it is in the history.
    fn take(cx: &mut App, id: u64) -> Option<UndoEntry> {
        let history = cx.try_global::<Self>()?;
        let ix = history.entries.iter().position(|e| e.id == id)?;
        Some(cx.global_mut::<Self>().entries.remove(ix))
    }

    /// The operation the next Ctrl+Z would undo, for the menu.
    pub(crate) fn last(cx: &App) -> Option<&UndoEntry> {
        cx.try_global::<Self>()?.entries.last()
    }
}

/// Undone operations that Ctrl+Y (or Ctrl+Shift+Z) can redo, newest last. Global like
/// [`UndoHistory`]; cleared when a new operation is recorded.
#[derive(Default)]
pub(crate) struct RedoStack {
    entries: Vec<RedoEntry>,
    /// Ids are never reused, so a stale "Redo" button can't redo something else.
    next_id: u64,
}

pub(crate) struct RedoEntry {
    pub(crate) id: u64,
    /// Original operation (locale key, `op.*`).
    pub(crate) verb: &'static str,
    again: Again,
    /// See [`OpFollowUp::into_new`].
    into_new: Option<PathBuf>,
    /// See [`OpFollowUp::merged`].
    merged: Option<PathBuf>,
}

/// What a redo does.
enum Again {
    /// Runs the operation once more.
    Op(FileOp),
    /// Changes the tags back (#312).
    Tags(TagUndo),
}

impl Global for RedoStack {}

impl RedoStack {
    fn push(
        cx: &mut App,
        verb: &'static str,
        again: Again,
        into_new: Option<PathBuf>,
        merged: Option<PathBuf>,
    ) -> u64 {
        let stack = cx.default_global::<Self>();
        stack.next_id += 1;
        let id = stack.next_id;
        stack.entries.push(RedoEntry {
            id,
            verb,
            again,
            into_new,
            merged,
        });
        if stack.entries.len() > UNDO_MAX {
            stack.entries.remove(0);
        }
        id
    }

    fn clear(cx: &mut App) {
        if cx
            .try_global::<Self>()
            .is_some_and(|s| !s.entries.is_empty())
        {
            cx.global_mut::<Self>().entries.clear();
        }
    }

    /// Whether this undone operation can still be redone.
    pub(crate) fn has(cx: &App, id: u64) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|s| s.entries.iter().any(|e| e.id == id))
    }

    fn take(cx: &mut App, id: u64) -> Option<RedoEntry> {
        let stack = cx.try_global::<Self>()?;
        let ix = stack.entries.iter().position(|e| e.id == id)?;
        Some(cx.global_mut::<Self>().entries.remove(ix))
    }

    /// The operation the next Ctrl+Y would redo, for the menu.
    pub(crate) fn last(cx: &App) -> Option<&RedoEntry> {
        cx.try_global::<Self>()?.entries.last()
    }
}

/// Carries out `undo`; what undoes that in turn is returned.
fn change_tags_back(undo: TagUndo, cx: &mut App) -> Option<TagUndo> {
    let tags = crate::tags::TagStore::global(cx);
    tags.update(cx, |tags, cx| tags.undo(undo, cx))
}

/// Cut items, shared by all tabs. Invalid once the clipboard sequence number changes (something
/// else was copied, or it was pasted).
pub(crate) struct CutMarks {
    seq: u32,
    parent: PathBuf,
    names: HashSet<Arc<str>>,
}

impl Global for CutMarks {}

impl CutMarks {
    /// Of the items cut as `from`, only those of `left` still are, on the clipboard as `seq`.
    pub(super) fn keep(from: u32, seq: u32, left: &[PathBuf], cx: &mut App) {
        if cx.try_global::<Self>().is_some_and(|m| m.seq == from) {
            let marks = cx.global_mut::<Self>();
            marks.seq = seq;
            let Self { parent, names, .. } = marks;
            names.retain(|name| left.contains(&parent.join(&**name)));
        }
    }
}

/// Items just copied to the clipboard, which flash once in the pane that copied them
/// ([`crate::motion::FLASH`] long): a light sign the copy went through, since a copy changes
/// nothing else to look at.
pub(crate) struct CopyFlash {
    /// Differs per copy, so a second copy of the same items flashes again.
    serial: u64,
    /// The pane that copied them: the other side of a split tab doesn't flash.
    view: gpui::EntityId,
    parent: PathBuf,
    names: HashSet<Arc<str>>,
    at: std::time::Instant,
}

impl Global for CopyFlash {}

/// A rename sent to the copy engine and not finished yet. The list still shows the old name
/// until the watcher reports the new one, so an item opened in that moment (Enter or a double
/// click right after naming a new folder) would open a path that is about to be gone: it opens
/// under its new name once the rename is done instead.
pub(crate) struct RenameInFlight {
    /// The item, by the name it had.
    pub(crate) from: PathBuf,
    /// Where it goes.
    pub(crate) to: PathBuf,
    /// Opened meanwhile: whether it is a folder (entered) or not (opened).
    pub(crate) open: Option<bool>,
}

/// What a rename from the box needs to bring the box back when the system refuses the name, so
/// the text the user typed is never lost (#2150).
#[derive(Clone)]
pub(crate) struct RenameAgain {
    /// The item the box was on, by the name the list shows.
    name: Arc<str>,
    /// What the box held, without the extension it hides.
    text: String,
    /// The name that asks for, with the extension.
    wanted: String,
    /// A rename of several items: all of them, in display order, as in [`Renaming::batch`].
    batch: Vec<Arc<str>>,
    /// What the rename left selected. The box only comes back while the selection is still
    /// this: another item picked meanwhile means the user went on to something else.
    selected: Vec<Arc<str>>,
    /// It is a search hit: the names are the hits' ([`Explorer::rename_rows`]).
    in_search: bool,
    /// See [`Renaming::level`].
    level: Option<PathBuf>,
}

impl Explorer {
    /// What follows the rename `renaming` to `wanted`: `select` gets selected (in a folder; hits
    /// stay selected as they are), and if it is refused the box comes back with `text`, what it
    /// held.
    fn rename_follow_up(
        &self,
        renaming: &Renaming,
        text: String,
        wanted: &str,
        select: Vec<Arc<str>>,
    ) -> OpFollowUp {
        let batch = if renaming.batch.len() > 1 {
            renaming.batch.clone()
        } else {
            Vec::new()
        };
        let selected = if !self.search.mode {
            select.clone()
        } else if batch.is_empty() {
            vec![Arc::clone(&renaming.name)]
        } else {
            batch.clone()
        };
        OpFollowUp {
            dest: self.current_path().map(Path::to_path_buf),
            rename_again: Some(Box::new(RenameAgain {
                name: Arc::clone(&renaming.name),
                text,
                wanted: wanted.to_owned(),
                batch,
                selected,
                in_search: self.search.mode,
                level: renaming.level.clone(),
            })),
            select,
            ..OpFollowUp::default()
        }
    }
}

/// Whether everything a rename failed on failed for a reason that is `one_of` those meant; `None`
/// where the error is about something else than the items.
fn all_failed_for(error: &ShellError, one_of: impl Fn(FailReason) -> bool) -> Option<bool> {
    use arke_core::failure::{from_hresult, from_io};
    match error {
        ShellError::Items { failed } => {
            (!failed.is_empty()).then(|| failed.iter().all(|f| one_of(f.reason)))
        }
        ShellError::Os(e) | ShellError::Path { source: e, .. } => {
            Some(one_of(from_hresult(e.code())))
        }
        // What a server or an archive says has no code of the system's.
        ShellError::Io(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            Some(one_of(FailReason::NameTaken))
        }
        ShellError::Io(e) => Some(one_of(from_io(e))),
        _ => None,
    }
}

/// Whether a failed rename is one the user can answer by typing another name. Not when the item
/// or its place is gone: there is nothing to type into.
fn name_can_be_retyped(error: &ShellError) -> bool {
    let gone = |reason: FailReason| {
        matches!(
            reason,
            FailReason::Gone | FailReason::DriveGone | FailReason::Offline
        )
    };
    all_failed_for(error, gone) == Some(false)
}

/// Item being renamed in place in the list.
pub(crate) struct Renaming {
    pub(crate) name: Arc<str>,
    /// The folder it is in when it is in a column before the column view's current one (#2593),
    /// not in the list.
    pub(crate) level: Option<PathBuf>,
    pub(crate) input: Entity<TextInput>,
    /// Multi-item rename: all selected items in display order, including the one being edited.
    /// Empty for a single item.
    pub(crate) batch: Vec<Arc<str>>,
    /// Why the typed name can't be used, shown right under the box like Explorer's balloon.
    /// Set while typing for problems more typing can't fix, and by Enter for everything else.
    pub(crate) problem: Option<NameError>,
    /// A file just made by "New file…": the whole name is typed over, so a new extension is what
    /// the user asked for and isn't confirmed.
    pub(crate) fresh: bool,
    /// The extension left out of the box while "Show file extensions" is off (`.docx`, with its
    /// dot), put back on the typed name when it is checked and committed. Empty when the box
    /// holds the whole name (extensions shown, folders, items without an extension).
    pub(crate) hidden_ext: String,
    /// Another program put a text in the box ([`Explorer::set_rename_text`]): what the box held
    /// before. Only Enter applies the name then; leaving the box in any other way keeps the old
    /// one. `None` again once the text is back to that (Undo).
    filled_over: Option<String>,
    _subscriptions: [Subscription; 2],
}

/// Problem to show while a name is being typed. Only what further typing can't fix: a name
/// that ends in a period or space is normal halfway through "report.txt", so those wait for
/// Enter (see [`commit_problem`]).
pub(crate) fn typing_problem(text: &str) -> Option<NameError> {
    match arke_core::path::validate_file_name(text.trim()) {
        Err(problem @ (NameError::BadChars | NameError::TooLong)) => Some(problem),
        _ => None,
    }
}

/// Problem that blocks Enter. Leading and trailing spaces are dropped on commit, and an empty
/// name just cancels, so neither counts.
pub(crate) fn commit_problem(text: &str) -> Option<NameError> {
    let name = text.trim();
    if name.is_empty() {
        return None;
    }
    arke_core::path::validate_file_name(name).err()
}

/// What to do after an operation finishes.
#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches for what follows an operation, each read on its own"
)]
pub(crate) struct OpFollowUp {
    /// Only apply the actions below if the current folder is still this one.
    dest: Option<PathBuf>,
    /// Names to select (pasted items, the new name after rename).
    select: Vec<Arc<str>>,
    /// Select them only if the selection still points at them: another item clicked meanwhile
    /// keeps the selection (a rename, #874).
    select_if_still: bool,
    /// Start renaming once this item appears (new folder); `true`: a file from "New file…", whose
    /// whole name is selected.
    rename: Option<(Arc<str>, bool)>,
    /// After delete: deleted names and where the item after them is without them. Once they leave
    /// the list, select the item at that index.
    deleted: Option<(Vec<Arc<str>>, usize)>,
    /// How to undo this operation (whatever completed, including before a cancel).
    undo: Option<Undo>,
    /// Job id in the progress center, if listed there.
    job: Option<u64>,
    /// Say what happened once it's done, with an Undo button (quiet operations otherwise only
    /// show in the progress center).
    announce: Option<Announce>,
    /// Subject known only later (paste has to read the clipboard first).
    subject: Option<(String, usize)>,
    /// The operation that ran, so its undo knows how to redo it (boxed: events stay small).
    pub(super) op: Option<Box<FileOp>>,
    /// This is an undo: once it is done, this (original verb, operation) can be redone.
    redo: Option<Box<(&'static str, FileOp)>>,
    /// This is a redo of that operation (verb): says so, and keeps the rest of the redo stack.
    redone: Option<&'static str>,
    /// Handed to the external copy program instead of running here.
    handed_off: bool,
    /// Folder the operation changed elsewhere (the other pane's): relisted if it is on a server,
    /// which sends no change notifications.
    touched: Option<PathBuf>,
    /// Copied or moved into this folder under these names: once done, they are selected there,
    /// in this pane or in the other one (whichever shows the folder), like a paste.
    arrive: Option<(PathBuf, Vec<Arc<str>>)>,
    /// It ran as administrator (#586): a failure offers neither Retry nor running it as
    /// administrator again.
    elevated: bool,
    /// It was to run as administrator, and the system's permission prompt was answered no: nothing
    /// ran, and the card or the dialog asks again.
    refused: bool,
    /// For a copy or move, the items that failed and can run again where they were going: Arke
    /// asks about them instead of reporting them.
    reruns: Option<Box<Reruns>>,
    /// A new file of a type from a folder's "New" (#735): what it is given once it is made,
    /// before it is renamed (a template's or the registry's bytes, or the shortcut wizard).
    fill: Option<crate::shell::NewFill>,
    /// This undoes a rename: what it renames back ([`renames_undone`]).
    renamed_back: Vec<(PathBuf, PathBuf)>,
    /// This undoes the operation with this id in [`UndoHistory`], and its verb.
    undoing: Option<(u64, &'static str)>,
    /// This is an undo: the folders items come back to or leave by it, which the sidebar's tree
    /// may list where no pane shows them. Also the folder another one is merged into.
    undone_in: Vec<PathBuf>,
    /// "Move to new folder": the folder made for the move. Undoing it takes the folder away again
    /// if nothing else is in it, and redoing it makes it anew.
    into_new: Option<PathBuf>,
    /// A folder given another one's name (#2150): this move takes what is in it into the other,
    /// and the folder itself away once nothing is left in it, as redoing it does.
    merged: Option<PathBuf>,
    /// That folder is gone.
    merged_gone: bool,
    /// A rename from the box refused because the name is taken: what can be done instead.
    instead: Option<Instead>,
    /// A restore from the Recycle Bin: how to undo it.
    restore: Option<RestoreUndo>,
    /// Items of a recycle that don't fit the Recycle Bin, which the user agreed to delete
    /// permanently (#1132): next, by an operation of its own.
    purge: Vec<PathBuf>,
    /// A rename from the box: if it is refused, the box comes back with what was typed.
    rename_again: Option<Box<RenameAgain>>,
    /// A rename of several items, for naming them around what the list doesn't show.
    batch: Option<Box<BatchRename>>,
}

impl OpFollowUp {
    /// This follow-up of `op` and `op` itself, with the items of a rename of several named around
    /// what the list doesn't show ([`BatchRename::names_around_unlisted`]). Background thread.
    fn around_unlisted(mut self, op: FileOp, fs: &dyn arke_core::Fs) -> (Self, FileOp) {
        let FileOp::RenameMany { items } = &op else {
            return (self, op);
        };
        let Some(batch) = self.batch.take() else {
            return (self, op);
        };
        let Some(names) = batch.names_around_unlisted(fs, items) else {
            return (self, op);
        };
        // Search hits aren't selected by their new names: they follow the rename.
        if !self.select.is_empty() {
            self.select = batch.rows(&names);
        }
        let items = batch.renames(&names);
        (self, FileOp::RenameMany { items })
    }

    /// A paste of `paths`: their names are what to select once it is done, the first (and how
    /// many) what the job is called.
    fn pasting(&mut self, paths: &[PathBuf]) {
        self.select = paths
            .iter()
            .filter_map(|p| p.file_name())
            .map(|n| Arc::from(n.to_string_lossy().as_ref()))
            .collect();
        self.subject = paths
            .first()
            .and_then(|p| p.file_name())
            .map(|n| (n.to_string_lossy().into_owned(), paths.len()));
    }

    /// Follow-up for the permanent half of a delete split by [`Explorer::ask_no_recycle_bin`]:
    /// same folder and reselect, no "moved to Recycle Bin" notice.
    pub(crate) fn purge_part(follow: &Self) -> Self {
        Self {
            dest: follow.dest.clone(),
            deleted: follow.deleted.clone(),
            ..Self::default()
        }
    }

    /// This follow-up of the recycle `op`, which ended in `result`, and the part of `op` that went
    /// on after the user was asked about items that don't fit the Recycle Bin (`answered`, #1132):
    /// those are no part of what was recycled, and are deleted next if that was the answer, unless
    /// the recycle was stopped. With nothing asked, or after a no, both as they were.
    fn after_bin_ask(
        mut self,
        op: FileOp,
        answered: Option<super::bin_ask::Answered>,
        result: &Result<OpOutcome, ShellError>,
    ) -> (Self, FileOp) {
        let (answer, over, paths) = match (answered, op) {
            (Some((answer, over)), FileOp::Delete { paths, recycle })
                if recycle && answer != BinAnswer::Cancel =>
            {
                (answer, over, paths)
            }
            (_, op) => return (self, op),
        };
        let staying: HashSet<&PathBuf> = over.iter().collect();
        let fitting: Vec<PathBuf> = paths
            .into_iter()
            .filter(|path| !staying.contains(path))
            .collect();
        self.announce = self
            .announce
            .filter(|_| !fitting.is_empty())
            .map(|_| Announce::Recycled(fitting.len()));
        let op = FileOp::Delete {
            paths: fitting,
            recycle: true,
        };
        self.subject = op.subject();
        let went_on = matches!(result, Ok(OpOutcome::Done) | Err(ShellError::Items { .. }));
        if answer == BinAnswer::Fitting {
            // What stays, stays selected.
            self.deleted = None;
        } else if went_on {
            self.purge = over;
        }
        (self, op)
    }

    /// This follow-up, announcing `count` recycled items.
    pub(crate) fn recycled(self, count: usize) -> Self {
        Self {
            announce: Some(Announce::Recycled(count)),
            ..self
        }
    }
}

/// What "New folder" and "New file" make.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NewItem {
    Folder,
    /// "New text document": `New Text Document.txt`, renamed with the stem selected.
    TextFile,
    /// "New file…" on a folder: the same file, renamed with the whole name selected so any name
    /// and extension can be typed.
    File,
}

/// "New folder…" / "New file…" on a folder item, waiting for that folder to be listed.
pub(crate) struct PendingCreate {
    kind: NewItem,
    /// The folder to create in.
    dir: PathBuf,
    /// Its row in the Details tree, when it was expanded in place; `None` when it was opened.
    row: Option<Arc<str>>,
}

/// This tab's file operations running now, and the progress of the latest one. The progress
/// goes when the last one finishes.
#[derive(Default)]
pub(crate) struct Running {
    count: usize,
    /// Progress of the running file operation (drawn by Arke) and which operation it is.
    pub(crate) progress: Option<(Arc<crate::shell::OpProgress>, &'static str)>,
    /// The ones that were shown before the latest and haven't ended: the card goes back to the
    /// last of them when the latest ends first.
    earlier: Vec<(Arc<crate::shell::OpProgress>, &'static str)>,
}

impl Running {
    /// How many are running.
    pub(crate) const fn count(&self) -> usize {
        self.count
    }

    /// One more started.
    const fn start(&mut self) {
        self.count += 1;
    }

    /// The card shows this one from now on; the one it was showing comes back when this one ends.
    fn show(&mut self, progress: Arc<crate::shell::OpProgress>, verb: &'static str) {
        if let Some(shown) = self.progress.take()
            && !Arc::ptr_eq(&shown.0, &progress)
        {
            self.earlier.push(shown);
        }
        self.progress = Some((progress, verb));
    }

    /// One finished: the one with `ended` as its progress, when that is known.
    fn finish(&mut self, ended: Option<&Arc<crate::shell::OpProgress>>) {
        self.count = self.count.saturating_sub(1);
        if let Some(ended) = ended {
            self.earlier.retain(|(p, _)| !Arc::ptr_eq(p, ended));
            if self
                .progress
                .as_ref()
                .is_some_and(|(shown, _)| Arc::ptr_eq(shown, ended))
            {
                self.progress = self.earlier.pop();
            }
        }
        if self.count == 0 {
            self.progress = None;
            self.earlier.clear();
        }
    }
}

/// What file operations wait to see in the listing: an item to rename once it shows up (a new
/// folder or file, a finished archive), a "New folder…" on a folder item waiting for that
/// folder's listing, and deleted items to be gone before the one at their place is selected.
/// Only this module reads it; going to another folder forgets it all, and Compress names its
/// archive.
pub(super) struct Awaited {
    /// After creating an item, start renaming it once it shows up in the list (`true`: whole name
    /// selected, see [`NewItem::File`]).
    rename_when_appears: Option<(Arc<str>, bool)>,
    /// A finished compression's archive: renamed once it is listed, unless the user is typing
    /// somewhere else by then (#409).
    rename_after_compress: Option<Arc<str>>,
    /// "New folder…" / "New file…" on a folder item, waiting for that folder's listing.
    create: Option<PendingCreate>,
    /// After delete, wait for the items to disappear, then select the item at this index.
    pub(crate) reselect: Option<(Vec<Arc<str>>, usize)>,
    /// A rename the system refused: the box comes back on its item, with the typed text, unless
    /// the user has gone on to something else (#2150).
    rename_again: Option<RenameAgain>,
}

impl Awaited {
    pub(super) const fn new() -> Self {
        Self {
            rename_again: None,
            rename_when_appears: None,
            rename_after_compress: None,
            create: None,
            reselect: None,
        }
    }

    /// Forgets everything: the listing it waited for belongs to a folder no longer shown.
    pub(super) fn forget(&mut self) {
        *self = Self::new();
    }

    /// Renames the archive `name` once it is listed, unless the user is typing elsewhere by then.
    pub(super) fn rename_archive(&mut self, name: Arc<str>) {
        self.rename_after_compress = Some(name);
    }
}

/// Short "done" notice with Undo for the one operation whose slip needs an immediate way back:
/// deleting by mistake. Every other finished operation stays quiet and is listed in the
/// operation center.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Announce {
    /// Moved to the Recycle Bin, with the item count.
    Recycled(usize),
}

impl Announce {
    pub(crate) fn text(self) -> String {
        match self {
            Self::Recycled(count) => tn!("notice.recycled", count).into_owned(),
        }
    }
}

/// What a job's background thread needs, read on the UI thread when the job starts.
#[derive(Clone)]
pub(crate) struct JobEnv {
    shell: Arc<dyn crate::shell::Shell>,
    /// Reads the destination of a copy or move for the names taken there.
    fs: Arc<dyn arke_core::Fs>,
    /// Where a copy or move asks the user about those names (`AppEvent::ConflictAsk`).
    asks: flume::Sender<AppEvent>,
    owner: Option<WindowRef>,
    /// Large transfers on the same drive run one after another (setting, see `op_queue.rs`).
    serialize: bool,
    /// Read copies back and compare them with their sources (setting).
    verify: bool,
    /// The external copy program, when copies and moves go to it (setting).
    external_copy: Option<crate::external::Command>,
    /// See [`OpFollowUp::merged`].
    merged: Option<PathBuf>,
    /// Told what each operation did: the items' tags go along with them (`tags.rs`).
    tags: crate::tags::Follower,
}

/// Whether `op` would add, rename, move or delete a share itself (`\\server\share`) or put
/// something straight into a server (`\\server`). A server's shares are only listed: deleting a
/// share root would delete everything in it. Copying a share somewhere else is fine.
pub(crate) fn changes_share_list(op: &FileOp) -> bool {
    use arke_core::net::{bare_server, is_share_root};
    let into_server = |dest: &Path| bare_server(dest).is_some();
    let any_share = |paths: &[PathBuf]| paths.iter().any(|p| is_share_root(p));
    match op {
        FileOp::Copy { dest, .. } => into_server(dest),
        FileOp::Move { sources, dest, .. } => into_server(dest) || any_share(sources),
        FileOp::Delete { paths, .. } => any_share(paths),
        FileOp::Rename { path, .. } => is_share_root(path),
        FileOp::RenameMany { items } => items.iter().any(|(p, _)| is_share_root(p)),
        FileOp::NewFolder { parent, .. } | FileOp::NewFile { parent, .. } => into_server(parent),
    }
}

/// The folders `op` would copy or move into themselves, or into a folder inside them, as
/// failures. With any, none of it is done: the same is no drop target at all (`dnd.rs`), and the
/// copy engine would only find out after the items before it are done.
fn into_itself(op: &FileOp) -> Vec<ItemFailure> {
    let (FileOp::Copy { sources, dest } | FileOp::Move { sources, dest }) = op else {
        return Vec::new();
    };
    sources
        .iter()
        .filter(|source| arke_core::path::is_within(dest, source))
        .map(|source| {
            ItemFailure::new(
                source.clone(),
                arke_core::failure::FailReason::Other,
                t!("fail.into_itself").into_owned(),
            )
        })
        .collect()
}

/// How a job ended: result, how to undo what completed, whether the external copy program took
/// it over, for a copy or move the names its items landed under in the destination (Keep both
/// gives some new ones) when known, and the items that failed and can run again.
type JobOutcome = (
    Result<OpOutcome, ShellError>,
    Option<Undo>,
    bool,
    Option<Vec<Arc<str>>>,
    Option<Box<Reruns>>,
);

/// The items of a copy or move that failed for something the user can agree to, placed where they
/// were going, so that nothing that arrived is done again.
#[derive(Default)]
struct Reruns {
    /// Those whose properties the destination can't keep, to run again without them
    /// ([`lossy_rerun`]).
    lossy: Option<SettledOp>,
    /// Those refused for lack of permission, to run again as administrator ([`denied_rerun`]).
    denied: Option<SettledOp>,
}

impl Reruns {
    /// What of `settled` can run again after its items in `failed` failed, if anything.
    fn of(settled: &SettledOp, failed: &[ItemFailure]) -> Option<Box<Self>> {
        let reruns = Self {
            lossy: lossy_rerun(settled, failed),
            denied: denied_rerun(settled, failed),
        };
        (reruns.lossy.is_some() || reruns.denied.is_some()).then(|| Box::new(reruns))
    }
}

/// How the names of a copy or move run as administrator are settled.
pub(crate) enum Names {
    /// The user is asked about those taken, but not again about the ones answered here, from
    /// before the operation was refused.
    Ask(super::Answers),
    /// They are: each item goes where it was going ([`denied_rerun`]).
    Placed(Box<SettledOp>),
}

/// The names the top-level items of a settled copy or move land under in its destination: their
/// own, a Keep both name, or for a folder that merged, the folder's. A copy beside itself is
/// named by the system: known once it is among `created`, what the copy reported making.
fn landed(settled: &SettledOp, created: &[PathBuf]) -> Vec<Arc<str>> {
    use arke_core::path::key as path_key;
    let (FileOp::Copy { sources, dest } | FileOp::Move { sources, dest }) = &settled.op else {
        return Vec::new();
    };
    let home = path_key(dest);
    let tops: std::collections::HashMap<String, &Landing> = settled
        .items
        .iter()
        .filter(|item| path_key(&item.folder) == home)
        .map(|item| (path_key(&item.source), &item.landing))
        .collect();
    let name_of = |path: &Path| {
        path.file_name()
            .map(|n| Arc::<str>::from(n.to_string_lossy().as_ref()))
    };
    let beside: std::collections::HashMap<String, Arc<str>> =
        if tops.values().any(|l| **l == Landing::Duplicate) {
            settled_copies(settled, created)
                .into_iter()
                .filter_map(|(source, copy)| Some((path_key(&source), name_of(&copy?)?)))
                .collect()
        } else {
            std::collections::HashMap::new()
        };
    sources
        .iter()
        .filter_map(|source| match tops.get(&path_key(source)) {
            Some(Landing::Renamed(name)) => Some(Arc::from(name.as_str())),
            Some(Landing::Duplicate) => beside.get(&path_key(source)).cloned(),
            _ => name_of(source),
        })
        .collect()
}

/// Which copy belongs to which source in a settled copy: each item's own target, and for the
/// copies beside themselves, which the system named, the copies it reported making that are
/// nobody else's ([`pair_copies`]).
fn settled_copies(settled: &SettledOp, created: &[PathBuf]) -> Vec<(PathBuf, Option<PathBuf>)> {
    use arke_core::path::key as path_key;
    let FileOp::Copy { dest, .. } = &settled.op else {
        return Vec::new();
    };
    let known: HashSet<String> = settled
        .items
        .iter()
        .filter_map(|item| item.target().map(|t| path_key(&t)))
        .collect();
    let others: Vec<PathBuf> = created
        .iter()
        .filter(|c| !known.contains(&path_key(c)))
        .cloned()
        .collect();
    let beside: Vec<PathBuf> = settled
        .items
        .iter()
        .filter(|item| item.landing == Landing::Duplicate)
        .map(|item| item.source.clone())
        .collect();
    let mut named = pair_copies(&beside, dest, &others).into_iter();
    settled
        .items
        .iter()
        .map(|item| match item.target() {
            Some(target) => (item.source.clone(), Some(target)),
            None => named.next().unwrap_or_else(|| (item.source.clone(), None)),
        })
        .collect()
}

/// How a rename asked for outside a pane ended ([`JobEnv::rename`]).
pub(crate) struct RenameEnd {
    pub(crate) result: Result<OpOutcome, ShellError>,
    pub(crate) undo: Option<Undo>,
    /// The system's permission prompt was answered no: nothing ran.
    pub(crate) refused: bool,
}

impl JobEnv {
    /// For a rename asked for outside a pane, in the Properties window: one settles no names with
    /// the user, and neither waits for the drive nor goes to another program.
    pub(crate) fn outside_pane(
        services: &super::Services,
        owner: Option<WindowRef>,
        cx: &App,
    ) -> Self {
        let (asks, _) = flume::unbounded();
        Self {
            shell: Arc::clone(&services.shell),
            fs: Arc::clone(&services.fs),
            asks,
            owner,
            serialize: false,
            verify: false,
            external_copy: None,
            merged: None,
            tags: crate::tags::Follower::of(cx),
        }
    }

    /// Tells the pane it runs for. Background thread.
    pub(super) fn tell(&self, event: AppEvent) {
        let _ = self.asks.send(event);
    }

    /// Runs the rename `op` as the list runs its own, or as administrator (#586). Background
    /// thread.
    pub(crate) fn rename(&self, op: &FileOp, as_admin: bool) -> RenameEnd {
        let progress = Arc::new(OpProgress::default());
        let (result, undo) = if as_admin {
            let names = Names::Ask(Vec::new());
            (self.run_elevated(op, &progress, &names).0, None)
        } else {
            let (result, undo, ..) = self.run(op, &progress);
            (result, undo)
        };
        let refused = progress.refused.load(std::sync::atomic::Ordering::Relaxed);
        RenameEnd {
            result,
            undo,
            refused,
        }
    }

    /// Waits for this job's turn in the queue (see `op_queue.rs` for who waits for whom); `Err`
    /// if cancelled while waiting. `sources`: what a copy or move reads, measured only if it would
    /// wait. Background thread.
    fn turn(
        &self,
        claim: crate::op_queue::Claim,
        sources: &[PathBuf],
        progress: &OpProgress,
    ) -> Result<crate::op_queue::Turn<'static>, OpOutcome> {
        let fs = &*self.fs;
        crate::op_queue::enter(claim, self.serialize, progress, || {
            crate::op_queue::transfer_is_small(fs, sources)
        })
        .ok_or(OpOutcome::Cancelled)
    }

    /// [`Self::turn`] for `op`, on the drives of its paths.
    fn op_turn(
        &self,
        op: &FileOp,
        progress: &OpProgress,
    ) -> Result<crate::op_queue::Turn<'static>, OpOutcome> {
        let drives = self.drives(&op_paths(op));
        let sources: &[PathBuf] = match op {
            FileOp::Copy { sources, .. } | FileOp::Move { sources, .. } => sources,
            _ => &[],
        };
        self.turn(crate::op_queue::Claim::of_op(op, drives), sources, progress)
    }

    /// The physical drives `paths` are on ([`crate::op_queue::drive_keys`]).
    fn drives(&self, paths: &[PathBuf]) -> Vec<String> {
        crate::op_queue::drive_keys(&*self.shell, paths.iter().map(PathBuf::as_path))
    }

    /// Runs an operation: hands copies and moves to the external copy program when set, otherwise
    /// waits for its turn on the drive (listed jobs only), runs it, and verifies copies when set.
    /// Background thread.
    fn run(&self, op: &FileOp, progress: &Arc<OpProgress>) -> JobOutcome {
        // A panic in the copy engine wrapper must still end the job (op center, toast, counters)
        // instead of leaving it running forever.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.run_job(op, progress)))
            .unwrap_or_else(|_| (Err(job_crashed()), None, false, None, None))
    }

    /// A paste of files the clipboard lists that aren't there (#678): the clipboard's data object
    /// itself goes to the copy engine, which is what makes a virtual machine's tools bring them
    /// over. In the destination drive's turn, like any copy. Background thread with OLE
    /// (`clipboard_thread`).
    fn run_clipboard_object(
        &self,
        dest: &Path,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        let _turn = match self.turn_into(dest, progress) {
            Ok(turn) => turn,
            Err(outcome) => return (Ok(outcome), None),
        };
        crate::platform::sys::paste_clipboard_object(dest, self.owner, progress)
    }

    /// Waits for the turn of a transfer into `dest` whose size is unknown until the files come: a
    /// large one. Background thread.
    fn turn_into(
        &self,
        dest: &Path,
        progress: &Arc<OpProgress>,
    ) -> Result<crate::op_queue::Turn<'static>, OpOutcome> {
        let claim = crate::op_queue::Claim::new(
            self.drives(&[dest.to_path_buf()]),
            std::iter::once(dest),
            crate::op_queue::Load::Heavy,
        );
        self.turn(claim, &[], progress)
    }

    /// Settles the name conflicts of a copy or move with the user before it runs (see
    /// `conflicts.rs`), as `earlier` answered them when they are the same: `Err` with how the job
    /// ends when it was cancelled or nothing is left to do. A folder whose items this moves into
    /// another ([`Self::merged`]) goes with them, if nothing is left in it then. Background
    /// thread.
    fn settle(
        &self,
        op: &FileOp,
        progress: &Arc<OpProgress>,
        earlier: &[(super::conflicts::Conflict, super::conflicts::Choice)],
    ) -> Result<SettledOp, OpOutcome> {
        let settled =
            super::conflicts::settle_with_user(op, &*self.fs, progress, &self.asks, earlier)?;
        let Some(folder) = &self.merged else {
            return settled.ok_or(OpOutcome::Done);
        };
        // An empty one has nothing to move, and still goes.
        let mut settled = match settled {
            Some(settled) => settled,
            None if matches!(op, FileOp::Move { sources, .. } if sources.is_empty()) => {
                SettledOp::plain(op.clone())
            }
            None => return Err(OpOutcome::Done),
        };
        // Last: the folders emptied inside it go first.
        settled.emptied.push(folder.clone());
        Ok(settled)
    }

    fn run_job(&self, op: &FileOp, progress: &Arc<OpProgress>) -> JobOutcome {
        if changes_share_list(op) {
            let refused = std::io::Error::other(t!("error.share_list").into_owned());
            return (Err(refused.into()), None, false, None, None);
        }
        let failed = into_itself(op);
        if !failed.is_empty() {
            return (Err(ShellError::Items { failed }), None, false, None, None);
        }
        // Before anything is asked or waited for: only zips can be changed.
        if let Some(barred) = crate::remote_shell::barred(op) {
            return (Err(barred), None, false, None, None);
        }
        // Nor on a device that doesn't allow it (#737).
        if let Some(refused) = self.shell.refuses(op) {
            return (Err(refused), None, false, None, None);
        }
        let paths = op_paths(op);
        // Servers (SFTP, WebDAV) are Arke's own: the external copy program and verify-after-copy
        // only see local and network-share paths.
        let remote = paths.iter().any(|p| off_disk(p));
        if let Some(program) = &self.external_copy
            && !remote
            && program.takes(op)
        {
            match program.hand_off(&*self.shell, op) {
                Ok(()) => return (Ok(OpOutcome::Done), None, true, None, None),
                Err(err) => log::warn!(
                    "the external copy program ({}) did not start, copying in Arke: {err}",
                    program.program.display()
                ),
            }
        }
        let turn = if op.listed() {
            match self.op_turn(op, progress) {
                Ok(turn) => Some(turn),
                Err(outcome) => return (Ok(outcome), None, false, None, None),
            }
        } else {
            None
        };
        if !matches!(op, FileOp::Copy { .. } | FileOp::Move { .. }) {
            let (result, undo) = self.run_in_place(op, progress);
            return (result, undo, false, None, None);
        }
        // Once its turn has come, so what it reads is what the destination holds when it runs.
        let settled = match self.settle(op, progress, &[]) {
            Ok(settled) => settled,
            // Nothing is left to do (everything skipped): nothing landed.
            Err(OpOutcome::Done) => {
                return (Ok(OpOutcome::Done), None, false, Some(Vec::new()), None);
            }
            Err(outcome) => return (Ok(outcome), None, false, None, None),
        };
        if let Some(turn) = &turn {
            turn.makes(&settled);
        }
        let (result, undo) = self.shell.file_op_settled(&settled, self.owner, progress);
        self.tell_tags(&settled, &result, undo.as_ref());
        let result = self.verified(&settled, remote, result, undo.as_ref(), progress);
        // Looked into only when items failed: nothing more to do otherwise.
        let reruns = match &result {
            Err(ShellError::Items { failed }) => Reruns::of(&settled, failed),
            _ => None,
        };
        let created = match &undo {
            Some(Undo::Remove(created)) => created.as_slice(),
            _ => &[],
        };
        let names = landed(&settled, created);
        (result, undo, false, Some(names), reruns)
    }

    /// Runs an operation that is neither a copy nor a move. Of a rename, the folders a running
    /// copy or move is still putting items into are left out and reported as still in use
    /// ([`crate::op_queue::is_being_filled`]). Background thread.
    fn run_in_place(
        &self,
        op: &FileOp,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        let renamed: Vec<&PathBuf> = match op {
            FileOp::Rename { path, .. } => vec![path],
            FileOp::RenameMany { items } => items.iter().map(|(path, _)| path).collect(),
            _ => Vec::new(),
        };
        if renamed.is_empty() && matches!(op, FileOp::RenameMany { .. }) {
            // Every item turned out to have its name already.
            return (Ok(OpOutcome::Done), None);
        }
        let busy: Vec<PathBuf> = renamed
            .into_iter()
            .filter(|path| crate::op_queue::is_being_filled(&*self.fs, path))
            .cloned()
            .collect();
        if busy.is_empty() {
            return self.in_place_now(op, progress);
        }
        log::info!("not renamed, still being copied into: {busy:?}");
        let rest: Vec<(PathBuf, String)> = match op {
            FileOp::RenameMany { items } => items
                .iter()
                .filter(|(path, _)| !busy.contains(path))
                .cloned()
                .collect(),
            _ => Vec::new(),
        };
        let (result, undo) = if rest.is_empty() {
            (Ok(OpOutcome::Done), None)
        } else {
            self.in_place_now(&FileOp::RenameMany { items: rest }, progress)
        };
        let mut failed: Vec<ItemFailure> = busy.into_iter().map(still_busy).collect();
        let result = match result {
            Ok(OpOutcome::Done) => Err(ShellError::Items { failed }),
            Err(ShellError::Items { failed: others }) => {
                failed.extend(others);
                Err(ShellError::Items { failed })
            }
            other => other,
        };
        (result, undo)
    }

    /// Runs `op`, neither a copy nor a move. Background thread.
    fn in_place_now(
        &self,
        op: &FileOp,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        let (result, undo) = self.shell.file_op_tracked(op, self.owner, progress);
        self.tell_tags(&SettledOp::plain(op.clone()), &result, undo.as_ref());
        (result, undo)
    }

    /// The items' tags follow what `op` did to them.
    fn tell_tags(
        &self,
        op: &SettledOp,
        result: &Result<OpOutcome, ShellError>,
        undo: Option<&Undo>,
    ) {
        let copies = |created: &[PathBuf]| settled_copies(op, created);
        self.tags.done(op, result, undo, copies);
    }

    /// `result` of a settled copy, with the copies read back and compared with their sources
    /// when "Verify after copy" is on: what differs is the result. Background thread.
    fn verified(
        &self,
        settled: &SettledOp,
        remote: bool,
        result: Result<OpOutcome, ShellError>,
        undo: Option<&Undo>,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        if self.verify
            && !remote
            && matches!(settled.op, FileOp::Copy { .. })
            && matches!(result, Ok(OpOutcome::Done))
            && let Some(Undo::Remove(created)) = undo
            && let Err(failed) = verify_copies(settled_copies(settled, created), progress)
        {
            return Err(failed);
        }
        result
    }

    /// Runs a copy or move settled before (items kept back and run again as the user agreed,
    /// [`lossy_rerun`]) after waiting for its turn on the drives it touches. Background thread.
    fn run_settled(
        &self,
        settled: &SettledOp,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let turn = match self.op_turn(&settled.op, progress) {
                Ok(turn) => turn,
                Err(outcome) => return (Ok(outcome), None),
            };
            turn.makes(settled);
            let remote = op_paths(&settled.op).iter().any(|p| off_disk(p));
            let (result, undo) = self.shell.file_op_settled(settled, self.owner, progress);
            self.tell_tags(settled, &result, undo.as_ref());
            let result = self.verified(settled, remote, result, undo.as_ref(), progress);
            (result, undo)
        }))
        .unwrap_or_else(|_| (Err(job_crashed()), None))
    }

    /// Runs an operation as administrator after waiting for its turn on the drives it touches;
    /// a copy or move settles its name conflicts with the user first, as `names` says. Also
    /// returns, for a copy or move, the names its items landed under. Background thread.
    pub(super) fn run_elevated(
        &self,
        op: &FileOp,
        progress: &Arc<OpProgress>,
        names: &Names,
    ) -> (Result<OpOutcome, ShellError>, Option<Vec<Arc<str>>>) {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let turn = match self.op_turn(op, progress) {
                Ok(turn) => turn,
                Err(outcome) => return (Ok(outcome), None),
            };
            let settled = match names {
                Names::Placed(settled) => {
                    remove_empty_starts(settled);
                    (**settled).clone()
                }
                Names::Ask(earlier) if matches!(op, FileOp::Copy { .. } | FileOp::Move { .. }) => {
                    match self.settle(op, progress, earlier) {
                        Ok(settled) => settled,
                        Err(outcome) => return (Ok(outcome), None),
                    }
                }
                Names::Ask(_) => SettledOp::plain(op.clone()),
            };
            turn.makes(&settled);
            let result = self.shell.file_op_elevated(&settled, self.owner, progress);
            self.tell_tags(&settled, &result, None);
            (result, Some(landed(&settled, &[])))
        }))
        .unwrap_or_else(|_| (Err(job_crashed()), None))
    }

    /// Moves what a job made in a folder of its own into where it is for, as the user, with the
    /// names taken there asked about as for any move (#1818). Background thread.
    pub(super) fn move_in(
        &self,
        op: &FileOp,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let settled = match self.settle(op, progress, &[]) {
                Ok(settled) => settled,
                Err(outcome) => return Ok(outcome),
            };
            let (result, undo) = self.shell.file_op_settled(&settled, self.owner, progress);
            self.tell_tags(&settled, &result, undo.as_ref());
            result
        }))
        .unwrap_or_else(|_| Err(job_crashed()))
    }

    /// Takes away the folder "Move to new folder" made, after an undo took the items out of it:
    /// only while it is empty. Background thread.
    fn unmake_folder(&self, folder: &Path) -> Result<(), ShellError> {
        if !in_archive(folder) {
            return std::fs::remove_dir(folder).map_err(ShellError::from);
        }
        // The archive is as it was with the folder just made, or this is refused.
        let made = Undo::Remove(vec![folder.to_path_buf()]);
        self.shell.undo(&made, self.owner).map(drop)
    }

    /// Makes the folder [`Self::unmake_folder`] took away. Background thread.
    fn make_folder_again(&self, folder: &Path) {
        if !in_archive(folder) {
            let _ = std::fs::create_dir(folder);
            return;
        }
        let (Some(parent), Some(name)) = (folder.parent(), folder.file_name()) else {
            return;
        };
        let op = FileOp::NewFolder {
            parent: parent.to_path_buf(),
            name: name.to_string_lossy().into_owned(),
        };
        if let Err(e) = self.shell.file_op_undoable(&op, self.owner).0 {
            log::info!("redo: {} isn't made again: {e}", folder.display());
        }
    }

    /// Runs an undo after waiting for its turn on the drives it touches. Background thread.
    fn undo(&self, undo: &Undo, progress: &Arc<OpProgress>) -> Result<OpOutcome, ShellError> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let drives = self.drives(&crate::op_queue::undo_paths(undo));
            // Items going back to another volume are copied there: measured like a copy.
            let sources: Vec<PathBuf> = match undo {
                Undo::PutBack(items) => items.iter().map(|i| PathBuf::from(&i.now)).collect(),
                Undo::Remove(_) => Vec::new(),
            };
            let claim = crate::op_queue::Claim::of_undo(undo, drives);
            let _turn = match self.turn(claim, &sources, progress) {
                Ok(turn) => turn,
                Err(outcome) => return Ok(outcome),
            };
            let result = self.shell.undo_tracked(undo, self.owner, progress);
            self.tags.undone(undo, &result);
            result
        }))
        .unwrap_or_else(|_| Err(job_crashed()))
    }
}

/// Writes virtual files to a folder of Arke's own, then moves them into `dest`: what a drop and
/// a paste of virtual files (#206, #221) share. Background thread with COM.
/// Pastes the virtual files on the clipboard (a Remote Desktop copy, an Outlook attachment), saved
/// into `dest` like a drop (#221); `verb` becomes the copy's when there are some.
fn paste_virtual(
    shell: &dyn crate::shell::Shell,
    dest: PathBuf,
    env: &JobEnv,
    progress: &Arc<OpProgress>,
    follow: &mut OpFollowUp,
    verb: &mut &'static str,
) -> Result<OpOutcome, ShellError> {
    // The clipboard's data object may be a proxy to the program that copied the files, so OLE
    // stays up on this thread until they are written.
    let _ole = crate::platform::sys::clipboard_thread();
    // The program that copied them may describe them and hand over their contents only as
    // slowly as it fetches them from another computer: Cancel reaches it meanwhile (#1705).
    // Dropped before OLE is.
    let read = {
        let _calls = crate::platform::sys::cancel_source_calls(progress);
        shell.clipboard_virtual_files()
    };
    match read {
        // Whatever the cancelled calls left is let go of.
        _ if progress.cancel.load(std::sync::atomic::Ordering::Relaxed) => Ok(OpOutcome::Cancelled),
        Err(e) => Err(e),
        Ok(None) => Err(ShellError::ClipboardEmpty),
        Ok(Some(drop)) => {
            *verb = "op.copy";
            follow.subject = drop.subject();
            if !off_disk(&dest) && drop.goes_straight_in(&dest) {
                return write_virtual_into(drop, &dest, env, progress, follow);
            }
            stage_and_move_virtual(drop, dest, env, progress, follow)
        }
    }
}

/// Writes pasted virtual files straight into `dest`, whose program may look for where the paste
/// makes them ([`crate::platform::VirtualDrop::goes_straight_in`], #1705). What is written stays
/// when the paste is cancelled, as File Explorer leaves it: that program may have put files of
/// its own there. Undone like a copy.
fn write_virtual_into(
    mut drop: crate::platform::VirtualDrop,
    dest: &Path,
    env: &JobEnv,
    progress: &Arc<OpProgress>,
    follow: &mut OpFollowUp,
) -> Result<OpOutcome, ShellError> {
    let _turn = match env.turn_into(dest, progress) {
        Ok(turn) => turn,
        Err(outcome) => return Ok(outcome),
    };
    log::info!("paste: no sizes described; written straight into the folder");
    let feedback = drop.feedback();
    let written = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop.extract_into(dest, progress)
    }))
    .map_err(|_panic| job_crashed())?;
    if !written.top.is_empty() {
        let names = written.top.iter().filter_map(|p| p.file_name());
        follow.arrive = Some((
            dest.to_path_buf(),
            names
                .map(|n| Arc::from(n.to_string_lossy().as_ref()))
                .collect(),
        ));
        follow.undo = Some(Undo::Remove(written.top));
    }
    if written.cancelled {
        return Ok(OpOutcome::Cancelled);
    }
    if let Some(failed) = written.failed {
        return Err(failed.into());
    }
    if let Some(feedback) = feedback {
        feedback.copied();
    }
    Ok(OpOutcome::Done)
}

fn stage_and_move_virtual(
    drop: crate::platform::VirtualDrop,
    dest: PathBuf,
    env: &JobEnv,
    progress: &Arc<OpProgress>,
    follow: &mut OpFollowUp,
) -> Result<OpOutcome, ShellError> {
    match super::new_drop_folder() {
        Err(e) => Err(e.into()),
        Ok(stage) => {
            let result = move_virtual_drop(drop, &stage, dest, env, progress, follow);
            // What the move left (skipped in a conflict, or cancelled) goes too, unless
            // the external copy program still has to move it.
            if !follow.handed_off {
                let _ = std::fs::remove_dir_all(&stage);
            }
            result
        }
    }
}

/// Writes a drop of virtual files into `stage`, then moves what was written into `dest`.
/// Background thread with COM.
fn move_virtual_drop(
    mut drop: crate::platform::VirtualDrop,
    stage: &Path,
    dest: PathBuf,
    env: &JobEnv,
    progress: &Arc<OpProgress>,
    follow: &mut OpFollowUp,
) -> Result<OpOutcome, ShellError> {
    use std::sync::atomic::Ordering;
    // Told once the items are where they were going, as File Explorer tells it (#1705).
    let feedback = drop.feedback();
    let extracted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop.extract(stage, progress)
    }))
    .map_err(|_panic| job_crashed())?;
    if extracted.cancelled {
        return Ok(OpOutcome::Cancelled);
    }
    if extracted.top.is_empty() {
        return extracted
            .failed
            .map_or(Ok(OpOutcome::Done), |e| Err(ShellError::from(e)));
    }
    follow.arrive = Some((
        dest.clone(),
        extracted
            .top
            .iter()
            .filter_map(|p| p.file_name())
            .map(|n| Arc::from(n.to_string_lossy().as_ref()))
            .collect(),
    ));
    // The move reports its own progress. The items are counted once, as the drop wrote them:
    // the move of what was written counts them again (#456).
    progress.reset_work();
    let written = progress.done.swap(0, Ordering::Relaxed);
    let op = FileOp::Move {
        sources: extracted.top,
        dest,
    };
    // On a thread of its own: a drop runs here with multithreaded COM (to read the other
    // program's data), but the copy engine of a move to another drive needs a single-threaded
    // one, and a thread can't change (#461).
    let ran = crate::platform::sys::run_on_file_op_thread(|| env.run(&op, progress));
    // What failed for properties the destination can't keep is reported, not run again: the
    // folder it was written to goes once this is over.
    let (result, undo, handed_off, landed, _) =
        ran.unwrap_or_else(|err| (Err(err.into()), None, false, None, None));
    if matches!(result, Ok(OpOutcome::Done)) {
        progress.done.store(written, Ordering::Relaxed);
        if extracted.failed.is_none()
            && let Some(feedback) = feedback
        {
            feedback.copied();
        }
    }
    if let (Some(names), Some((_, arrive))) = (landed, follow.arrive.as_mut()) {
        *arrive = names;
    }
    follow.handed_off = handed_off;
    // Undone like a copy: what arrived is removed (to the Recycle Bin), not put back in the
    // temp folder.
    follow.undo = undo.map(|undo| match undo {
        Undo::PutBack(items) => Undo::Remove(
            items
                .into_iter()
                .map(|item| PathBuf::from(item.now))
                .collect(),
        ),
        removed @ Undo::Remove(_) => removed,
    });
    match (result, extracted.failed) {
        (Ok(OpOutcome::Done), Some(failed)) => Err(failed.into()),
        (result, _) => result,
    }
}

/// The failure of an item something is still at work on: it can be tried again in a moment.
pub(crate) fn still_busy(path: PathBuf) -> ItemFailure {
    ItemFailure::new(
        path,
        arke_core::failure::FailReason::StillBusy,
        String::new(),
    )
}

/// The error a job reports when its thread panicked (logged by the panic hook).
fn job_crashed() -> ShellError {
    std::io::Error::other(t!("ops.crashed").into_owned()).into()
}

/// What to try again after `op` failed on some items: the same operation on the selected items
/// that failed (a folder when something inside it failed). `None` when retrying can't help: the
/// name or the drive is the problem, not a program or a moment.
pub(crate) fn retry_of(op: &FileOp, error: &ShellError) -> Option<FileOp> {
    use arke_core::failure::FailReason;
    let ShellError::Items { failed } = error else {
        return None;
    };
    let FileOp::Delete { paths, recycle } = op else {
        return None;
    };
    let again: Vec<PathBuf> = failed
        .iter()
        .filter(|f| {
            !matches!(
                f.reason,
                FailReason::BadName
                    | FailReason::BadNameInside
                    | FailReason::NoRecycleBin
                    | FailReason::TooBigForBin
                    | FailReason::PathTooLong
                    | FailReason::NameTooLong
                    | FailReason::Gone
            )
        })
        .map(|f| f.path.clone())
        .collect();
    let paths = arke_core::failure::retry_targets(paths, &again);
    (!paths.is_empty()).then_some(FileOp::Delete {
        paths,
        recycle: *recycle,
    })
}

/// Why a recycle kept `failure`'s item back for Arke to ask about deleting it permanently, if it
/// did: too big for the Recycle Bin, or no Recycle Bin takes it, where that is known only once it is
/// tried (`Shell::has_recycle_bin` tells Windows drives without one apart before): no usable trash
/// on its file system, or a sync client that lets nothing out of its folder, as a phone's (#2143).
fn kept_from_bin(failure: &crate::shell::ItemFailure) -> Option<super::confirm::NoBinWhy> {
    use arke_core::failure::FailReason;
    match failure.reason {
        FailReason::TooBigForBin => Some(super::confirm::NoBinWhy::TooBig),
        FailReason::NoRecycleBin => Some(super::confirm::NoBinWhy::NoBin),
        _ => None,
    }
}

/// Whether `failure` is one of the items `rerun` runs again, or inside one of them.
fn reruns(rerun: &SettledOp, failure: &crate::shell::ItemFailure) -> bool {
    failure.reason == arke_core::failure::FailReason::PropertiesLost
        && rerun.items.iter().any(|item| {
            arke_core::path::is_within(&arke_core::path::unverbatim(&failure.path), &item.source)
        })
}

/// The items of the settled copy or move `settled` that failed only because the destination can't
/// keep some of their properties ([`FailReason::PropertiesLost`]: alternate data streams or
/// extended attributes on an exFAT drive, #613), placed where they were going, to run again
/// without those properties once the user agrees. The engine left them out, so nothing of them
/// is at the destination. An item the operation was handed goes as it was placed; one inside a
/// folder it copied or moved goes into that folder's copy, at the same place. A move removes the
/// source folders this leaves empty. `None` when no item failed that way or none can be placed
/// (inside a copy beside itself, which the system named).
///
/// [`FailReason::PropertiesLost`]: arke_core::failure::FailReason::PropertiesLost
pub(crate) fn lossy_rerun(
    settled: &SettledOp,
    failed: &[crate::shell::ItemFailure],
) -> Option<SettledOp> {
    use arke_core::failure::FailReason;
    let lost: Vec<PathBuf> = failed
        .iter()
        .filter(|f| f.reason == FailReason::PropertiesLost)
        .map(|f| arke_core::path::unverbatim(&f.path))
        .collect();
    Some(SettledOp {
        drop_properties: true,
        ..rerun_of(settled, &lost)?
    })
}

/// The items of the settled copy or move `settled` refused for lack of permission, to run again as
/// administrator once the user agrees, when some of them are inside a folder the operation was
/// handed: an unreadable folder deep in the one being copied, say (#2698). Only they run, each
/// where it was going, as in [`lossy_rerun`]; what arrived is not done again. `None` when only
/// items the operation was handed were refused: those run as they were asked for
/// ([`super::elevate::elevation_of`]).
pub(crate) fn denied_rerun(settled: &SettledOp, failed: &[ItemFailure]) -> Option<SettledOp> {
    use arke_core::failure::FailReason;
    use arke_core::path::key as path_key;
    let (FileOp::Copy { sources, .. } | FileOp::Move { sources, .. }) = &settled.op else {
        return None;
    };
    let denied: Vec<PathBuf> = failed
        .iter()
        .filter(|f| f.reason == FailReason::AccessDenied)
        .map(|f| source_of(settled, &arke_core::path::unverbatim(&f.path)))
        .collect();
    let rerun = rerun_of(settled, &denied)?;
    let handed: HashSet<String> = sources.iter().map(|s| path_key(s)).collect();
    rerun
        .items
        .iter()
        .any(|item| !handed.contains(&path_key(&item.source)))
        .then_some(rerun)
}

/// The item of the settled copy or move `settled` that the failure of `path` is about: `path`
/// itself, or the item that was going there, or the one of that name when the engine gave no more.
fn source_of(settled: &SettledOp, path: &Path) -> PathBuf {
    use arke_core::path::is_within;
    let items = &settled.items;
    if items.iter().any(|item| is_within(path, &item.source)) {
        return path.to_path_buf();
    }
    if path.parent().is_none_or(|p| p.as_os_str().is_empty()) {
        let named = |item: &&Placed| {
            item.source
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(path.as_os_str()))
        };
        return items
            .iter()
            .find(named)
            .map_or_else(|| path.to_path_buf(), |item| item.source.clone());
    }
    items
        .iter()
        .find_map(|item| {
            let target = item.target().filter(|target| is_within(path, target))?;
            // Component by component: joining an empty path would end it in a separator.
            let inside = path.components().skip(target.components().count());
            Some(inside.fold(item.source.clone(), |at, part| at.join(part)))
        })
        .unwrap_or_else(|| path.to_path_buf())
}

/// Takes away the empty folders at the places the items of `settled` go to under their own names.
/// Those names were free, so the first run made them, for folders it then couldn't read. Only empty
/// ones go, and never what a link points at. Background thread.
fn remove_empty_starts(settled: &SettledOp) {
    let targets = settled
        .items
        .iter()
        .filter(|item| item.landing == Landing::Free)
        .filter_map(Placed::target);
    for target in targets.filter(|target| !off_disk(target)) {
        if std::fs::symlink_metadata(&target).is_ok_and(|found| found.is_dir()) {
            // Refused when anything is in it, or without permission: the run then reports the name
            // as taken.
            let _ = std::fs::remove_dir(&target);
        }
    }
}

/// The items `lost` of the settled copy or move `settled`, placed where they were going: one the
/// operation was handed as it was placed, one inside a folder it copied or moved in that folder's
/// copy, at the same place. `None` when there are none, or none can be placed.
fn rerun_of(settled: &SettledOp, lost: &[PathBuf]) -> Option<SettledOp> {
    use arke_core::path::{is_within, key as path_key};
    let (FileOp::Copy { dest, .. } | FileOp::Move { dest, .. }) = &settled.op else {
        return None;
    };
    let is_move = settled.is_move();
    let mut items: Vec<Placed> = Vec::new();
    let mut emptied: Vec<PathBuf> = Vec::new();
    let mut placed_keys = HashSet::new();
    for path in lost {
        let key = path_key(path);
        // Reported twice, or inside another item that runs again (which brings it along).
        if !placed_keys.insert(key.clone())
            || lost
                .iter()
                .any(|other| path_key(other) != key && is_within(path, other))
        {
            continue;
        }
        let placed = if let Some(item) = settled
            .items
            .iter()
            .find(|item| path_key(&item.source) == key)
        {
            item.clone()
        } else {
            let Some(item) = settled
                .items
                .iter()
                .find(|item| is_within(path, &item.source))
            else {
                continue;
            };
            let Some(target) = item.target() else {
                continue;
            };
            let depth = item.source.components().count();
            let rel: PathBuf = path.components().skip(depth).collect();
            let Some(folder) = target.join(rel).parent().map(Path::to_path_buf) else {
                continue;
            };
            if is_move {
                // The folders it leaves behind, up to the one the operation was handed.
                emptied.extend(
                    path.ancestors()
                        .skip(1)
                        .take_while(|dir| is_within(dir, &item.source))
                        .map(Path::to_path_buf),
                );
            }
            Placed {
                source: path.clone(),
                folder,
                landing: Landing::Free,
            }
        };
        if is_move {
            // Folders whose items were moved one by one, which still hold this one.
            emptied.extend(
                settled
                    .emptied
                    .iter()
                    .filter(|dir| is_within(path, dir))
                    .cloned(),
            );
        }
        items.push(placed);
    }
    if items.is_empty() {
        return None;
    }
    // Deepest first, each once.
    emptied.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    let mut seen = HashSet::new();
    emptied.retain(|dir| seen.insert(path_key(dir)));
    let sources: Vec<PathBuf> = items.iter().map(|item| item.source.clone()).collect();
    let dest = dest.clone();
    let op = if is_move {
        FileOp::Move { sources, dest }
    } else {
        FileOp::Copy { sources, dest }
    };
    Some(SettledOp {
        op,
        items,
        replaced: settled.replaced.clone(),
        emptied,
        drop_properties: false,
    })
}

/// Items of a copy or move kept back because the destination can't keep some of their
/// properties, waiting to be asked about (the dialog needs a Window; asked during render, once
/// no other dialog is open).
pub(crate) struct PropertiesAsk {
    /// What runs again without those properties if the user agrees ([`lossy_rerun`]).
    pub(crate) rerun: SettledOp,
    /// Their failures, named by a notice if the user skips them.
    pub(crate) failed: Vec<crate::shell::ItemFailure>,
    /// The folder the operation's follow-up applies to.
    dest: Option<PathBuf>,
}

/// How long after an operation of Arke's own changed the folder shown its watch has to report it
/// before the folder is listed again ([`Explorer::expect_change_notice`]).
const CHANGE_NOTICE_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

impl Explorer {
    /// An operation of Arke's own changed the folder shown: unless the list changes within
    /// [`CHANGE_NOTICE_WAIT`] (its watch told of the change), the folder is listed again. On one
    /// PC the watch told of nothing, and what Arke had just made only showed after F5 (#1130).
    /// Where the watch works the list has changed by then, and nothing more is done.
    fn expect_change_notice(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.model.as_ref() else {
            return;
        };
        let (generation, version) = (model.generation, model.version);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHANGE_NOTICE_WAIT).await;
            let _ = this.update(cx, |this, cx| {
                let Some(model) = this.model.as_ref() else {
                    return;
                };
                if model.generation == generation && model.version == version {
                    log::info!(
                        "no change notice for {} after an operation there: listing it again",
                        model.path.display()
                    );
                    this.reload(cx);
                }
            });
        })
        .detach();
    }
}

/// Folders whose changes never reach the watcher: SFTP/WebDAV servers and WSL's 9P share. After
/// an operation of Arke's own the list is read again (local disks and SMB deliver events, and so
/// does the folder an archive file is in).
fn sends_no_changes(path: &Path) -> bool {
    arke_core::remote::is_remote(path) || arke_core::net::is_wsl(&holding_file(path))
}

/// Top-level paths an operation removed from where they were: deleted or moved away, minus those
/// that failed (or hold something that failed). Search results drop these.
pub(crate) fn removed_paths(op: &FileOp, result: &Result<OpOutcome, ShellError>) -> Vec<PathBuf> {
    let (FileOp::Delete { paths, .. } | FileOp::Move { sources: paths, .. }) = op else {
        return Vec::new();
    };
    match result {
        Ok(OpOutcome::Done) => paths.clone(),
        Err(ShellError::Items { failed }) => paths
            .iter()
            .filter(|p| {
                !failed
                    .iter()
                    .any(|f| arke_core::path::is_within(&f.path, p))
            })
            .cloned()
            .collect(),
        // Cancelled or failed as a whole: what was done shows when the search runs again.
        _ => Vec::new(),
    }
}

/// The items a finished rename gave another name: their old paths and the new ones. `undo` has the
/// ones it reached, under the names they got; without it (run as administrator) a rename that is
/// done reached them all.
fn renamed_paths(
    op: &FileOp,
    undo: Option<&Undo>,
    result: &Result<OpOutcome, ShellError>,
) -> Vec<(PathBuf, PathBuf)> {
    let asked = match op {
        FileOp::Rename { path, new_name } => vec![(path.clone(), path.with_file_name(new_name))],
        FileOp::RenameMany { items } => items
            .iter()
            .map(|(path, new_name)| (path.clone(), path.with_file_name(new_name)))
            .collect(),
        _ => return Vec::new(),
    };
    match undo {
        Some(undo) => renames_undone(undo)
            .into_iter()
            .map(|(now, before)| (before, now))
            .collect(),
        None if matches!(result, Ok(OpOutcome::Done)) => asked,
        None => Vec::new(),
    }
}

/// What undoing a rename renames back: where each item is, and where it goes. None for the undo
/// of anything else, whose items come back from another folder.
fn renames_undone(undo: &Undo) -> Vec<(PathBuf, PathBuf)> {
    let Undo::PutBack(items) = undo else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let now = Path::new(&item.now);
            if !super::same_folder(now.parent()?, &item.parent) {
                return None;
            }
            // Its folder as the list has it: the engine may say it in another form.
            let now = item.parent.join(now.file_name()?);
            Some((now, item.parent.join(&item.name)))
        })
        .collect()
}

/// Of `renames`, what an undo that ended with `result` renamed back: all but the ones that failed.
/// Cancelled, or failed as a whole, it doesn't say.
fn renamed_back(
    renames: Vec<(PathBuf, PathBuf)>,
    result: &Result<OpOutcome, ShellError>,
) -> Vec<(PathBuf, PathBuf)> {
    match result {
        Ok(OpOutcome::Done) => renames,
        Err(ShellError::Items { failed }) => renames
            .into_iter()
            .filter(|(now, before)| {
                let is = |path: &Path| failed.iter().any(|f| super::same_folder(&f.path, path));
                !is(now) && !is(before)
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The one line the log gets for an operation that failed (WARN): what it was, the error codes
/// and the kind of place of what failed (never a name), and what ran it (`ran`, from the
/// operation's job). `drive_type` tells what a drive letter is (`GetDriveTypeW`'s numbers); it is
/// asked once per letter. Arke's own question about the Recycle Bin and a cancelled operation
/// aren't failures: they don't come here.
fn failure_log(
    verb: &str,
    error: &ShellError,
    op: Option<&FileOp>,
    ran: &[&str],
    drive_type: impl Fn(char) -> u32,
) -> String {
    use arke_core::failure::FailReason;
    use arke_platform::op_summary::{PathKind, failure_line, path_kind};
    let known = std::cell::RefCell::new(Vec::<(char, u32)>::new());
    let drive = |letter: char| {
        let cached = known
            .borrow()
            .iter()
            .find(|(l, _)| *l == letter)
            .map(|(_, kind)| *kind);
        if let Some(kind) = cached {
            return kind;
        }
        let kind = drive_type(letter);
        known.borrow_mut().push((letter, kind));
        kind
    };
    // For what fails as a whole, not item by item: where the operation was headed.
    let place = op
        .and_then(|op| match op {
            FileOp::Copy { dest, .. } | FileOp::Move { dest, .. } => Some(dest.clone()),
            other => op_paths(other).into_iter().next(),
        })
        .map_or(PathKind::Unknown, |path| path_kind(&path, drive));
    let mut causes: Vec<(Option<u32>, FailReason, PathKind)> = match error {
        ShellError::Items { failed } | ShellError::Stopped { failed, .. } => failed
            .iter()
            .map(|f| (f.code, f.reason, path_kind(&f.path, drive)))
            .collect(),
        ShellError::Os(e) => vec![(Some(e.code().cast_unsigned()), FailReason::Other, place)],
        ShellError::Path { path, source } => vec![(
            Some(source.code().cast_unsigned()),
            FailReason::Other,
            path_kind(path, drive),
        )],
        ShellError::Io(e) => vec![(
            e.raw_os_error().map(i32::cast_unsigned),
            arke_core::failure::from_io(e),
            place,
        )],
        _ => Vec::new(),
    };
    if causes.is_empty() {
        causes.push((None, FailReason::Other, place));
    }
    failure_line(verb, &causes, ran)
}

/// Paths an operation reads or writes, for the queue.
fn op_paths(op: &FileOp) -> Vec<PathBuf> {
    match op {
        FileOp::Copy { sources, dest } | FileOp::Move { sources, dest } => sources
            .iter()
            .chain(std::iter::once(dest))
            .cloned()
            .collect(),
        FileOp::Delete { paths, .. } => paths.clone(),
        FileOp::Rename { path, .. } => vec![path.clone()],
        FileOp::RenameMany { items } => items.iter().map(|(p, _)| p.clone()).collect(),
        FileOp::NewFolder { parent, .. } | FileOp::NewFile { parent, .. } => vec![parent.clone()],
    }
}

/// Paths `op` would need permission for as administrator: a copy or move out of an archive only
/// needs it for where it goes, since the items are taken out, and leave the archive, as the user.
/// Not a move with other items in it too.
fn admin_paths(op: &FileOp) -> Vec<PathBuf> {
    let mut paths = op_paths(op);
    let dest = match op {
        FileOp::Copy { dest, .. } => Some(dest),
        FileOp::Move { sources, dest } if sources.iter().all(|p| in_archive(p)) => Some(dest),
        _ => None,
    };
    if let Some(dest) = dest {
        paths.retain(|path| path == dest || !in_archive(path));
    }
    paths
}

/// Which copy belongs to which source. The copy engine reports the top-level copies in the order
/// it was given the sources, so when the counts match they pair up in order (this also covers
/// "x - Copy" renames); otherwise by name. `None`: no copy found.
pub(crate) fn pair_copies(
    sources: &[PathBuf],
    dest: &Path,
    created: &[PathBuf],
) -> Vec<(PathBuf, Option<PathBuf>)> {
    let folder = arke_core::path::key;
    let dest = folder(dest);
    let top: Vec<&PathBuf> = created
        .iter()
        .filter(|c| c.parent().is_some_and(|p| folder(p) == dest))
        .collect();
    if top.len() == sources.len() {
        return sources
            .iter()
            .cloned()
            .zip(top.into_iter().cloned().map(Some))
            .collect();
    }
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
    sources
        .iter()
        .map(|source| {
            let copy = top
                .iter()
                .find(|c| name(c) == name(source))
                .map(|c| (*c).clone());
            (source.clone(), copy)
        })
        .collect()
}

/// "Verify after copy": reads each copy back and compares it with its source, reporting progress
/// as bytes compared. Background thread.
fn verify_copies(
    pairs: Vec<(PathBuf, Option<PathBuf>)>,
    progress: &OpProgress,
) -> Result<(), ShellError> {
    use arke_core::verify::Problem;
    use std::sync::atomic::Ordering;
    progress.verifying.store(true, Ordering::Relaxed);
    progress.set_work(arke_platform::types::Work {
        done: 0,
        total: progress.bytes_total.load(Ordering::Relaxed),
        in_bytes: true,
    });
    let mut failed = Vec::new();
    let count = pairs.len();
    for (source, copy) in pairs {
        let Some(copy) = copy else {
            let name = source
                .file_name()
                .map_or_default(|n| n.to_string_lossy().into_owned());
            failed.push(t!("verify.reason_missing", name = name).into_owned());
            continue;
        };
        let found = arke_core::verify::compare(&source, &copy, &progress.cancel, &mut |n| {
            progress.add_work_done(n);
            // Between two blocks read: a paused job waits here.
            progress.wait_if_paused();
        });
        for mismatch in found {
            let name = mismatch.path.display().to_string();
            failed.push(
                match mismatch.problem {
                    Problem::Missing => t!("verify.reason_missing", name = name),
                    Problem::Size => t!("verify.reason_size", name = name),
                    Problem::Content => t!("verify.reason_content", name = name),
                    Problem::Unreadable(why) => {
                        t!("verify.reason_unreadable", name = name, error = why)
                    }
                }
                .into_owned(),
            );
        }
    }
    progress.verifying.store(false, Ordering::Relaxed);
    if failed.is_empty() {
        log::info!("verified {count} copies");
        Ok(())
    } else {
        log::warn!("verify after copy: {} items differ", failed.len());
        Err(ShellError::Verify { failed })
    }
}

/// The external copy program setting, read for one job: `None` when it is off or can't be used
/// (said in the log; Arke then copies by itself).
fn external_copy(line: &str) -> Option<crate::external::Command> {
    match crate::external::Command::parse(line, crate::external::Use::Copy)? {
        Ok(program) => Some(program),
        Err(err) => {
            log::warn!("the external copy program setting can't be used, copying in Arke: {err}");
            None
        }
    }
}

impl Explorer {
    /// Settings for a job thread. `transfer`: a copy or move the user started, which may go to
    /// the external copy program (undo and redo never do).
    pub(super) fn job_env(&self, transfer: bool, cx: &mut App) -> JobEnv {
        let tags = crate::tags::Follower::of(cx);
        let settings = &crate::settings::SettingsStore::global(cx).read(cx).settings;
        JobEnv {
            shell: Arc::clone(&self.services.shell),
            fs: Arc::clone(&self.services.fs),
            asks: self.events_tx.clone(),
            owner: self.owner,
            serialize: settings.queue_same_drive,
            verify: settings.verify_copies,
            external_copy: transfer
                .then(|| external_copy(&settings.external_copy))
                .flatten(),
            merged: None,
            tags,
        }
    }

    pub(crate) fn owner_from(window: &Window) -> Option<WindowRef> {
        crate::shell::window_ref(window)
    }

    /// Full paths of the selection (only visible items while filtering), with their names. In
    /// search mode, the selected results, which may be in different folders.
    pub(super) fn selected_targets(&self) -> Vec<(PathBuf, Arc<str>)> {
        if self.search.mode {
            return self
                .selected_hits()
                .into_iter()
                .map(|(path, hit)| (path, Arc::clone(&hit.entry.name)))
                .collect();
        }
        if let Some((model, picked)) = self.level_pick() {
            return vec![(model.path.join(&*picked.name), Arc::clone(&picked.name))];
        }
        let (Some(model), Some(view)) = (self.model.as_ref(), self.view()) else {
            return Vec::new();
        };
        view.iter()
            .filter(|e| self.selection.contains(&e.name))
            .map(|e| (model.path.join(&*e.name), Arc::clone(&e.name)))
            .collect()
    }

    // ───────────────────────── Clipboard ─────────────────────────

    /// Ctrl+C: the text selected in the preview while there is some (#273), else the files.
    pub(super) fn copy_files(&mut self, _: &CopyFiles, _: &mut Window, cx: &mut Context<Self>) {
        if self.copy_preview_text(cx) {
            return;
        }
        self.put_on_clipboard(false, cx);
    }

    pub(super) fn cut_files(&mut self, _: &CutFiles, _: &mut Window, cx: &mut Context<Self>) {
        self.put_on_clipboard(true, cx);
    }

    /// Puts the selected files on the clipboard, to be moved (`cut`) or copied.
    pub(super) fn put_on_clipboard(&mut self, cut: bool, cx: &mut Context<Self>) {
        let targets = self.selected_targets();
        // Moving something out of an archive changes it.
        if targets.is_empty() || (cut && self.refused_in_archive(&targets[0].0, cx)) {
            return;
        }
        // Marked against the folder shown (where the names come from), so items inside expanded
        // tree folders dim too. Search results may come from several folders: the marks are for
        // the first one's, and only its items are marked.
        let parent = if self.search.mode {
            targets[0].0.parent().map(PathBuf::from)
        } else {
            self.targets_dir().map(PathBuf::from)
        }
        .unwrap_or_default();
        let names: HashSet<Arc<str>> = targets
            .iter()
            .filter(|(path, _)| !self.search.mode || path.parent() == Some(parent.as_path()))
            .map(|(_, n)| Arc::clone(n))
            .collect();
        let files = ClipboardFiles {
            paths: targets.into_iter().map(|(p, _)| p).collect(),
            cut,
        };
        self.set_clipboard(files, parent, names, cx);
    }

    /// Puts `paths` on the clipboard to be copied, as Ctrl+C does for the selection: "Copy" in a
    /// sidebar folder's menu (D#774). Copied items in the folder shown flash once.
    pub(crate) fn put_paths_on_clipboard(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(parent) = paths.first().and_then(|p| p.parent()).map(PathBuf::from) else {
            return;
        };
        let names: HashSet<Arc<str>> = paths
            .iter()
            .filter(|p| p.parent() == Some(parent.as_path()))
            .filter_map(|p| p.file_name())
            .map(|n| Arc::from(n.to_string_lossy().as_ref()))
            .collect();
        self.set_clipboard(ClipboardFiles { paths, cut: false }, parent, names, cx);
    }

    pub(super) fn handle_clipboard_set(
        &mut self,
        result: Result<u32, crate::shell::ShellError>,
        cut: bool,
        _count: usize,
        parent: PathBuf,
        names: HashSet<Arc<str>>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(seq) => {
                // No toast: cut items are drawn faded until they are pasted, and copied ones
                // flash once.
                if cut {
                    cx.set_global(CutMarks { seq, parent, names });
                } else {
                    static NEXT_FLASH: std::sync::atomic::AtomicU64 =
                        std::sync::atomic::AtomicU64::new(1);
                    let serial = NEXT_FLASH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let view = cx.entity_id();
                    cx.set_global(CopyFlash {
                        serial,
                        view,
                        parent,
                        names,
                        at: std::time::Instant::now(),
                    });
                }
            }
            // The user said no to the question for an archive's password.
            Err(e) if e.is_cancelled() => {}
            Err(e) => self.error = Some(t!("clip.failed", error = e).into_owned()),
        }
        cx.notify();
    }

    /// Which of these names are currently cut and pending paste (drawn translucent).
    pub(crate) fn cut_flags(&self, names: &[Arc<str>], cx: &App) -> Vec<bool> {
        match self.current_path() {
            Some(dir) => self.cut_flags_in(dir, names, cx),
            None => vec![false; names.len()],
        }
    }

    /// Which of these names of the folder `dir` are cut and pending paste: the folder shown, or
    /// the parent the column view lists beside it, so cut items stay faded there after going
    /// into a folder next to them.
    pub(crate) fn cut_flags_in(&self, dir: &Path, names: &[Arc<str>], cx: &App) -> Vec<bool> {
        let marks = cx
            .try_global::<CutMarks>()
            .filter(|m| m.seq == self.services.shell.clipboard_seq() && m.parent.as_path() == dir);
        names
            .iter()
            .map(|n| marks.is_some_and(|m| m.names.contains(n)))
            .collect()
    }

    /// The copy flash for these names of the folder shown, while it runs in this pane: its
    /// serial, and which of the names flash.
    pub(crate) fn copy_flash_flags(
        &self,
        names: &[Arc<str>],
        cx: &Context<Self>,
    ) -> Option<(u64, Vec<bool>)> {
        let flash = cx.try_global::<CopyFlash>().filter(|f| {
            f.view == cx.entity_id()
                && f.at.elapsed() < crate::motion::FLASH
                && self.current_path() == Some(f.parent.as_path())
        })?;
        Some((
            flash.serial,
            names.iter().map(|n| flash.names.contains(n)).collect(),
        ))
    }

    pub(super) fn paste_files(&mut self, _: &PasteFiles, _: &mut Window, cx: &mut Context<Self>) {
        let Some(dest) = self.current_path().map(PathBuf::from) else {
            return;
        };
        self.paste_into(dest, cx);
    }

    /// Pastes the clipboard's files (or a picture or text, as a new file) into `dest`: the folder
    /// shown, or one of its folders from that folder's menu (#1087).
    pub(crate) fn paste_into(&mut self, dest: PathBuf, cx: &mut Context<Self>) {
        if self.refused_in_archive(&dest, cx) {
            return;
        }
        if Self::paste_after_copying(&dest, cx) {
            return;
        }
        // Items cut on the Recycle Bin page, still what the clipboard holds: moved out of the
        // bin into this folder, which restores them here (#739). A server's folder takes none.
        let cut = cx
            .try_global::<crate::recycle_bin::BinCut>()
            .filter(|cut| cut.seq == self.services.shell.clipboard_seq())
            .filter(|_| !off_disk(&dest))
            .map(|cut| Arc::clone(&cut.items));
        if let Some(items) = cut {
            self.paste_recycled(items, dest, cx);
            return;
        }
        // No files, but a picture or text: it becomes a new file here (#675). Only format checks
        // decide it; a server's folder is left out (it can't be filled in).
        if !self.services.shell.clipboard_has_files()
            && self.services.shell.clipboard_has_data()
            && (!off_disk(&dest) || in_archive(&dest))
        {
            self.paste_data_as_file(&dest, cx);
            return;
        }
        let shell = Arc::clone(&self.services.shell);
        let env = self.job_env(true, cx);
        let tx = self.events_tx.clone();
        self.running.start();
        let (job, progress) = self.track_op("op.paste", None, true, cx);
        spawn_thread("paste", move || {
            let mut follow = OpFollowUp {
                dest: Some(dest.clone()),
                job,
                ..OpFollowUp::default()
            };
            let mut verb = "op.paste";
            let result = match shell.clipboard_files() {
                Err(e) => Err(e),
                // No files on disk: it may still hold virtual ones (a Remote Desktop copy, an
                // Outlook attachment), which are saved here like a drop (#221).
                Ok(None) => paste_virtual(&*shell, dest, &env, &progress, &mut follow, &mut verb),
                // Cut and pasted back into the same folder: nothing to do.
                Ok(Some((files, _)))
                    if files.cut && files.paths.iter().all(|p| p.parent() == Some(&*dest)) =>
                {
                    Ok(OpOutcome::Done)
                }
                // Copied files not there, a virtual machine's (#678): see `paste_not_there`.
                Ok(Some((files, _)))
                    if !files.cut && files.paths.iter().any(|p| absent(&*env.fs, p)) =>
                {
                    verb = "op.copy";
                    let paste = if in_archive(&dest) {
                        paste_not_there_into_zip
                    } else {
                        paste_not_there
                    };
                    paste(&files.paths, &dest, &env, &progress, &mut follow)
                }
                Ok(Some((files, seq))) => {
                    follow.pasting(&files.paths);
                    let cut = files.cut.then(|| files.paths.clone());
                    // Kept until they are copied.
                    let late = super::late_files::fetch(&files.paths, &progress.cancel);
                    let op = if cut.is_some() {
                        FileOp::Move {
                            sources: files.paths,
                            dest,
                        }
                    } else {
                        FileOp::Copy {
                            sources: files.paths,
                            dest,
                        }
                    };
                    verb = op.verb();
                    let result = run_pasted(op, &env, &progress, &mut follow);
                    drop(late);
                    // Like Explorer, cut items leave the clipboard once pasted.
                    if let Some(cut) = cut {
                        if matches!(result, Ok(OpOutcome::Done)) {
                            shell.clear_clipboard_if(seq);
                        } else {
                            keep_cut(&cut, seq, &*shell, &*env.fs, &tx);
                        }
                    }
                    result
                }
            };
            let finished = AppEvent::OpFinished {
                verb,
                result,
                follow: Box::new(follow),
            };
            deliver(&tx, finished);
        });
        cx.notify();
    }

    /// Paste of items cut on the Recycle Bin page (#739): they are moved out of the bin into
    /// `dest`, keeping their original names (Windows asks if a name is taken there), and leave
    /// the clipboard once they are. Listed in the operation center like a paste.
    fn paste_recycled(
        &mut self,
        items: Arc<Vec<crate::shell::RecycledItem>>,
        dest: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        let owner = self.owner;
        let subject = items.first().map(|item| (item.name.clone(), items.len()));
        self.running.start();
        let (job, _progress) = self.track_op("recycle.restore", subject.clone(), true, cx);
        spawn_thread("paste-recycled", move || {
            let seq = shell.clipboard_seq();
            let restoring = Restoring::of(&items, Some(&dest), &*shell);
            let result = shell.recycle_restore_to(&items, &dest, owner);
            let follow = OpFollowUp {
                dest: Some(dest),
                job,
                select: items
                    .iter()
                    .map(|item| Arc::from(item.name.as_str()))
                    .collect(),
                subject,
                restore: Some(restoring.over()),
                ..OpFollowUp::default()
            };
            // Like Explorer, cut items leave the clipboard once pasted.
            if matches!(result, Ok(OpOutcome::Done)) {
                shell.clear_clipboard_if(seq);
            }
            deliver(
                &tx,
                AppEvent::OpFinished {
                    verb: "recycle.restore",
                    result,
                    follow: Box::new(follow),
                },
            );
        });
        cx.notify();
    }

    /// Paste with a picture or text on the clipboard and no files (#675): makes a `.png` or a
    /// UTF-8 `.txt` in `dest`, named after the date and time, and selects it once it is there if
    /// that is the folder shown. Made like any new file, so Ctrl+Z removes it. The clipboard is
    /// read and the picture encoded on a background thread.
    fn paste_data_as_file(&mut self, dest: &Path, cx: &mut Context<Self>) {
        // Only checks listed items, as for a new text document; another folder is listed on the
        // background thread.
        let listed: Option<HashSet<String>> = self
            .model
            .as_ref()
            .filter(|listing| listing.path == dest)
            .map(|listing| {
                let names = listing.entries.iter().map(|e| e.name.to_lowercase());
                names.collect()
            });
        let word = t!("ops.pasted_name").into_owned();
        let shell = Arc::clone(&self.services.shell);
        let env = self.job_env(false, cx);
        let tx = self.events_tx.clone();
        let dest = dest.to_path_buf();
        self.running.start();
        self.notice.text = None;
        let verb = "op.new_file";
        let (job, progress) = self.track_op(verb, None, false, cx);
        spawn_thread("paste-data", move || {
            let existing = listed.unwrap_or_else(|| {
                let entries = env.fs.read_dir(&dest).into_iter().flatten().flatten();
                entries.map(|e| e.name.to_lowercase()).collect()
            });
            let (name, bytes) = match super::paste_data::pasted_file(&*shell, &word, &existing) {
                Ok(made) => made,
                Err(error) => {
                    deliver(
                        &tx,
                        AppEvent::OpFinished {
                            verb,
                            result: Err(error),
                            follow: Box::new(OpFollowUp {
                                dest: Some(dest),
                                job,
                                ..OpFollowUp::default()
                            }),
                        },
                    );
                    return;
                }
            };
            let follow = OpFollowUp {
                dest: Some(dest.clone()),
                select: vec![Arc::from(name.as_str())],
                job,
                ..OpFollowUp::default()
            };
            let (result, follow) = if in_archive(&dest) {
                let (result, undo) = new_file_in_zip(&dest, &name, &bytes, &env, &progress);
                (result, OpFollowUp { undo, ..follow })
            } else {
                let made = dest.join(&name);
                let op = FileOp::NewFile { parent: dest, name };
                let (result, undo, _, _, reruns) = env.run(&op, &progress);
                // The new file is empty until its bytes are in; if they can't be written, say so
                // (the empty file stays, and Ctrl+Z still removes it).
                let made = made_item(undo.as_ref(), &made);
                let result = match result {
                    Ok(OpOutcome::Done) => shell
                        .fill_new_file(&made, &crate::shell::NewFill::Data(bytes))
                        .map(|()| OpOutcome::Done),
                    other => other,
                };
                let follow = OpFollowUp {
                    undo,
                    op: Some(Box::new(op)),
                    reruns,
                    ..follow
                };
                (result, follow)
            };
            deliver(
                &tx,
                AppEvent::OpFinished {
                    verb,
                    result,
                    follow: Box::new(follow),
                },
            );
        });
        cx.notify();
    }

    // ───────────────────────── Dual pane ─────────────────────────

    /// Alt+C: copy to the other pane.
    pub(super) fn copy_to_peer(
        &mut self,
        _: &super::CopyToPeer,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pane.peer.is_some() {
            self.transfer_to_peer(false, cx);
        } else {
            cx.propagate();
        }
    }

    /// Alt+M: move to the other pane.
    pub(super) fn move_to_peer(
        &mut self,
        _: &super::MoveToPeer,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pane.peer.is_some() {
            self.transfer_to_peer(true, cx);
        } else {
            cx.propagate();
        }
    }

    /// Copies or moves the selection to the other pane's folder via IFileOperation.
    pub(crate) fn transfer_to_peer(&mut self, is_move: bool, cx: &mut Context<Self>) {
        let Some(dest) = self.pane.peer.clone() else {
            return;
        };
        let sources: Vec<PathBuf> = self
            .selected_targets()
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        if !sources.is_empty() && sources.iter().all(|p| p.parent() == Some(dest.as_path())) {
            self.notice.text = Some(t!("ops.same_folder").into_owned());
            cx.notify();
            return;
        }
        self.transfer_paths(sources, dest, is_move, cx);
    }

    /// Runs a copy or move through IFileOperation on a background thread and reports the result.
    pub(crate) fn run_transfer(
        &mut self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        is_move: bool,
        cx: &mut Context<Self>,
    ) {
        self.run_transfer_with(sources, dest, is_move, Writable::default(), cx);
    }

    /// [`Self::run_transfer`] for a command, whose result a screen reader is told however short
    /// the job is (#2203).
    pub(super) fn run_told_transfer(
        &mut self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        is_move: bool,
        cx: &mut Context<Self>,
    ) {
        let job = self.run_transfer_with(sources, dest, is_move, Writable::default(), cx);
        if let Some(job) = job {
            crate::op_center::OpCenter::tell_end(cx, job);
        }
    }

    /// Copies files another program dropped; those in `writable` stay writable (#482).
    pub(super) fn run_dropped_copy(
        &mut self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        writable: Writable,
        cx: &mut Context<Self>,
    ) {
        self.run_transfer_with(sources, dest, false, writable, cx);
    }

    fn run_transfer_with(
        &mut self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        is_move: bool,
        writable: Writable,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let touched = Some(dest.clone());
        let names: Vec<Arc<str>> = sources
            .iter()
            .filter_map(|p| p.file_name())
            .map(|n| Arc::from(n.to_string_lossy().as_ref()))
            .collect();
        let arrive = Some((dest.clone(), names));
        let op = if is_move {
            FileOp::Move { sources, dest }
        } else {
            FileOp::Copy { sources, dest }
        };
        let env = self.job_env(true, cx);
        let tx = self.events_tx.clone();
        self.running.start();
        let (job, progress) = self.track_op(op.verb(), op.subject(), true, cx);
        spawn_thread("transfer", move || {
            let verb = op.verb();
            // Dropped files the program they come from is still writing are waited for first.
            let sources: &[PathBuf] = match &op {
                FileOp::Copy { sources, .. } | FileOp::Move { sources, .. } => sources,
                _ => &[],
            };
            let dropped = super::dnd::settle(sources, &progress);
            let (result, undo, handed_off, landed, reruns) = if dropped.is_some() {
                env.run(&op, &progress)
            } else {
                (Ok(OpOutcome::Cancelled), None, false, None, None)
            };
            let result = match (dropped, &landed, &arrive) {
                (Some(dropped), Some(names), Some((dest, _))) if !handed_off => {
                    dropped.checked(result, sources, dest, names)
                }
                _ => result,
            };
            if !writable.is_empty()
                && matches!(result, Ok(OpOutcome::Done))
                && let (Some(names), Some((dest, _))) = (&landed, &arrive)
            {
                writable.unlock_copies(dest, names);
            }
            let arrive = match (landed, arrive) {
                (Some(names), Some((dir, _))) => Some((dir, names)),
                (_, arrive) => arrive,
            };
            deliver(
                &tx,
                AppEvent::OpFinished {
                    verb,
                    result,
                    follow: Box::new(OpFollowUp {
                        undo,
                        job,
                        op: Some(Box::new(op)),
                        handed_off,
                        touched,
                        arrive,
                        reruns,
                        ..OpFollowUp::default()
                    }),
                },
            );
        });
        cx.notify();
        job
    }

    /// Virtual files dropped into `dest` (see `platform/src/windows/virtual_drop.rs`): written to a folder of
    /// Arke's own on a background thread, then moved into `dest` like any drop, so conflicts
    /// ask the same question. Listed in the progress center as a copy, and undone like one.
    pub(crate) fn drop_virtual_files(
        &mut self,
        drop: crate::platform::VirtualDrop,
        dest: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let env = self.job_env(true, cx);
        let tx = self.events_tx.clone();
        self.running.start();
        let (job, progress) = self.track_op("op.copy", drop.subject(), true, cx);
        spawn_thread("virtual drop", move || {
            let _com = crate::platform::sys::drop_thread();
            let mut follow = OpFollowUp {
                job,
                touched: Some(dest.clone()),
                ..OpFollowUp::default()
            };
            let result = stage_and_move_virtual(drop, dest, &env, &progress, &mut follow);
            deliver(
                &tx,
                AppEvent::OpFinished {
                    verb: "op.copy",
                    result,
                    follow: Box::new(follow),
                },
            );
        });
        cx.notify();
    }

    // ───────────────────────── Delete ─────────────────────────

    pub(crate) fn delete_files(
        &mut self,
        _: &DeleteFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete(true, window, cx);
    }

    pub(super) fn delete_permanently(
        &mut self,
        _: &DeletePermanently,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delete(false, window, cx);
    }

    /// Recycles or deletes the selection. In the shelf's list it only leaves the shelf.
    fn delete(&mut self, recycle: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.shows_shelf() {
            self.take_selected_off_shelf(cx);
            return;
        }
        let targets = self.selected_targets();
        if targets.is_empty() {
            return;
        }
        let (paths, names): (Vec<_>, Vec<_>) = targets.into_iter().unzip();
        // What a level's column loses leaves nothing to select in the folder shown.
        let here = !self.search.mode && self.level_pick().is_none();
        let reselect = here.then(|| {
            let ix = self.place_once_gone(&names);
            (names, ix)
        });
        self.delete_paths(paths, recycle, reselect, window, cx);
    }

    /// Where the item to select is once the items `names` have left the list: the one after the
    /// cursor (or the cursor's own, if it stays), counted without the ones that go, which the
    /// cursor may be in the middle or at the end of (#1587). A folder expanded in place takes the
    /// rows under it along. Without a cursor, the one after the last item that goes.
    fn place_once_gone(&self, names: &[Arc<str>]) -> usize {
        let Some(view) = self.view() else {
            return 0;
        };
        let gone: HashSet<&str> = names.iter().map(|n| &**n).collect();
        let goes = |name: &str| {
            std::iter::successors(Some(name), |n| arke_core::tree::parent(n))
                .any(|n| gone.contains(n))
        };
        let cursor = self
            .cursor
            .or_else(|| view.iter().rposition(|e| gone.contains(&*e.name)))
            .unwrap_or(0);
        view.iter().take(cursor).filter(|e| !goes(&e.name)).count()
    }

    /// Files let go on the Recycle Bin (`dnd.rs`): recycled, or deleted permanently, asking first
    /// as the Delete key does. Whether they are on their way already.
    pub(crate) fn delete_dropped(
        &mut self,
        paths: Vec<PathBuf>,
        recycle: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        !paths.is_empty() && self.delete_paths(paths, recycle, None, window, cx)
    }

    /// Recycles or deletes `paths`; `reselect` is the selection's names and where the item after
    /// them is without them ([`Self::place_once_gone`]), for the list to select it. Whether they
    /// are on their way already: not when it asks first.
    fn delete_paths(
        &mut self,
        paths: Vec<PathBuf>,
        recycle: bool,
        reselect: Option<(Vec<Arc<str>>, usize)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if paths.iter().any(|p| self.refused_in_archive(p, cx)) {
            return false;
        }
        // Servers and archives have no Recycle Bin: deleting there is permanent, so it always
        // asks.
        let recycle = recycle && !paths.iter().any(|p| off_disk(p));
        let follow = OpFollowUp {
            dest: self.current_path().map(PathBuf::from),
            deleted: reselect,
            announce: recycle.then_some(Announce::Recycled(paths.len())),
            ..OpFollowUp::default()
        };
        // Permanent delete always confirms since it can't be recovered. Recycling doesn't by
        // default
        // (Ctrl+Z undoes it) unless the setting asks to.
        let ask = recycle
            && crate::settings::SettingsStore::global(cx)
                .read(cx)
                .settings
                .confirm_recycle;
        // Network shares, USB sticks and the like have no Recycle Bin: Windows would delete
        // those permanently, so say so and ask first, like a permanent delete.
        let (paths, no_bin): (Vec<PathBuf>, Vec<PathBuf>) = if recycle {
            let shell = Arc::clone(&self.services.shell);
            split_by_recycle_bin(paths, |p| shell.has_recycle_bin(p))
        } else {
            (paths, Vec::new())
        };
        if !no_bin.is_empty() {
            self.ask_no_recycle_bin(
                paths,
                no_bin,
                super::confirm::NoBinWhy::NoBin,
                follow,
                window,
                cx,
            );
        } else if !recycle {
            self.ask_delete_permanently(paths, follow, window, cx);
        } else if ask {
            self.ask_recycle(paths, follow, window, cx);
        } else {
            self.run_op(FileOp::Delete { paths, recycle }, follow, cx);
            return true;
        }
        false
    }

    /// Deleted items have left the list: select the item after them, or the last one left, so
    /// Delete can be pressed again. One in a collapsed section can't be seen, so the nearest one
    /// on screen is taken instead (none when every section is collapsed).
    pub(super) fn try_reselect_after_delete(&mut self) {
        let Some((names, ix)) = &self.awaited.reselect else {
            return;
        };
        let Some(view) = self.view() else { return };
        if names.iter().any(|n| view.iter().any(|e| e.name == *n)) {
            return; // watcher hasn't caught up yet
        }
        let ix = *ix;
        self.awaited.reselect = None;
        let on_screen = self
            .skip_collapsed(ix, true)
            .or_else(|| self.skip_collapsed(ix, false));
        if let Some(ix) = on_screen {
            self.selection.select_only(&view, ix);
            self.cursor = Some(ix);
            if self.photos_active() {
                // On the wall the next picture may be in another column and tall: the wall
                // stays put while it shows.
                self.photo_keep_in_sight(ix);
            } else {
                self.scroll_to_index(ix, ScrollStrategy::Nearest);
            }
        }
    }

    // ───────────────────────── Rename and new folder ─────────────────────────

    pub(super) fn rename_file(
        &mut self,
        _: &RenameFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.search.mode {
            if let Some((name, batch)) = self.hits_to_rename() {
                self.start_rename_of(name, batch, window, cx);
            }
            return;
        }
        let picked = self
            .level_pick()
            .map(|(model, picked)| (model.path.clone(), Arc::clone(&picked.name)));
        if let Some((dir, name)) = picked {
            self.start_rename_as(name, false, Some(dir), window, cx);
            return;
        }
        let name = self.view().and_then(|view| {
            let entry = match self.cursor {
                Some(ix) => view.get(ix),
                // Everything was selected before any item was gone to (#2837).
                None => view.iter().find(|e| self.selection.contains(&e.name)),
            };
            entry.map(|e| Arc::clone(&e.name))
        });
        let Some(name) = name else {
            // Nothing in the list to rename: a mapped drive or network place open here is the
            // one to rename (the workspace checks it can be).
            if let Some(path) = self.current_path() {
                cx.emit(super::ExplorerEvent::RenamePlace(path.to_path_buf()));
            }
            return;
        };
        // Multiple selected with the cursor inside: edit the cursor item, then rename all selected
        // to
        // "name (1)", "name (2)", ...
        let batch: Vec<Arc<str>> = if self.selection.len() > 1 && self.selection.contains(&name) {
            self.view().map_or_default(|v| {
                v.iter()
                    .filter(|e| self.selection.contains(&e.name))
                    .map(|e| Arc::clone(&e.name))
                    .collect()
            })
        } else {
            Vec::new()
        };
        self.start_rename_of(name, batch, window, cx);
    }

    /// Starts renaming the item `name`, and with it the ones of `batch` when there are several.
    fn start_rename_of(
        &mut self,
        name: Arc<str>,
        batch: Vec<Arc<str>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_rename(name, window, cx);
        if let Some(renaming) = self.renaming.as_mut() {
            renaming.batch = batch;
        }
    }

    pub(super) fn start_rename(
        &mut self,
        name: Arc<str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_rename_as(name, false, None, window, cx);
    }

    /// `fresh`: a file just made by "New file…": the whole name is selected, extension and all.
    /// `level`: see [`Renaming::level`].
    fn start_rename_as(
        &mut self,
        name: Arc<str>,
        fresh: bool,
        level: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self
            .rename_rows(level.as_deref())
            .and_then(|v| v.iter().find(|e| e.name == name).cloned())
        else {
            return;
        };
        if let Some(root) = self.rename_root(level.as_deref()) {
            let path = root.join(&*name);
            // The top of a drive has no name to change.
            let Some(folder) = path.parent() else {
                return;
            };
            if self.refused_in_archive(folder, cx) {
                return;
            }
        }
        // Nested tree rows are named by their relative path; only the file name is edited. A
        // folder named by its desktop.ini is renamed by that name, as in File Explorer (#370).
        let leaf = entry
            .shown
            .as_deref()
            .unwrap_or_else(|| arke_core::tree::leaf(&name));
        // With extensions hidden, the box holds only the stem, as in File Explorer, so the
        // extension can't be edited by mistake; it is put back on commit. A shortcut's never
        // shows, so it never is in the box either (#889).
        let hide = (!self.display.show_extensions
            || arke_core::filetype::never_shows_extension(&entry))
            && !entry.is_dir_like()
            && entry.shown.is_none();
        let (stem, hidden_ext) = if hide {
            arke_core::path::split_hidden_extension(leaf)
        } else {
            (leaf, "")
        };
        let range = if fresh || entry.shown.is_some() || hide {
            0..stem.len()
        } else {
            arke_core::path::rename_selection(leaf, entry.is_dir_like())
        };
        let text = stem.to_string();
        let hidden_ext = hidden_ext.to_owned();
        let max_len = arke_core::path::NAME_MAX.saturating_sub(hidden_ext.len());
        let wrap = self.rename_wrap();
        let input = cx.new(|cx| {
            let mut input = TextInput::new("", cx);
            // No name can be longer, so typing or pasting stops there, as in File Explorer's
            // rename box (#645); the hidden extension counts.
            input.set_max_len(max_len);
            input.set_wrap(wrap, cx);
            input.set_text(text, cx);
            input.select_range(range, cx);
            input
        });
        let focus = input.read(cx).focus_handle(cx);
        let subscriptions =
            [
                cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::Confirm => this.commit_rename(window, cx),
                        InputEvent::Cancel => this.cancel_rename(window, cx),
                        InputEvent::Changed => this.rename_edited(cx),
                    }
                }),
                // Clicking elsewhere commits, like Explorer.
                cx.on_blur(&focus, window, |this, window, cx| {
                    this.leave_rename(false, window, cx);
                }),
            ];
        // Make this row the only selection and scroll it into view.
        if let Some(dir) = &level {
            self.pick_in_level(dir.clone(), Arc::clone(&name));
            self.reveal_in_level(dir, &name);
        } else if let Some(view) = self.rename_rows(None)
            && let Some(ix) = view.iter().position(|e| e.name == name)
        {
            if self.search.mode {
                self.search_select_only(ix);
                let row = self.search_row_of(ix);
                self.search
                    .scroll
                    .scroll_to_item(row, ScrollStrategy::Nearest);
            } else {
                self.selection.select_only(&view, ix);
                self.cursor = Some(ix);
                self.follow_current();
                self.scroll_to_index(ix, ScrollStrategy::Nearest);
            }
        }
        self.renaming = Some(Renaming {
            name,
            level,
            input,
            batch: Vec::new(),
            problem: None,
            fresh,
            hidden_ext,
            filled_over: None,
            _subscriptions: subscriptions,
        });
        self.error = None;
        window.focus(&focus, cx);
        cx.notify();
    }

    /// The rename in the list itself: none for an item of a level's column, whose name one in the
    /// list may have too.
    pub(super) fn list_renaming(&self) -> Option<&Renaming> {
        self.renaming.as_ref().filter(|r| r.level.is_none())
    }

    /// How the rename box wraps in the view shown: under an icon, the whole name on as many lines
    /// as it takes, as in File Explorer (#982); in a row or over a photo, one line.
    pub(super) fn rename_wrap(&self) -> Option<usize> {
        // Search results are rows whatever the folder's view is.
        let tiles = matches!(
            self.view_mode,
            super::ViewMode::Icons | super::ViewMode::Photos
        );
        (tiles && !self.search.mode).then_some(super::RENAME_MAX_LINES)
    }

    /// The view changed while renaming: the box takes the new view's shape.
    pub(super) fn rename_view_changed(&self, cx: &mut Context<Self>) {
        if let Some(renaming) = self.renaming.as_ref() {
            let wrap = self.rename_wrap();
            renaming
                .input
                .update(cx, |input, cx| input.set_wrap(wrap, cx));
        }
    }

    /// Live check while typing: shows or clears the message under the box.
    fn rename_edited(&mut self, cx: &mut Context<Self>) {
        let Some(renaming) = self.renaming.as_mut() else {
            return;
        };
        let text = renaming.input.read(cx).text();
        if renaming.filled_over.as_deref() == Some(text) {
            renaming.filled_over = None;
        }
        let problem = typing_problem(&format!("{text}{}", renaming.hidden_ext));
        if renaming.problem != problem {
            renaming.problem = problem;
            cx.notify();
        }
    }

    /// Puts `text` in the open rename box with the caret at byte `caret`, as if it had been typed
    /// (one Undo takes it back), but only Enter applies it ([`Renaming::filled_over`]). For another
    /// program's request (`api.rs`).
    pub(crate) fn set_rename_text(&mut self, text: String, caret: usize, cx: &mut Context<Self>) {
        let Some(renaming) = self.renaming.as_mut() else {
            return;
        };
        if renaming.filled_over.is_none() {
            renaming.filled_over = Some(renaming.input.read(cx).text().to_owned());
        }
        renaming.input.update(cx, |input, cx| {
            input.replace_text(text, cx);
            input.select_range(caret..caret, cx);
        });
        self.rename_edited(cx);
    }

    fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.take().is_some() {
            window.focus(&self.list_focus, cx);
            cx.notify();
        }
    }

    /// Tab and Shift+Tab in the rename box: commits this name and starts renaming the item after
    /// (before) it in the list, in the order shown. At the last (first) item it only commits, and
    /// when the name is refused (a problem under the box, or the extension question) it stays
    /// here. A multi-item rename names all its items at once, so it only commits.
    pub(super) fn rename_next(
        &mut self,
        _: &RenameNext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rename_step(true, window, cx);
    }

    pub(super) fn rename_prev(
        &mut self,
        _: &RenamePrev,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rename_step(false, window, cx);
    }

    fn rename_step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(renaming) = self.renaming.as_ref() else {
            return;
        };
        let (name, level) = (Arc::clone(&renaming.name), renaming.level.clone());
        let next = if renaming.batch.len() > 1 {
            None
        } else {
            self.neighbor_in_view(&name, level.as_deref(), forward)
        };
        let committed = self.leave_rename(next.is_some(), window, cx);
        if committed && let Some(next) = next {
            self.start_rename_as(next, false, level, window, cx);
        }
    }

    /// The name of the item next to `name` in the list it is in ([`Self::rename_rows`]).
    fn neighbor_in_view(
        &mut self,
        name: &str,
        level: Option<&Path>,
        forward: bool,
    ) -> Option<Arc<str>> {
        let view = self.rename_rows(level)?;
        let ix = view.iter().position(|e| &*e.name == name)?;
        let next = if forward { ix + 1 } else { ix.checked_sub(1)? };
        view.get(next).map(|e| Arc::clone(&e.name))
    }

    fn commit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_rename_inner(false, window, cx);
    }

    /// The rename box is left without Enter (a click elsewhere, Tab, anything that takes the
    /// focus): commits what the user typed, as [`Self::commit_rename_inner`] says, but not a name
    /// another program put there. That one may have moved the focus itself.
    fn leave_rename(
        &mut self,
        moving_on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self
            .renaming
            .as_ref()
            .is_none_or(|renaming| renaming.filled_over.is_none())
        {
            return self.commit_rename_inner(moving_on, window, cx);
        }
        self.renaming = None;
        // As when a name is committed (#565).
        if !self.confirm_dialog.is_open() {
            window.focus(&self.list_focus, cx);
        }
        cx.notify();
        true
    }

    /// Commits the rename in progress. `moving_on`: another item is renamed next, so the renamed
    /// one isn't selected afterwards, which would take the selection from it. Returns whether the
    /// name was taken (sent, or left as it was); `false` when the box stays open or waits for
    /// the extension question.
    fn commit_rename_inner(
        &mut self,
        moving_on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(mut renaming) = self.renaming.take() else {
            return false;
        };
        // A dialog opened over the rename took the focus, which is what ended it: the keyboard
        // stays with the dialog (#565).
        let list_focus = (!self.confirm_dialog.is_open()).then(|| self.list_focus.clone());
        let focus_list = |window: &mut Window, cx: &mut Context<Self>| {
            if let Some(list) = &list_focus {
                window.focus(list, cx);
            }
        };
        let mut typed = renaming.input.read(cx).text().to_owned();
        // What the box held, for bringing it back if the name is refused.
        let visible = typed.clone();
        // An empty box cancels, whatever extension is hidden; otherwise the hidden extension goes
        // back on, so every check below sees the final full name.
        // Spaces typed at the end of the visible part would end up inside the name (#998); a name
        // that had some and wasn't edited keeps them.
        if !typed.trim().is_empty() {
            let old = arke_core::tree::leaf(&renaming.name);
            if !renaming.hidden_ext.is_empty()
                && old.strip_suffix(&*renaming.hidden_ext) != Some(typed.as_str())
            {
                typed.truncate(typed.trim_end().len());
            }
            typed.push_str(&renaming.hidden_ext);
        }
        let new_name = typed.trim().to_owned();
        let entry = self
            .rename_rows(renaming.level.as_deref())
            .and_then(|v| v.iter().find(|e| e.name == renaming.name).cloned());
        if renaming.batch.len() <= 1
            && let Some(shown) = entry.as_ref().and_then(|e| e.shown.clone())
        {
            focus_list(window, cx);
            if !new_name.is_empty() && new_name != *shown {
                self.rename_shown(Arc::clone(&renaming.name), new_name, cx);
            }
            cx.notify();
            return true;
        }
        let old_leaf = arke_core::tree::leaf(&renaming.name);
        if new_name.is_empty() || new_name == old_leaf {
            focus_list(window, cx);
            cx.notify();
            return true;
        }
        if let Some(problem) = commit_problem(&typed) {
            // Invalid name: stay in edit mode so it can be fixed, with the reason next to the box
            // rather than in a toast across the window.
            renaming.problem = Some(problem);
            let focus = renaming.input.read(cx).focus_handle(cx);
            self.renaming = Some(renaming);
            window.focus(&focus, cx);
            cx.notify();
            return false;
        }
        focus_list(window, cx);
        let Some(dir) = self.rename_root(renaming.level.as_deref()) else {
            return false;
        };
        if renaming.batch.len() > 1 {
            self.commit_batch_rename(&dir, &renaming, &new_name, visible, cx);
            return true;
        }
        // The renamed row keeps its place in the tree.
        let new_name_arc =
            arke_core::tree::join(arke_core::tree::parent(&renaming.name), &new_name);
        // Point the selection at the new name first so it gets selected when the watcher reports
        // it. Not when the rename ended because another item was clicked: the selection stays on
        // that one, as in File Explorer (#874).
        // A search hit keeps its name until it has the new one (`search_rename.rs`), and so does
        // an item of a level's column, which isn't in the folder shown.
        let clicked_away = !self.selection.contains(&renaming.name);
        let elsewhere = self.search.mode || renaming.level.is_some();
        let select = if moving_on || clicked_away || elsewhere {
            Vec::new()
        } else {
            self.selection.select_name(Arc::clone(&new_name_arc));
            self.scroll_to_cursor = Some(ScrollStrategy::Nearest);
            vec![new_name_arc]
        };
        let follow = OpFollowUp {
            select_if_still: true,
            ..self.rename_follow_up(&renaming, visible, &new_name, select)
        };
        let path = dir.join(&*renaming.name);
        // Confirm extension changes on files (can be disabled in settings). Folders have no
        // extension.
        let is_file = entry.is_some_and(|e| !e.is_dir_like());
        let warn = crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .warn_extension_change;
        let asked = renaming.fresh;
        if is_file && warn && !asked && super::confirm::extension_changed(old_leaf, &new_name) {
            self.ask_extension_change(path, new_name, follow, window, cx);
            return false;
        }
        self.send_rename(path, new_name, follow, cx);
        true
    }

    /// Opening `path` while it is being renamed: it opens under its new name when the rename is
    /// done (see [`RenameInFlight`]). Returns whether it was held.
    pub(super) fn hold_open_for_rename(&mut self, path: &Path, is_dir: bool) -> bool {
        match self.rename_in_flight.as_mut() {
            Some(rename) if rename.from == path => {
                rename.open = Some(is_dir);
                true
            }
            _ => false,
        }
    }

    /// A rename finished: opens the item under its new name if it was opened meanwhile. A
    /// rename that failed or was cancelled opens nothing; its error says why.
    fn finish_rename_in_flight(&mut self, op: Option<&FileOp>, done: bool, cx: &mut Context<Self>) {
        let Some(FileOp::Rename { path, .. }) = op else {
            return;
        };
        if self
            .rename_in_flight
            .as_ref()
            .is_none_or(|rename| rename.from != *path)
        {
            return;
        }
        let Some(rename) = self.rename_in_flight.take() else {
            return;
        };
        match rename.open.filter(|_| done) {
            Some(true) => self.navigate(rename.to, arke_core::NavKind::New, cx),
            Some(false) => self.open_file(rename.to, cx),
            None => {}
        }
    }

    /// Multi-item rename like Explorer: the typed name minus extension becomes the stem, and the
    /// items keep their own extensions, named in display order as `ops/batch_names.rs` says. Runs
    /// as one operation with a single undo.
    fn commit_batch_rename(
        &mut self,
        dir: &Path,
        renaming: &Renaming,
        typed: &str,
        visible: String,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.rename_rows(None) else {
            return;
        };
        let batch: HashSet<&Arc<str>> = renaming.batch.iter().collect();
        let entries: std::collections::HashMap<&Arc<str>, &arke_core::Entry> = view
            .iter()
            .filter(|e| batch.contains(&e.name))
            .map(|e| (&e.name, e))
            .collect();
        let edited_is_file = entries
            .get(&renaming.name)
            .is_some_and(|e| !e.is_dir_like());
        let stem = if edited_is_file {
            Path::new(typed)
                .file_stem()
                .map_or_else(|| typed.to_owned(), |s| s.to_string_lossy().into_owned())
        } else {
            typed.to_owned()
        };
        let picked = renaming.batch.iter().filter_map(|name| {
            let is_dir = entries.get(name)?.is_dir_like();
            let ext = (!is_dir)
                .then(|| Path::new(&**name).extension())
                .flatten()
                .map_or_default(|e| format!(".{}", e.to_string_lossy()));
            Some((Arc::clone(name), ext, is_dir))
        });
        let batch = BatchRename::new(dir, stem, picked);
        let names = if self.search.mode {
            // What else is in the hits' folders is looked at before anything is renamed.
            batch.names_among(view.iter().map(|e| &*e.name))
        } else {
            // What a filter leaves out of the view is in the way too; items in expanded folders
            // are only in the view.
            let Some(model) = self.model.as_ref() else {
                return;
            };
            let nested = view
                .iter()
                .filter(|e| arke_core::tree::parent(&e.name).is_some());
            batch.names_among(model.entries.iter().chain(nested).map(|e| &*e.name))
        };
        let items = batch.renames(&names);
        if items.is_empty() {
            return;
        }
        let select = if self.search.mode {
            let selection = &mut self.search_pick.selection;
            selection.select_names(renaming.batch.iter().cloned());
            selection.set_cursor_name(Some(Arc::clone(&renaming.name)));
            Vec::new()
        } else {
            let select = batch.rows(&names);
            self.selection.select_names(select.clone());
            select
        };
        let follow = OpFollowUp {
            batch: Some(Box::new(batch)),
            ..self.rename_follow_up(renaming, visible, typed, select)
        };
        self.run_op(FileOp::RenameMany { items }, follow, cx);
    }

    pub(super) fn new_folder(&mut self, _: &NewFolder, _: &mut Window, cx: &mut Context<Self>) {
        self.create_new(NewItem::Folder, None, cx);
    }

    /// Creates a new folder or file in the folder shown (`row: None`) or in the expanded tree
    /// folder `row`, picking a name not taken there, then starts renaming it once it appears.
    fn create_new(&mut self, kind: NewItem, row: Option<&Arc<str>>, cx: &mut Context<Self>) {
        let Some(shown) = self.current_path().map(Path::to_path_buf) else {
            return;
        };
        if self.refused_in_archive(&shown, cx) {
            return;
        }
        let listing = match row {
            None => self.model.as_ref(),
            Some(row) => self.tree_folder(row),
        };
        let Some(listing) = listing else { return };
        // Only checks listed items (the UI thread doesn't touch the file system). If it collides
        // with a hidden item, Windows renames it automatically.
        let existing: HashSet<String> = listing
            .entries
            .iter()
            .map(|e| e.name.to_lowercase())
            .collect();
        let name = match kind {
            NewItem::Folder => {
                arke_core::path::unique_name(&t!("ops.new_folder_name"), |n| existing.contains(n))
            }
            NewItem::TextFile | NewItem::File => {
                arke_core::path::unique_file_name(&t!("ops.new_text_file_name"), "txt", |n| {
                    existing.contains(n)
                })
            }
        };
        let parent = listing.path.clone();
        // Nested tree rows are named by their path relative to the folder shown.
        let name_arc = arke_core::tree::join(row.map(|r| &**r), &name);
        let follow = OpFollowUp {
            dest: Some(shown),
            select: vec![Arc::clone(&name_arc)],
            rename: Some((name_arc, kind == NewItem::File)),
            ..OpFollowUp::default()
        };
        let op = match kind {
            NewItem::Folder => FileOp::NewFolder { parent, name },
            NewItem::TextFile | NewItem::File => FileOp::NewFile { parent, name },
        };
        self.run_op(op, follow, cx);
    }

    /// "New folder…" / "New file…" on a folder item: creates it inside that folder. In the tree
    /// the folder opens in place and the new row is renamed there; elsewhere the folder is opened
    /// first, like Explorer's new items. Waits for the folder's listing so the name is free.
    pub(super) fn new_item_in(&mut self, kind: NewItem, dir: &Path, cx: &mut Context<Self>) {
        // A server's shares are only listed (see `changes_share_list`).
        if arke_core::net::bare_server(dir).is_some() || self.refused_in_archive(dir, cx) {
            return;
        }
        let Some(shown) = self.current_path().map(Path::to_path_buf) else {
            return;
        };
        let row: Option<Arc<str>> = dir
            .strip_prefix(&shown)
            .ok()
            .and_then(Path::to_str)
            .filter(|rel| !rel.is_empty())
            .map(Arc::from);
        if self.tree_active()
            && let Some(row) = row
            && self.tree_open_row(&row, cx)
        {
            self.awaited.create = Some(PendingCreate {
                kind,
                dir: dir.to_path_buf(),
                row: Some(row),
            });
        } else if dir == shown {
            self.create_new(kind, None, cx);
            return;
        } else if self.keeps_folder() {
            // A pinned tab keeps its folder: the item is made in a tab on `dir` instead.
            let dir = arke_core::site::canonical(dir.to_path_buf());
            cx.emit(super::ExplorerEvent::LockedNewItem { dir, kind });
            return;
        } else {
            let dir = arke_core::site::canonical(dir.to_path_buf());
            self.navigate(dir.clone(), arke_core::NavKind::New, cx);
            self.awaited.create = Some(PendingCreate {
                kind,
                dir,
                row: None,
            });
        }
        self.poll_pending_create(cx);
    }

    /// Makes a new item in `dir` once this pane shows it listed (a pinned tab asked a tab on
    /// `dir` to make it, see [`super::ExplorerEvent::LockedNewItem`]).
    pub(crate) fn create_on_arrival(
        &mut self,
        kind: NewItem,
        dir: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if !self
            .display_path()
            .is_some_and(|here| super::same_folder(here, &dir))
        {
            return;
        }
        let dir = self.display_path().map_or(dir, Path::to_path_buf);
        self.awaited.create = Some(PendingCreate {
            kind,
            dir,
            row: None,
        });
        self.poll_pending_create(cx);
    }

    /// Runs a [`PendingCreate`] once its folder is listed; drops it if the folder went away
    /// (collapsed, failed to open, navigated elsewhere).
    pub(super) fn poll_pending_create(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.awaited.create.as_ref() else {
            return;
        };
        let ready = match &pending.row {
            Some(row) => self.tree_folder(row).map(|m| m.complete),
            None if self.pending.is_some() => Some(false),
            None => self
                .model
                .as_ref()
                .filter(|m| m.path == pending.dir)
                .map(|m| m.complete),
        };
        match ready {
            Some(false) => {}
            None => self.awaited.create = None,
            Some(true) => {
                if let Some(pending) = self.awaited.create.take() {
                    self.create_new(pending.kind, pending.row.as_ref(), cx);
                }
            }
        }
    }

    /// "Move to new folder": creates a folder here, moves the selection into it, then starts
    /// renaming it.
    /// Both steps run in order on one background thread. Ctrl+Z undoes the move and takes the
    /// folder away again.
    pub(super) fn move_into_new_folder(&mut self, cx: &mut Context<Self>) {
        if self.search.mode {
            return;
        }
        // The new folder goes where the items are: a level's column when one of its is picked.
        let picked_in = self.level_pick().map(|(model, _)| model);
        let Some(model) = picked_in.or(self.model.as_ref()) else {
            return;
        };
        let sources: Vec<PathBuf> = self
            .selected_targets()
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        if sources.is_empty() {
            return;
        }
        let existing: HashSet<String> = model
            .entries
            .iter()
            .map(|e| e.name.to_lowercase())
            .collect();
        let name =
            arke_core::path::unique_name(&t!("ops.new_folder_name"), |n| existing.contains(n));
        let parent = model.path.clone();
        let name_arc: Arc<str> = Arc::from(name.as_str());
        let follow = OpFollowUp {
            dest: Some(parent.clone()),
            select: vec![Arc::clone(&name_arc)],
            rename: Some((name_arc, false)),
            ..OpFollowUp::default()
        };
        let create = FileOp::NewFolder {
            parent: parent.clone(),
            name: name.clone(),
        };
        let mut mv = FileOp::Move {
            sources,
            dest: parent.join(&name),
        };
        let shell = Arc::clone(&self.services.shell);
        let env = self.job_env(false, cx);
        let tx = self.events_tx.clone();
        let owner = self.owner;
        self.running.start();
        self.notice.text = None;
        let (job, progress) = self.track_op(mv.verb(), mv.subject(), mv.listed(), cx);
        spawn_thread("move-to-new-folder", move || {
            let (created, made) = shell.file_op_tracked(&create, owner, &progress);
            if let Err(error) = created {
                deliver(
                    &tx,
                    AppEvent::OpFinished {
                        verb: create.verb(),
                        result: Err(error),
                        follow: Box::new(OpFollowUp {
                            job,
                            ..OpFollowUp::default()
                        }),
                    },
                );
                return;
            }
            // Into the folder just made, never one by its name that the list doesn't show.
            let mut into_new = None;
            if let FileOp::Move { dest, .. } = &mut mv {
                *dest = made_item(made.as_ref(), dest);
                into_new = Some(dest.clone());
            }
            let (result, undo, _, _, reruns) = env.run(&mv, &progress);
            deliver(
                &tx,
                AppEvent::OpFinished {
                    verb: mv.verb(),
                    result,
                    follow: Box::new(OpFollowUp {
                        undo,
                        job,
                        op: Some(Box::new(mv)),
                        reruns,
                        into_new,
                        ..follow
                    }),
                },
            );
        });
        cx.notify();
    }

    /// "New text document": picks a unique name like new folder, then renames it with only the stem
    /// selected.
    pub(super) fn new_text_file(&mut self, cx: &mut Context<Self>) {
        self.create_new(NewItem::TextFile, None, cx);
    }

    /// A file of a type from a folder's "New" (#735): made like the text document in the folder
    /// shown, as `stem` (numbered when taken there) with `ext` (`.docx`), given what its type
    /// starts with once it is there (`fill`), then renamed with only the stem selected, unless
    /// the type says not to (the shortcut, whose wizard names it).
    pub(crate) fn create_new_of_type(
        &mut self,
        stem: &str,
        ext: &str,
        fill: crate::shell::NewFill,
        rename: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(shown) = self.current_path().map(Path::to_path_buf) else {
            return;
        };
        if self.refused_in_archive(&shown, cx) {
            return;
        }
        let Some(listing) = self.model.as_ref() else {
            return;
        };
        // Only checks listed items, as for the text document.
        let existing: HashSet<String> = listing
            .entries
            .iter()
            .map(|e| e.name.to_lowercase())
            .collect();
        let name = arke_core::path::unique_file_name(stem, ext.trim_start_matches('.'), |n| {
            existing.contains(n)
        });
        let parent = listing.path.clone();
        let name_arc: Arc<str> = Arc::from(name.as_str());
        let follow = OpFollowUp {
            dest: Some(shown),
            select: vec![Arc::clone(&name_arc)],
            rename: rename.then_some((name_arc, false)),
            fill: (fill != crate::shell::NewFill::Empty).then_some(fill),
            ..OpFollowUp::default()
        };
        self.run_op(FileOp::NewFile { parent, name }, follow, cx);
    }

    /// Starts renaming the new folder once it appears. Checked during render because moving focus
    /// needs a Window.
    pub(super) fn poll_pending_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.poll_rename_after_compress(window, cx);
        self.poll_rename_again(window, cx);
        let Some((name, fresh)) = self.awaited.rename_when_appears.clone() else {
            return;
        };
        if self
            .view()
            .is_some_and(|v| v.iter().any(|e| e.name == name))
        {
            self.awaited.rename_when_appears = None;
            self.start_rename_as(name, fresh, None, window, cx);
        }
    }

    /// A new archive from "Compress" is listed: it is already selected, and is renamed too, but
    /// only while this list still has the keyboard and nothing else was selected meanwhile. Focus
    /// is never taken from a text field, another pane, the sidebar or the tab strip.
    fn poll_rename_after_compress(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.awaited.rename_after_compress.clone() else {
            return;
        };
        if !self
            .view()
            .is_some_and(|v| v.iter().any(|e| e.name == name))
        {
            return;
        }
        self.awaited.rename_after_compress = None;
        if self.selection.len() == 1
            && self.selection.contains(&name)
            && self.list_focus.is_focused(window)
        {
            self.start_rename(name, window, cx);
        }
    }

    /// A rename the system refused (a name taken, a file in use, not allowed, a bad name): the
    /// box comes back on that item with what was typed, the caret at its end, and the failure
    /// notice says why (#2150). Only while the user is where they were
    /// ([`Self::undisturbed_since`]) and the folder is the same (going elsewhere forgets this).
    /// Otherwise the notice alone stays. Decided at the first frame, so it never comes back
    /// later. Also what saying no to [`Self::poll_taken_name`]'s question does.
    fn poll_rename_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(again) = self.awaited.rename_again.take() else {
            return;
        };
        if !self.undisturbed_since(&again, window) {
            return;
        }
        // Starting a rename clears the failure notice; it stays, since it says why.
        let notice = (
            self.error.take(),
            self.error_action.take(),
            self.error_failures.take(),
        );
        let name = Arc::clone(&again.name);
        self.start_rename_as(name, false, again.level.clone(), window, cx);
        (self.error, self.error_action, self.error_failures) = notice;
        let Some(renaming) = self.renaming.as_mut() else {
            return;
        };
        renaming.batch = again.batch;
        let text = again.text;
        renaming
            .input
            .update(cx, |input, cx| input.set_text(text, cx));
        // `start_rename` selected only the item; a batch keeps its items selected.
        if !renaming.batch.is_empty() {
            let batch = renaming.batch.clone();
            if again.in_search {
                let selection = &mut self.search_pick.selection;
                selection.select_names(batch);
                selection.set_cursor_name(Some(again.name));
                return;
            }
            self.selection.select_names(batch);
            self.cursor = self
                .view()
                .and_then(|v| v.iter().position(|e| e.name == again.name));
        }
    }

    /// Whether the user is still where a refused rename left them: the list (or the notice that
    /// just took the keyboard) has it, nothing else is being renamed or asked, and the selection
    /// is what the rename left.
    fn undisturbed_since(&self, again: &RenameAgain, window: &Window) -> bool {
        let selection = if again.in_search {
            &self.search_pick.selection
        } else {
            &self.selection
        };
        self.renaming.is_none()
            && self.search.mode == again.in_search
            && !self.confirm_dialog.is_open()
            && self.admin_ask.is_none()
            && (self.list_focus.is_focused(window) || self.error_toast_held(window))
            && (again.level.as_deref()).is_none_or(|level| {
                let picked = self.level_pick();
                picked.is_some_and(|(model, e)| model.path == level && e.name == again.name)
            })
            && selection.len() == again.selected.len()
            && again.selected.iter().all(|name| selection.contains(name))
    }

    // ───────────────────────── Undo ─────────────────────────

    /// Ctrl+Z: undoes the last file operation from any tab. Restored items in the current folder
    /// get selected.
    pub(crate) fn undo_file_op(&mut self, _: &UndoFileOp, _: &mut Window, cx: &mut Context<Self>) {
        let last = UndoHistory::last(cx).map(|e| e.id);
        self.undo_by_id(last, cx);
    }

    /// Ctrl+Y / Ctrl+Shift+Z: redoes the last undone file operation.
    pub(crate) fn redo_file_op(&mut self, _: &RedoFileOp, _: &mut Window, cx: &mut Context<Self>) {
        let last = RedoStack::last(cx).map(|e| e.id);
        self.redo_by_id(last, cx);
    }

    /// "Redo" in the progress center: redoes that undone operation, the same way Ctrl+Y does.
    pub(crate) fn redo_op(&mut self, id: u64, cx: &mut Context<Self>) {
        self.redo_by_id(Some(id), cx);
    }

    fn redo_by_id(&mut self, id: Option<u64>, cx: &mut Context<Self>) {
        let Some(entry) = id.and_then(|id| RedoStack::take(cx, id)) else {
            self.notice.text = Some(t!("redo.nothing").into_owned());
            cx.notify();
            return;
        };
        let op = match entry.again {
            Again::Op(op) => op,
            Again::Tags(tags) => {
                if let Some(undo) = change_tags_back(tags, cx) {
                    UndoHistory::push_tags(cx, undo, false);
                }
                return;
            }
        };
        // Select what the redo leaves here: the new name of a rename, a new folder.
        let (dest, select): (Option<PathBuf>, Vec<Arc<str>>) = match &op {
            FileOp::Rename { path, new_name } => (
                path.parent().map(Path::to_path_buf),
                vec![Arc::from(new_name.as_str())],
            ),
            FileOp::NewFolder { parent, name } | FileOp::NewFile { parent, name } => {
                (Some(parent.clone()), vec![Arc::from(name.as_str())])
            }
            _ => (None, Vec::new()),
        };
        let follow = OpFollowUp {
            dest,
            select,
            redone: Some(entry.verb),
            into_new: entry.into_new,
            merged: entry.merged,
            ..OpFollowUp::default()
        };
        self.run_op(op, follow, cx);
    }

    /// "Undo" on a notice or in the progress center: undoes that operation (if it still can be),
    /// the same way Ctrl+Z does.
    pub(crate) fn undo_op(&mut self, id: u64, cx: &mut Context<Self>) {
        self.undo_by_id(Some(id), cx);
    }

    fn undo_by_id(&mut self, id: Option<u64>, cx: &mut Context<Self>) {
        if id.is_some_and(|id| UndoHistory::is_blocked(cx, id)) {
            self.notice.text = Some(t!("undo.blocked").into_owned());
            cx.notify();
            return;
        }
        let Some(entry) = id.and_then(|id| UndoHistory::take(cx, id)) else {
            self.notice.text = Some(t!("undo.nothing").into_owned());
            cx.notify();
            return;
        };
        if let Some(tags) = entry.tags {
            if let Some(again) = change_tags_back(tags, cx) {
                RedoStack::push(cx, entry.verb, Again::Tags(again), None, None);
            }
            self.notice.text = None;
            cx.notify();
            return;
        }
        let select: Vec<Arc<str>> = match &entry.undo {
            Undo::PutBack(items) => items.iter().map(|i| Arc::from(i.name.as_str())).collect(),
            Undo::Remove(_) => Vec::new(),
        };
        let follow = OpFollowUp {
            dest: entry.undo.target_dir().map(Path::to_path_buf),
            select,
            redo: entry.redo.clone().map(|op| Box::new((entry.verb, op))),
            renamed_back: renames_undone(&entry.undo),
            undoing: Some((entry.id, entry.verb)),
            undone_in: undone_in(&entry.undo),
            into_new: entry.into_new.clone(),
            merged: entry.merged.clone(),
            ..OpFollowUp::default()
        };
        let env = self.job_env(false, cx);
        let tx = self.events_tx.clone();
        self.running.start();
        self.notice.text = None;
        // Progress center shows "Undo <name> and N more".
        let (job, progress) = self.track_op("op.undo", undo_subject(&entry.undo), true, cx);
        let follow = OpFollowUp { job, ..follow };
        spawn_thread("undo", move || {
            let result = match &entry.made {
                Some(made) if !made.untouched() => {
                    Err(ShellError::ChangedSince { name: made.name() })
                }
                _ => env.undo(&entry.undo, &progress),
            };
            // Only goes while it is empty.
            if let (Some(folder), Ok(OpOutcome::Done)) = (&entry.into_new, &result)
                && let Err(e) = env.unmake_folder(folder)
            {
                log::info!("undo: {} stays: {e}", folder.display());
            }
            deliver(
                &tx,
                AppEvent::OpFinished {
                    verb: "op.undo",
                    result,
                    follow: Box::new(follow),
                },
            );
        });
        cx.notify();
    }

    // ───────────────────────── Execution and results ─────────────────────────

    /// Starts tracking an operation's progress (drawn by Arke instead of the Windows progress
    /// dialog).
    /// The background thread writes counts into the returned handle. `listed` adds it to the
    /// progress
    /// center and returns its id; `verb` is a locale key; `subject` is the first name and item
    /// count.
    fn track_op(
        &mut self,
        verb: &'static str,
        subject: Option<(String, usize)>,
        listed: bool,
        cx: &mut Context<Self>,
    ) -> (Option<u64>, Arc<crate::shell::OpProgress>) {
        let (job, progress) = if listed {
            let (id, progress) = crate::op_center::OpCenter::begin(cx, verb, subject);
            (Some(id), progress)
        } else {
            (None, Arc::new(crate::shell::OpProgress::default()))
        };
        self.running.show(Arc::clone(&progress), verb);
        (job, progress)
    }

    /// Shows the download of remote items for a program they were dropped on (#1433) like any copy
    /// of this pane: its card here, a row in the operation center. `told` says when it starts and
    /// ends; it hears nothing for a drop that needs none.
    pub(crate) fn follow_drop_copies(
        subject: Option<(String, usize)>,
        told: flume::Receiver<crate::remote_shell::DropCopy>,
        cx: &mut Context<Self>,
    ) {
        use crate::remote_shell::DropCopy;
        const VERB: &str = "op.copy";
        cx.spawn(async move |this, cx| {
            let Ok(DropCopy::Started(progress)) = told.recv_async().await else {
                return;
            };
            let ended = Arc::clone(&progress);
            let Ok(job) = this.update(cx, |this, cx| {
                let shown = Arc::clone(&progress);
                let job = crate::op_center::OpCenter::begin_with(cx, VERB, subject, shown);
                this.running.start();
                this.running.show(progress, VERB);
                cx.notify();
                job
            }) else {
                return;
            };
            let Ok(DropCopy::Ended(result)) = told.recv_async().await else {
                return;
            };
            let left = this.update(cx, |this, cx| {
                this.running.finish(Some(&ended));
                crate::op_center::OpCenter::finish(cx, job, VERB, &result);
                if let Err(err) = &result {
                    this.show_op_failure(VERB, err, None, None, Some(job), cx);
                }
                cx.notify();
            });
            if left.is_err() {
                log::debug!("the pane a drop was downloaded for is gone");
            }
        })
        .detach();
    }

    /// The error toast for a failed operation, with Retry (also in the operation center) when
    /// trying again can help. Items refused for lack of permission, where that permission can be
    /// asked for, are asked about instead (#586): on the operation's card (a copy, move or delete,
    /// listed in the operation center) or in a dialog (a rename or a new item); the toast reports
    /// only what else failed, if anything did. `denied` are the items refused inside a folder being
    /// copied or moved, with where they were going ([`denied_rerun`]).
    fn show_op_failure(
        &mut self,
        verb: &'static str,
        error: &ShellError,
        op: Option<&FileOp>,
        denied: Option<SettledOp>,
        job: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        // Nothing new to show: don't jump to the cursor later, when something else changes.
        self.scroll_to_cursor = None;
        // The toast gives a summary in the user's words; the log keeps one line of what failed
        // and what ran it.
        let ran = job.map(|id| crate::op_center::OpCenter::ran(cx, id));
        log::warn!(
            "{}",
            failure_log(
                verb,
                error,
                op,
                ran.as_deref().unwrap_or_default(),
                crate::platform::sys::drive_type
            )
        );
        // The job keeps every item that failed, whatever the toast goes on to report.
        let list = crate::shell::failure_list(error);
        if let (Some(job), Some(list)) = (job, list.clone()) {
            crate::op_center::OpCenter::set_failures(cx, job, list);
        }
        let placed = denied.map(Box::new);
        let elevate = match &placed {
            Some(placed) => op.map(|_| placed.op.clone()),
            None => op.and_then(|op| super::elevate::elevation_of(op, error)),
        }
        .filter(|op| self.services.shell.can_elevate(&admin_paths(op)));
        let rest;
        let (error, list) = match elevate {
            Some(elevate) => {
                let pane = cx.entity_id();
                match (job, op) {
                    (Some(job), Some(op)) => {
                        let done = crate::op_center::item_count(op)
                            .saturating_sub(super::elevate::failed_items(op, error));
                        crate::op_center::OpCenter::ask_admin(
                            cx, job, elevate, None, placed, done, pane,
                        );
                    }
                    _ => self.admin_ask = Some(elevate),
                }
                // Permission is all it lacked: nothing else to report.
                let Some(other) = super::elevate::other_failures(error) else {
                    return;
                };
                rest = other;
                (&rest, crate::shell::failure_list(&rest))
            }
            None => (error, list),
        };
        let retry = op.and_then(|op| retry_of(op, error));
        if let (Some(job), Some(op)) = (job, retry.clone()) {
            crate::op_center::OpCenter::set_retry(cx, job, op);
        }
        let summary = match (error, op) {
            (
                ShellError::Items { failed },
                Some(
                    FileOp::Delete { paths: roots, .. }
                    | FileOp::Copy { sources: roots, .. }
                    | FileOp::Move { sources: roots, .. },
                ),
            ) => crate::shell::items_failed_in(failed, roots),
            _ => error.to_string(),
        };
        let text = t!("ops.failed", op = t!(verb), error = summary).into_owned();
        self.error_failures = list.map(|list| (text.clone(), list));
        self.error = Some(text);
        self.error_action = retry.map(|op| super::ErrorAction::RetryOp(Box::new(op)));
        // The toast takes the keyboard if the list has it (`ErrorKeys`, #795).
        self.error_keys.take();
    }

    /// Runs a failed operation again on the items that failed (the error toast's and the
    /// operation center's Retry). Permanent deletes were confirmed the first time.
    pub(crate) fn retry_op(&mut self, op: FileOp, cx: &mut Context<Self>) {
        self.error = None;
        self.error_action = None;
        let announce = match &op {
            FileOp::Delete {
                paths,
                recycle: true,
            } => Some(Announce::Recycled(paths.len())),
            _ => None,
        };
        let follow = OpFollowUp {
            dest: self.current_path().map(PathBuf::from),
            announce,
            ..OpFollowUp::default()
        };
        self.run_op(op, follow, cx);
    }

    /// Runs an operation as administrator (#586): a copy or move settles its name conflicts with
    /// the user first, on the job's thread (`conflicts.rs`); the system's permission prompt is its
    /// only window, and there is nothing to undo (see `Shell::file_op_elevated`). `job` is the
    /// card's job, which runs again with this progress handle; without one (a rename or a new
    /// item, from its dialog) it isn't listed in the operation center: the dialog shows the wait.
    /// `names` has the job's answers about names taken, which it doesn't ask about again.
    pub(super) fn run_elevated(
        &mut self,
        op: FileOp,
        job: Option<(u64, Arc<crate::shell::OpProgress>)>,
        names: Names,
        cx: &mut Context<Self>,
    ) {
        let env = self.job_env(false, cx);
        let tx = self.events_tx.clone();
        self.running.start();
        self.notice.text = None;
        let verb = op.verb();
        let (job, progress) = match job {
            Some((id, progress)) => {
                self.running.show(Arc::clone(&progress), verb);
                (Some(id), progress)
            }
            None => self.track_op(verb, op.subject(), false, cx),
        };
        let dest = match &op {
            FileOp::Copy { dest, .. } | FileOp::Move { dest, .. } => Some(dest.clone()),
            _ => None,
        };
        // A renamed or new item is selected once it is there, as after any rename.
        let select = match &op {
            FileOp::Rename { new_name, .. } => vec![Arc::from(new_name.as_str())],
            FileOp::NewFolder { name, .. } | FileOp::NewFile { name, .. } => {
                vec![Arc::from(name.as_str())]
            }
            _ => Vec::new(),
        };
        let follow = OpFollowUp {
            dest: self.current_path().map(PathBuf::from),
            select,
            elevated: true,
            ..OpFollowUp::default()
        };
        spawn_thread("file-op-elevated", move || {
            let listening = super::bin_ask::listen(&op, &progress, &tx, &env.fs);
            let (result, landed) = env.run_elevated(&op, &progress, &names);
            let (follow, op) = follow.after_bin_ask(op, listening.answered(), &result);
            let refused = progress.refused.load(std::sync::atomic::Ordering::Relaxed);
            deliver(
                &tx,
                AppEvent::OpFinished {
                    verb,
                    result,
                    follow: Box::new(OpFollowUp {
                        job,
                        arrive: dest.zip(landed),
                        op: Some(Box::new(op)),
                        refused,
                        ..follow
                    }),
                },
            );
        });
        cx.notify();
    }

    /// "Copy without them": runs the items kept back for properties the destination can't keep
    /// again, without those properties, into the same places. Recorded for Ctrl+Z like any
    /// operation.
    pub(super) fn run_without_properties(&mut self, ask: PropertiesAsk, cx: &mut Context<Self>) {
        use arke_core::path::key as path_key;
        let PropertiesAsk { rerun, dest, .. } = ask;
        let env = self.job_env(false, cx);
        let tx = self.events_tx.clone();
        self.running.start();
        self.notice.text = None;
        let verb = rerun.op.verb();
        let (job, progress) = self.track_op(verb, rerun.op.subject(), true, cx);
        // What redoes it: the same operation, when every item went straight into the
        // destination under its own name (then it reads as one).
        let plain = match &rerun.op {
            FileOp::Copy { dest: into, .. } | FileOp::Move { dest: into, .. } => {
                let into = path_key(into);
                rerun
                    .items
                    .iter()
                    .all(|i| i.landing == Landing::Free && path_key(&i.folder) == into)
            }
            _ => false,
        };
        let follow = OpFollowUp {
            dest,
            ..OpFollowUp::default()
        };
        spawn_thread("file-op-without-properties", move || {
            let (result, undo) = env.run_settled(&rerun, &progress);
            deliver(
                &tx,
                AppEvent::OpFinished {
                    verb,
                    result,
                    follow: Box::new(OpFollowUp {
                        undo,
                        job,
                        op: plain.then(|| Box::new(rerun.op)),
                        ..follow
                    }),
                },
            );
        });
        cx.notify();
    }

    /// "Skip": the items kept back for properties the destination can't keep stay out, reported
    /// like any other item the operation couldn't do.
    /// Skip: the items kept back are left out, as the user chose. Said by a notice, not reported as
    /// a failure (the operation's other failures were reported when it finished).
    pub(super) fn skip_without_properties(
        &mut self,
        failed: &[crate::shell::ItemFailure],
        cx: &mut Context<Self>,
    ) {
        let names: Vec<String> = failed
            .iter()
            .map(|f| super::confirm::item_name(&f.path))
            .collect();
        let text = match names.as_slice() {
            [] => return,
            [one] => t!("ops.lossy_skipped_one", name = one.as_str()),
            many => t!(
                "ops.lossy_skipped_many",
                count = arke_core::format::format_count(many.len()),
                names = super::confirm::some_names(many)
            ),
        };
        self.notice.text = Some(text.into_owned());
        cx.notify();
    }

    pub(crate) fn run_op(&mut self, op: FileOp, follow: OpFollowUp, cx: &mut Context<Self>) {
        let env = JobEnv {
            merged: follow.merged.clone(),
            ..self.job_env(false, cx)
        };
        let tx = self.events_tx.clone();
        self.running.start();
        self.notice.text = None;
        // The items may leave the list before the operation reports it is done (the watcher can be
        // first): the item that takes their place is already awaited then, so what showed the
        // selection (Quick Look) moves on to it instead of finding nothing and closing.
        if let Some(deleted) = &follow.deleted {
            self.awaited.reselect = Some(deleted.clone());
        }
        let (job, progress) = self.track_op(op.verb(), op.subject(), op.listed(), cx);
        spawn_thread("file-op", move || {
            let (follow, op) = follow.around_unlisted(op, &*env.fs);
            if let Some(folder) = &follow.into_new {
                // Redone: the folder went with the undo. Still there, it stayed.
                env.make_folder_again(folder);
            }
            let listening = super::bin_ask::listen(&op, &progress, &tx, &env.fs);
            let (result, undo, _, _, reruns) = env.run(&op, &progress);
            let (follow, op) = follow.after_bin_ask(op, listening.answered(), &result);
            let follow = follow.looked_after(&op, &result, &*env.fs);
            // A new file of a type: given its start before it shows to be renamed (#735).
            if let (Ok(OpOutcome::Done), Some(fill), FileOp::NewFile { parent, name }) =
                (&result, &follow.fill, &op)
                && let made = made_item(undo.as_ref(), &parent.join(name))
                && let Err(e) = env.shell.fill_new_file(&made, fill)
            {
                log::warn!("new {name}: not filled: {e}");
            }
            // Windows asked whether to delete them for good: not "moved to the Recycle Bin".
            let for_good = &progress.deleted_for_good;
            let announce = follow
                .announce
                .filter(|_| !for_good.load(std::sync::atomic::Ordering::Relaxed));
            deliver(
                &tx,
                AppEvent::OpFinished {
                    verb: op.verb(),
                    result,
                    follow: Box::new(OpFollowUp {
                        undo,
                        job,
                        op: Some(Box::new(op)),
                        reruns,
                        announce,
                        ..follow
                    }),
                },
            );
        });
        cx.notify();
    }

    /// Selects items that just arrived in this folder (a copy or move from either pane), like a
    /// paste does, and scrolls to them. Names not listed yet are picked up when they appear.
    pub(crate) fn select_arrived(&mut self, names: Vec<Arc<str>>, cx: &mut Context<Self>) {
        self.selection = Selection::default();
        self.selection.select_names(names);
        self.scroll_to_cursor = Some(ScrollStrategy::Nearest);
        self.resolve_cursor();
        cx.notify();
    }

    /// Whether the user must see `event`, from an operation whose tab closed: a question or a
    /// failure (not the user declining to run it as administrator).
    pub(crate) fn needs_user(event: &AppEvent) -> bool {
        match event {
            AppEvent::ConflictAsk(_) | AppEvent::BinAsk(_) => true,
            // Or what the user agreed to delete permanently is still to be.
            AppEvent::OpFinished { result, follow, .. } => {
                (result.is_err() && !follow.refused) || !follow.purge.is_empty()
            }
            AppEvent::ExtractDone { result, .. } => result.is_err(),
            AppEvent::CompressDone { result, .. } => result.is_err(),
            _ => false,
        }
    }

    /// Takes over what an operation reports after its own tab closed (`finish_first.rs`).
    /// `opened`: this window opened for it, so a failure also shows the operation list, which
    /// the new window's first folder doesn't clear like a toast.
    pub(crate) fn adopt(&mut self, event: AppEvent, opened: bool, cx: &mut Context<Self>) {
        let failed = !matches!(event, AppEvent::ConflictAsk(_) | AppEvent::BinAsk(_));
        let archive = match &event {
            AppEvent::ExtractDone { job, result, .. } => {
                result.as_ref().err().map(|e| (*job, "op.extract", e))
            }
            AppEvent::CompressDone { job, result, .. } => {
                result.as_ref().err().map(|e| (*job, "op.compress", e))
            }
            _ => None,
        };
        if let Some((job, verb, error)) = archive {
            let failure: Result<OpOutcome, _> = Err(error);
            crate::op_center::OpCenter::finish(cx, job, verb, &failure);
            self.error = Some(error.to_string());
            cx.notify();
        } else {
            if failed {
                // It ends as if it had started here.
                self.running.start();
            }
            self.handle_event(event, cx);
        }
        if failed && opened {
            self.open_ops(cx);
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one place that settles every finished operation, outcome by outcome"
    )]
    pub(super) fn handle_op_finished(
        &mut self,
        verb: &'static str,
        result: Result<OpOutcome, crate::shell::ShellError>,
        mut follow: OpFollowUp,
        cx: &mut Context<Self>,
    ) {
        // Not deleted after all (failed, cancelled, kept back for a question): nothing is awaited
        // to leave the list. What goes on (the rest, run again after the question) awaits again.
        if follow.deleted.is_some() && !matches!(result, Ok(OpOutcome::Done)) {
            self.awaited.reselect = None;
        }
        let purge = (!follow.purge.is_empty()).then(|| {
            let paths = std::mem::take(&mut follow.purge);
            (paths, OpFollowUp::purge_part(&follow))
        });
        // The card goes back to a job still running, if this one was the one it showed.
        let ended = follow.job.and_then(|id| {
            crate::op_center::OpCenter::jobs(cx)
                .iter()
                .find(|job| job.id == id)
                .map(|job| Arc::clone(&job.progress))
        });
        self.running.finish(ended.as_ref());
        if follow.refused {
            match follow.job {
                Some(id) => crate::op_center::OpCenter::admin_refused(cx, id),
                None => self.admin_dialog_answered(true),
            }
            cx.notify();
            return;
        }
        if follow.elevated && follow.job.is_none() {
            self.admin_dialog_answered(false);
        }
        // Delete, copy and move change free space, so refresh the sidebar capacity bars.
        self.refresh_disk_space();
        if matches!(verb, "recycle.restore" | "op.recycle") {
            // Items moved out of the bin by a paste, or into it by a delete: the Recycle Bin page
            // lists it again (#1881).
            crate::recycle_bin::bin_changed(cx);
        }
        // Shelf items may have been moved or deleted.
        self.recheck_shelf(cx);
        if let Some(id) = follow.job {
            if let Some(subject) = follow.subject.clone() {
                crate::op_center::OpCenter::set_subject(cx, id, subject);
            }
            let nothing_fit = purge.is_some()
                && follow
                    .op
                    .as_deref()
                    .is_some_and(|op| crate::op_center::item_count(op) == 0);
            if nothing_fit {
                // It only asked: the permanent delete has a row of its own.
                crate::op_center::OpCenter::forget(cx, id);
            } else {
                crate::op_center::OpCenter::finish(cx, id, verb, &result);
            }
        }
        // Record whatever completed, even on cancel, so Ctrl+Z can undo it.
        let redo = follow
            .op
            .as_ref()
            .zip(follow.undo.as_ref())
            .and_then(|(op, undo)| crate::shell::redo_of(op, undo));
        let undo_id = follow
            .undo
            .clone()
            .map(|undo| UndoHistory::push(cx, verb, undo, redo, follow.redone.is_none()))
            .or_else(|| follow.restore.and_then(|restore| restore.record(cx)));
        if undo_id.is_some() && (follow.into_new.is_some() || follow.merged.is_some()) {
            UndoHistory::last_moved(cx, follow.into_new.clone(), follow.merged.clone());
        }
        if undo_id.is_none() && follow.merged_gone {
            // An empty folder merged into another: nothing was moved that could be moved back.
            UndoHistory::push_blocked(cx, verb);
        }
        if let (Some(job), Some(undo)) = (follow.job, undo_id) {
            crate::op_center::OpCenter::set_undo(cx, job, undo);
        }
        if let (Some((id, verb)), Err(ShellError::ChangedSince { .. })) = (follow.undoing, &result)
        {
            UndoHistory::block(cx, id, verb);
        }
        // Undone completely: Ctrl+Y can redo it.
        if let (Some(redo), Ok(OpOutcome::Done)) = (follow.redo.clone(), &result) {
            let (original, op) = *redo;
            let (into_new, merged) = (follow.into_new.clone(), follow.merged.clone());
            let redo_id = RedoStack::push(cx, original, Again::Op(op), into_new, merged);
            if let Some(job) = follow.job {
                crate::op_center::OpCenter::set_redo(cx, job, redo_id);
            }
        }
        if let (Some(announce), Ok(OpOutcome::Done)) = (follow.announce, &result) {
            let text = announce.text();
            self.notice.undo = undo_id.map(|id| (text.clone(), id));
            self.notice.text = Some(text);
        }
        self.finish_rename_in_flight(
            follow.op.as_deref(),
            matches!(result, Ok(OpOutcome::Done)),
            cx,
        );
        // Tabs on a renamed folder, in any window, and the favorites go on to its new path.
        let renamed = match follow.op.as_deref() {
            Some(op) => renamed_paths(op, follow.undo.as_ref(), &result),
            None => renamed_back(follow.renamed_back, &result),
        };
        if !renamed.is_empty() {
            // Later: this pane is one of those that may follow.
            cx.defer(move |cx| crate::workspace::follow_own_renames(&renamed, cx));
        }
        let here = follow.dest.is_none() || follow.dest.as_deref() == self.current_path();
        // Servers and WSL folders send no change notifications (#804): relist to show what the
        // operation changed.
        let current = self.current_path().map(Path::to_path_buf);
        if let Some(folder) = current.filter(|p| sends_no_changes(p)) {
            self.reload(cx);
            // Nor does the other pane on this folder hear of it: the window has it relist.
            cx.emit(super::ExplorerEvent::RemoteChanged(folder));
        } else if follow.dest.is_some() && here && matches!(result, Ok(OpOutcome::Done)) {
            self.expect_change_notice(cx);
        }
        if let Some(other) = follow
            .touched
            .clone()
            .filter(|p| sends_no_changes(p) && Some(p.as_path()) != self.current_path())
        {
            cx.emit(super::ExplorerEvent::RemoteChanged(other));
        }
        // The sidebar's tree shows folders that arrived or came back, where no pane's watcher
        // would tell it; also when only some did.
        let arrived_in = follow.arrive.iter().map(|(dir, _)| dir);
        for dir in follow.undone_in.iter().chain(arrived_in) {
            cx.emit(super::ExplorerEvent::FolderRescanned(dir.clone()));
        }
        // Copied or moved items: select them where they landed.
        if let (Ok(OpOutcome::Done), false, Some((dir, names))) =
            (&result, follow.handed_off, follow.arrive)
            && !names.is_empty()
        {
            if self.current_path() == Some(dir.as_path()) {
                self.select_arrived(names, cx);
            } else {
                cx.emit(super::ExplorerEvent::Arrived { dir, names });
            }
        }
        if let Some(op) = follow.op.as_deref() {
            let mut gone = removed_paths(op, &result);
            gone.extend(follow.merged.clone().filter(|_| follow.merged_gone));
            self.forget_search_hits(&gone, cx);
            // The sidebar's tree drops them now, not when a watcher gets round to it (#914).
            if !gone.is_empty() {
                cx.emit(super::ExplorerEvent::PathsGone(gone));
            }
        }
        let recycled = matches!(
            follow.op.as_deref(),
            Some(FileOp::Delete { recycle: true, .. })
        );
        let rename_again = follow.rename_again.take();
        let Reruns { lossy, denied } = follow.reruns.take().map_or_default(|reruns| *reruns);
        // What a failure offers to try again: nothing after running as administrator.
        let failed_op = follow.op.as_deref().filter(|_| !follow.elevated);
        match result {
            // Too big for the Recycle Bin, or no Recycle Bin takes them: kept, and
            // Arke asks about deleting them permanently (instead of the error toast); other
            // failures still show theirs.
            Err(ShellError::Items { failed })
                if recycled && failed.iter().any(|f| kept_from_bin(f).is_some()) =>
            {
                use super::confirm::NoBinWhy;
                let why = if failed
                    .iter()
                    .any(|f| kept_from_bin(f) == Some(NoBinWhy::NoBin))
                {
                    NoBinWhy::NoBin
                } else {
                    NoBinWhy::TooBig
                };
                let (big, rest): (Vec<_>, Vec<_>) =
                    failed.into_iter().partition(|f| kept_from_bin(f).is_some());
                let purge_follow = OpFollowUp {
                    dest: follow.dest.clone(),
                    deleted: follow.deleted.clone(),
                    ..OpFollowUp::default()
                };
                let big = big.into_iter().map(|f| f.path);
                match &mut self.too_big_ask {
                    // Another recycle's are still waiting: ask about all of them at once, as
                    // having no Recycle Bin when any of them has none.
                    Some((waiting, _, asked)) => {
                        waiting.extend(big);
                        if why == NoBinWhy::NoBin {
                            *asked = why;
                        }
                    }
                    None => self.too_big_ask = Some((big.collect(), purge_follow, why)),
                }
                if rest.is_empty() {
                    self.scroll_to_cursor = None;
                } else {
                    let rest = ShellError::Items { failed: rest };
                    self.show_op_failure(verb, &rest, failed_op, None, follow.job, cx);
                }
            }
            // Properties the destination can't keep: kept back, and Arke asks about going on
            // without them, as File Explorer does (instead of the error toast); other failures
            // still show theirs.
            Err(ShellError::Items { failed })
                if lossy
                    .as_ref()
                    .is_some_and(|rerun| failed.iter().any(|f| reruns(rerun, f))) =>
            {
                let (lost, rest): (Vec<_>, Vec<_>) = failed
                    .into_iter()
                    .partition(|f| lossy.as_ref().is_some_and(|rerun| reruns(rerun, f)));
                if let Some(rerun) = lossy {
                    self.properties_ask.push(PropertiesAsk {
                        rerun,
                        failed: lost,
                        dest: follow.dest.clone(),
                    });
                }
                if rest.is_empty() {
                    self.scroll_to_cursor = None;
                } else {
                    let rest = ShellError::Items { failed: rest };
                    self.show_op_failure(verb, &rest, failed_op, denied, follow.job, cx);
                }
            }
            Err(error) => {
                // The typed name comes back in its box (see `poll_rename_again`), unless it was
                // sent as administrator or the folder shown is another one by now.
                let again = rename_again
                    .filter(|_| here && !follow.elevated && name_can_be_retyped(&error));
                match (again, follow.instead, failed_op, follow.dest) {
                    // Or Arke asks what to do about a name something else has.
                    (
                        Some(again),
                        Some(instead),
                        Some(FileOp::Rename { path, new_name }),
                        Some(folder),
                    ) => {
                        let taken = TakenName {
                            path: path.clone(),
                            name: new_name.clone(),
                            instead,
                            error,
                            folder,
                            again: *again,
                        };
                        self.ask_instead(taken, follow.job, cx);
                    }
                    (again, ..) => {
                        self.show_op_failure(verb, &error, failed_op, denied, follow.job, cx);
                        if let Some(again) = again {
                            self.awaited.rename_again = Some(*again);
                        }
                    }
                }
            }
            Ok(OpOutcome::Cancelled) => {
                self.scroll_to_cursor = None;
                self.notice.text = Some(t!("ops.cancelled", op = t!(verb)).into_owned());
            }
            Ok(OpOutcome::Done) if here => {
                let moved_on = follow.select_if_still
                    && !follow.select.iter().all(|n| self.selection.contains(n));
                if !follow.select.is_empty() && !moved_on {
                    self.selection = Selection::default();
                    self.selection.select_names(follow.select);
                    self.scroll_to_cursor = Some(ScrollStrategy::Nearest);
                }
                if let Some(rename) = follow.rename {
                    self.awaited.rename_when_appears = Some(rename);
                }
                if let Some(deleted) = follow.deleted {
                    self.selection.clear();
                    self.awaited.reselect = Some(deleted);
                    self.try_reselect_after_delete();
                }
                self.resolve_cursor();
            }
            Ok(OpOutcome::Done) => {}
        }
        if let Some((paths, follow)) = purge {
            // What was recycled keeps its notice, with Undo.
            let notice = self.notice.text.take();
            let op = FileOp::Delete {
                paths,
                recycle: false,
            };
            self.run_op(op, follow, cx);
            self.notice.text = notice;
        }
        cx.notify();
    }
}

/// Splits `paths` into those whose deletion can go to the Recycle Bin and those Windows would
/// delete permanently, asking `has_bin` once per drive or share instead of once per item. The
/// answer depends only on the path's root, and asking reads drive info and the registry on the
/// UI thread, which for a few thousand selected items was a noticeable wait after Delete. Paths
/// without a root (relative ones) are asked one by one.
pub(super) fn split_by_recycle_bin(
    paths: Vec<PathBuf>,
    has_bin: impl Fn(&Path) -> bool,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    // A few drives at most: a list beats hashing.
    let mut roots: Vec<(OsString, bool)> = Vec::new();
    paths.into_iter().partition(|path| {
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            return has_bin(path.as_path());
        };
        let root = prefix.as_os_str();
        if let Some(&(_, bin)) = roots.iter().find(|(r, _)| r.as_os_str() == root) {
            return bin;
        }
        let bin = has_bin(path.as_path());
        roots.push((root.to_os_string(), bin));
        bin
    })
}

/// The folders `undo` puts items back in or takes them out of, each once.
fn undone_in(undo: &Undo) -> Vec<PathBuf> {
    let parent = |path: &Path| path.parent().map(Path::to_path_buf);
    let folders: HashSet<PathBuf> = match undo {
        Undo::PutBack(items) => items
            .iter()
            .flat_map(|i| [Some(i.parent.clone()), parent(Path::new(&i.now))])
            .flatten()
            .collect(),
        Undo::Remove(paths) => paths.iter().filter_map(|p| parent(p)).collect(),
    };
    folders.into_iter().collect()
}

/// First name and item count of an undo, for the progress center title.
fn undo_subject(undo: &Undo) -> Option<(String, usize)> {
    let first = match undo {
        Undo::PutBack(items) => items.first().map(|i| i.name.clone()),
        Undo::Remove(paths) => paths
            .first()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned()),
    }?;
    Some((first, undo.len()))
}

/// The file or folder an operation asked to make `asked` made, to put something in it: the one it
/// reported, since the system gives it another name where `asked` is taken by an item the list
/// doesn't show, and that one must be left alone.
fn made_item(undo: Option<&Undo>, asked: &Path) -> PathBuf {
    let made = match undo {
        Some(Undo::Remove(made)) => made.first(),
        _ => None,
    };
    made.map_or_else(|| asked.to_path_buf(), Clone::clone)
}

/// Whether a path the clipboard lists for a paste isn't there: just a name (a virtual machine's
/// tools list only that), or a path to nothing (#678). A place on a server, a phone or in an
/// archive is a whole path too, though Windows doesn't call it absolute. Background thread.
fn absent(fs: &dyn arke_core::Fs, path: &Path) -> bool {
    !(path.is_absolute() || arke_core::site::off_disk(path))
        || fs
            .stat(path)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// After a paste of the items `cut`, on the clipboard as `seq`, that didn't move them all: those
/// still where they were are what stays cut, so pasting again moves them instead of failing on
/// the ones that are gone (#2703). Background thread.
fn keep_cut(
    cut: &[PathBuf],
    seq: u32,
    shell: &dyn crate::shell::Shell,
    fs: &dyn arke_core::Fs,
    tx: &flume::Sender<AppEvent>,
) {
    let left: Vec<PathBuf> = cut.iter().filter(|p| !absent(fs, p)).cloned().collect();
    // None moved, or something else was copied meanwhile.
    if left.len() == cut.len() || shell.clipboard_seq() != seq {
        return;
    }
    if left.is_empty() {
        shell.clear_clipboard_if(seq);
        return;
    }
    let files = ClipboardFiles {
        paths: left,
        cut: true,
    };
    match shell.set_clipboard_files(&files) {
        Ok(now) => {
            let left = AppEvent::CutLeft {
                from: seq,
                seq: now,
                left: files.paths,
            };
            let _ = tx.send(left);
        }
        Err(error) => log::warn!("clipboard: the items still cut can't be kept: {error}"),
    }
}

/// [`paste_not_there`] into a zip, which the clipboard's data object can't be pasted into: the
/// files come to a folder of Arke's own, and go on from there.
fn paste_not_there_into_zip(
    paths: &[PathBuf],
    dest: &Path,
    env: &JobEnv,
    progress: &Arc<OpProgress>,
    follow: &mut OpFollowUp,
) -> Result<OpOutcome, ShellError> {
    let stage = super::new_drop_folder()?;
    let brought = paste_not_there(paths, &stage, env, progress, follow);
    // What that made is in the folder that goes.
    follow.undo = None;
    let result = if matches!(brought, Ok(OpOutcome::Done)) {
        let items = std::fs::read_dir(&stage).into_iter().flatten().flatten();
        let op = FileOp::Move {
            sources: items.map(|item| item.path()).collect(),
            dest: dest.to_path_buf(),
        };
        run_pasted(op, env, progress, follow)
    } else {
        brought
    };
    let _ = std::fs::remove_dir_all(&stage);
    result
}

/// Makes the file `name` with `bytes` in the folder `dest` of a zip. Nothing there is filled in
/// later, so the file is complete before it goes in. Background thread.
fn new_file_in_zip(
    dest: &Path,
    name: &str,
    bytes: &[u8],
    env: &JobEnv,
    progress: &Arc<OpProgress>,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    let stage = match super::new_drop_folder() {
        Ok(stage) => stage,
        Err(error) => return (Err(error.into()), None),
    };
    let file = stage.join(name);
    let made = match std::fs::write(&file, bytes) {
        Ok(()) => {
            let op = FileOp::Move {
                sources: vec![file],
                dest: dest.to_path_buf(),
            };
            let (result, undo, ..) = env.run(&op, progress);
            (result, undo)
        }
        Err(error) => (Err(error.into()), None),
    };
    let _ = std::fs::remove_dir_all(&stage);
    made
}

/// Runs `op`, a paste's copy or move, and keeps what the follow-up needs of it: what landed (to
/// select), how to undo it, and the op itself. Background thread.
fn run_pasted(
    op: FileOp,
    env: &JobEnv,
    progress: &Arc<OpProgress>,
    follow: &mut OpFollowUp,
) -> Result<OpOutcome, ShellError> {
    let (result, undo, handed_off, landed, reruns) = env.run(&op, progress);
    if let Some(names) = landed {
        follow.select = names;
    }
    follow.undo = undo;
    follow.reruns = reruns;
    follow.op = Some(Box::new(op));
    follow.handed_off = handed_off;
    result
}

/// Pastes files the clipboard lists that aren't there into `dest` (#678), a virtual machine's.
/// Outside it (on the host, of files copied inside), the clipboard's data object goes to the copy
/// engine ([`JobEnv::run_clipboard_object`]), which makes VMware's tools bring them over. Inside
/// it, the engine fails before copying anything: there the tools bring them over only for the
/// shell's own copy ([`crate::platform::sys::bring_over_files`]), and Arke then copies them from
/// where they came like any paste. The listed names are what to select afterwards. Background
/// thread.
fn paste_not_there(
    paths: &[PathBuf],
    dest: &Path,
    env: &JobEnv,
    progress: &Arc<OpProgress>,
    follow: &mut OpFollowUp,
) -> Result<OpOutcome, ShellError> {
    log::info!(
        "paste: {} listed, not there; the clipboard's data object goes to the copy engine",
        paths.len()
    );
    follow.pasting(paths);
    let _ole = crate::platform::sys::clipboard_thread();
    let (result, undo) = env.run_clipboard_object(dest, progress);
    let error = match (result, undo) {
        (Err(error), None) => error,
        (result, undo) => {
            follow.undo = undo;
            return result;
        }
    };
    log::info!(
        "paste: the copy engine copied nothing ({error}); the shell's copy brings them over"
    );
    let started = std::time::Instant::now();
    match crate::platform::sys::bring_over_files(paths, dest, progress)? {
        crate::shell::BroughtOver::Cancelled => Ok(OpOutcome::Cancelled),
        crate::shell::BroughtOver::Copied => Ok(OpOutcome::Done),
        crate::shell::BroughtOver::Here(sources) => {
            log::info!(
                "paste: {} brought over in {:?}; copied from there",
                sources.len(),
                started.elapsed()
            );
            // The bytes brought over were shown as they came; the copy counts its own, and its
            // speed and time left are its own too.
            progress
                .bytes
                .store(0, std::sync::atomic::Ordering::Relaxed);
            progress
                .restart
                .store(true, std::sync::atomic::Ordering::Relaxed);
            let op = FileOp::Copy {
                sources,
                dest: dest.to_path_buf(),
            };
            run_pasted(op, env, progress, follow)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failed operation leaves one WARN line in the log: what it was, what kind of place the
    /// items were in, the error code and what ran it; never a name from the user's disk.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn a_failed_operation_leaves_one_line_without_names() {
        use arke_core::failure::FailReason;
        let failure = |path: &str, code: u32| {
            ItemFailure::new(PathBuf::from(path), FailReason::AccessDenied, String::new())
                .with_code(code)
        };
        let error = ShellError::Items {
            failed: vec![
                failure(r"C:\Users\bob\taxes.docx", 5),
                failure(r"C:\Users\bob\notes.txt", 5),
                failure(r"C:\Users\bob\todo.md", 5),
                failure(r"\\nas\share\photos\a.jpg", 53),
            ],
        };
        let op = FileOp::Copy {
            sources: vec![PathBuf::from(r"C:\Users\bob\taxes.docx")],
            dest: PathBuf::from(r"\\nas\share\photos"),
        };
        let line = failure_log(
            "op.copy",
            &error,
            Some(&op),
            &["fast copy", "copy engine"],
            |_| 3,
        );
        assert!(!line.contains('\n'), "{line}");
        for name in ["taxes", "bob", "photos", "nas", "share", "docx"] {
            assert!(!line.contains(name), "{name}: {line}");
        }
        assert!(line.contains("op.copy"), "{line}");
        assert!(line.contains("3x 5 access denied on local drive"), "{line}");
        assert!(
            line.contains("1x 53 network path lost on UNC path"),
            "{line}"
        );
        assert!(line.contains("fast copy + copy engine"), "{line}");
    }

    /// #678: a bare name, or a path to nothing, is a file not there; a file that is there isn't.
    #[test]
    fn a_listed_file_not_there_is_absent() {
        let fs = arke_core::fs::RealFs;
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().join("here.txt");
        std::fs::write(&here, "x").unwrap();
        assert!(!absent(&fs, &here));
        assert!(absent(&fs, &dir.path().join("gone.txt")));
        assert!(absent(&fs, Path::new("folder-test")), "just a name");
        assert!(absent(&fs, Path::new("file-test.bin")));
        // A phone's or a server's file copied in Arke: there, though not an absolute path.
        let fake = arke_core::fake::FakeFs::new();
        let photo = arke_core::Entry::new("a.jpg", arke_core::EntryKind::File, 1, None, 0);
        fake.insert_dir("mtp://phone/Internal", vec![photo]);
        assert!(!absent(&*fake, Path::new("mtp://phone/Internal/a.jpg")));
        assert!(absent(&*fake, Path::new("mtp://phone/Internal/gone.jpg")));
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn the_recycle_bin_is_asked_about_once_per_drive() {
        let asked = std::cell::RefCell::new(Vec::new());
        let has_bin = |p: &Path| {
            asked.borrow_mut().push(p.to_path_buf());
            !p.starts_with(r"D:\") && !p.starts_with(r"\\server\share")
        };
        let paths: Vec<PathBuf> = [
            r"C:\a\1",
            r"D:\x",
            r"C:\a\2",
            r"\\server\share\y",
            r"D:\z",
            r"C:\b\3",
            "relative",
            r"\\server\share\w",
        ]
        .map(PathBuf::from)
        .into();
        let (bin, no_bin) = split_by_recycle_bin(paths, has_bin);
        assert_eq!(
            bin,
            [r"C:\a\1", r"C:\a\2", r"C:\b\3", "relative"].map(PathBuf::from)
        );
        assert_eq!(
            no_bin,
            [r"D:\x", r"\\server\share\y", r"D:\z", r"\\server\share\w"].map(PathBuf::from)
        );
        assert_eq!(
            asked.into_inner(),
            [r"C:\a\1", r"D:\x", r"\\server\share\y", "relative"].map(PathBuf::from),
            "once per drive or share, and for each path without one"
        );
    }

    #[test]
    fn copies_pair_with_their_sources_in_order_or_by_name() {
        let a = Path::new("a");
        let sources = [a.join("x.txt"), a.join("y")];
        // Renamed on collision: order decides.
        let renamed = [a.join("x - Copy.txt"), a.join("y - Copy")];
        assert_eq!(
            pair_copies(&sources, a, &renamed),
            [
                (sources[0].clone(), Some(renamed[0].clone())),
                (sources[1].clone(), Some(renamed[1].clone())),
            ]
        );
        // Cancelled after the first, with a nested item reported too: by name.
        let b = Path::new("b");
        let partial = [b.join("X.TXT"), b.join("X.TXT").join("inner")];
        let b_slash = format!("b{}", std::path::MAIN_SEPARATOR);
        assert_eq!(
            pair_copies(&sources, Path::new(&b_slash), &partial),
            [
                (sources[0].clone(), Some(partial[0].clone())),
                (sources[1].clone(), None),
            ]
        );
    }

    fn failure(path: &str, reason: arke_core::failure::FailReason) -> crate::shell::ItemFailure {
        crate::shell::ItemFailure::new(PathBuf::from(path), reason, "Some reason".into())
    }

    /// Retry takes the selected items that failed (a folder for a failure inside it), and only
    /// when retrying can help; search results drop everything else that went.
    #[test]
    fn retry_and_removed_items_after_a_partial_delete() {
        use arke_core::failure::FailReason;
        let t =
            |rel: &str| -> PathBuf { rel.split('/').fold(PathBuf::from("t"), |p, n| p.join(n)) };
        let at = |rel: &str| t(rel).to_string_lossy().into_owned();
        let paths: Vec<PathBuf> = ["a.txt", "dir", "ok.txt", "x."].map(t).to_vec();
        let op = FileOp::Delete {
            paths: paths.clone(),
            recycle: true,
        };
        let partial = || ShellError::Items {
            failed: vec![
                failure(&at("a.txt"), FailReason::InUse),
                failure(&at("dir/inner/held.txt"), FailReason::AccessDenied),
                failure(&at("x."), FailReason::BadName),
            ],
        };
        assert_eq!(
            retry_of(&op, &partial()),
            Some(FileOp::Delete {
                paths: vec![t("a.txt"), t("dir")],
                recycle: true,
            })
        );
        // A name the Recycle Bin can't take fails the same way every time.
        let names_only = ShellError::Items {
            failed: vec![failure(&at("x."), FailReason::BadName)],
        };
        assert_eq!(retry_of(&op, &names_only), None);
        assert_eq!(retry_of(&op, &ShellError::Unsupported), None);

        assert_eq!(removed_paths(&op, &Err(partial())), [t("ok.txt")]);
        assert_eq!(removed_paths(&op, &Ok(OpOutcome::Done)), paths);
        assert!(removed_paths(&op, &Ok(OpOutcome::Cancelled)).is_empty());
    }

    /// One failure reads as one sentence naming the file; several are counted and listed (the
    /// first three); in-use failures say what to do.
    #[test]
    fn failure_reports_name_the_items_and_say_what_to_do() {
        use crate::shell::{Holder, items_failed};
        use arke_core::failure::FailReason;
        let at = |name: &str| Path::new("t").join(name).to_string_lossy().into_owned();
        let mut held = failure(&at("report.docx"), FailReason::InUse);
        held.holders = vec![
            Holder {
                app: "Microsoft Word".into(),
                pid: 1234,
            },
            Holder {
                app: "Backup".into(),
                pid: 99,
            },
            Holder {
                app: "Indexer".into(),
                pid: 7,
            },
        ];
        let apps = format!(
            "{}{}{}{}",
            t!("fail.app_pid", app = "Microsoft Word", pid = 1234),
            t!("ops.list_separator"),
            t!("fail.app_pid", app = "Backup", pid = 99),
            t!("fail.more_apps", count = 1)
        );
        let held_text = t!("fail.in_use_by", name = "report.docx", apps = apps).into_owned();
        assert_eq!(crate::shell::failure_text(&held), held_text);
        assert_eq!(
            items_failed(std::slice::from_ref(&held)),
            format!(
                "{held_text}{}{}",
                t!("fail.sentence_gap"),
                t!("fail.hint_close")
            )
        );

        let denied = failure(&at("secret.txt"), FailReason::AccessDenied);
        assert_eq!(
            crate::shell::failure_text(&denied),
            t!("fail.access_denied", name = "secret.txt")
        );
        let other = failure(&at("odd.bin"), FailReason::Other);
        assert_eq!(
            crate::shell::failure_text(&other),
            t!("error.path", path = "odd.bin", error = "Some reason")
        );
        let many = [
            denied,
            other,
            failure(&at("long"), FailReason::PathTooLong),
            failure(&at("fourth"), FailReason::DiskFull),
        ];
        let text = items_failed(&many);
        assert!(text.contains("secret.txt") && text.contains("odd.bin") && text.contains("long"));
        assert!(!text.contains("fourth"), "only the first three: {text}");
        assert!(text.contains(&*t!("fail.more_items", count = 1)), "{text}");
        assert!(!text.contains(&*t!("fail.hint_close")), "{text}");

        let bin = [failure(r"\\server\share\x.txt", FailReason::NoRecycleBin)];
        let hint = t!("fail.hint_permanent", action = t!("cmd.delete_permanently"));
        assert!(items_failed(&bin).ends_with(&*hint));
    }

    /// Hundreds of failures inside one picked folder read as one line naming that folder and
    /// the usual reason, never the hashed names of the files inside it (#575).
    #[test]
    fn failures_inside_a_folder_read_as_a_summary() {
        use crate::shell::{failures_summary, items_failed_in};
        use arke_core::failure::FailReason;
        let cache = Path::new("u").join(".cache");
        let hashed = |i: usize| {
            let file = cache
                .join("models")
                .join(format!("{i:04}a1b2c3d4e5f60718.bin"));
            failure(&file.to_string_lossy(), FailReason::AccessDenied)
        };
        let mut failed: Vec<_> = (0..40).map(hashed).collect();
        failed.push(failure(
            &cache.join("x.txt").to_string_lossy(),
            FailReason::InUse,
        ));
        let roots = [cache.clone(), Path::new("u").join("other")];
        let summary = failures_summary(&failed, &roots);
        assert_eq!(summary.count, 41);
        assert_eq!(summary.reason, FailReason::AccessDenied);
        assert_eq!(summary.names, [".cache"]);
        assert_eq!(summary.more, 0);
        let text = items_failed_in(&failed, &roots);
        assert!(text.contains(".cache") && text.contains("41"), "{text}");
        assert!(text.contains(&*t!("fail.why_denied")), "{text}");
        assert!(!text.contains("a1b2c3d4"), "{text}");
        // Without roots the hashed names are still left out, and the count says how many.
        let text = items_failed_in(&failed, &[]);
        assert!(
            !text.contains("a1b2c3d4") && text.contains("x.txt"),
            "{text}"
        );
    }

    /// The names shown are the ones the user knows: at most three, then "and N more"; internal
    /// names count as failures but are never listed; a tie goes to the reason seen first.
    #[test]
    fn failure_summary_names_and_reason() {
        use crate::shell::{failures_summary, is_internal_name};
        use arke_core::failure::FailReason;
        for internal in [
            "$RABC123.txt",
            "$I9X8Y7Z.docx",
            "~$report.docx",
            "download.tmp",
            "0f3a9c1d2b4e5678",
            "9b74c9897bac770ffc029102a200c5de.json",
        ] {
            assert!(is_internal_name(internal), "{internal}");
        }
        for plain in [
            "report.docx",
            "photo 2024.jpg",
            "20240101.log",
            "cafe.txt",
            ".cache",
        ] {
            assert!(!is_internal_name(plain), "{plain}");
        }
        let at = |name: &str| Path::new("t").join(name).to_string_lossy().into_owned();
        let failed = [
            failure(&at("$R1A2B3C.txt"), FailReason::InUse),
            failure(&at("a.txt"), FailReason::AccessDenied),
            failure(&at("b.txt"), FailReason::AccessDenied),
            failure(&at("a.txt"), FailReason::AccessDenied),
            failure(&at("c.txt"), FailReason::InUse),
            failure(&at("d.txt"), FailReason::Gone),
            failure(&at("e.txt"), FailReason::Gone),
        ];
        let summary = failures_summary(&failed, &[]);
        assert_eq!(summary.count, 7);
        // Three denied, two in use, two gone.
        assert_eq!(summary.reason, FailReason::AccessDenied);
        let tie = [
            failure(&at("p.txt"), FailReason::InUse),
            failure(&at("q.txt"), FailReason::Gone),
        ];
        assert_eq!(failures_summary(&tie, &[]).reason, FailReason::InUse);
        assert_eq!(summary.names, ["a.txt", "b.txt", "c.txt"]);
        assert_eq!(summary.more, 2);
        let none = failures_summary(&[], &[]);
        assert_eq!((none.count, none.more), (0, 0));
    }

    fn placed(source: &str, folder: &str, landing: Landing) -> Placed {
        Placed {
            source: PathBuf::from(source),
            folder: PathBuf::from(folder),
            landing,
        }
    }

    /// What a copy selects once it is done: for an item copied beside itself the copy the system
    /// named, when the copy reported it; the others' own names.
    #[test]
    fn a_copy_beside_itself_lands_under_its_new_name() {
        let s = Path::new("s");
        let (a, b) = (s.join("a.txt"), Path::new("d").join("b.txt"));
        let op = SettledOp {
            items: vec![
                Placed {
                    source: a.clone(),
                    folder: s.to_path_buf(),
                    landing: Landing::Duplicate,
                },
                Placed {
                    source: b.clone(),
                    folder: s.to_path_buf(),
                    landing: Landing::Free,
                },
            ],
            ..SettledOp::plain(FileOp::Copy {
                sources: vec![a, b],
                dest: s.to_path_buf(),
            })
        };
        let created = [s.join("a - Copy.txt"), s.join("b.txt")];
        let names = |created: &[PathBuf]| -> Vec<String> {
            landed(&op, created)
                .iter()
                .map(ToString::to_string)
                .collect()
        };
        assert_eq!(names(&created), ["a - Copy.txt", "b.txt"]);
        assert_eq!(names(&[]), ["b.txt"]);
    }

    /// Items that failed only for properties the destination can't keep (#613) run again where
    /// they were going, without those properties: one the operation was handed as it was placed
    /// (under its Keep both name), one inside a folder it moved into that folder's place at the
    /// destination, once even if reported twice, and not again inside a folder that runs again
    /// itself. The source folders the move leaves empty go, deepest first. Other failures, and
    /// items whose place the system named (inside a copy beside itself), are not run again.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn items_that_lost_properties_run_again_where_they_were_going() {
        use arke_core::failure::FailReason;
        let moved = SettledOp {
            items: vec![
                placed(r"C:\s\Docs", r"E:\", Landing::Free),
                placed(r"C:\s\x.txt", r"E:\", Landing::Renamed("x (2).txt".into())),
                placed(r"C:\s\Pics", r"E:\", Landing::Free),
                placed(r"C:\s\ok.txt", r"E:\", Landing::Free),
            ],
            ..SettledOp::plain(FileOp::Move {
                sources: [r"C:\s\Docs", r"C:\s\x.txt", r"C:\s\Pics", r"C:\s\ok.txt"]
                    .map(PathBuf::from)
                    .to_vec(),
                dest: PathBuf::from(r"E:\"),
            })
        };
        let failed = [
            failure(r"C:\s\Docs\sub\deep.txt", FailReason::PropertiesLost),
            failure(r"C:\s\x.txt", FailReason::PropertiesLost),
            failure(r"C:\s\Docs\sub\deep.txt", FailReason::PropertiesLost),
            failure(r"C:\s\Pics\album", FailReason::PropertiesLost),
            failure(r"C:\s\Pics\album\cover.jpg", FailReason::PropertiesLost),
            failure(r"C:\s\locked.txt", FailReason::InUse),
        ];
        let rerun = lossy_rerun(&moved, &failed).expect("runs again");
        assert!(rerun.drop_properties);
        assert_eq!(
            rerun.items,
            [
                placed(r"C:\s\Docs\sub\deep.txt", r"E:\Docs\sub", Landing::Free),
                placed(r"C:\s\x.txt", r"E:\", Landing::Renamed("x (2).txt".into())),
                placed(r"C:\s\Pics\album", r"E:\Pics", Landing::Free),
            ]
        );
        assert_eq!(
            rerun.op,
            FileOp::Move {
                sources: [r"C:\s\Docs\sub\deep.txt", r"C:\s\x.txt", r"C:\s\Pics\album"]
                    .map(PathBuf::from)
                    .to_vec(),
                dest: PathBuf::from(r"E:\"),
            }
        );
        assert_eq!(
            rerun.emptied,
            [r"C:\s\Docs\sub", r"C:\s\Docs", r"C:\s\Pics"].map(PathBuf::from),
            "deepest first"
        );

        // A copy leaves its sources where they are; a folder copied beside itself was named by
        // the system, so nothing inside it can be placed.
        let copied = SettledOp {
            items: vec![
                placed(r"C:\s\Docs", r"E:\", Landing::Free),
                placed(r"C:\s\Same", r"C:\s", Landing::Duplicate),
            ],
            ..SettledOp::plain(FileOp::Copy {
                sources: [r"C:\s\Docs", r"C:\s\Same"].map(PathBuf::from).to_vec(),
                dest: PathBuf::from(r"E:\"),
            })
        };
        let rerun = lossy_rerun(
            &copied,
            &[
                failure(r"C:\s\Docs\a.txt", FailReason::PropertiesLost),
                failure(r"C:\s\Same\b.txt", FailReason::PropertiesLost),
            ],
        )
        .expect("runs again");
        assert_eq!(
            rerun.items,
            [placed(r"C:\s\Docs\a.txt", r"E:\Docs", Landing::Free)]
        );
        assert!(rerun.emptied.is_empty());
        assert!(matches!(rerun.op, FileOp::Copy { .. }));
        assert_eq!(
            lossy_rerun(
                &copied,
                &[failure(r"C:\s\Same\b.txt", FailReason::PropertiesLost)]
            ),
            None
        );
        assert_eq!(
            lossy_rerun(&copied, &[failure(r"C:\s\Docs\a.txt", FailReason::InUse)]),
            None,
            "only failures for properties run again"
        );
    }

    /// What runs again as administrator when something inside a folder was refused (#2698): only
    /// that, in its place in the folder's copy, whether the engine named it by where it was or by
    /// where it was going, beside an item that was refused itself. When only items the operation
    /// was handed were refused, it runs again as it was asked for.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn only_what_was_refused_runs_again_as_administrator() {
        use arke_core::failure::FailReason;
        let copied = SettledOp {
            items: vec![
                placed(r"C:\s\Docs", r"E:\", Landing::Renamed("Docs (2)".into())),
                placed(r"C:\s\x.txt", r"E:\", Landing::Free),
                placed(r"C:\s\Same", r"C:\s", Landing::Duplicate),
            ],
            ..SettledOp::plain(FileOp::Copy {
                sources: [r"C:\s\Docs", r"C:\s\x.txt", r"C:\s\Same"]
                    .map(PathBuf::from)
                    .to_vec(),
                dest: PathBuf::from(r"E:\"),
            })
        };
        let denied = |path: &str| failure(path, FailReason::AccessDenied);
        let rerun = denied_rerun(
            &copied,
            &[
                denied(r"C:\s\Docs\sub\Rule"),
                denied(r"E:\Docs (2)\sub\rule"),
                denied(r"E:\Docs (2)\deep\b.txt"),
                denied("X.TXT"),
                failure(r"C:\s\Docs\busy.txt", FailReason::InUse),
            ],
        )
        .expect("runs again");
        assert!(!rerun.drop_properties);
        assert_eq!(
            rerun.items,
            [
                placed(r"C:\s\Docs\sub\Rule", r"E:\Docs (2)\sub", Landing::Free),
                placed(r"C:\s\Docs\deep\b.txt", r"E:\Docs (2)\deep", Landing::Free),
                placed(r"C:\s\x.txt", r"E:\", Landing::Free),
            ]
        );
        for whole in [r"C:\s\x.txt", r"E:\x.txt", r"C:\s\Docs"] {
            assert_eq!(denied_rerun(&copied, &[denied(whole)]), None, "{whole}");
        }
        assert_eq!(
            denied_rerun(&copied, &[denied(r"C:\s\Same\locked")]),
            None,
            "the system named that copy: nothing in it can be placed"
        );
    }
}
