// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Column view (like Finder's columns): … | parent | current folder | preview.
//!
//! - A column for every level of the path (#247), from the drive down to the parent folder, each
//!   with the folder gone into marked; clicking another folder goes there. A drive root has no
//!   parent: above it are the computer's drives (#523), those of the sidebar's This PC.
//! - After them the current folder (names only); Left goes up, Right enters a folder.
//! - Right column shows the preview without opening the preview pane. It stays where it is.
//!
//! The columns before the preview are a strip that scrolls sideways (its scrollbar, Shift and the
//! wheel, a touchpad). Its end is what shows on opening a folder, and what the keyboard brings
//! back: the current folder on the right, its parent beside it, and before that as many of the
//! levels above as fit whole while the current folder's column stays roomy
//! ([`layout::current_column_want`]) (#1836). It takes what they leave, so nothing is blank and the
//! preview stays where it is however deep the folder. The other levels are reached by scrolling.
//!
//! Each level has its own [`DirService`], like an expanded folder of the Details tree: listed off
//! the UI thread with the tab's sort and hidden-items setting, then watched, so items copied or
//! moved into it, or changed by other programs, show up (#524). The parent is listed on opening a
//! folder, a level above it only while it is on screen; a level that stays on the path keeps its
//! listing (moving among the folders it lists costs nothing). It is listed again on F5 and when
//! hidden items are toggled, and its watch stops once it is off the path or the column view is
//! left. A listing that fails says why in the column and is tried again on the next navigation or
//! F5.
//!
//! The levels and the current column can be sized like Finder's: drag the divider on a column's
//! right edge (the current column's is the preview's edge), double-click it to fit the column to
//! its longest name. The levels share one width. The widths are app-wide, the same in every folder.
//! Names cut off by a narrow column show in full in the tip on the item (`hover_info.rs`).

use std::cell::Cell;
use std::ops::Range;
use std::path::{Component, Path, PathBuf, Prefix};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arke_core::filetype::FileKind;
use arke_core::{DeltaOutcome, DirModel, DirService, Entry, IoEvent, NavKind, service};
use gpui::{
    AnyElement, ClickEvent, Context, Div, ElementId, Entity, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, ScrollHandle, ScrollStrategy, SharedString, Stateful,
    UniformListScrollHandle, Window, div, point, prelude::*, px, svg, uniform_list,
};
use rust_i18n::t;

use super::drop_policy::Role;
use super::enter::{into_zip, is_zip};
use super::hover_info::Spot;
use super::view::cells::{RenamePlace, name_cell, rename_box_h};
use super::view::decor::{Decoration, Marks};
use super::{
    AppEvent, DragPreview, DraggedFiles, DropPlace, Explorer, Look, TakesDrops as _, ViewMode,
    layout,
};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::media::{ItemPicture, MediaKey};
use crate::prefs::ViewColumn;
use crate::scrollbar::ScrollbarDrag;
use crate::settings::KeepsUnknownKeys;
use crate::shell::{Place, PlaceKind};
use crate::splitter::{DragEnd, Splitter};
use crate::theme;

/// A row's answer to the drag over it, for its highlight ([`Look::Told`]).
type Told = Rc<Cell<bool>>;

/// Default width of the columns left of the current one
pub(super) fn parent_w() -> gpui::Pixels {
    crate::theme::width_for_text(240.)
}
/// Fitting measures at most this many names, the longest by character count: enough to find the
/// widest one without shaping every name of a huge folder.
const FIT_CANDIDATES: usize = 256;

/// Tells a parent listing's events apart from an earlier one's.
static NEXT_LISTING: AtomicU64 = AtomicU64::new(0);

/// What a column left of the current folder's lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ParentLevel {
    /// A folder of the path (above a share root, its server's shares).
    Folder(PathBuf),
    /// The computer's drives, above a drive root (#523).
    Drives,
}

/// A level of the path above the current folder: the parent's column, or one above it.
pub(crate) struct ParentColumn {
    pub(crate) level: ParentLevel,
    /// What the path goes on to from here, marked in the column: the next column's folder, or
    /// for the parent the current folder.
    marked: PathBuf,
    /// The folder's live listing: `None` for the drives, which are the sidebar's places, and for
    /// a level that wasn't on screen yet.
    listing: Option<ParentListing>,
    pub(crate) scroll: UniformListScrollHandle,
    /// The marked item has been scrolled into view.
    placed: bool,
    /// The sort changed while the column was off screen: it follows once it is back.
    unsorted: bool,
}

impl ParentColumn {
    fn new(level: ParentLevel, marked: PathBuf) -> Self {
        Self {
            level,
            marked,
            listing: None,
            scroll: UniformListScrollHandle::new(),
            placed: false,
            unsorted: false,
        }
    }

    /// The path goes on to `marked` from here now: marked, and scrolled to if it is out of view.
    fn mark(&mut self, marked: PathBuf) {
        if self.marked == marked {
            return;
        }
        self.marked = marked;
        if let Some(listing) = &self.listing
            && let Some(name) = arke_core::path::leaf_name(&self.marked)
            && let Some(ix) = listing.model.index_of(&name)
        {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
    }
}

/// A level's folder, listed and watched (#524). Dropping it stops the watch.
struct ParentListing {
    id: u64,
    service: DirService,
    model: DirModel,
    failed: Option<ParentFailure>,
}

/// Why a level's folder couldn't be listed.
struct ParentFailure {
    reason: String,
    /// The current folder then: the level is listed again once it changes.
    from: Option<PathBuf>,
}

/// `C:\`: a drive's root, which has no parent folder.
pub(super) fn is_drive_root(path: &Path) -> bool {
    let mut parts = path.components();
    let disk = match parts.next() {
        Some(Component::Prefix(p)) => matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)),
        _ => false,
    };
    disk && parts.next() == Some(Component::RootDir) && parts.next().is_none()
}

/// What the column left of the folder `here` lists: its parent (a share root's is its server,
/// listed as its shares), or the drives for a drive root, which has none.
fn parent_level(here: &Path) -> Option<ParentLevel> {
    match arke_core::path::parent(here) {
        Some(parent) => Some(ParentLevel::Folder(parent)),
        None => is_drive_root(here).then_some(ParentLevel::Drives),
    }
}

/// Every level above the folder `here`, the topmost first and its parent last, each with what
/// the path goes on to from there.
fn levels_above(here: &Path) -> Vec<(ParentLevel, PathBuf)> {
    let mut levels = Vec::new();
    let mut below = here.to_path_buf();
    while let Some(level) = parent_level(&below) {
        let next = match &level {
            ParentLevel::Folder(dir) if *dir != below => Some(dir.clone()),
            _ => None,
        };
        levels.push((level, below));
        let Some(dir) = next else {
            break;
        };
        below = dir;
    }
    levels.reverse();
    levels
}

/// Which of the `above` columns before the parent's, `step` wide each, are on screen when the
/// strip is scrolled `at` from its start in a list `view_w` wide. A column reaching in by less than
/// a pixel (rounding) isn't.
fn on_screen(at: Pixels, view_w: Pixels, step: Pixels, above: usize) -> Range<usize> {
    if above == 0 || step <= px(0.) {
        return above..above;
    }
    let first = ((at + px(1.)) / step).floor().max(0.) as usize;
    let last = ((at + view_w - px(1.)) / step).ceil().max(0.) as usize;
    let first = first.min(above);
    first..last.clamp(first, above)
}

