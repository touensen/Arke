// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Renaming in the list: the box, what it sends, and bringing it back when a name is refused.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::failure::FailReason;
use arke_core::path::NameError;
use gpui::{AppContext, Context, Entity, Focusable, ScrollStrategy, Subscription, Window};

use super::{BatchRename, OpFollowUp, RenameFile, RenameNext, RenamePrev};
use crate::explorer::Explorer;
use crate::shell::{FileOp, OpOutcome, ShellError, Undo};
use crate::text_input::{InputEvent, TextInput};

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
    pub(super) name: Arc<str>,
    /// What the box held, without the extension it hides.
    text: String,
    /// The name that asks for, with the extension.
    pub(super) wanted: String,
    /// A rename of several items: all of them, in display order, as in [`Renaming::batch`].
    batch: Vec<Arc<str>>,
    /// What the rename left selected. The box only comes back while the selection is still
    /// this: another item picked meanwhile means the user went on to something else.
    pub(super) selected: Vec<Arc<str>>,
    /// It is a search hit: the names are the hits' ([`Explorer::rename_rows`]).
    pub(super) in_search: bool,
    /// See [`Renaming::level`].
    pub(super) level: Option<PathBuf>,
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
pub(super) fn all_failed_for(
    error: &ShellError,
    one_of: impl Fn(FailReason) -> bool,
) -> Option<bool> {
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
pub(super) fn name_can_be_retyped(error: &ShellError) -> bool {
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

/// How a rename asked for outside a pane ended ([`JobEnv::rename`]).
pub(crate) struct RenameEnd {
    pub(crate) result: Result<OpOutcome, ShellError>,
    pub(crate) undo: Option<Undo>,
    /// The system's permission prompt was answered no: nothing ran.
    pub(crate) refused: bool,
}

impl Explorer {
    // ───────────────────────── Rename and new folder ─────────────────────────

    pub(in crate::explorer) fn rename_file(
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
                cx.emit(crate::explorer::ExplorerEvent::RenamePlace(
                    path.to_path_buf(),
                ));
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

    pub(in crate::explorer) fn start_rename(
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
    pub(in crate::explorer) fn list_renaming(&self) -> Option<&Renaming> {
        self.renaming.as_ref().filter(|r| r.level.is_none())
    }

    /// How the rename box wraps in the view shown: under an icon, the whole name on as many lines
    /// as it takes, as in File Explorer (#982); in a row or over a photo, one line.
    pub(in crate::explorer) fn rename_wrap(&self) -> Option<usize> {
        // Search results are rows whatever the folder's view is.
        let tiles = matches!(
            self.view_mode,
            crate::explorer::ViewMode::Icons | crate::explorer::ViewMode::Photos
        );
        (tiles && !self.search.mode).then_some(crate::explorer::RENAME_MAX_LINES)
    }

    /// The view changed while renaming: the box takes the new view's shape.
    pub(in crate::explorer) fn rename_view_changed(&self, cx: &mut Context<Self>) {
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
    pub(in crate::explorer) fn rename_next(
        &mut self,
        _: &RenameNext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rename_step(true, window, cx);
    }

    pub(in crate::explorer) fn rename_prev(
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
        if is_file
            && warn
            && !asked
            && crate::explorer::confirm::extension_changed(old_leaf, &new_name)
        {
            self.ask_extension_change(path, new_name, follow, window, cx);
            return false;
        }
        self.send_rename(path, new_name, follow, cx);
        true
    }

    /// Opening `path` while it is being renamed: it opens under its new name when the rename is
    /// done (see [`RenameInFlight`]). Returns whether it was held.
    pub(in crate::explorer) fn hold_open_for_rename(&mut self, path: &Path, is_dir: bool) -> bool {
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
    pub(super) fn finish_rename_in_flight(
        &mut self,
        op: Option<&FileOp>,
        done: bool,
        cx: &mut Context<Self>,
    ) {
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

    /// Starts renaming the new folder once it appears. Checked during render because moving focus
    /// needs a Window.
    pub(in crate::explorer) fn poll_pending_rename(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
    pub(super) fn undisturbed_since(&self, again: &RenameAgain, window: &Window) -> bool {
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
}
