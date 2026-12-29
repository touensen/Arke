// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The list's selection and cursor: selecting by keyboard and pointer, the view mode, opening
//! items, and presses, hovers and type-ahead on the rows.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::{Entry, NavKind, SearchHit, Selection};
use gpui::{App, Context, KeyDownEvent, MouseDownEvent, Pixels, ScrollStrategy, Window};

use super::enter::{EnterIn, as_folder, folder_shortcut_target, is_shortcut_file, opens_here};
use super::packed::say_copies_stay_copies;
use super::{
    AppEvent, Escape, Explorer, ExplorerEvent, GoUp, HoverPick, InvertSelection, Landing, Lines,
    MarqueeList as _, OpenInNewTab, OpenInSplit, OpenLocation, OpenSelected, PointList, SelectAll,
    ShowProperties, SpacePreview, Step, ToggleCursor, TypedList as _, ViewColumns, ViewDetails,
    ViewMode, preview, spawn_thread, stays_picked, typed_text,
};
use crate::press_guard::is_double_click;
use crate::theme;

/// What letting go of a press on a selected item does to the selection, unless it was dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OnRelease {
    /// Only the item stays selected (a plain click inside a multi-selection).
    Narrow,
    /// The item leaves the selection (Ctrl+click).
    Unselect,
}

/// What a left press on item `ix` of `list` does to `selection`, the same in a folder's list, in
/// search results and on the Shelf's card: Shift selects a range (keeping the rest with Ctrl),
/// Ctrl toggles, a plain press selects only the item. A press on a selected item keeps the
/// selection, as in File Explorer, since it may be dragged (copied, with Ctrl): returns what the
/// release does.
pub(crate) fn press_selection(
    selection: &mut Selection,
    list: &[Entry],
    ix: usize,
    m: gpui::Modifiers,
    click_count: usize,
) -> Option<OnRelease> {
    let in_selection = list.get(ix).is_some_and(|e| selection.contains(&e.name));
    if m.shift {
        selection.extend_to(list, ix, m.control);
    } else if m.control {
        // Ctrl+double-click opens a folder in a new tab: its second click leaves the item
        // selected, whether the first one selected it or (already selected) unselected it.
        if !in_selection {
            selection.toggle(list, ix);
        } else if !is_double_click(click_count) {
            return Some(OnRelease::Unselect);
        }
    } else if in_selection && selection.len() > 1 {
        return Some(OnRelease::Narrow);
    } else {
        selection.select_only(list, ix);
    }
    None
}

/// The press on item `ix` of `list` that left `then` for its release ([`press_selection`]) was let
/// go without a drag, the `clicks`th time in a row. Whether that changed the selection.
pub(crate) fn release_selection(
    selection: &mut Selection,
    list: &[Entry],
    ix: usize,
    then: OnRelease,
    clicks: usize,
) -> bool {
    match then {
        OnRelease::Narrow if clicks != 1 => return false,
        OnRelease::Narrow => selection.select_only(list, ix),
        OnRelease::Unselect => selection.toggle(list, ix),
    }
    true
}

impl Explorer {
    pub(super) fn entry_count(&self) -> usize {
        self.model.as_ref().map_or(0, |m| m.entries.len())
    }

    /// Length of the displayed list (filter or search results).
    pub(super) fn list_len(&self) -> usize {
        if self.search.mode {
            self.search.results.as_ref().map_or(0, |r| r.hits.len())
        } else {
            self.view().map_or(0, |v| v.len())
        }
    }

    pub(super) const fn current_cursor(&self) -> Option<usize> {
        if self.search.mode {
            self.search.cursor
        } else {
            self.cursor
        }
    }