/// The column view's own state: the columns of the path's levels, how far their strip is scrolled,
/// and the column divider being dragged or not saved yet. Only this module reads or changes it,
/// except that the preview's edge is the current column's divider in this view (`preview.rs`
/// starts and ends that drag) and leaving the column view drops the columns.
pub(super) struct ColumnView {
    /// The levels above the current folder, the topmost first: the last is the parent.
    levels: Vec<ParentColumn>,
    /// The folder they are the levels of.
    here: Option<PathBuf>,
    /// The strip's sideways scroll.
    strip: ScrollHandle,
    strip_bar: ScrollbarDrag,
    /// Bring the strip's end, the current column and its parent, into view on the next frame.
    follow: Cell<bool>,
    /// A level's column as drawn, in whole device pixels, so the strip's end is where the columns
    /// add up to at any scale.
    step: Pixels,
    /// Room the levels before the parent's have at the strip's end, left of it: whole columns,
    /// unless a column was sized since (`held`).
    beside: Pixels,
    /// A column was sized in this folder: `beside` stays as that left it until the next folder,
    /// so nothing jumps under the pointer or on release.
    held: bool,
    /// How far the strip scrolls: to the current column at the list's right edge.
    end: Pixels,
    /// The levels before the parent's on screen.
    shown: Range<usize>,
    /// The strip was drawn this frame (an empty folder's page takes the whole list).
    drawn: bool,
    /// A column was dragged but its width is not saved yet (saved on release).
    resized: Option<ViewColumn>,
    /// Pressed on a divider: which column, where (x), and the column's width then (until
    /// released).
    pub(super) drag: Option<(ViewColumn, Pixels, Pixels)>,
    /// The level whose divider was pressed last, and where its left edge was then, from the
    /// list's: the edge stays there while the shared width changes.
    sized: (usize, Pixels),
    /// A click in a level's column is being followed ([`Explorer::browse_to`]).
    browsing: bool,
    /// The item of a level pressed last ([`Explorer::level_pick`]).
    picked: Option<LevelPick>,
}

/// An item of a level, by the folder it is in and its name: rows move as items come and go.
struct LevelPick {
    dir: PathBuf,
    name: Arc<str>,
}

impl ColumnView {
    pub(super) fn new() -> Self {
        Self {
            levels: Vec::new(),
            here: None,
            strip: ScrollHandle::new(),
            strip_bar: ScrollbarDrag::default(),
            follow: Cell::new(true),
            step: px(0.),
            beside: px(0.),
            held: false,
            end: px(0.),
            shown: 0..0,
            drawn: false,
            resized: None,
            drag: None,
            sized: (0, px(0.)),
            browsing: false,
            picked: None,
        }
    }

    /// Drops the levels' columns, and their watches with them.
    pub(super) fn close(&mut self) {
        self.picked = None;
        self.levels.clear();
        self.here = None;
        self.shown = 0..0;
    }

    /// Columns before the parent's.
    fn above(&self) -> usize {
        self.levels.len().saturating_sub(1)
    }

    #[cfg(test)]
    fn parent(&self) -> Option<&ParentColumn> {
        self.levels.last()
    }

    /// Whether `level` is on screen; the parent always counts as it.
    fn is_shown(&self, level: usize) -> bool {
        level == self.above() || self.shown.contains(&level)
    }

    /// How far the strip is scrolled from its start.
    fn at(&self) -> Pixels {
        (-self.strip.offset().x).clamp(px(0.), self.end)
    }

    fn at_end(&self) -> bool {
        self.at() > self.end - px(1.)
    }

    fn scroll_to(&self, at: Pixels) {
        self.strip
            .set_offset(point(-at.clamp(px(0.), self.end), px(0.)));
    }

    /// Lays the strip out for columns `step` wide in a list `view_w` wide, whose current column
    /// wants `current`. One that showed its end goes on showing it, however many columns there are
    /// and however wide.
    fn place(&mut self, step: Pixels, view_w: Pixels, current: Pixels) {
        let at_end = self.at_end();
        let at = self.at();
        self.step = step;
        let above = self.above();
        self.beside = if self.held {
            // As it was left, down to the narrowest current column.
            let room = view_w - step - layout::view_column_min();
            self.beside.min(step * above as f32).min(room).max(px(0.))
        } else {
            step * layout::levels_beside(view_w, step, current, above) as f32
        };
        self.end = step * above as f32 - self.beside;
        self.scroll_to(if self.follow.take() || at_end {
            self.end
        } else {
            at
        });
        self.shown = on_screen(self.at(), view_w, step, self.above());
    }
}

impl Explorer {
    /// In the column view (not showing search results). Its preview is its own last column, so
    /// a split tab draws no shared preview for this side (#806).
    pub(crate) fn columns_active(&self) -> bool {
        self.view_mode == ViewMode::Columns && !self.search.mode
    }

    /// Called on every render: in column view, the columns follow the folder shown, and the ones
    /// on screen that weren't yet are listed. Nothing to list while the path stays the same and
    /// the strip isn't scrolled.
    pub(super) fn sync_levels(&mut self, window: &Window) {
        self.column_view.drawn = false;
        if self.view_mode != ViewMode::Columns {
            // Left the column view: the watches go with it.
            self.column_view.close();
            return;
        }
        if self.search.mode {
            return;
        }
        // Something is selected in the current column: that is what the user went on to.
        if !self.selection.is_empty() {
            self.column_view.picked = None;
        }
        self.follow_path();
        let step = window.pixel_snap(self.parent_column_drawn());
        // From the pane, not the last paint: right in the first frame and while resizing too.
        let view_w = self.measured.pane_width - layout::paper_margin();
        let current = layout::current_column_want(
            &self.fit_input(self.measured.paper_width, self.measured.screen.0.width),
        );
        self.column_view.place(step, view_w, current);
        for level in self.column_view.shown.clone() {
            self.open_level(level);
        }
        self.open_level(self.column_view.above());
    }

    /// The folder shown changed: a column for every level above it. The ones that are still on the
    /// path are kept as they are; the others go, which stops their watches.
    fn follow_path(&mut self) {
        if self.current_path() == self.column_view.here.as_deref() {
            return;
        }
        let here = self.current_path().map(Path::to_path_buf);
        let levels = here.as_deref().map_or_default(levels_above);
        let view = &mut self.column_view;
        let mut old = std::mem::take(&mut view.levels);
        view.levels = levels
            .into_iter()
            .map(
                |(level, marked)| match old.iter().position(|c| c.level == level) {
                    Some(ix) => {
                        let mut column = old.swap_remove(ix);
                        column.mark(marked);
                        // The folder gone to may have its own sort.
                        column.unsorted = true;
                        column
                    }
                    None => ParentColumn::new(level, marked),
                },
            )
            .collect();
        view.here = here;
        view.held = false;
        view.follow.set(true);
    }

    /// `level` is on screen: listed if it wasn't yet, and again if that failed and the user went
    /// to another folder since.
    fn open_level(&mut self, level: usize) {
        let Some(column) = self.column_view.levels.get(level) else {
            return;
        };
        match (&column.level, &column.listing) {
            (ParentLevel::Folder(dir), None) => {
                let listing = self.list_level(dir.clone());
                if let Some(column) = self.column_view.levels.get_mut(level) {
                    column.listing = Some(listing);
                    column.unsorted = false;
                }
            }
            (ParentLevel::Folder(_), Some(listing)) => {
                let failed = listing.failed.as_ref();
                if failed.is_some_and(|f| f.from.as_deref() != self.current_path()) {
                    self.relist_level(level);
                } else if column.unsorted {
                    self.resort_level(level);
                }
            }
            (ParentLevel::Drives, _) if !column.placed => {
                let current = self
                    .column_drives()
                    .position(|d| super::same_folder(&d.path, &column.marked));
                if let Some(ix) = current {
                    column.scroll.scroll_to_item(ix, ScrollStrategy::Center);
                }
                if let Some(column) = self.column_view.levels.get_mut(level) {
                    column.placed = true;
                }
            }
            (ParentLevel::Drives, _) => {}
        }
    }

