// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! New folders and new files.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{Context, Window};

use super::{NewFolder, OpFollowUp, made_item};
use crate::explorer::{AppEvent, Explorer, spawn_thread};
use crate::finish_first::deliver;
use crate::shell::FileOp;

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

impl Explorer {
    pub(in crate::explorer) fn new_folder(
        &mut self,
        _: &NewFolder,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
    pub(in crate::explorer) fn new_item_in(
        &mut self,
        kind: NewItem,
        dir: &Path,
        cx: &mut Context<Self>,
    ) {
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
            cx.emit(crate::explorer::ExplorerEvent::LockedNewItem { dir, kind });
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
    /// `dir` to make it, see [`crate::explorer::ExplorerEvent::LockedNewItem`]).
    pub(crate) fn create_on_arrival(
        &mut self,
        kind: NewItem,
        dir: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if !self
            .display_path()
            .is_some_and(|here| crate::explorer::same_folder(here, &dir))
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
    pub(in crate::explorer) fn poll_pending_create(&mut self, cx: &mut Context<Self>) {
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
    pub(in crate::explorer) fn move_into_new_folder(&mut self, cx: &mut Context<Self>) {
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
    pub(in crate::explorer) fn new_text_file(&mut self, cx: &mut Context<Self>) {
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
}
