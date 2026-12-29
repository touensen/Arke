// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Selecting on the Recycle Bin's page, by the rules of a folder's list: the selection is the
//! same [`Selection`] and a press goes through the same [`press_selection`].
//!
//! A folder tells its items by name. The bin can hold one name many times, so here an item is told
//! by where it is in the bin ([`Stored::now`]), which no other item has. Never by its row: more
//! items are sorted in while a big bin is read and a filter leaves some out, and a restore or a
//! permanent delete must reach the item that was pressed, whatever row it has by then.

use std::ops::Deref;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use arke_core::selection::position;
use arke_core::{Entry, EntryKind, Selection};
use gpui::{
    Axis, Bounds, ClickEvent, Context, FocusHandle, MouseDownEvent, Pixels, Point, Window, point,
    px,
};

use super::RecycleBin;
use crate::explorer::{
    Ground, Landing, ListBounds, ListTyping, Marquee, MarqueeList, Tiles, TypedList, ViewMode,
    lines_between, press_selection, release_selection, select_hits,
};
use crate::press_guard::is_double_click;
use crate::shell::RecycledItem;
use crate::theme;

/// An item as the page holds it. Cheap to clone: a sort makes a list of its own (`order.rs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BinItem(Arc<Stored>);

/// A [`RecycledItem`] whose names are shared with what tells the item by them ([`keys_of`]).
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Stored {
    /// Where it is in the bin: what restore and purge know it by, and the selection.
    pub(super) now: Arc<str>,
    /// Original name.
    pub(super) name: Arc<str>,
    /// Original folder.
    pub(super) from: PathBuf,
    /// When it was deleted.
    pub(super) deleted: Option<SystemTime>,
    /// Size; for folders the total of their contents.
    pub(super) size: u64,
    /// Whether it is a folder.
    pub(super) is_dir: bool,
}

impl From<RecycledItem> for BinItem {
    fn from(item: RecycledItem) -> Self {
        Self(Arc::new(Stored {
            now: item.now.into(),
            name: item.name.into(),
            from: item.from,
            deleted: item.deleted,
            size: item.size,
            is_dir: item.is_dir,
        }))
    }
}

impl Deref for BinItem {
    type Target = Stored;

    fn deref(&self) -> &Stored {
        &self.0
    }
}

impl BinItem {
    /// The item, for what restores, deletes or carries it.
    pub(super) fn whole(&self) -> RecycledItem {
        RecycledItem {
            now: self.now.to_string(),
            name: self.name.to_string(),
            from: self.from.clone(),
            deleted: self.deleted,
            size: self.size,
            is_dir: self.is_dir,
        }
    }
}

/// `items` as the entries [`Selection`] takes, each named by where its item is in the bin and shown
/// by its own name, which typing looks for.
pub(super) fn keys_of<'a>(items: impl Iterator<Item = &'a BinItem>) -> Vec<Entry> {
    // Only a key's two names are ever read.
    let blank = Entry::new("", EntryKind::File, 0, None, 0);
    items
        .map(|item| {
            let mut key = blank.clone();
            key.name = Arc::clone(&item.now);
            key.shown = Some(Arc::clone(&item.name));
            key
        })
        .collect()
}

/// The rectangle (#812, #1362), told where the page's list lies.
impl MarqueeList for RecycleBin {
    type Row = Arc<str>;

    fn marquee(&self) -> Option<&Marquee<Arc<str>>> {
        self.marquee.as_ref()
    }

    fn marquee_mut(&mut self) -> &mut Option<Marquee<Arc<str>>> {
        &mut self.marquee
    }

    fn list_bounds(&self) -> &ListBounds {
        &self.list_bounds
    }

    fn ground(&self) -> Ground {
        let bounds = self.list_bounds.get();
        Ground {
            bounds,
            // Under the list's top padding.
            rows: bounds.origin + point(px(0.), theme::s_4()),
            scroll: self.scroll.0.borrow().base_handle.clone(),
            strip: px(0.),
            sideways: false,
        }
    }

    fn select_in_area(&mut self, area: Bounds<Pixels>, base: Vec<Arc<str>>, toggle: bool) {
        let keys = self.keys();
        let line = self.line_h();
        let hits = if self.view == ViewMode::Icons {
            let (across, left, gap) = self.grid;
            let width = self.tile().w;
            let tiles = Tiles {
                across,
                left,
                width,
                gap,
                line,
            };
            tiles.hits(area, keys.len())
        } else {
            let lines = lines_between(area.top(), area.bottom(), line);
            (lines.start..lines.end.min(keys.len())).collect()
        };
        let (selection, cursor) = (&mut self.selection, &mut self.cursor);
        select_hits(selection, &keys, cursor, &hits, base, toggle);
    }

    fn drew_from_row(&mut self) {
        self.after_marquee = true;
        self.on_release = None;
    }

    fn takes_finger(&self, _: Point<Pixels>, axis: Axis, cx: &Context<Self>) -> bool {
        // The list scrolls up and down only, once it is longer than what shows.
        let most = self.scroll.0.borrow().base_handle.max_offset().y;
        let scrolls = axis == Axis::Vertical && most > px(0.5);
        !scrolls && self.ask.is_none() && !self.menu_open(cx)
    }
}