    /// A click in a level's column goes to `path`, selecting `select` there: browsing in the
    /// columns, as going into a folder is, so they stay whatever view the folder has of its own.
    /// Going to the same folder by another way (the sidebar, the path bar) isn't.
    fn browse_to(&mut self, path: PathBuf, select: Option<Arc<str>>, cx: &mut Context<Self>) {
        self.column_view.browsing = true;
        self.navigate_selecting(path, NavKind::New, select, cx);
        self.column_view.browsing = false;
    }

    /// The navigation being sent comes from a click in a level's column ([`Self::browse_to`]).
    pub(super) const fn browsing_columns(&self) -> bool {
        self.column_view.browsing
    }

    /// The menu and the keyboard's commands are for the item `name` of the level listing `dir`.
    pub(super) fn pick_in_level(&mut self, dir: PathBuf, name: Arc<str>) {
        self.selection.clear();
        self.cursor = None;
        self.column_view.picked = Some(LevelPick { dir, name });
    }

    /// No item of a level is what the commands are for any more.
    pub(super) fn drop_level_pick(&mut self) {
        self.column_view.picked = None;
    }

    /// Whether an item of a level was pressed last.
    pub(super) const fn has_level_pick(&self) -> bool {
        self.column_view.picked.is_some()
    }

    /// What the level on `dir` lists.
    pub(super) fn level_model(&self, dir: &Path) -> Option<&DirModel> {
        self.column_view
            .levels
            .iter()
            .filter_map(|column| Some(&column.listing.as_ref()?.model))
            .find(|model| model.path == dir)
    }

    /// The item of a level that the menu and the keyboard's commands are for (#2593), with the
    /// listing it is in: the one pressed last, until something is selected in the current column.
    pub(super) fn level_pick(&self) -> Option<(&DirModel, &Entry)> {
        if !self.columns_active() || !self.selection.is_empty() {
            return None;
        }
        let picked = self.column_view.picked.as_ref()?;
        let model = self.level_model(&picked.dir)?;
        let entry = model.entries.get(model.index_of(&picked.name)?)?;
        Some((model, entry))
    }

    /// [`Self::level_pick`]'s path, and whether it is a folder.
    pub(super) fn level_pick_item(&self) -> Option<(PathBuf, bool)> {
        let (model, entry) = self.level_pick()?;
        Some((model.path.join(&*entry.name), entry.is_dir_like()))
    }

    /// The folder the items the commands are for are in: the level's of [`Self::level_pick`], or
    /// the one shown.
    pub(super) fn targets_dir(&self) -> Option<&Path> {
        self.level_pick()
            .map(|(model, _)| model.path.as_path())
            .or_else(|| self.current_path())
    }

    /// Items were renamed in Arke: the picked one stays picked under its new name.
    pub(super) fn level_pick_follow(&mut self, renames: &crate::workspace::Renames) {
        let Some(picked) = &mut self.column_view.picked else {
            return;
        };
        if let Some(now) = renames.rebased(&picked.dir.join(&*picked.name))
            && let (Some(dir), Some(name)) = (now.parent(), now.file_name())
        {
            picked.name = Arc::from(name.to_string_lossy().as_ref());
            picked.dir = dir.to_path_buf();
        }
    }

