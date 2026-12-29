// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Undo and redo: the history of what was done, and running it back or again.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{App, Context, Global, Window};

use super::{OpFollowUp, RedoFileOp, UndoFileOp};
use crate::explorer::extract_undo::Made;
use crate::explorer::{AppEvent, Explorer, spawn_thread};
use crate::finish_first::deliver;
use crate::shell::{FileOp, OpOutcome, ShellError, Undo};
use crate::tags::TagUndo;

/// Undo history for file operations, global across windows and tabs like Explorer. Holds all of
/// them until Arke is closed.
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
    pub(super) fn last_moved(cx: &mut App, into_new: Option<PathBuf>, merged: Option<PathBuf>) {
        if let Some(entry) = cx.default_global::<Self>().entries.last_mut() {
            entry.into_new = into_new;
            entry.merged = merged;
        }
    }

    /// [`Self::push`] for an operation undone only while what it `made` is as it left it.
    pub(in crate::explorer) fn push_checked(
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
    pub(in crate::explorer) fn push_blocked(cx: &mut App, verb: &'static str) {
        RedoStack::clear(cx);
        Self::add(cx, UndoEntry::blocked(0, verb));
    }

    /// The operation `id`, taken to be undone, turned out not to be: it is back in its place, as
    /// one that can't be.
    pub(super) fn block(cx: &mut App, id: u64, verb: &'static str) {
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
        id
    }

    /// Whether this operation can still be undone (not undone yet).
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
pub(super) enum Again {
    /// Runs the operation once more.
    Op(FileOp),
    /// Changes the tags back (#312).
    Tags(TagUndo),
}

impl Global for RedoStack {}

impl RedoStack {
    pub(super) fn push(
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

impl Explorer {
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
}

/// What undoing a rename renames back: where each item is, and where it goes. None for the undo
/// of anything else, whose items come back from another folder.
pub(super) fn renames_undone(undo: &Undo) -> Vec<(PathBuf, PathBuf)> {
    let Undo::PutBack(items) = undo else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let now = Path::new(&item.now);
            if !crate::explorer::same_folder(now.parent()?, &item.parent) {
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
pub(super) fn renamed_back(
    renames: Vec<(PathBuf, PathBuf)>,
    result: &Result<OpOutcome, ShellError>,
) -> Vec<(PathBuf, PathBuf)> {
    match result {
        Ok(OpOutcome::Done) => renames,
        Err(ShellError::Items { failed }) => renames
            .into_iter()
            .filter(|(now, before)| {
                let is = |path: &Path| {
                    failed
                        .iter()
                        .any(|f| crate::explorer::same_folder(&f.path, path))
                };
                !is(now) && !is(before)
            })
            .collect(),
        _ => Vec::new(),
    }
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