/// Typing goes to the item that had the name when it was deleted, among the rows that show.
impl TypedList for RecycleBin {
    fn typing(&self) -> &ListTyping {
        &self.typing
    }

    fn typing_mut(&mut self) -> &mut ListTyping {
        &mut self.typing
    }

    fn keyboard(&self) -> &FocusHandle {
        &self.focus
    }

    fn takes_typing(&self) -> bool {
        self.row_count() > 0 && self.ask.is_none()
    }

    fn typed_among(&mut self) -> Option<(Arc<Vec<Entry>>, Option<usize>)> {
        Some((self.keys(), self.cursor))
    }

    fn go_to_typed(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.land(ix, Landing::Select);
        self.scroll_to_row(ix);
        cx.notify();
    }

    fn select_with_space(&mut self, cx: &mut Context<Self>) {
        if self.takes_typing() {
            self.go_to_typed(self.cursor.unwrap_or(0), cx);
        }
    }

    fn beep(&self) {
        self.shell.beep();
    }
}

impl RecycleBin {
    /// The rows as the selection knows them ([`keys_of`]). Made when first asked for after the
    /// rows changed, not for every batch of a listing.
    pub(super) fn keys(&mut self) -> Arc<Vec<Entry>> {
        if let Some(keys) = &self.keys {
            return Arc::clone(keys);
        }
        let shown = self.shown_items().filter_map(|ix| self.items.get(ix));
        let keys = Arc::new(keys_of(shown));
        self.keys = Some(Arc::clone(&keys));
        keys
    }

    /// Whether something is selected, or the cursor is on an item: both go along with the items
    /// when the rows change.
    pub(super) fn selects(&self) -> bool {
        !self.selection.is_empty() || self.selection.cursor_name().is_some()
    }

    /// The rows are other ones now, with these `keys` if they were made already. What isn't among
    /// them leaves the selection, so Restore and Delete only ever act on rows that show, and the
    /// cursor goes along with its item.
    pub(super) fn rows_changed(&mut self, keys: Option<Arc<Vec<Entry>>>) {
        self.keys = keys;
        self.shown_size.set(None);
        if !self.selects() {
            self.cursor = None;
            return;
        }
        let keys = self.keys();
        self.selection.retain_visible(&keys);
        self.cursor = self.selection.cursor_index(&keys, self.cursor);
    }

    /// Nothing is selected, and the cursor is on no row.
    pub(super) fn unselect(&mut self) {
        self.selection = Selection::default();
        self.cursor = None;
    }

    /// Selects only the item at `row`, with the cursor on it.
    pub(super) fn select_row(&mut self, row: usize) {
        let keys = self.keys();
        self.selection.select_only(&keys, row);
        self.cursor = Some(row);
    }

    /// A key took the cursor to `row`.
    pub(super) fn land(&mut self, row: usize, landing: Landing) {
        let keys = self.keys();
        match landing {
            Landing::Select => self.selection.select_only(&keys, row),
            Landing::Extend => self.selection.extend_to(&keys, row, false),
            Landing::Cursor => self.selection.move_cursor(&keys, row),
        }
        self.cursor = Some(row);
    }

    /// Ctrl+A: every item shown.
    pub(super) fn select_all(&mut self, cx: &mut Context<Self>) {
        let keys = self.keys();
        self.selection.select_all(&keys);
        cx.notify();
    }

    /// "Invert selection": of the items shown, those that weren't selected.
    pub(super) fn invert_selection(&mut self, cx: &mut Context<Self>) {
        let keys = self.keys();
        self.selection.invert(&keys);
        cx.notify();
    }

    /// Ctrl+Space: the cursor's item joins the selection or leaves it.
    pub(super) fn toggle_cursor(&mut self, cx: &mut Context<Self>) {
        if let Some(row) = self.cursor {
            let keys = self.keys();
            self.selection.toggle(&keys, row);
            cx.notify();
        }
    }

    /// The items selected, in the list's order.
    pub(super) fn chosen(&self) -> Vec<RecycledItem> {
        if self.selection.is_empty() {
            return Vec::new();
        }
        self.shown_items()
            .filter_map(|ix| self.items.get(ix))
            .filter(|item| self.selection.contains(&item.now))
            .map(BinItem::whole)
            .collect()
    }

    /// How large the items selected are together. Worked out once for a selection: the status
    /// asks at every frame.
    pub(super) fn chosen_size(&self) -> u64 {
        let of = (self.selection.revision(), self.revision);
        if let Some((known, size)) = self.chosen_size.get()
            && known == of
        {
            return size;
        }
        let size = if self.selection.len() == self.row_count() {
            self.shown_size()
        } else {
            self.chosen_from_cursor().map(|item| item.size).sum()
        };
        self.chosen_size.set(Some((of, size)));
        size
    }