    /// Scrolls the item `name` of the level on `dir` into view in its column.
    pub(super) fn reveal_in_level(&self, dir: &Path, name: &str) {
        let column = (self.column_view.levels.iter())
            .find(|c| c.listing.as_ref().is_some_and(|l| l.model.path == dir));
        if let Some(column) = column
            && let Some(ix) = (column.listing.as_ref()).and_then(|l| l.model.index_of(name))
        {
            column.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
    }

    /// Right press on an item of a level (#2593): its menu, as [`Self::on_row_right_down`] opens
    /// a list row's.
    fn on_level_right_down(
        &mut self,
        dir: PathBuf,
        name: Arc<str>,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if self.renaming.is_some() || self.stop_sticking(cx) {
            return;
        }
        window.focus(&self.list_focus, cx);
        self.press.hover_pick = None;
        self.pick_in_level(dir, name);
        self.note_right_press(event.position, cx);
        self.make_early_menu(event.modifiers.shift, cx);
    }

    /// Starts listing and watching `dir` for its level's column.
    fn list_level(&self, dir: PathBuf) -> ParentListing {
        let id = NEXT_LISTING.fetch_add(1, Ordering::Relaxed);
        let tx = self.events_tx.clone();
        let mut service = DirService::new(
            Arc::clone(&self.services.fs),
            Arc::new(move |event| {
                let _ = tx.send(AppEvent::ParentIo { column: id, event });
            }),
        );
        if let Some(probe) = self.services.shell.net_probe() {
            service = service.with_probe(probe);
        }
        // Sorted like the middle column (folders first, case-insensitive natural order, current
        // sort column).
        let generation = service.navigate(dir.clone(), self.tree_list_options());
        ParentListing {
            id,
            service,
            model: DirModel::new(dir, generation, self.sort),
            failed: None,
        }
    }

    /// F5 or hidden items toggled: the levels on screen are listed again (what they show stays
    /// until the new listing arrives), the others once they are back on screen.
    pub(super) fn levels_relist(&mut self) {
        for level in 0..self.column_view.levels.len() {
            if self.column_view.is_shown(level) {
                self.relist_level(level);
            } else if let Some(column) = self.column_view.levels.get_mut(level) {
                column.listing = None;
            }
        }
    }

    /// The sort changed: the levels on screen follow, the others once they are back on screen.
    pub(super) fn levels_resort(&mut self) {
        for level in 0..self.column_view.levels.len() {
            if self.column_view.is_shown(level) {
                self.resort_level(level);
            } else if let Some(column) = self.column_view.levels.get_mut(level) {
                column.unsorted = true;
            }
        }
    }

    /// Lists `level`'s folder again, if it was.
    fn relist_level(&mut self, level: usize) {
        let opts = self.tree_list_options();
        if let Some(column) = self.column_view.levels.get_mut(level)
            && let Some(listing) = column.listing.as_mut()
        {
            listing.failed = None;
            listing.model.generation = listing.service.navigate(listing.model.path.clone(), opts);
            column.unsorted = false;
        }
    }

    /// `level`'s items in the tab's order.
    fn resort_level(&mut self, level: usize) {
        let spec = self.sort;
        let opts = self.tree_list_options();
        let Some(column) = self.column_view.levels.get_mut(level) else {
            return;
        };
        column.unsorted = false;
        let Some(listing) = column.listing.as_mut() else {
            return;
        };
        let model = &mut listing.model;
        if model.sorted_by == spec {
            return;
        }
        if model.entries.len() <= super::tree::INLINE_RESORT_MAX {
            let sorted = service::resort(&model.entries, spec);
            model.replace_sorted(Arc::new(sorted), spec);
        } else {
            model.generation = listing.service.navigate(model.path.clone(), opts);
        }
    }

    /// A listing, change or failure for the folder of the level listed as `id`.
    pub(super) fn handle_parent_io(&mut self, id: u64, event: IoEvent, cx: &mut Context<Self>) {
        let opts = self.tree_list_options();
        let here = self.current_path().map(Path::to_path_buf);
        let mut columns = self.column_view.levels.iter_mut().enumerate();
        let Some((level, column)) =
            columns.find(|(_, c)| c.listing.as_ref().is_some_and(|l| l.id == id))
        else {
            return;
        };
        let marked = arke_core::path::leaf_name(&column.marked);
        let Some(listing) = column.listing.as_mut() else {
            return;
        };
        let current = listing.service.current_gen();
        let relist = match event {
            IoEvent::Listing {
                generation,
                entries,
                sorted_by,
                complete,
                ..
            } if generation == current => {
                listing.failed = None;
                let outcome = listing.model.set_snapshot(entries, sorted_by, complete);
                if !column.placed
                    && let Some(ix) = marked.and_then(|name| listing.model.index_of(&name))
                {
                    column.scroll.scroll_to_item(ix, ScrollStrategy::Center);
                    column.placed = true;
                }
                outcome == DeltaOutcome::NeedsRescan
            }
            IoEvent::Delta { generation, delta } if generation == current => {
                listing.model.apply_delta(delta) == DeltaOutcome::NeedsRescan
            }
            IoEvent::NeedsRescan { generation } if generation == current => true,
            IoEvent::ListFailed {
                generation,
                path,
                error,
                ..
            } if generation == current => {
                log::warn!("column view: listing {} failed: {error}", path.display());
                listing.failed = Some(ParentFailure {
                    reason: error,
                    from: here,
                });
                false
            }
            // Stale: an earlier listing of this folder.
            _ => return,
        };
        if relist {
            listing.model.generation = listing.service.navigate(listing.model.path.clone(), opts);
        }
        // A listing requested before the sort last changed arrives in the old order.
        self.resort_level(level);
        cx.notify();
    }

    /// The drives the column above a drive root lists: the ones under This PC, mapped network
    /// drives included (each is a drive root too).
    fn column_drives(&self) -> impl Iterator<Item = &Place> {
        self.places
            .iter()
            .filter(|p| matches!(p.kind, PlaceKind::Drive { .. }))
    }

    /// Row `ix` of `level`'s column, drawn as the current column's rows are: as high, so the rows
    /// of all columns line up, as wide as its column, and with their highlight
    /// ([`row_wash`](super::view::cells::row_wash)). `marked`: what the path goes on to, in the
    /// neutral selection color, for the focus is in the current column. `picked`: it is what the
    /// commands are for ([`Self::level_pick`]), selected like a row of the current column, and
    /// whether the list has the keyboard. `told` says whether the highlight shows a drag over it
    /// ([`accept_drops`]).
    fn level_row(
        &self,
        level: usize,
        (part, ix): (&'static str, usize),
        marked: bool,
        picked: Option<bool>,
        told: &Told,
    ) -> Stateful<Div> {
        let up = self.column_view.above() - level;
        let group = SharedString::from(format!("level-{level}-{ix}"));
        let told = Some(Rc::clone(told));
        let selected = marked || picked.is_some();
        let focused = picked == Some(true);
        let wash = super::view::cells::row_wash(ix, &group, selected, false, focused, told)
            .when(marked && picked.is_none(), |d| d.bg(theme::selection()));
        div()
            .id((part, ix))
            .debug_selector(move || level_selector(up, &format!("{part}-{ix}")))
            .group(group)
            .relative()
            .w_full()
            .h(self.row_height())
            .px(theme::s_8())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .cursor_pointer()
            .child(wash)
    }

    /// Asks for the side column's icons (queued after the middle column's) and returns the ones
    /// already loaded.
    fn side_images(
        &mut self,
        keys: &[Option<MediaKey>],
        cx: &mut Context<Self>,
    ) -> Vec<Option<ItemPicture>> {
        let view = cx.entity_id();
        let wanted: Vec<MediaKey> = keys.iter().flatten().cloned().collect();
        self.media.update(cx, |m, cx| m.want_side(view, wanted, cx));
        let media = self.media.read(cx);
        keys.iter()
            .map(|k| k.as_ref().and_then(|k| media.picture(k)))
            .collect()
    }

    /// System icons for the .exe/.lnk/.ico files among `range` of `entries`, a level's items in
    /// `dir`, like the middle column's, loaded after it so they don't compete.
    fn level_images(
        &mut self,
        entries: &[Entry],
        dir: &Path,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<Option<ItemPicture>> {
        if !self.media_ok(dir, cx) {
            return Vec::new();
        }
        let icon_px =
            crate::media::icon_source_px(f32::from(theme::icon()), self.measured.ui_scale);
        let keys: Vec<Option<MediaKey>> = range
            .map(|ix| {
                let entry = entries.get(ix)?;
                let path = dir.join(&*entry.name);
                let key = self
                    .media
                    .update(cx, |media, cx| media.shown_key(path, entry, None, cx))?;
                Some(key.with_icon_px(icon_px))
            })
            .collect();
        self.side_images(&keys, cx)
    }

    /// What the items `range` of a level showing `dir` are marked with.
    fn level_marks(
        &mut self,
        entries: &Arc<Vec<Entry>>,
        dir: &Path,
        range: &Range<usize>,
        cx: &mut Context<Self>,
    ) -> Marks {
        Marks {
            shares: super::view::cells::lists_shares(Some(dir)),
            images: self.level_images(entries, dir, range.clone(), cx),
            targets: self.link_targets(Some(dir), entries, range.clone(), cx),
            known: self.known_folders(Some(dir), entries, range.clone(), cx),
            // Items cut from the level stay faded here after going into a folder beside them, as
            // in the list.
            cut: self.level_cut_flags(entries, dir, range.clone(), cx),
            tags: self.tag_marks(dir, entries[range.clone()].iter(), cx),
            // The icons are too small for an app's badge, and the cloud states aren't read here.
            ..Marks::default()
        }
    }

    /// Rows `range` of `level`'s column.
    fn render_level_rows(
        &mut self,
        level: usize,
        range: Range<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(column) = self.column_view.levels.get(level) else {
            return Vec::new();
        };
        let Some(listing) = &column.listing else {
            return match column.level {
                ParentLevel::Drives => self.render_drive_rows(level, range, window, cx),
                ParentLevel::Folder(_) => Vec::new(),
            };
        };
        let entries = Arc::clone(&listing.model.entries);
        // Without the blank row after the last.
        let len = entries.len();
        let range = range.start.min(len)..range.end.min(len);
        let dir = listing.model.path.clone();
        let marked = column.marked.clone();
        let picked = self
            .level_pick()
            .filter(|(model, _)| model.path == dir)
            .map(|(_, entry)| Arc::clone(&entry.name));
        let focused = self.list_focus.is_focused(window);
        let marks = self.level_marks(&entries, &dir, &range, cx);
        let me = cx.entity();
        let start = range.start;
        range
            .filter_map(|ix| entries.get(ix).map(|e| (ix, e)))
            .map(|(ix, entry)| {
                let path = dir.join(&*entry.name);
                let current = marked == path;
                let is_dir = entry.is_dir_like();
                // A known folder here (Downloads, wherever the user put it) has its own name, as
                // in the current column (#1820). Only such a row pays for a copy.
                let named;
                let entry = match self.known.name_of(&path) {
                    Some(label) if is_dir && entry.shown.is_none() => {
                        named = entry.with_shown(Some(Arc::from(label)));
                        &named
                    }
                    _ => entry,
                };
                let spot = Spot::Level(level, ix);
                let decor = self.decoration(ix - start, entry, &marks);
                let decor = self.hover_info.watch(spot, decor);
                let name: Arc<str> = Arc::clone(&entry.name);
                let parent = dir.clone();
                // Into a folder, or a zip (#1490).
                let drop_to = if is_dir {
                    Some(path.clone())
                } else {
                    is_zip(&name).then(|| into_zip(&path)).flatten()
                };
                // Through a shortcut, into the folder it leads to (#1786).
                let shortcut = (!is_dir)
                    .then(|| DropPlace::shortcut(&path, Some(&dir), Self::drop_tab(cx)))
                    .flatten();
                // The folder shown on the right is marked.
                let told = Told::default();
                let is_picked = picked.as_ref() == Some(&name);
                self.level_row(level, ("row", ix), current, is_picked.then_some(focused), &told)
                    .map(|row| Self::with_level_menu(row, (dir.clone(), Arc::clone(&name)), cx))
                    .a11y_item(ix, current || is_picked, false, || {
                        crate::a11y::item_label(&self.shown_name_of(entry), &decor.spoken_tags())
                    })
                    // Its item drags like a list row's (#525).
                    .on_drag(
                        DraggedFiles::from_level(me.downgrade(), level, ix),
                        |dragged, grab, _, cx| {
                            let preview = DragPreview::start(dragged, grab, cx);
                            cx.new(|_| preview)
                        },
                    )
                    .on_mouse_move(cx.listener(
                        move |this, event: &gpui::MouseMoveEvent, window, cx| {
                            this.hover_info_moved(spot, event, window, cx);
                        },
                    ))
                    .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                        if !*over {
                            this.hover_info_left(spot, cx);
                        }
                    }))
                    .map(|row| decor.dress(row))
                    .child(decor.visual(
                        entry,
                        theme::icon(),
                        theme::icon(),
                        self.measured.ui_scale,
                    ))
                    .child(self.level_name(entry, &dir, &decor, cx))
                    .when(is_dir, |d| d.child(chevron()))
                    .when_some(shortcut, |d, place| {
                        d.drop_target(place.look(Look::Told(Rc::clone(&told))))
                    })
                    // A folder here takes drops like a folder row in the list.
                    .when_some(drop_to, |d, dest| {
                        accept_drops(d, dest, Role::Column, Look::Told(told), &me)
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if is_dir {
                            // Sibling folder: go there. It is what was clicked, so the keyboard
                            // is for it until something in it is selected.
                            this.browse_to(path.clone(), None, cx);
                            this.pick_in_level(parent.clone(), Arc::clone(&name));
                        } else {
                            // File in the parent: go up and select it
                            this.browse_to(parent.clone(), Some(Arc::clone(&name)), cx);
                        }
                    }))
                    .into_any_element()
            })
            .collect()
    }

    /// `row` of the item `name` in `dir` with the right button's part: a press picks the item, and
    /// the menu comes on release.
    fn with_level_menu(
        row: Stateful<Div>,
        (dir, name): (PathBuf, Arc<str>),
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        row.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                this.on_level_right_down(dir.clone(), Arc::clone(&name), event, window, cx);
            }),
        )
        // What the window-wide listener doesn't hear yet, as on a list row.
        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
            this.right_press_moved(event, window, cx);
        }))
        .on_mouse_up(
            MouseButton::Right,
            cx.listener(|this, event: &MouseUpEvent, window, cx| {
                if !cx.has_global::<super::RightDrag>() {
                    this.right_press_released(event.position, window, cx);
                }
            }),
        )
    }

    /// The name of `entry` in the level on `dir`, with its tags, or the box while it is renamed.
    fn level_name(&self, entry: &Entry, dir: &Path, decor: &Decoration, cx: &Context<Self>) -> Div {
        let rename = self
            .renaming
            .as_ref()
            .filter(|r| r.name == entry.name && r.level.as_deref() == Some(dir))
            .map(|r| (r.input.clone(), r.problem));
        let cell = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(theme::s_6());
        if rename.is_some() {
            cell.child(name_cell(
                entry,
                rename,
                decor.name_text(),
                RenamePlace::Row,
                None,
                rename_box_h(self.row_height()),
                None,
            ))
        } else {
            cell.child(div().min_w_0().truncate().child(decor.name_text()))
                .children(Self::row_tags(decor, false, cx))
        }
    }

    /// Rows of the drives (#523), `level`'s column: like folder rows, with the sidebar's drive
    /// icons and names. A drop on a drive goes into it, as on the sidebar's drive.
    fn render_drive_rows(
        &self,
        level: usize,
        range: Range<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let drives: Vec<(PathBuf, SharedString, Icon, bool)> = {
            let here = self.column_view.levels.get(level).map(|c| &c.marked);
            self.column_drives()
                .enumerate()
                .filter(|(ix, _)| range.contains(ix))
                .map(|(_, place)| {
                    let icon = crate::workspace::place_icon(place.kind);
                    let current = here.is_some_and(|h| super::same_folder(&place.path, h));
                    let label = crate::place_names::place_label(&self.display.place_names, place);
                    (place.path.clone(), label.into(), icon, current)
                })
                .collect()
        };
        let width = self.parent_column_drawn();
        let me = cx.entity();
        let start = range.start;
        drives
            .into_iter()
            .enumerate()
            .map(|(i, (root, label, icon, current))| {
                let ix = start + i;
                let cut = name_width(window, &label) > width - parent_row_chrome(true);
                let (open, menu_of) = (root.clone(), root.clone());
                let tip = label.clone();
                let told = Told::default();
                let row = self
                    .level_row(level, ("drive", ix), current, None, &told)
                    // A drive's menu is the one it has in the sidebar.
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if this.renaming.is_none() && !this.stop_sticking(cx) {
                                cx.emit(super::ExplorerEvent::FolderMenu {
                                    path: menu_of.clone(),
                                    position: event.position,
                                });
                            }
                        }),
                    )
                    .a11y_item(ix, current, false, || label.to_string())
                    .when(cut, |d| d.tooltip(crate::workspace::tooltip(tip)))
                    .text_color(theme::text())
                    .child(crate::assets::place_visual(
                        &root,
                        icon,
                        theme::icon(),
                        theme::text_muted(),
                    ))
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .child(chevron());
                accept_drops(row, root, Role::Column, Look::Told(told), &me)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.browse_to(open.clone(), None, cx);
                    }))
                    .into_any_element()
            })
            .collect()
    }

    /// The columns before the preview: the levels of the path and, filling the room after the
    /// parent's, `current`, the folder's own list. They scroll sideways; only the levels on screen
    /// are drawn, each at its own place in the strip.
    pub(super) fn render_strip(
        &mut self,
        current: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.column_view.drawn = true;
        let view = &self.column_view;
        let parent = view.above();
        let shown = view.shown.clone().chain([parent]);
        // What shows at the strip's end: as wide as the list, whatever is before it. The current
        // column has what the levels there leave of it.
        let before = div().flex_none().w(view.end);
        let end = div()
            .flex()
            .flex_none()
            .w_full()
            .pl(view.step + view.beside)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .pt(theme::s_4())
                    .child(current),
            );
        let levels: Vec<AnyElement> = shown.clone().map(|ix| self.render_level(ix, cx)).collect();
        let dividers: Vec<Stateful<Div>> =
            shown.map(|ix| self.render_level_divider(ix, cx)).collect();
        let strip = div()
            .id("column-strip")
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_x_scroll()
            .overflow_y_hidden()
            // The wheel goes down the column under it; only sideways moves the strip.
            .restrict_scroll_to_axis()
            .track_scroll(&self.column_view.strip)
            .children(levels)
            .child(before)
            .child(end)
            .children(dividers);
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(strip)
            .child(crate::scrollbar::hscrollbar(
                self.column_view.strip.clone(),
                Rc::clone(&self.column_view.strip_bar),
            ))
            .into_any_element()
    }

    /// Where the current column starts, from the list's left edge: after the parent's and the
    /// levels beside it, further right with the ones before them scrolled to.
    pub(super) fn current_column_left(&self) -> Pixels {
        let view = &self.column_view;
        let beside = if view.drawn { view.beside } else { px(0.) };
        self.parent_column_drawn() + beside + self.strip_back()
    }

    /// How far the levels scrolled to push the current column to the right of where it is with
    /// the strip at its end.
    pub(super) fn strip_back(&self) -> Pixels {
        let view = &self.column_view;
        if view.drawn {
            view.end - view.at()
        } else {
            px(0.)
        }
    }

    /// The strip's sideways scroll, while it is drawn.
    pub(super) fn strip_scroll(&self) -> Option<&ScrollHandle> {
        self.column_view.drawn.then_some(&self.column_view.strip)
    }

    /// Brings the current column, and its parent beside it, back into view: the keyboard moved in
    /// it, or a rename box opened there.
    pub(super) fn follow_current(&self) {
        self.column_view.follow.set(true);
    }

    /// `level`'s column. Without such a level (a server's shares have none above) it is blank.
    fn render_level(&self, level: usize, cx: &mut Context<Self>) -> AnyElement {
        let up = self.column_view.above().saturating_sub(level);
        let shown = self.column_view.levels.get(level);
        let column = div()
            .id(("level-column", level))
            .debug_selector(move || level_selector(up, "column"))
            .absolute()
            .top_0()
            .bottom_0()
            .left(self.column_view.step * level as f32)
            .w(self.column_view.step)
            .flex()
            .flex_col()
            .pt(theme::s_4())
            .border_r_1()
            .border_color(theme::line());
        let Some(shown) = shown else {
            return column.into_any_element();
        };
        let column = column.a11y_lazy(gpui::Role::ListBox, || match &shown.level {
            ParentLevel::Folder(dir) => self.path_label(dir),
            ParentLevel::Drives => t!("sidebar.this_pc").into_owned(),
        });
        let (column, len) = match (&shown.listing, &shown.level) {
            (Some(listing), _) => {
                let dir = &listing.model.path;
                // The empty space takes drops for the folder the column shows, like the list's
                // own.
                let me = cx.entity();
                let column = accept_drops(column, dir.clone(), Role::Column, Look::Not, &me);
                if let Some(failed) = &listing.failed {
                    return level_failed(column, up, dir, &failed.reason);
                }
                let model = &listing.model;
                if model.entries.is_empty() {
                    return if model.complete {
                        level_empty(column, dir)
                    } else {
                        level_loading(column)
                    };
                }
                (column, model.entries.len())
            }
            (None, ParentLevel::Drives) => (column, self.column_drives().count()),
            (None, ParentLevel::Folder(_)) => return level_loading(column),
        };
        // With a scrollbar along the bottom, a blank row after the last keeps it clear of it, as
        // the current column's does.
        let rows = len + usize::from(self.column_view.end > px(0.));
        column
            .aria_size_of_set(len)
            .child(
                uniform_list(
                    ("parent-column", level),
                    rows,
                    cx.processor(move |this, range: Range<usize>, window, cx| {
                        this.render_level_rows(level, range, window, cx)
                    }),
                )
                .track_scroll(&shown.scroll)
                // Sideways moves the strip, not this list.
                .map(super::view::list::sideways_is_not_down)
                // The left margin of the current column's rows on both sides: the blank strip right of
                // those is there to start a marquee on, which there is none of here.
                .px(theme::list_inset())
                .flex_1(),
            )
            // A drag resting near its top or bottom scrolls it, as it does the current column.
            .children(super::dnd::edge_scroller(
                shown.scroll.0.borrow().base_handle.clone(),
                super::dnd::ScrollAxis::Vertical,
                cx,
            ))
            .into_any_element()
    }

    /// The names `level`'s column shows, for fitting the levels' width.
    fn level_shown_names(&self, level: usize) -> Vec<SharedString> {
        let Some(column) = self.column_view.levels.get(level) else {
            return Vec::new();
        };
        match &column.listing {
            Some(listing) => listing
                .model
                .entries
                .iter()
                .map(|e| super::view::cells::shown_name(e, self.display.show_extensions))
                .collect(),
            None => self
                .column_drives()
                .map(|p| crate::place_names::place_label(&self.display.place_names, p).into())
                .collect(),
        }
    }

    /// Middle column rows show only the name; folders get a trailing arrow.
    pub(super) fn column_row_tail(entry: &Entry) -> Option<AnyElement> {
        Self::column_row_tail_shown(entry).then(|| chevron().into_any_element())
    }

    /// Width of the parent column, and of each level above it: what the user gave it, or the
    /// default.
    pub(super) fn parent_column_width() -> Pixels {
        crate::prefs::view_column_width(ViewColumn::Parent).unwrap_or_else(parent_w)
    }

    /// Width the parent column is drawn at: [`Self::parent_column_width`], but no more than this
    /// pane leaves it. The width is shared by all panes, so one set in a wide pane would otherwise
    /// squeeze the current column to nothing in a split tab or a smaller window.
    pub(super) fn parent_column_drawn(&self) -> Pixels {
        self.fit_input(self.measured.paper_width, self.measured.screen.0.width)
            .parent_w
    }

    /// How wide `col` is, as its divider sizes it (the current column: what the parent left of the
    /// list at the last paint, so also while it fills the room; the levels beside the parent have
    /// theirs from it, [`Self::current_column_left`]).
    pub(super) fn view_column_shown_width(&self, col: ViewColumn) -> Pixels {
        let parent = self.parent_column_drawn();
        match col {
            ViewColumn::Parent => parent,
            ViewColumn::Current => (self.list_bounds.get().size.width - parent).max(px(0.)),
        }
    }

    /// Widest `col` may be made in this pane now.
    fn view_column_room(&self, col: ViewColumn) -> Pixels {
        let input = self.fit_input(self.measured.paper_width, self.measured.screen.0.width);
        match col {
            ViewColumn::Parent => layout::parent_room(&input),
            ViewColumn::Current => layout::current_room(&input),
        }
    }

    /// A divider moved during a drag: size `col` to `width`, kept between the minimum and what
    /// the pane leaves. Saved on release (see `before_render`).
    pub(super) fn drag_view_column(
        &mut self,
        col: ViewColumn,
        width: Pixels,
        cx: &mut Context<Self>,
    ) {
        let width = width.clamp(layout::view_column_min(), self.view_column_room(col));
        crate::prefs::set_view_column_width(col, Some(width), cx);
        self.column_view.resized = Some(col);
        self.column_view.held = true;
        cx.notify();
    }

    /// A divider was double-clicked: fit `col` to its longest name (within the fit bounds and
    /// what the pane leaves), and save it. The levels, which share their width, fit the one whose
    /// divider it was.
    pub(super) fn fit_view_column(
        &mut self,
        col: ViewColumn,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let show_ext = self.display.show_extensions;
        let mut names: Vec<SharedString> = match col {
            ViewColumn::Parent => self.level_shown_names(self.column_view.sized.0),
            ViewColumn::Current => self.view().map_or_else(Vec::new, |entries| {
                entries
                    .iter()
                    .map(|e| super::view::cells::shown_name(e, show_ext))
                    .collect()
            }),
        };
        if names.is_empty() {
            return;
        }
        names.sort_unstable_by_key(|n| std::cmp::Reverse(n.chars().count()));
        names.truncate(FIT_CANDIDATES);
        let widest = names
            .iter()
            .map(|n| name_width(window, n))
            .fold(px(0.), Ord::max);
        let chrome = match col {
            ViewColumn::Parent => parent_row_chrome(true),
            ViewColumn::Current => self.current_row_chrome(true),
        };
        // A little air so subpixel rounding never truncates the widest name.
        let width = (chrome + widest + theme::s_4())
            .ceil()
            .clamp(layout::view_column_min(), layout::view_column_fit_max())
            .min(self.view_column_room(col));
        log::info!("column view fit: {col:?} {width:?}");
        crate::prefs::set_view_column_width(col, Some(width), cx);
        self.column_view.resized = Some(col);
        self.column_view.held = true;
        if col == ViewColumn::Current {
            // All of the width is for this folder's names.
            self.column_view.beside = px(0.);
        }
        self.save_view_column_widths(cx);
    }

    /// After sizing a column view column: save the widths to settings (shared by all windows).
    pub(crate) fn save_view_column_widths(&mut self, cx: &mut Context<Self>) {
        if self.column_view.resized.take().is_none() {
            return;
        }
        let widths = crate::prefs::stored_view_column_widths();
        log::info!("column view widths: {widths:?}");
        crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |st| {
                    let mut widths = widths;
                    widths.keep_unknown_keys_of(Some(&st.column_view_widths));
                    st.column_view_widths = widths;
                },
                cx,
            );
        });
        cx.notify();
    }

    /// Room a current column row takes besides its name: the list's left inset, right padding and
    /// gutter, the row's padding, the checkbox and icon, and the folder arrow (`chevron`).
    fn current_row_chrome(&self, chevron: bool) -> Pixels {
        let mut w = theme::list_inset()
            + theme::s_8()
            + layout::list_gutter()
            + layout::row_pad_l()
            + layout::row_pad_r()
            + self.name_lead(None);
        if chevron {
            w += layout::col_gap() + theme::icon_sm();
        }
        w
    }

    /// Whether a middle column row ends with a folder arrow.
    fn column_row_tail_shown(entry: &Entry) -> bool {
        entry.is_dir_like() && arke_core::filetype::file_kind(entry) == FileKind::Folder
    }

    /// `level`'s divider was pressed: its column's left edge stays where it is while the width
    /// changes ([`Self::hold_level`]).
    fn press_level_divider(&mut self, level: usize) {
        let view = &mut self.column_view;
        view.sized = (level, view.step * level as f32 - view.at());
    }

    /// The levels' width changed by the divider pressed last: the strip scrolls so that its
    /// column stays where it was and the divider follows the pointer.
    fn hold_level(&mut self, window: &Window) {
        let step = window.pixel_snap(self.parent_column_drawn());
        let view = &mut self.column_view;
        let (level, left) = view.sized;
        let at_end = view.at_end();
        let all = step * view.above() as f32;
        let at = step * level as f32 - left;
        view.step = step;
        // At the strip's end there is nothing to scroll by: the levels beside get the room.
        if at_end {
            view.beside = all - at;
        }
        view.beside = view.beside.clamp(px(0.), all);
        view.end = all - view.beside;
        view.scroll_to(at);
    }

    /// `level`'s divider, over its column's right border (drawn above the next column, whose left
    /// padding it covers, so rows on either side keep their clicks): drag to size the levels'
    /// columns, double-click to fit them to this one's names.
    fn render_level_divider(&self, level: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        // A press on the strip's scrollbar is the scrollbar's.
        let bottom = if self.column_view.end > px(0.) {
            theme::s_12()
        } else {
            px(0.)
        };
        let hit = div()
            .absolute()
            .top_0()
            .bottom(bottom)
            .left(self.column_view.step * (level + 1) as f32 - theme::s_4())
            .w(theme::s_8())
            // Presses stay here: the list under it would clear the selection. The wheel goes on to
            // what is under it, or a divider coming under the pointer would stop the strip.
            .block_mouse_except_scroll();
        let line = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(theme::s_4() - px(1.))
            .w(px(2.));
        let dragging = matches!(self.column_view.drag, Some((ViewColumn::Parent, ..)))
            && self.column_view.sized.0 == level;
        let id: ElementId = if level == self.column_view.above() {
            "parent-column-resize".into()
        } else {
            ("level-column-resize", level).into()
        };
        Splitter::new(id, gpui::CursorStyle::ResizeColumn)
            .dragging(dragging)
            // Like the preview's edge: the drag moves the divider by as much as the cursor moved
            // since the press, so it neither jumps nor lags.
            .on_start(cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                this.activate_on_press(cx);
                this.press_level_divider(level);
                this.column_view.drag =
                    Some((ViewColumn::Parent, e.position.x, this.parent_column_drawn()));
            }))
            .on_double_click(cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                this.activate_on_press(cx);
                this.press_level_divider(level);
                this.fit_view_column(ViewColumn::Parent, window, cx);
                this.hold_level(window);
            }))
            .on_drag(cx.listener(|this, e: &gpui::MouseMoveEvent, window, cx| {
                if let Some((ViewColumn::Parent, from, start)) = this.column_view.drag {
                    this.drag_view_column(ViewColumn::Parent, start + e.position.x - from, cx);
                    this.hold_level(window);
                }
            }))
            .on_end(cx.listener(|this, _: &DragEnd, _, cx| {
                if matches!(this.column_view.drag, Some((ViewColumn::Parent, ..))) {
                    this.column_view.drag = None;
                    this.save_view_column_widths(cx);
                    cx.notify();
                }
            }))
            .render(hit, line)
    }
}