    pub(crate) fn select_index(&mut self, ix: usize, cx: &mut Context<Self>) {
        // While renaming, arrow keys belong to the input.
        if self.renaming.is_some() {
            return;
        }
        let len = self.list_len();
        if len == 0 {
            return;
        }
        let ix = ix.min(len - 1);
        if self.search.mode {
            self.search_select_only(ix);
            let row = self.search_row_of(ix);
            self.search
                .scroll
                .scroll_to_item(row, ScrollStrategy::Nearest);
        } else if let Some(view) = self.view() {
            // Arrow keys never land in a collapsed section; type to select and the like open it.
            self.reveal_item(ix);
            self.similar.unfocus();
            self.selection.select_only(&view, ix);
            self.cursor = Some(ix);
            self.scroll_to_cursor = None;
            self.follow_current();
            self.scroll_to_index(ix, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// Shift+arrow: select from the anchor to `ix`.
    pub(super) fn extend_index(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.renaming.is_some() {
            return;
        }
        if self.search.mode {
            self.search_extend(ix, cx);
            return;
        }
        let Some(view) = self.view() else { return };
        if view.is_empty() {
            return;
        }
        let ix = ix.min(view.len() - 1);
        self.similar.unfocus();
        self.selection.extend_to(&view, ix, false);
        self.drop_hidden_selection();
        self.cursor = Some(ix);
        self.follow_current();
        self.scroll_to_index(ix, ScrollStrategy::Nearest);
        cx.notify();
    }

    pub(super) fn search_grid_active(&self) -> bool {
        self.search.mode && matches!(self.view_mode, ViewMode::Icons | ViewMode::Photos)
    }

    pub(super) fn grid_active(&self) -> bool {
        (self.view_mode == ViewMode::Icons && !self.search.mode) || self.search_grid_active()
    }

    /// Scrolls to item `ix` (converted to a row in grid view).
    pub(super) fn scroll_to_index(&self, ix: usize, strategy: ScrollStrategy) {
        // The photo wall scrolls to the picture itself (`photos.rs`).
        if self.photos_active() {
            self.photo_scroll_to_index(ix, strategy);
            return;
        }
        // The List view scrolls sideways to the item's column, once it is laid out (`flow.rs`).
        if self.flow_active() {
            self.flow_reveal(ix, strategy);
            return;
        }
        self.scroll.scroll_to_item(self.row_at(ix), strategy);
    }

    /// The row of the list, as laid out, that item `ix` is in.
    pub(super) fn row_at(&self, ix: usize) -> usize {
        if self.grid_active() {
            // Grouped grid scrolls by slot.
            self.grid_groups()
                .map_or_else(|| ix / self.measured.grid_cols.max(1), |g| g.slot_of(ix))
        } else {
            // Headers take rows when grouped.
            self.display_row(ix)
        }
    }

    /// The user picked a view mode: show it and remember it for this folder.
    pub(crate) fn pick_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        if self.view_mode == mode {
            return;
        }
        self.view_cue.fire();
        self.set_view_mode(mode, cx);
        self.remember_folder_view(cx);
    }

    /// Shows `mode` without recording it anywhere (defaults, remembered views).
    pub(super) fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        if self.view_mode == mode {
            return;
        }
        // The List view scrolls sideways and the others down (Details only sideways when its
        // columns are wider than the pane): either starts from the list's corner in the other.
        if (mode == ViewMode::List) != (self.view_mode == ViewMode::List) {
            let handle = self.scroll.0.borrow().base_handle.clone();
            handle.set_offset(gpui::Point::default());
        }
        self.view_mode = mode;
        self.photos_view_changed(mode);
        self.rename_view_changed(cx);
        // Grouped by a date, folders go into the date sections only outside column view.
        self.ensure_sorted(cx);
        self.icons.recenter |= mode == ViewMode::Icons;
        if mode != ViewMode::Details {
            self.tree_clear();
        }
        if mode != ViewMode::Columns {
            // Stops the columns' watches, also in a tab not drawn right now.
            self.column_view.close();
        }
        if let Some(ix) = self.cursor {
            self.scroll_to_index(ix, ScrollStrategy::Center);
        } else {
            self.scroll_to_top();
        }
        cx.notify();
    }

    /// Scrolls the folder's list back to its start (in the List view, sideways).
    pub(super) fn scroll_to_top(&self) {
        if self.flow_active() {
            self.flow_reveal(0, ScrollStrategy::Top);
        } else {
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
    }

    pub(super) fn view_details(&mut self, _: &ViewDetails, _: &mut Window, cx: &mut Context<Self>) {
        self.pick_view_mode(ViewMode::Details, cx);
    }

    /// A key that goes through the list.
    pub(super) fn key_step(
        &mut self,
        step: Step,
        landing: Landing,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match (landing, step) {
            (Landing::Select, Step::Left) => self.move_left(w, cx),
            (Landing::Select, Step::Right) => self.move_right(w, cx),
            (Landing::Select, _) => self.select_step(step, w, cx),
            (Landing::Extend, _) => self.extend_step(step, w, cx),
            (Landing::Cursor, _) => self.cursor_step(step, w, cx),
        }
    }

    fn move_left(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        // Quick Look seeks a video back and, where items are under each other, turns a PDF's pages
        // first; otherwise the Details tree collapses.
        if self.video_seek_by(-preview::SEEK_STEP, cx)
            || (!self.side_by_side() && self.turn_pdf_page(preview::PageTurn::Prev, cx))
        {
            return;
        }
        // Otherwise, in Quick Look, to the previous item in every view (as in Windows Photos);
        // Up and Down keep moving by row in the icons grid (#546).
        if self.quick_look.open {
            self.select_index(self.target(Step::Left, w), cx);
            return;
        }
        if self.tree_left(cx) {
            return;
        }
        if self.side_by_side() {
            if !self.search_move(Step::Left, w, cx) {
                self.select_index(self.target(Step::Left, w), cx);
            }
        } else if self.columns_active() {
            // Column view: Left goes up.
            self.go_up(&GoUp, w, cx);
        }
    }

    fn move_right(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.video_seek_by(preview::SEEK_STEP, cx)
            || (!self.side_by_side() && self.turn_pdf_page(preview::PageTurn::Next, cx))
        {
            return;
        }
        if self.quick_look.open {
            self.select_index(self.target(Step::Right, w), cx);
            return;
        }
        if self.tree_right(cx) {
            return;
        }
        if self.side_by_side() {
            if !self.search_move(Step::Right, w, cx) {
                self.select_index(self.target(Step::Right, w), cx);
            }
        } else if self.columns_active()
            && let Some(ix) = self.current_cursor()
            && self.path_at(ix).is_some_and(|(_, is_dir)| is_dir)
        {
            // Column view: Right enters the folder.
            self.open_index(ix, cx);
        }
    }

    pub(super) fn view_columns(&mut self, _: &ViewColumns, _: &mut Window, cx: &mut Context<Self>) {
        self.pick_view_mode(ViewMode::Columns, cx);
    }

    /// Height taken outside the list: top bar, context bar, column header, bottom margin and list
    /// padding.
    fn list_chrome() -> Pixels {
        theme::h_bar() + theme::h_ctx() + theme::h_header() + theme::paper_gap() + theme::s_8()
    }

    /// How tall the list's rows are.
    pub(crate) fn row_height(&self) -> Pixels {
        super::row_height(self.display.density, self.pane.split)
    }

    pub(super) fn page_rows(&self, window: &Window) -> usize {
        let height: Pixels = window.viewport_size().height - Self::list_chrome();
        ((height / self.row_height()).floor() as usize).max(1)
    }

    /// Where `step` goes, skipping the items of collapsed sections.
    pub(super) fn target(&self, step: Step, window: &Window) -> usize {
        let to = self.target_unchecked(step, window);
        if !self.sections.any_collapsed() || self.search.mode {
            return to;
        }
        let forward = matches!(
            step,
            Step::Next | Step::Right | Step::PageDown | Step::First
        );
        self.skip_collapsed(to, forward)
            .or_else(|| self.skip_collapsed(to, !forward))
            .unwrap_or_else(|| self.current_cursor().unwrap_or(0))
    }

    fn target_unchecked(&self, step: Step, window: &Window) -> usize {
        // The photo wall: Up and Down within a column, Left and Right through the list's order,
        // a page a screen within the column (`photos/layout.rs`).
        if self.photos_active()
            && let Some(to) = self.photo_target(step)
        {
            return to;
        }
        // The List view: Left and Right to the column before or after, a page a screen of
        // columns; Up and Down through the list's order, below. In Quick Look, which covers the
        // columns, Left and Right are the previous and next item, as in every view.
        if self.flow_active()
            && !self.quick_look.open
            && let Some(to) = self.flow_target(step)
        {
            return to;
        }
        let cur = self.current_cursor();
        // Grid view: up/down moves a whole row; page moves a screen of rows.
        let (across, page) = if self.grid_active() {
            let rows =
                ((window.viewport_size().height - Self::list_chrome()) / self.tile().h).floor();
            (self.measured.grid_cols.max(1), (rows as usize).max(1))
        } else {
            (1, self.page_rows(window))
        };
        let lines = Lines {
            len: self.list_len(),
            across,
            page,
        };
        // Grouped grid: up/down goes to the same column of the adjacent row (a section's last row
        // may be short).
        if self.grid_active()
            && let (Some(groups), Some(i)) = (self.grid_groups(), cur)
        {
            let rows = isize::try_from(page).unwrap_or(1);
            match step {
                Step::Prev => return groups.step(i, -1),
                Step::Next => return groups.step(i, 1),
                Step::PageUp => return groups.step(i, -rows),
                Step::PageDown => return groups.step(i, rows),
                _ => {}
            }
        }
        lines.target(cur, step)
    }

    /// The arrows (Left and Right where items lie beside each other), Page Up and Page Down, Home
    /// and End. The last four turn a PDF's pages first, in Quick Look.
    fn select_step(&mut self, step: Step, w: &Window, cx: &mut Context<Self>) {
        let turn = match step {
            Step::PageUp => Some(preview::PageTurn::Prev),
            Step::PageDown => Some(preview::PageTurn::Next),
            Step::First => Some(preview::PageTurn::First),
            Step::Last => Some(preview::PageTurn::Last),
            Step::Prev | Step::Next | Step::Left | Step::Right => None,
        };
        if turn.is_some_and(|turn| self.turn_pdf_page(turn, cx)) || self.search_move(step, w, cx) {
            return;
        }
        self.select_index(self.target(self.vertical_step(step), w), cx);
    }

    /// Up or Down (`step`): in Quick Look over icons or the photo wall, the previous or next item
    /// in the list, as its hint says. The list can't be seen behind it, so the item under in the
    /// same column would only look like a jump to some other one (#2774).
    fn vertical_step(&self, step: Step) -> Step {
        let one_by_one = self.quick_look.open && (self.grid_active() || self.photos_active());
        match step {
            Step::Prev if one_by_one => Step::Left,
            Step::Next if one_by_one => Step::Right,
            other => other,
        }
    }

    /// The same keys with Shift.
    fn extend_step(&mut self, step: Step, w: &Window, cx: &mut Context<Self>) {
        let arrow = match step {
            Step::Left | Step::Right if !self.side_by_side() => return,
            Step::Prev | Step::Next | Step::Left | Step::Right => true,
            Step::PageUp | Step::PageDown | Step::First | Step::Last => false,
        };
        // Search results with "Similar results" move by list rows, extending from hit to hit.
        if arrow && self.search_extend_move(step, w, cx) {
            return;
        }
        self.extend_index(self.target(step, w), cx);
    }

    /// Items sit side by side, so Left and Right move between them: the icons grid, the photo
    /// wall and the List view's columns. They do in Quick Look too, where Page Up and Page Down
    /// turn a document's pages (#2416).
    pub(super) fn side_by_side(&self) -> bool {
        self.grid_active() || self.photos_active() || self.flow_active()
    }

    /// Ctrl+arrows, Ctrl+Home and Ctrl+End: the cursor goes where the plain key would take it, and
    /// what is selected stays as it is (D#1160). The item under the cursor is told to a screen
    /// reader as the focused one, and as selected or not.
    fn cursor_step(&mut self, step: Step, w: &Window, cx: &mut Context<Self>) {
        let step = self.vertical_step(step);
        // Left and Right go sideways only where items sit side by side.
        if matches!(step, Step::Left | Step::Right) && !self.side_by_side() {
            return;
        }
        if self.search_cursor_move(step, w, cx) {
            return;
        }
        self.move_cursor_to(self.target(step, w), cx);
    }

    /// Puts the cursor on item `ix` without touching the selection.
    pub(super) fn move_cursor_to(&mut self, ix: usize, cx: &mut Context<Self>) {
        // While renaming, arrow keys belong to the input.
        if self.renaming.is_some() {
            return;
        }
        let len = self.list_len();
        if len == 0 {
            return;
        }
        let ix = ix.min(len - 1);
        if self.search.mode {
            self.search_move_cursor(ix);
            let row = self.search_row_of(ix);
            self.search
                .scroll
                .scroll_to_item(row, ScrollStrategy::Nearest);
        } else if let Some(view) = self.view() {
            self.reveal_item(ix);
            self.similar.unfocus();
            self.drop_level_pick();
            self.selection.move_cursor(&view, ix);
            self.cursor = Some(ix);
            self.scroll_to_cursor = None;
            self.follow_current();
            self.scroll_to_index(ix, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    pub(super) fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        // Quick Look covers the list: its text is what is meant (#2450). Without any, the key is
        // the list's as before. The pane's text stays the mouse's, and gives Ctrl+C back.
        if self.quick_look.open {
            if self
                .preview
                .update(cx, super::preview::PreviewPane::select_all_text)
            {
                return;
            }
        } else {
            self.preview
                .update(cx, |preview, cx| preview.drop_pane_selection(cx));
        }
        if self.search.mode {
            self.search_select_all();
            cx.notify();
            return;
        }
        if let Some(view) = self.view() {
            self.selection.select_all(&view);
            self.drop_hidden_selection();
            cx.notify();
        }
    }

    /// "Invert selection" (#879): every item that isn't selected, and none of the ones that are.
    pub(super) fn invert_selection(
        &mut self,
        _: &InvertSelection,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.search.mode {
            if let Some(keys) = self.search_keys() {
                self.search_pick.picked = true;
                self.search_pick.selection.invert(&keys);
                cx.notify();
            }
            return;
        }
        if let Some(view) = self.view() {
            self.selection.invert(&view);
            self.drop_hidden_selection();
            cx.notify();
        }
    }

    pub(super) fn toggle_cursor(
        &mut self,
        _: &ToggleCursor,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.stick_selected(cx) {
            return;
        }
        if self.search.mode {
            self.search_toggle_cursor();
            cx.notify();
        } else if let (Some(ix), Some(view)) = (self.cursor, self.view()) {
            self.selection.toggle(&view, ix);
            cx.notify();
        }
    }

    /// The Quick Look command (Space by default). Where Space is something else, the key goes on
    /// to `on_list_key_down`: "Similar results" toggles on it when focused, it is a letter of a
    /// name being typed, a dialog over the list owns it, and a box inside the list takes it.
    pub(super) fn space_preview_action(
        &mut self,
        _: &SpacePreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let elsewhere = !self.list_focus.is_focused(window)
            || self.confirm_dialog.is_open()
            || self.similar_focused()
            || self.typing.under_way();
        if elsewhere {
            cx.propagate();
            return;
        }
        // A key between the clicks and the rename: no rename (#89).
        self.press.rename_wait = None;
        // The keyboard repeating a held key is no new press: nothing runs, and nothing else gets
        // the key either (#1801). Wherever the focus is: the window knows what it is dispatching.
        // Run from a menu or the command list there is no key press, so this is false.
        if window.key_event_is_held() || self.stick_selected(cx) {
            return;
        }
        self.space_preview(cx);
    }

    /// Esc: clears the filter first, then the selection.
    pub(super) fn escape(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        if self.close_view_options(cx) || self.escape_sort_options(cx) || self.close_photo_jump(cx)
        {
            return;
        }
        // The pointer lets go of the tag it carries.
        if self.stop_sticking(cx) {
            return;
        }
        // A video in fullscreen leaves fullscreen first, as players do; Esc again closes Quick Look.
        if self.video_leave_fullscreen(cx) {
            return;
        }
        if self.quick_look.open {
            self.toggle_quick_look(cx);
            return;
        }
        if self.query.is_empty() && self.shows_shelf() {
            self.search_check_all(false);
        } else if !self.query.is_empty() || self.search.mode {
            self.reset_filter(cx);
            self.resolve_cursor();
        } else {
            self.selection.clear();
            self.drop_level_pick();
        }
        cx.notify();
    }

    pub(super) fn open_selected(
        &mut self,
        _: &OpenSelected,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // "Similar results" isn't an item: Enter opens or closes them.
        if self.similar_focused() {
            self.toggle_similar(cx);
            return;
        }
        // Enter on several selected items opens them all, as in File Explorer (#747).
        // Folders alone keep the old way: Enter enters the one under the cursor.
        if self.search.mode || self.selection.len() > 1 {
            let targets = self.menu_targets();
            let files: Vec<PathBuf> = targets
                .into_iter()
                .filter(|(_, is_dir)| !is_dir)
                .map(|(path, _)| path)
                .collect();
            if files.len() > 1 {
                self.open_files(files, cx);
                return;
            }
        }
        // The folder shown was clicked in its parent's column: there is nothing to open there.
        let picked = self
            .level_pick_item()
            .filter(|(path, _)| self.current_path() != Some(path.as_path()));
        if let Some(target) = picked {
            self.open_targets(&[target], cx);
        } else if let Some(ix) = self.current_cursor() {
            self.open_index(ix, cx);
        }
    }

    /// Ctrl+Enter: opens the folder under the cursor in a new tab, or, with several folders
    /// selected, each of them in one of its own, as many as "Open file location in new tab" opens
    /// ([`MAX_LOCATION_TABS`](super::search_select::MAX_LOCATION_TABS)).
    pub(super) fn open_in_new_tab(
        &mut self,
        _: &OpenInNewTab,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets = self.menu_targets();
        if Self::open_folders_in_tabs(&targets, cx) {
            return;
        }
        if let Some((path, true)) = self.command_item() {
            cx.emit(ExplorerEvent::OpenInNewTab {
                path,
                activate: true,
            });
            return;
        }
        let files: Vec<PathBuf> = targets.into_iter().map(|(path, _)| path).collect();
        self.open_archives_in(&files, EnterIn::Tab { activate: true });
    }

    /// Opens the folders among `targets`, each in a tab of its own with the first in front. Does
    /// nothing and says false when there aren't several.
    pub(super) fn open_folders_in_tabs(
        targets: &[(PathBuf, bool)],
        cx: &mut Context<Self>,
    ) -> bool {
        let folders: Vec<(PathBuf, Vec<Arc<str>>)> = targets
            .iter()
            .filter(|(_, is_dir)| *is_dir)
            .map(|(path, _)| (path.clone(), Vec::new()))
            .take(super::search_select::MAX_LOCATION_TABS)
            .collect();
        let several = folders.len() > 1;
        if several {
            cx.emit(ExplorerEvent::OpenLocations { folders });
        }
        several
    }

    /// "Open in split pane": the folder under the cursor opens beside this one.
    pub(super) fn open_in_split(
        &mut self,
        _: &OpenInSplit,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.command_item() {
            Some((path, true)) => cx.emit(ExplorerEvent::OpenInSplit { path }),
            Some((path, false)) => self.open_archives_in(&[path], EnterIn::Split),
            None => {}
        }
    }

    /// The one item a command for a single item is for, and whether it is a folder: the one
    /// pressed in the columns before the current one, else the one under the cursor.
    fn command_item(&self) -> Option<(PathBuf, bool)> {
        self.level_pick_item()
            .or_else(|| self.path_at(self.current_cursor()?))
    }

    /// Alt+Enter: the Properties window for the selection (the folder itself when nothing is
    /// selected).
    pub(super) fn show_properties(
        &mut self,
        _: &ShowProperties,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut targets = self.menu_targets();
        if targets.is_empty()
            && let Some(path) = self.current_path()
        {
            targets.push((path.to_path_buf(), true));
        }
        self.open_properties(targets, cx);
    }

    /// Shift+Enter (search results): goes to the item's folder and selects it.
    pub(super) fn open_location(
        &mut self,
        _: &OpenLocation,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ix) = self.search.cursor {
            self.open_hit_location(ix, cx);
        }
    }

    pub(super) fn search_hit(&self, ix: Option<usize>) -> Option<Arc<SearchHit>> {
        let results = self.search.results.as_ref()?;
        results.hits.get(ix?).cloned()
    }

    /// Full path of list item `ix` and whether it's a folder.
    pub(super) fn path_at(&self, ix: usize) -> Option<(PathBuf, bool)> {
        if self.search.mode {
            let results = self.search.results.as_ref()?;
            let hit = results.hits.get(ix)?;
            Some((results.root.join(&*hit.rel), hit.entry.is_dir_like()))
        } else {
            let model = self.model.as_ref()?;
            let view = self.view()?;
            let entry = view.get(ix)?;
            Some((model.path.join(&*entry.name), entry.is_dir_like()))
        }
    }

    pub(super) fn open_index(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some((path, is_dir)) = self.path_at(ix) else {
            return;
        };
        // Just renamed and the list doesn't show the new name yet: it opens under that name
        // once the rename is done.
        if self.hold_open_for_rename(&path, is_dir) {
            return;
        }
        if is_dir {
            self.navigate(path, NavKind::New, cx);
        } else if cfg!(target_family = "wasm")
            && !arke_core::archive_path::in_archive(&path)
            && path
                .file_name()
                .and_then(|name| arke_core::archive::archive_kind(&name.to_string_lossy()))
                .is_none()
        {
            // A page has no programs to open files with; Quick Look shows them.
            if !self.quick_look.open {
                self.toggle_quick_look(cx);
            }
        } else {
            self.open_file(path, cx);
        }
    }

    /// Opens with the default app, in this view's sort order (Photos steps through the folder in
    /// it). ShellExecuteExW loads third-party shell extensions, so it runs on a dedicated STA
    /// thread. Shortcuts (`.lnk`) to folders open in Arke instead of Explorer, and so do archives
    /// the system has no program of its own for (`explorer/enter.rs`). Any other file whose type
    /// Windows opens with Arke itself isn't handed over: that would only start Arke with it again,
    /// over and over (#913); the tab says so instead.
    pub(super) fn open_file(&self, path: PathBuf, cx: &mut App) {
        self.open_file_sorted(path, Some(self.sort), cx);
    }

    /// [`Self::open_file`] for a file that isn't in the folder shown, which has no view order to
    /// step in: a recent file on Home, a favorite file in the sidebar (#348).
    pub(crate) fn open_file_elsewhere(&self, path: PathBuf, cx: &mut App) {
        self.open_file_sorted(path, None, cx);
    }

    fn open_file_sorted(&self, path: PathBuf, sort: Option<arke_core::SortSpec>, cx: &mut App) {
        if arke_core::archive_path::in_archive(&path) {
            self.open_packed(vec![path], cx);
            return;
        }
        // Opened files rank first among same-name results in "This PC" search.
        crate::search_history::SearchHistory::record(&path, false, cx);
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        let archive = as_folder(&path);
        spawn_thread("shell-open", move || {
            if let Some(folder) = archive
                && opens_here(&*shell, &path)
            {
                let _ = tx.send(AppEvent::OpenFolder(folder));
                return;
            }
            if let Some(target) = folder_shortcut_target(&*shell, &path) {
                let _ = tx.send(AppEvent::OpenFolder(target));
                return;
            }
            let started = std::time::Instant::now();
            let arke = shell.opens_with_arke(&path);
            // The program's name is read before the file is handed over: in a slow open
            // (#1059) the log tells this step from the next ones (`Shell::open`).
            let checked = started.elapsed();
            if checked.as_millis() >= 100 {
                log::info!("open {}: program checked in {checked:?}", path.display());
            }
            if arke {
                log::info!("{} opens with Arke: not handed to Windows", path.display());
                let error = crate::shell::ShellError::OpensWithArke;
                let _ = tx.send(AppEvent::OpenFailed { path, error });
                return;
            }
            match shell.open(&path, sort) {
                Ok(()) => say_copies_stay_copies(&path, &tx),
                Err(error) => {
                    let _ = tx.send(AppEvent::OpenFailed { path, error });
                }
            }
        });
    }

    /// Runs `task`, which asks the system for something on behalf of the sidebar or Home, on the
    /// thread `name`; what it says went wrong shows on this pane's error toast, as for the same
    /// thing asked in the list.
    pub(crate) fn ask_shell(
        &self,
        name: &str,
        task: impl FnOnce(&dyn crate::shell::Shell) -> Result<(), String> + Send + 'static,
    ) {
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread(name, move || {
            if let Err(error) = task(&*shell) {
                let _ = tx.send(AppEvent::Notice(Err(error)));
            }
        });
    }

    /// Opens several files at once (#747): those that open with the same program go to it in one
    /// call, as File Explorer hands them over, so three videos open as one playlist in one
    /// window. Shortcuts open one by one (one to a folder opens it in Arke). A single file
    /// takes [`Self::open_file`]'s way.
    pub(crate) fn open_files(&self, mut paths: Vec<PathBuf>, cx: &mut App) {
        if paths.len() < 2 {
            if let Some(path) = paths.pop() {
                self.open_file(path, cx);
            }
            return;
        }
        // Files in archives are unpacked together.
        let (packed, paths): (Vec<_>, Vec<_>) = paths
            .into_iter()
            .partition(|path| arke_core::archive_path::in_archive(path));
        self.open_packed(packed, cx);
        let (shortcuts, files): (Vec<_>, Vec<_>) =
            paths.into_iter().partition(|p| is_shortcut_file(p));
        for path in shortcuts {
            self.open_file(path, cx);
        }
        if files.len() < 2 {
            for path in files {
                self.open_file(path, cx);
            }
            return;
        }
        for path in &files {
            crate::search_history::SearchHistory::record(path, false, cx);
        }
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        let sort = self.sort;
        spawn_thread("shell-open", move || {
            // Archives Arke goes into, each in a tab.
            let (folders, files): (Vec<PathBuf>, Vec<PathBuf>) = files
                .into_iter()
                .partition(|p| as_folder(p).is_some() && opens_here(&*shell, p));
            if !folders.is_empty() {
                let folders = folders.iter().filter_map(|p| as_folder(p)).collect();
                let how = EnterIn::Tab { activate: true };
                let _ = tx.send(AppEvent::EnterArchives { folders, how });
            }
            // As in `open_file`: what opens with Arke itself isn't handed over (#913).
            let (ours, files): (Vec<_>, Vec<_>) =
                files.into_iter().partition(|p| shell.opens_with_arke(p));
            for path in ours {
                let error = crate::shell::ShellError::OpensWithArke;
                let _ = tx.send(AppEvent::OpenFailed { path, error });
            }
            if files.is_empty() {
                return;
            }
            let failed = shell.open_many(&files, Some(sort));
            for path in &files {
                if failed.iter().all(|(not, _)| not != path) {
                    say_copies_stay_copies(path, &tx);
                }
            }
            for (path, error) in failed {
                let _ = tx.send(AppEvent::OpenFailed { path, error });
            }
        });
    }

    pub(super) fn on_row_mouse_down(
        &mut self,
        ix: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.stick_press(ix, is_double_click(event.click_count), window, cx) {
            self.press.row = true;
            return;
        }
        let list_was_focused = self.list_focus.is_focused(window);
        let on_name = self.press.name.take() == Some(ix);
        let on_location = self.take_location_press(ix);
        // On the row's blank space, not its icon or a text: dragged, it draws a marquee, as in
        // File Explorer (#917). Decided before this press changes the selection, which a marquee
        // with Ctrl keeps.
        let marquee_base = self.blank_press_base(ix, on_name, event, window, cx);
        self.press.after_marquee = false;
        window.focus(&self.list_focus, cx);
        self.press.row = true;
        // A press decides the selection; a pending point-to-select must not undo it.
        self.press.hover_pick.clear();
        let m = event.modifiers;
        self.press.rename_wait = None;
        self.press.rename = None;
        let alt_props_opened = std::mem::take(&mut self.press.alt_props_opened);
        // Explorer's slow second click: the item was already the only selection, the list
        // already had focus (the click isn't the one bringing Arke or the list back), and the
        // press is on the name.
        if on_name
            && list_was_focused
            && event.click_count == 1
            && !event.first_mouse
            && !(m.control || m.shift || m.alt || m.platform)
            && self.renaming.is_none()
            && !crate::prefs::single_click()
            && let Some(name) = self.hover_key(ix)
            && self.is_only_selected(&name)
        {
            self.press.rename = Some(name);
        }
        if self.search.mode {
            self.search_press(ix, m, event.click_count);
        } else if let Some(view) = self.view() {
            self.similar.unfocus();
            self.press.on_release =
                press_selection(&mut self.selection, &view, ix, m, event.click_count)
                    .map(|what| (ix, what));
            if m.shift {
                self.drop_hidden_selection();
            }
            self.cursor = Some(ix);
            self.scroll_to_cursor = None;
        }
        // Double-click opens. In single-click mode, opening happens on release (`on_row_click`), so
        // don't open again here: the second click would land on whatever is under the cursor in
        // the new folder. Only the even clicks of a quick run are double-clicks.
        if is_double_click(event.click_count)
            && !m.control
            && !m.shift
            && !crate::prefs::single_click()
        {
            if m.alt {
                // Alt+double-click: Properties of the selection it is in, as in File Explorer
                // (#337). Not again if its first click already opened them (#493).
                if !alt_props_opened {
                    self.open_properties(self.menu_targets(), cx);
                }
            } else if on_location {
                // A search hit's Location: its folder, with it selected (#398).
                self.open_hit_location(ix, cx);
            } else {
                self.open_index(ix, cx);
            }
        }
        // Ctrl+double-click on a folder: a new tab, in the background; with Shift too, in front, as
        // Ctrl+click on a link in a browser (#291). Ctrl+click alone selects, as in File Explorer.
        if is_double_click(event.click_count) && m.control {
            self.open_row_in_tab(ix, m.shift, cx);
        }
        if let Some(base) = marquee_base {
            self.start_marquee(event.position, base, m.control, Some(ix));
        }
        cx.notify();
    }

    /// The press on the selected item's name was released without a drag: rename once the
    /// double-click time has passed with no other click or key (#89).
    pub(super) fn on_row_released(
        &mut self,
        ix: usize,
        event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self.press.rename.take() else {
            return;
        };
        if event.click_count() != 1 || self.hover_key(ix).is_none_or(|n| n != name) {
            return;
        }
        let wait = crate::platform::sys::double_click_time();
        self.press.rename_wait = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.press.rename_wait = None;
                if this.renaming.is_none()
                    && this.list_focus.is_focused(window)
                    && this.is_only_selected(&name)
                {
                    this.start_rename(name, window, cx);
                }
            });
        }));
    }

    /// Whether the item `name` (as [`Self::hover_key`] has it), and nothing else, is selected: by
    /// the user, not because the results' first hit counts as selected.
    fn is_only_selected(&self, name: &str) -> bool {
        let selection = if self.search.mode {
            if !self.search_pick.picked {
                return false;
            }
            &self.search_pick.selection
        } else {
            &self.selection
        };
        selection.len() == 1 && selection.contains(name)
    }

    /// Records a press on an item's name; the item's own press handler runs next.
    pub(super) const fn on_name_pressed(&mut self, ix: usize) {
        self.press.name = Some(ix);
    }

    /// Single-click mode: opens on release if there was no drag and no Ctrl/Shift. Every click of
    /// a quick run opens (counts 1, 2, 3...), as in File Explorer, so clicking where a folder's
    /// only subfolder shows goes down a level per click. Returns whether the click was handled.
    pub(super) fn on_row_click(
        &mut self,
        ix: usize,
        event: &gpui::ClickEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let m = event.modifiers();
        let previous = self.press.last_open.take();
        if crate::prefs::single_click()
            && m.alt
            && !m.control
            && !m.shift
            && self.renaming.is_none()
        {
            // Alt+click: Properties of the selection the press made, not opening it, as in File
            // Explorer. Its double-click is two clicks, and the first one already opened the
            // window (#493).
            if !is_double_click(event.click_count()) {
                self.press.on_release = None;
                self.press.alt_props_opened = true;
                self.open_properties(self.menu_targets(), cx);
            }
            return true;
        }
        if !crate::prefs::single_click() || m.control || m.shift || m.alt || self.renaming.is_some()
        {
            return false;
        }
        self.press.on_release = None;
        let here = (
            self.path_at(ix).map(|(path, _)| path),
            self.current_path().map(Path::to_path_buf),
        );
        if event.click_count() > 1
            && let (Some(item), folder) = &here
            && previous.as_ref() == Some(&(item.clone(), folder.clone()))
        {
            // Still on what the run's previous click opened, in the same folder: don't open it
            // again.
            self.press.last_open = previous;
            return true;
        }
        if self.take_location_click(ix) {
            self.open_hit_location(ix, cx);
        } else {
            self.open_index(ix, cx);
        }
        self.press.last_open = here.0.map(|item| (item, here.1));
        true
    }

    /// A press on item `ix` was let go without a drag, the `clicks`th time in a row: does to the
    /// selection what the press left for now. Whether it changed.
    pub(super) fn release_selection(&mut self, ix: usize, clicks: usize) -> bool {
        let Some((_, what)) = self.press.on_release.filter(|(on, _)| *on == ix) else {
            return false;
        };
        let changed = if self.search.mode {
            self.search_release(ix, what, clicks)
        } else {
            self.view()
                .is_none_or(|view| release_selection(&mut self.selection, &view, ix, what, clicks))
        };
        if changed {
            self.press.on_release = None;
        }
        changed
    }

    /// Middle click on a folder: a new tab in the background, in front with Ctrl (#591).
    pub(super) fn on_row_middle_down(&mut self, ix: usize, activate: bool, cx: &mut Context<Self>) {
        self.open_row_in_tab(ix, activate, cx);
    }

    /// Opens item `ix` in a new tab when it is a folder, an archive Arke goes into or a shortcut
    /// to a folder (#875).
    fn open_row_in_tab(&self, ix: usize, activate: bool, cx: &mut Context<Self>) {
        match self.path_at(ix) {
            Some((path, true)) => cx.emit(ExplorerEvent::OpenInNewTab { path, activate }),
            Some((path, false)) => self.open_archives_in(&[path], EnterIn::Tab { activate }),
            None => {}
        }
    }

    /// Type-to-select in the list. Disabled while filtering or searching, where keys go to the
    /// filter box.
    pub(super) fn on_list_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Only when the list itself has focus; the rename input in the list takes its own keys.
        if !self.list_focus.is_focused(window) {
            return;
        }
        // A key between the clicks and the rename: no rename (#89).
        self.press.rename_wait = None;
        // A dialog over the list owns the keyboard (#565).
        if self.confirm_dialog.is_open() {
            return;
        }
        let Some(text) = typed_text(event) else {
            return;
        };
        // K plays or pauses the video Quick Look plays (Space closes Quick Look, as ever).
        // F switches it to fullscreen and back.
        if (text.eq_ignore_ascii_case("k") && self.video_toggle_play(cx))
            || (text.eq_ignore_ascii_case("f") && self.video_toggle_fullscreen(cx))
        {
            cx.stop_propagation();
            return;
        }
        if text == " " && self.similar_focused() {
            self.toggle_similar(cx);
            cx.stop_propagation();
            return;
        }
        self.key_typed(text, event.is_held, cx);
    }
}