    /// The items selected, looked for from the cursor on in both directions until all are found:
    /// they are mostly around it, and a big bin is long.
    fn chosen_from_cursor(&self) -> impl Iterator<Item = &BinItem> {
        let at = self.cursor.unwrap_or(0);
        (0..self.row_count())
            .flat_map(move |step| [at.checked_add(step), at.checked_sub(step + 1)])
            .filter_map(|row| self.at_row(row?))
            .filter(|item| self.selection.contains(&item.now))
            .take(self.selection.len())
    }

    /// How large the items shown are together. Added up once for the rows there are.
    pub(super) fn shown_size(&self) -> u64 {
        self.shown_size.get().unwrap_or_else(|| {
            let size = self.shown_items().map(|ix| self.items[ix].size).sum();
            self.shown_size.set(Some(size));
            size
        })
    }

    /// What a drag that starts on the item at `now` in the bin carries: the selection if the item
    /// is in it, else the item alone, as in the file list.
    pub(crate) fn drag_items(&self, now: &str) -> Vec<RecycledItem> {
        if self.selection.contains(now) {
            self.chosen()
        } else {
            let item = self.items.iter().find(|item| &*item.now == now);
            item.map(BinItem::whole).into_iter().collect()
        }
    }

    /// A left press on the item `now`, last drawn at `row`: selects as in a folder. On the blank
    /// space of a row that isn't selected, or with a finger that swiped anywhere on one, it may
    /// draw a rectangle (#917, #1362, #2409); let go there, it is a click.
    pub(super) fn row_press(
        &mut self,
        now: &Arc<str>,
        row: usize,
        event: &MouseDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.row_pressed = true;
        self.after_marquee = false;
        self.on_release = None;
        self.hover_pick.clear();
        if self.ask.is_some() {
            return;
        }
        let keys = self.keys();
        let Some(row) = position(&keys, now, Some(row)) else {
            return;
        };
        let m = event.modifiers;
        // Decided before the press changes the selection, which a rectangle with Ctrl keeps.
        let blank = !self.selection.contains(now)
            && !is_double_click(event.click_count)
            && (crate::touch_hold::swiped(cx) || self.press_on_blank(row, event.position, window));
        let base = blank.then(|| self.marquee_base(m.control));
        self.on_release = press_selection(&mut self.selection, &keys, row, m, event.click_count)
            .map(|then| (Arc::clone(now), then));
        self.cursor = Some(row);
        if let Some(base) = base {
            self.start_marquee(event.position, base, m.control, Some(Arc::clone(now)));
        }
        self.notice = None;
        cx.notify();
    }

    /// The press on the item `now`, last drawn at `row`, was let go without a drag; or a screen
    /// reader clicked it, which no press comes before.
    pub(super) fn row_released(
        &mut self,
        now: &Arc<str>,
        row: usize,
        event: &ClickEvent,
        cx: &mut Context<Self>,
    ) {
        let pressed = matches!(event, ClickEvent::Mouse(_));
        if pressed && std::mem::take(&mut self.after_marquee) {
            return;
        }
        let keys = self.keys();
        let Some(row) = position(&keys, now, Some(row)) else {
            return;
        };
        if !pressed {
            self.select_row(row);
            self.notice = None;
        } else if let Some((_, then)) = self.on_release.take().filter(|(on, _)| on == now) {
            release_selection(&mut self.selection, &keys, row, then, event.click_count());
        }
        cx.notify();
    }

    /// The selection a rectangle starts from: the one before it with Ctrl, nothing without.
    pub(super) fn marquee_base(&self, keep: bool) -> Vec<Arc<str>> {
        if keep {
            self.selection.names().cloned().collect()
        } else {
            Vec::new()
        }
    }

    /// A right press on the item `now`, last drawn at `row`: what its menu is for is selected now,
    /// and the menu opens on the release, as in a folder.
    pub(super) fn row_right_press(
        &mut self,
        now: &str,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // This press decides what the menu is for; a pending point-to-select must not (#935).
        self.hover_pick.clear();
        if self.ask.is_some() {
            return;
        }
        let keys = self.keys();
        if let Some(row) = position(&keys, now, Some(row)) {
            window.focus(&self.focus, cx);
            self.select_for_menu(row);
            self.right_pressed = true;
            self.notice = None;
            cx.notify();
        }
    }

    /// The right button was let go over the list at `at`: the menu, if an item was pressed.
    pub(super) fn right_released(
        &mut self,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if std::mem::take(&mut self.right_pressed) {
            self.open_menu(at, false, window, cx);
        }
    }

    /// The menu opens on the item at `row`: one that isn't selected is then the only one, as in a
    /// folder.
    pub(super) fn select_for_menu(&mut self, row: usize) {
        let keys = self.keys();
        let selected = |key: &Entry| self.selection.contains(&key.name);
        if keys.get(row).is_some_and(selected) {
            self.selection.move_cursor(&keys, row);
            self.cursor = Some(row);
        } else {
            self.select_row(row);
        }
    }

    /// The row the keyboard's menu is for: the cursor's, or the first one selected.
    pub(super) fn menu_target(&mut self) -> Option<usize> {
        if self.cursor.is_some() || self.selection.is_empty() {
            return self.cursor;
        }
        let keys = self.keys();
        keys.iter()
            .position(|key| self.selection.contains(&key.name))
    }
}