/// Makes `d` take drops into `dest`, as the drop policy says for `role`, with the list's own
/// functions: the same move or copy, drop menu, undo and card label as a folder row or the list's
/// background. `look`: what shows that a drag `dest` takes is over it: a column's row tells its
/// highlight ([`Explorer::level_row`]), the empty space shows nothing, like the list's.
pub(super) fn accept_drops<E: InteractiveElement>(
    d: E,
    dest: PathBuf,
    role: Role,
    look: Look,
    target: &Entity<Explorer>,
) -> E {
    let place = DropPlace::folder(
        dest,
        role,
        crate::spring::Target::Explorer(target.downgrade()),
    );
    // The column's blank space is a list's, as the list's own (`DropPlace::not_for_favorites`).
    let place = if matches!(look, Look::Not) {
        place.not_for_favorites()
    } else {
        place
    };
    d.drop_target(place.look(look))
}

/// What tests find a part of a level's column by: the parent's is `parent-…`, one `up` levels above
/// it `ancestor-{up}-…`.
fn level_selector(up: usize, part: &str) -> String {
    if up == 0 {
        format!("parent-{part}")
    } else {
        format!("ancestor-{up}-{part}")
    }
}

/// A level's column while its folder is being listed.
fn level_loading(column: Stateful<Div>) -> AnyElement {
    column
        .items_center()
        .justify_center()
        .text_size(theme::fs_12())
        .text_color(theme::text_subtle())
        .child(t!("info.loading").to_string())
        .into_any_element()
}