impl PointList for Explorer {
    fn hover_pick(&mut self) -> &mut HoverPick {
        &mut self.press.hover_pick
    }

    /// An item's name in a folder's list, a hit's path below the search root (`rel`) in search
    /// results, where names repeat across folders (#1275).
    fn hover_key(&self, ix: usize) -> Option<Arc<str>> {
        if self.search.mode {
            return self.search_hit(Some(ix)).map(|hit| Arc::clone(&hit.rel));
        }
        self.view()
            .and_then(|v| v.get(ix).map(|e| Arc::clone(&e.name)))
    }

    fn may_point(&self, _: &App) -> bool {
        self.renaming.is_none() && self.marquee.is_none() && self.context_menu.open.is_none()
    }

    fn pick_hovered(&mut self, ix: usize, key: &str, cx: &mut Context<Self>) {
        if self.hover_key(ix).is_none_or(|now| &*now != key) {
            return;
        }
        if self.search.mode {
            // Search results: the same pick, on the hits' own selection.
            let at_cursor = self.search.cursor == Some(ix);
            if self.search_pick.picked && stays_picked(&self.search_pick.selection, key, at_cursor)
            {
                return;
            }
            self.search_select_only(ix);
        } else {
            let Some(view) = self.view() else { return };
            if stays_picked(&self.selection, key, self.cursor == Some(ix)) {
                return;
            }
            self.selection.select_only(&view, ix);
            self.cursor = Some(ix);
        }
        self.press.on_release = None;
        cx.notify();
    }
}