/// A level's column when its folder couldn't be listed: why, like the list's own error page.
fn level_failed(column: Stateful<Div>, up: usize, dir: &Path, reason: &str) -> AnyElement {
    let name = arke_core::path::leaf_name(dir).unwrap_or_else(|| dir.display().to_string());
    let icon = svg()
        .path(Icon::Close.path())
        .size(theme::s_24())
        .text_color(theme::danger())
        .into_any_element();
    column
        .child(
            div()
                .debug_selector(move || level_selector(up, "column-error"))
                .flex_1()
                .flex()
                .flex_col()
                .px(theme::s_12())
                .text_center()
                .child(Explorer::empty_state(
                    icon,
                    t!("list.failed_title", name = name).into_owned(),
                    Some(reason.to_owned()),
                )),
        )
        .into_any_element()
}

/// A level's column when its folder lists nothing (all hidden, or a server without shares), like
/// the list's empty state.
fn level_empty(column: Stateful<Div>, dir: &Path) -> AnyElement {
    let state = if super::view::cells::lists_shares(Some(dir)) {
        Explorer::empty_state(
            crate::assets::tinted(Icon::NetDrive, theme::icon_empty(), theme::text_subtle()),
            t!("list.no_shares").into_owned(),
            None,
        )
    } else {
        Explorer::empty_state(
            super::kind_icon(FileKind::Folder, theme::icon_empty()),
            t!("list.empty").into_owned(),
            None,
        )
    };
    column
        .child(
            div()
                .flex_1()
                .flex()
                .flex_col()
                .px(theme::s_12())
                .child(state),
        )
        .into_any_element()
}

/// Room a level's row takes besides its name: the column's border, the margins beside the row,
/// its padding, the icon, and the folder arrow (`chevron`).
fn parent_row_chrome(chevron: bool) -> Pixels {
    let margins = theme::list_inset() * 2.;
    let mut w = px(1.) + margins + theme::s_8() * 2. + theme::icon() + theme::s_8();
    if chevron {
        w += theme::s_8() + theme::icon_sm();
    }
    w
}

/// Width of a row's name as drawn.
fn name_width(window: &Window, name: &str) -> Pixels {
    super::details::text_width(window, name, theme::fs_14(), gpui::FontWeight::NORMAL)
}

fn chevron() -> impl IntoElement {
    gpui::svg()
        .path(crate::assets::Icon::ChevronRight.path())
        .size(theme::icon_sm())
        .flex_none()
        .text_color(theme::text_subtle())
}

impl Explorer {
    /// The item of row `ix` in `level`'s column (its path and whether it is a folder), for a
    /// drag from it (#525). `None` for the drives, which drag from the sidebar.
    pub(super) fn level_item(&self, level: usize, ix: usize) -> Option<(PathBuf, bool)> {
        let listing = self.column_view.levels.get(level)?.listing.as_ref()?;
        let entry = listing.model.entries.get(ix)?;
        Some((listing.model.path.join(&*entry.name), entry.is_dir_like()))
    }

    /// The same item whole, for the tip on it (`hover_info.rs`).
    pub(super) fn level_entry(&self, level: usize, ix: usize) -> Option<(Entry, PathBuf)> {
        let listing = self.column_view.levels.get(level)?.listing.as_ref()?;
        let entry = listing.model.entries.get(ix)?;
        Some((entry.clone(), listing.model.path.join(&*entry.name)))
    }

    /// The kind of row `ix` in `level`'s column, for the drag card's icon.
    pub(super) fn level_kind(&self, level: usize, ix: usize) -> FileKind {
        self.column_view
            .levels
            .get(level)
            .and_then(|c| c.listing.as_ref())
            .and_then(|l| l.model.entries.get(ix))
            .map_or(FileKind::Other, arke_core::filetype::file_kind)
    }

    /// Which of a level's items in `range` (of `entries`, the listing of `dir`) are cut and
    /// pending paste: drawn faded, as in the list.
    fn level_cut_flags(
        &self,
        entries: &[Entry],
        dir: &Path,
        range: Range<usize>,
        cx: &gpui::App,
    ) -> Vec<bool> {
        let names: Vec<Arc<str>> = range
            .filter_map(|ix| entries.get(ix).map(|e| Arc::clone(&e.name)))
            .collect();
        self.cut_flags_in(dir, &names, cx)
    }
}

#[cfg(test)]
impl Explorer {
    /// The names of the parent column's items drawn faded as cut, in its order.
    pub(crate) fn parent_column_cut(&self, cx: &gpui::App) -> Vec<String> {
        let parent = self.column_view.parent();
        let Some(listing) = parent.and_then(|c| c.listing.as_ref()) else {
            return Vec::new();
        };
        let entries = &listing.model.entries;
        let flags = self.level_cut_flags(entries, &listing.model.path, 0..entries.len(), cx);
        entries
            .iter()
            .zip(flags)
            .filter(|(_, cut)| *cut)
            .map(|(e, _)| e.name.to_string())
            .collect()
    }

    /// How far the parent column is scrolled down (`None` without one).
    pub(crate) fn parent_column_scrolled(&self) -> Option<Pixels> {
        let parent = self.column_view.parent()?;
        Some(-parent.scroll.0.borrow().base_handle.offset().y)
    }

    pub(crate) fn parent_column_names(&self) -> Vec<String> {
        let Some(listing) = self
            .column_view
            .parent()
            .and_then(|c| c.listing.as_ref())
            .filter(|l| l.failed.is_none())
        else {
            return Vec::new();
        };
        listing
            .model
            .entries
            .iter()
            .map(|e| e.name.to_string())
            .collect()
    }

    /// The drives the parent column lists at a drive root, and which of them is current; `None`
    /// when it lists a folder.
    pub(crate) fn parent_column_drives(&self) -> Option<(Vec<PathBuf>, Option<usize>)> {
        let column = self.column_view.parent()?;
        if column.level != ParentLevel::Drives {
            return None;
        }
        let here = self.current_path();
        let drives: Vec<PathBuf> = self.column_drives().map(|d| d.path.clone()).collect();
        let current = drives
            .iter()
            .position(|d| here.is_some_and(|h| super::same_folder(d, h)));
        Some((drives, current))
    }

    /// Why the parent column's folder couldn't be listed.
    pub(crate) fn parent_column_error(&self) -> Option<String> {
        self.column_view
            .parent()
            .and_then(|c| c.listing.as_ref())
            .and_then(|l| l.failed.as_ref())
            .map(|f| f.reason.clone())
    }

    /// The folder the parent column lists and watches (`None`: no service, so no watch).
    pub(crate) fn parent_column_lists(&self) -> Option<PathBuf> {
        self.column_view
            .parent()
            .and_then(|c| c.listing.as_ref())
            .map(|l| l.model.path.clone())
    }
}

#[cfg(test)]
mod level_tests {
    use super::*;

    /// The levels above `here`, each with what is marked in it.
    fn levels(here: &str) -> Vec<(String, String)> {
        levels_above(Path::new(here))
            .into_iter()
            .map(|(level, marked)| {
                let level = match level {
                    ParentLevel::Folder(dir) => dir.display().to_string(),
                    ParentLevel::Drives => "drives".to_owned(),
                };
                (level, marked.display().to_string())
            })
            .collect()
    }

    fn pairs(of: &[(&str, &str)]) -> Vec<(String, String)> {
        of.iter()
            .map(|(level, marked)| ((*level).to_owned(), (*marked).to_owned()))
            .collect()
    }

    /// From the drives down to the parent; a share's from its server, which has nothing above.
    #[test]
    #[cfg_attr(not(windows), ignore = "written with Windows paths")]
    fn the_levels_go_from_the_top_to_the_parent() {
        assert_eq!(
            levels(r"C:\a\b"),
            pairs(&[("drives", r"C:\"), (r"C:\", r"C:\a"), (r"C:\a", r"C:\a\b")])
        );
        assert_eq!(levels(r"D:\"), pairs(&[("drives", r"D:\")]));
        let share = levels(r"\\server\share\a");
        assert_eq!(share.len(), 2, "{share:?}");
        assert_eq!(share[0].0, r"\\server");
        assert!(levels(r"\\server").is_empty());
    }

    /// At its end the strip shows none of the levels before the parent's, whatever the rounding;
    /// scrolled, those it reaches and no others.
    #[test]
    fn only_the_levels_scrolled_to_are_on_screen() {
        let shown = |at: f32, view_w: f32| on_screen(px(at), px(view_w), px(240.), 4);
        assert_eq!(shown(960., 900.), 4..4);
        assert_eq!(shown(959.7, 900.), 4..4);
        assert_eq!(shown(940., 900.), 3..4);
        assert_eq!(shown(0., 900.), 0..4);
        assert_eq!(shown(0., 400.), 0..2, "a narrow pane");
        assert_eq!(shown(960., 0.), 4..4, "not drawn yet");
        assert_eq!(on_screen(px(0.), px(900.), px(240.), 0), 0..0);
    }
}
