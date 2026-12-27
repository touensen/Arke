// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The list of tags in the corner of the pane: always the same list, in the user's own order.
//!
//! - A small pile of bookmarks at the right end of the status row, and there without the row too
//!   (`explorer/status_chip.rs`); resting on it opens the list
//!   above it, and it goes again shortly after the pointer left both. A click or F6 opens it to
//!   stay, with the keyboard in its box, until Esc or a click elsewhere.
//! - The pointer on a tag lights what has it, a click pins it, a double click takes it along to
//!   stick on item after item (`tagging/sticking.rs`).
//! - The box finds a tag, or makes one: what no tag is called is offered in the row below, in a
//!   color of its own.
//! - A right click, "..." or F2 on a tag shows its name, color and Delete in the list's place.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use arke_core::tags::{Tag, TagColor, TagId, next_color};
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, DragMoveEvent, Entity, ExternalPaths, FocusHandle,
    Focusable as _, KeyBinding, MouseButton, MouseDownEvent, Pixels, Point, Render, ScrollHandle,
    SharedString, Stateful, StyleRefinement, Subscription, Task, Window, actions, anchored,
    deferred, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::super::dnd::{Added, DropPlace, TakesDrops as _};
use super::super::drop_policy::Target;
use super::super::ops::UndoHistory;
use super::super::view::tag_marks::tag_mark;
use super::colors::{OnPick, Pick, color_row};
use super::{Explorer, names_of};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{Button, ButtonVariant, IconButton, IconButtonSize, MenuRow};
use crate::explorer::DraggedFiles;
use crate::key_reorder::{self, KeyMove, MoveEarlier, MoveFirst, MoveLast, MoveLater};
use crate::keynav::KeyStop as _;
use crate::motion::Leaving;
use crate::settings::SettingsStore;
use crate::tags::{TagStore, TagUndo};
use crate::text_input::{InputEvent, TextInput};
use crate::theme::{self, UiFont as _};

actions!(
    tag_list,
    [
        /// Up: the row before.
        TagUp,
        /// Down: the row after.
        TagDown,
        /// F2: the tag's name and color.
        TagEdit,
        /// Tab: the next of the list's controls.
        TagNext,
        /// Shift+Tab: the one before.
        TagPrev,
        /// Escape on a control of the list: back to the list, or out of it.
        TagLeave
    ]
);

const CONTEXT: &str = "TagList";

pub(in crate::explorer) fn bind_keys(cx: &mut App) {
    let list = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", TagUp, list),
        KeyBinding::new("down", TagDown, list),
        KeyBinding::new("f2", TagEdit, list),
        KeyBinding::new("tab", TagNext, list),
        KeyBinding::new("shift-tab", TagPrev, list),
        KeyBinding::new("escape", TagLeave, list),
    ]);
    key_reorder::bind_keys(cx, CONTEXT, key_reorder::Layout::Column);
}

/// How long the pointer rests on the pile before the list opens, and is off both before it goes.
const OPENS: Duration = Duration::from_millis(150);
const CLOSES: Duration = Duration::from_millis(300);

/// How many bookmarks the pile is drawn with.
const PILE: usize = 3;

/// Rows shown at once; the half one says there is more.
const ROWS: f32 = 8.5;

fn width() -> Pixels {
    theme::width_for_text(236.)
}

/// Why the list is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Open {
    /// For as long as the pointer is on it.
    Hovered,
    /// Until it is closed: the keyboard is in it.
    Held,
}

/// How much shows of the list while a tag dragged out of it is away from it: it is where the tag
/// came from, and what lies under it can be reached.
const ASIDE: f32 = 0.25;

/// The tag whose name and color the list shows in its place.
struct Edit {
    tag: TagId,
    name: Entity<TextInput>,
    _heard: Subscription,
    /// The name typed is another tag's.
    taken: bool,
}

/// Where the pointer is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::explorer) enum Part {
    Pile,
    List,
}

/// The list of tags, and the box in it.
#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "where the pointer is and what is shown, each on its own; not a state machine"
)]
pub(super) struct TagList {
    open: Option<Open>,
    /// A tag was dragged out of it and is still held: it is drawn faintly ([`ASIDE`]) and takes
    /// nothing.
    aside: bool,
    closing: Option<Leaving<()>>,
    on_pile: bool,
    on_list: bool,
    /// Opens it, or closes it.
    timer: Option<Task<()>>,
    find: Option<(Entity<TextInput>, Subscription)>,
    /// All of the list, for Tab.
    scope: Option<FocusHandle>,
    colors: Option<FocusHandle>,
    /// The row the keyboard is on, once an arrow key was pressed.
    at: Option<usize>,
    /// The color picked for the tag about to be made, and whether the strip of hues is shown.
    color: Option<TagColor>,
    hues: bool,
    edit: Option<Edit>,
    scroll: ScrollHandle,
    bar: crate::scrollbar::ScrollbarDrag,
    counts: RefCell<Counts>,
    /// What screen readers were told last, and how often they were told anything.
    said: (usize, Option<String>),
}

/// A state of the list of tagged items, and a folder of it (all of it, if none).
type Place = (u64, Option<String>);

/// How many items have which tags, counted anew only when something changed.
#[derive(Default)]
struct Counts {
    /// Each tag, below the folder shown.
    here: Option<(Place, Rc<HashMap<TagId, usize>>)>,
    /// Each tag, everywhere.
    all: Option<(Place, Rc<HashMap<TagId, usize>>)>,
    /// Any of those pinned, below the folder shown.
    pinned: Option<((Place, Vec<TagId>), usize)>,
}

/// What `kept` holds if it is of `of`, else what `count` finds, which is kept.
fn counted<K: PartialEq, T: Clone>(
    kept: &mut Option<(K, T)>,
    of: K,
    count: impl FnOnce(&K) -> T,
) -> T {
    if let Some((was, found)) = kept
        && *was == of
    {
        return found.clone();
    }
    let found = count(&of);
    *kept = Some((of, found.clone()));
    found
}

/// A row of the list.
enum Row {
    Tag(Tag),
    /// Makes a tag called this.
    Make(String),
}

impl TagList {
    fn typed(&self, cx: &App) -> String {
        self.find
            .as_ref()
            .map_or_else(String::new, |(find, _)| find.read(cx).query_text())
    }

    fn rows(&self, cx: &App) -> Vec<Row> {
        let (tags, make) = crate::tags::find(&self.typed(cx), cx);
        tags.into_iter()
            .map(Row::Tag)
            .chain(make.map(Row::Make))
            .collect()
    }

    /// The row Enter takes: the one the arrows are on, else with something typed the tag called
    /// just that, or the row that makes it.
    fn current(&self, rows: &[Row], cx: &App) -> Option<usize> {
        if let Some(at) = self.at {
            return (!rows.is_empty()).then(|| at.min(rows.len() - 1));
        }
        let typed = arke_core::tags::clean_name(&self.typed(cx));
        if typed.is_empty() {
            return None;
        }
        rows.iter().position(|row| match row {
            Row::Tag(tag) => arke_core::tags::same_name(&tag.name, &typed),
            Row::Make(_) => true,
        })
    }

    fn say(&mut self, text: String) {
        self.said = (self.said.0 + 1, Some(text));
    }

    /// The input typed into: a tag's name, or the box.
    fn input(&self) -> Option<&Entity<TextInput>> {
        match &self.edit {
            Some(edit) => Some(&edit.name),
            None => self.find.as_ref().map(|(find, _)| find),
        }
    }
}

impl Explorer {
    /// The tag list has the keyboard (F6).
    pub(crate) fn tag_list_held(&self, window: &Window, cx: &App) -> bool {
        let list = &self.tagging.list;
        list.open.is_some()
            && (list
                .input()
                .is_some_and(|input| input.focus_handle(cx).is_focused(window))
                || list
                    .scope
                    .as_ref()
                    .is_some_and(|scope| scope.contains_focused(window, cx)))
    }

    /// Whether the corner with the pile is drawn.
    pub(crate) fn tag_corner_shown(&self, cx: &App) -> bool {
        self.failed.is_none() && crate::tags::on(cx)
    }

    /// Before each render: the list goes once the keyboard went elsewhere or its corner is gone.
    pub(super) fn sync_tag_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.tagging.list.open else {
            return;
        };
        let held = self.tag_list_held(window, cx);
        if !self.tag_corner_shown(cx) || (open == Open::Held && !held) {
            self.close_tag_list(window, cx);
            return;
        }
        if held {
            self.tagging.list.open = Some(Open::Held);
        }
        // The tag shown may be gone (deleted in another window, undone).
        let known = crate::tags::tags(cx);
        let list = &mut self.tagging.list;
        if list
            .edit
            .as_ref()
            .is_some_and(|edit| !known.iter().any(|tag| tag.id == edit.tag))
        {
            list.edit = None;
        }
        // A click on the list's own surface leaves the keyboard in the box.
        if list.scope.as_ref().is_some_and(|s| s.is_focused(window))
            && let Some(input) = list.input()
        {
            let input = input.focus_handle(cx);
            window.focus(&input, cx);
        }
    }

    /// The box, made when the list is first opened.
    fn tag_box(&mut self, window: &Window, cx: &mut Context<Self>) -> Entity<TextInput> {
        if let Some((find, _)) = &self.tagging.list.find {
            return find.clone();
        }
        let find = cx.new(|cx| TextInput::new(t!("tag.find"), cx).key_stop());
        let heard =
            cx.subscribe_in(
                &find,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Changed => {
                        let list = &mut this.tagging.list;
                        list.at = None;
                        list.scroll.scroll_to_item(0);
                        this.tagging.over = None;
                        this.say_tag_row(cx);
                        cx.notify();
                    }
                    InputEvent::Confirm => this.take_tag_row(None, window, cx),
                    InputEvent::Cancel => this.leave_tag_list(window, cx),
                },
            );
        let list = &mut self.tagging.list;
        list.scope = Some(cx.focus_handle());
        list.colors = Some(cx.focus_handle());
        list.find = Some((find.clone(), heard));
        find
    }

    fn open_tag_list(&mut self, open: Open, window: &mut Window, cx: &mut Context<Self>) {
        let find = self.tag_box(window, cx);
        let list = &mut self.tagging.list;
        list.timer = None;
        list.closing = None;
        list.aside = false;
        if list.open.is_none() {
            list.at = None;
            list.hues = false;
        }
        list.open = Some(open);
        if open == Open::Held {
            let find = find.focus_handle(cx);
            window.focus(&find, cx);
        }
        cx.notify();
    }

    /// F6, or a click on the pile: the list opens with the keyboard in it.
    pub(crate) fn hold_tag_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_tag_list(Open::Held, window, cx);
    }

    /// Closes the list; the keyboard goes back to the files if it was in it. `false` when it
    /// wasn't open.
    pub(super) fn close_tag_list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let held = self.tag_list_held(window, cx);
        let list = &mut self.tagging.list;
        list.timer = None;
        if list.open.take().is_none() {
            return false;
        }
        list.on_list = false;
        list.edit = None;
        list.at = None;
        list.color = None;
        if let Some((find, _)) = &list.find {
            find.update(cx, |find, cx| find.set_text("", cx));
        }
        self.tagging.over = None;
        Leaving::start(self, (), |this| &mut this.tagging.list.closing, cx);
        if held {
            window.focus(&self.list_focus, cx);
        }
        cx.notify();
        true
    }

    /// Esc: what was typed goes first, then the list.
    fn leave_tag_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tagging.list.edit.is_some() {
            self.stop_tag_edit(window, cx);
            return;
        }
        let typed = !self.tagging.list.typed(cx).is_empty();
        if typed && let Some((find, _)) = &self.tagging.list.find {
            find.update(cx, |find, cx| find.set_text("", cx));
            self.tagging.list.at = None;
            cx.notify();
            return;
        }
        self.close_tag_list(window, cx);
    }

    /// The pointer came onto the pile or the list, or left it.
    pub(in crate::explorer) fn tag_corner_hovered(
        &mut self,
        part: Part,
        on: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let list = &mut self.tagging.list;
        match part {
            Part::Pile => list.on_pile = on,
            Part::List => list.on_list = on,
        }
        let on = list.on_pile || list.on_list;
        let wait = match list.open {
            None if on => OPENS,
            Some(Open::Hovered) if !on => CLOSES,
            _ => {
                list.timer = None;
                return;
            }
        };
        if list.timer.is_some() {
            return;
        }
        list.timer = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.tagging.list.timer = None;
                if on {
                    this.open_tag_list(Open::Hovered, window, cx);
                } else {
                    this.close_tag_list(window, cx);
                }
            });
        }));
    }

    /// Up and Down.
    fn step_tag_row(&mut self, forward: bool, cx: &mut Context<Self>) {
        let list = &mut self.tagging.list;
        if list.edit.is_some() {
            cx.propagate();
            return;
        }
        let rows = list.rows(cx);
        if rows.is_empty() {
            return;
        }
        let at = match (list.current(&rows, cx), forward) {
            (None, true) => 0,
            (None, false) => rows.len() - 1,
            (Some(at), true) => (at + 1) % rows.len(),
            (Some(at), false) => (at + rows.len() - 1) % rows.len(),
        };
        list.at = Some(at);
        list.scroll.scroll_to_item(at);
        // As under the pointer: what has the tag is lit.
        self.tagging.over = match &rows[at] {
            Row::Tag(tag) => Some(tag.id),
            Row::Make(_) => None,
        };
        self.say_tag_row(cx);
        cx.notify();
    }

    /// Tells screen readers the row the keyboard is on: the box keeps the focus.
    fn say_tag_row(&mut self, cx: &App) {
        if !crate::a11y::active() {
            return;
        }
        let list = &self.tagging.list;
        let rows = list.rows(cx);
        let Some(row) = list.current(&rows, cx).and_then(|at| rows.get(at)) else {
            return;
        };
        let text = match row {
            Row::Tag(tag) => {
                let mut text = self.tag_row_label(tag, cx);
                if self.tagging.pinned.contains(&tag.id) {
                    text.push_str(", ");
                    text.push_str(&t!("tag.pinned"));
                }
                text
            }
            Row::Make(name) => t!("tag.make", name = name).into_owned(),
        };
        self.tagging.list.say(text);
    }

    /// How many items below the folder shown have a tag that is pinned; anywhere, where no folder
    /// is.
    fn pinned_count(&self, cx: &App) -> usize {
        let Some(store) = TagStore::try_global(cx) else {
            return 0;
        };
        let items = store.read(cx).items();
        let of = (
            (items.revision(), self.tag_folder()),
            self.tagging.pinned.clone(),
        );
        let kept = &mut self.tagging.list.counts.borrow_mut().pinned;
        counted(kept, of, |((_, folder), ids)| match folder {
            Some(folder) => items.count_in(folder, ids),
            None => items.with_any(ids, None).len(),
        })
    }

    /// "Work, 12 items".
    fn tag_row_label(&self, tag: &Tag, cx: &App) -> String {
        let count = self.tag_counts(cx).get(&tag.id).copied().unwrap_or(0);
        format!("{}, {}", tag.name, tn!("info.items", count))
    }

    /// Enter, or a click on row `at`: the tag is pinned or let go of, or made.
    fn take_tag_row(&mut self, at: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let list = &self.tagging.list;
        let rows = list.rows(cx);
        let Some(row) = at.or_else(|| list.current(&rows, cx)) else {
            return;
        };
        match rows.into_iter().nth(row) {
            Some(Row::Tag(tag)) => {
                self.pin_tag(tag.id, cx);
                if self.tagging.pinned.contains(&tag.id) {
                    // What is highlighted now: with several pinned, what has any of them.
                    let matches = tn!("tag.matches", self.pinned_count(cx));
                    let text = format!("{}, {}, {matches}", tag.name, t!("tag.pinned"));
                    self.tagging.list.say(text);
                } else {
                    self.say_tag_row(cx);
                }
            }
            Some(Row::Make(name)) => {
                let color = self.tagging.list.color.take();
                let store = TagStore::global(cx);
                store.update(cx, |store, cx| store.make_tag(&name, color, cx));
                let list = &mut self.tagging.list;
                list.hues = false;
                list.say(t!("tag.made", name = name).into_owned());
                if let Some((find, _)) = &list.find {
                    find.update(cx, |find, cx| find.set_text("", cx));
                }
                // The new one is the last: in sight.
                list.at = None;
                list.scroll.scroll_to_bottom();
                self.refocus_tag_list(window, cx);
            }
            None => {}
        }
        cx.notify();
    }

    /// After a click on one of its controls the keyboard stays in the list's text field, if it
    /// was in the list.
    fn refocus_tag_list(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tag_list_held(window, cx)
            && let Some(input) = self.tagging.list.input()
        {
            let input = input.focus_handle(cx);
            window.focus(&input, cx);
        }
    }

    /// Shift+Alt with the arrows: the tag the keyboard is on moves in the list.
    fn move_tag_row(&mut self, to: KeyMove, cx: &mut Context<Self>) {
        let list = &self.tagging.list;
        if list.edit.is_some() || !list.typed(cx).is_empty() {
            return;
        }
        let rows = list.rows(cx);
        let Some(at) = list.current(&rows, cx) else {
            return;
        };
        let (Some(Row::Tag(tag)), Some(to)) =
            (rows.get(at), key_reorder::target(at, rows.len(), to))
        else {
            return;
        };
        let id = tag.id;
        TagStore::global(cx).update(cx, |_, cx| TagStore::move_tag(id, to, cx));
        let list = &mut self.tagging.list;
        list.at = Some(to);
        list.scroll.scroll_to_item(to);
        list.say(key_reorder::position_text(to, rows.len()));
        cx.notify();
    }

    /// Shows the name and color of `tag` in the list's place.
    fn edit_tag(&mut self, tag: TagId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(known) = crate::tags::tags(cx).into_iter().find(|t| t.id == tag) else {
            return;
        };
        self.open_tag_list(Open::Held, window, cx);
        let name = cx.new(|cx| {
            let mut input = TextInput::new(t!("tag.name"), cx).key_stop();
            input.set_text(known.name.clone(), cx);
            input.select_all_text(cx);
            input
        });
        let heard =
            cx.subscribe_in(
                &name,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Changed => {
                        if let Some(edit) = &mut this.tagging.list.edit {
                            edit.taken = false;
                        }
                        cx.notify();
                    }
                    InputEvent::Confirm => {
                        if this.name_tag(None, cx) {
                            this.stop_tag_edit(window, cx);
                        }
                    }
                    InputEvent::Cancel => this.stop_tag_edit(window, cx),
                },
            );
        let focus = name.focus_handle(cx);
        let list = &mut self.tagging.list;
        list.hues = matches!(known.color, TagColor::Custom(_));
        list.edit = Some(Edit {
            tag,
            name,
            _heard: heard,
            taken: false,
        });
        self.tagging.over = None;
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Gives the tag shown the name typed, and `color` if one was picked. `false` when another
    /// tag has the name: the list says so.
    fn name_tag(&mut self, color: Option<TagColor>, cx: &mut Context<Self>) -> bool {
        let Some(edit) = &self.tagging.list.edit else {
            return true;
        };
        let id = edit.tag;
        let typed = edit.name.read(cx).text().to_owned();
        let Some(tag) = crate::tags::tags(cx).into_iter().find(|t| t.id == id) else {
            return true;
        };
        let store = TagStore::global(cx);
        let color = color.unwrap_or(tag.color);
        // Nothing left of the name: it keeps the one it had.
        let name = if arke_core::tags::clean_name(&typed).is_empty() {
            tag.name.clone()
        } else {
            typed
        };
        let done = store.update(cx, |store, cx| store.change_tag(id, &name, color, cx));
        if !done {
            // The color at least is changed.
            store.update(cx, |store, cx| {
                store.change_tag(id, &tag.name, color, cx);
            });
            if let Some(edit) = &mut self.tagging.list.edit {
                edit.taken = true;
            }
            self.tagging
                .list
                .say(t!("tag.taken", name = name).into_owned());
        }
        cx.notify();
        done
    }

    /// Back to the list.
    fn stop_tag_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tagging.list.edit = None;
        self.tagging.list.hues = false;
        if let Some((find, _)) = &self.tagging.list.find {
            let find = find.focus_handle(cx);
            window.focus(&find, cx);
        }
        cx.notify();
    }

    /// Deletes the tag shown, off everything that has it; the notice offers it back.
    fn delete_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.tagging.list.edit else {
            return;
        };
        let id = edit.tag;
        let name = names_of(crate::tags::tags(cx).iter().filter(|tag| tag.id == id));
        self.stop_tag_edit(window, cx);
        let undo = TagStore::global(cx).update(cx, |store, cx| store.remove_tag(id, cx));
        if let Some(undo) = undo {
            self.tags_changed(t!("tag.deleted", name = name).into_owned(), undo, cx);
        }
    }

    /// Records a change of tags for Undo, and says so with Undo beside it.
    pub(in crate::explorer) fn tags_changed(
        &mut self,
        text: String,
        undo: TagUndo,
        cx: &mut Context<Self>,
    ) {
        let id = UndoHistory::push_tags(cx, undo, true);
        self.notice.undo = Some((text.clone(), id));
        self.notice.text = Some(text);
        cx.notify();
    }

    /// How many items below the folder shown have each tag; everywhere, where no folder is.
    fn tag_counts(&self, cx: &App) -> Rc<HashMap<TagId, usize>> {
        let Some(store) = TagStore::try_global(cx) else {
            return Rc::default();
        };
        let items = store.read(cx).items();
        let kept = &mut self.tagging.list.counts.borrow_mut().here;
        counted(
            kept,
            (items.revision(), self.tag_folder()),
            |(_, folder)| {
                Rc::new(match folder {
                    Some(folder) => items.totals_in(folder),
                    None => items.totals(),
                })
            },
        )
    }

    /// How many items have `tag`, wherever they are.
    fn tagged_anywhere(&self, tag: TagId, cx: &App) -> usize {
        let Some(store) = TagStore::try_global(cx) else {
            return 0;
        };
        let items = store.read(cx).items();
        let kept = &mut self.tagging.list.counts.borrow_mut().all;
        let totals = counted(kept, (items.revision(), None), |_| Rc::new(items.totals()));
        totals.get(&tag).copied().unwrap_or(0)
    }

    /// The folder what is counted is in, as the list of tagged items keys it; `None` for
    /// everything (This PC, a search of all of it).
    pub(super) fn tag_folder(&self) -> Option<String> {
        if self.search.global {
            return None;
        }
        self.current_path().map(arke_core::path::key)
    }

    /// Whether the corner has more to show than its pile.
    pub(in crate::explorer) fn tags_pinned(&self) -> bool {
        !self.tagging.pinned.is_empty()
    }

    /// The right end of the status row: what is pinned, and the pile the list opens from.
    pub(in crate::explorer) fn render_tag_corner(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.tag_corner_shown(cx) {
            return None;
        }
        let tags = crate::tags::tags(cx);
        let said = self.tagging.list.said.clone();
        let beside = match super::carried(cx) {
            Some(tag) => Some(Self::render_sticking(&tag, cx)),
            None => self.render_pinned_tags(&tags, cx),
        };
        Some(
            div()
                .id("tag-corner")
                .a11y_announce_each(said.0, || said.1)
                .flex_none()
                .ml_auto()
                .flex()
                .items_center()
                .gap(theme::s_8())
                .children(beside)
                .child(self.render_tag_pile(&tags, window, cx))
                .into_any_element(),
        )
    }

    /// "List all 12" and "Work ×", while tags are pinned.
    fn render_pinned_tags(&self, tags: &[Tag], cx: &mut Context<Self>) -> Option<AnyElement> {
        let pinned: Vec<&Tag> = self
            .tagging
            .pinned
            .iter()
            .filter_map(|id| tags.iter().find(|tag| tag.id == *id))
            .collect();
        let first = pinned.first()?;
        let count = self.pinned_count(cx);
        let label = if pinned.len() == 1 {
            first.name.clone()
        } else {
            tn!("tag.several", pinned.len()).into_owned()
        };
        let color = first.color;
        let all = Button::new("tag-list-all", tn!("tag.list_all", count))
            .variant(ButtonVariant::Subtle)
            .disabled(count == 0)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.list_pinned(window, cx);
            }));
        let unpin = div()
            .id("tag-unpin")
            .debug_selector(|| "tag-unpin".to_owned())
            .a11y_button(t!("tag.unpin", tag = label))
            .flex()
            .items_center()
            .gap(theme::s_4())
            .h(theme::s_20())
            .px(theme::s_6())
            .rounded(theme::r_4())
            .bg(theme::tag_wash(color))
            .text_color(theme::text())
            .cursor_pointer()
            .hover(|s| s.opacity(0.8))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.unpin_tags(cx);
            }))
            .child(
                div()
                    .max_w(theme::width_for_text(120.))
                    .truncate()
                    .child(label),
            )
            .child(
                svg()
                    .path(Icon::Close.path())
                    .size(theme::icon_sm())
                    .flex_none()
                    .text_color(theme::text_muted()),
            );
        Some(
            div()
                .flex()
                .items_center()
                .gap(theme::s_4())
                .child(all)
                .child(unpin)
                .into_any_element(),
        )
    }

    /// Lists everything that has a tag pinned: the search box asks for them, below the folder
    /// shown and in it. Clearing the box goes back, with the tags still pinned.
    fn list_pinned(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tags = crate::tags::tags(cx);
        let names = self.tagging.pinned.iter().filter_map(|id| {
            let tag = tags.iter().find(|tag| tag.id == *id)?;
            Some(tag.name.as_str())
        });
        let query = arke_core::index_query::tag_term(&t!("tag.word"), names);
        self.search_below(query, window, cx);
    }

    /// The pile of bookmarks, and the list above it while it is open.
    fn render_tag_pile(&self, tags: &[Tag], window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let open = self.tagging.list.open.is_some();
        let mark = theme::scaled_px(8.);
        let marks = tags.iter().take(PILE).enumerate().map(|(nth, tag)| {
            tag_mark(tag.color, mark).when(nth > 0, |s| s.ml(-theme::scaled_px(3.)))
        });
        let pile = div()
            .id("tag-pile")
            .debug_selector(|| "tag-pile".to_owned())
            .a11y_button(t!("tag.list"))
            .a11y_open_close(open, cx.entity().downgrade(), |this, window, cx| {
                if !this.close_tag_list(window, cx) {
                    this.hold_tag_list(window, cx);
                }
            })
            .h(theme::s_20())
            .min_w(theme::s_24())
            .px(theme::s_4())
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::r_4())
            .cursor_pointer()
            .when(open, |d| d.bg(theme::wash_strong()))
            .when(!open, |d| d.hover(|s| s.bg(theme::wash())))
            .map(|d| {
                if tags.is_empty() {
                    d.child(
                        svg()
                            .path(Icon::Tag.path())
                            .size(theme::icon())
                            .text_color(theme::text_subtle()),
                    )
                } else {
                    d.children(marks)
                }
            })
            .on_hover(cx.listener(|this, on: &bool, window, cx| {
                this.tag_corner_hovered(Part::Pile, *on, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    // The files would take the keyboard with the press.
                    cx.stop_propagation();
                    window.prevent_default();
                    if this.tagging.list.open == Some(Open::Held) {
                        this.close_tag_list(window, cx);
                    } else {
                        this.hold_tag_list(window, cx);
                    }
                }),
            );
        let pile = Self::follow_drags(pile, Part::Pile, cx);
        let popup = if open {
            let list = crate::motion::appear(
                div().child(self.render_tag_list(tags, false, window, cx)),
                "tag-list-appear",
                0.,
                crate::motion::NUDGE,
            );
            Some(list)
        } else if self.tagging.list.aside {
            Some(self.render_tag_list(tags, true, window, cx))
        } else {
            self.tagging.list.closing.as_ref().map(|ghost| {
                crate::motion::leave(
                    div().child(self.render_tag_list(tags, false, window, cx)),
                    ghost.id("tag-list-leave"),
                    0.,
                    crate::motion::NUDGE,
                )
            })
        };
        div()
            .relative()
            .flex_none()
            .child(pile)
            .children(popup.map(|popup| {
                div().absolute().bottom(theme::s_24()).right_0().child(
                    deferred(
                        anchored()
                            .anchor(gpui::Anchor::BottomRight)
                            .snap_to_window_with_margin(theme::s_8())
                            .child(popup),
                    )
                    .with_priority(1),
                )
            }))
            .into_any_element()
    }

    /// `aside`: only to be seen, for a tag is being dragged out of it ([`TagList::aside`]).
    fn render_tag_list(
        &self,
        tags: &[Tag],
        aside: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list = &self.tagging.list;
        let editing = list
            .edit
            .as_ref()
            .and_then(|edit| Some((edit, tags.iter().find(|tag| tag.id == edit.tag)?)));
        let body = match editing {
            Some((edit, tag)) => self.render_tag_edit(edit, tag, window, cx),
            None => self.render_tag_rows(tags, aside, window, cx),
        };
        let list_box = |d: Stateful<Div>| {
            d.w(width())
                .py(theme::s_6())
                .flex()
                .flex_col()
                .rounded(theme::r_12())
                .bg(theme::overlay())
                .shadow(theme::elev_3())
                .text_size(theme::fs_14())
                .text_color(theme::text())
        };
        if aside {
            return list_box(div().id("tag-list-aside"))
                .debug_selector(|| "tag-list-aside".to_owned())
                .opacity(ASIDE)
                .child(body)
                .into_any_element();
        }
        list_box(div().id("tag-list"))
            .debug_selector(|| "tag-list".to_owned())
            .a11y(gpui::Role::Dialog, t!("tag.list"))
            .key_context(CONTEXT)
            .when_some(list.scope.as_ref(), gpui::InteractiveElement::track_focus)
            .on_action(cx.listener(|this, _: &TagUp, _, cx| this.step_tag_row(false, cx)))
            .on_action(cx.listener(|this, _: &TagDown, _, cx| this.step_tag_row(true, cx)))
            .on_action(cx.listener(|this, _: &TagEdit, window, cx| {
                let list = &this.tagging.list;
                let rows = list.rows(cx);
                if list.edit.is_none()
                    && let Some(Row::Tag(tag)) = list.current(&rows, cx).and_then(|at| rows.get(at))
                {
                    this.edit_tag(tag.id, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &TagNext, window, cx| {
                if let Some(scope) = this.tagging.list.scope.clone() {
                    crate::keynav::next_within(&scope, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &TagPrev, window, cx| {
                if let Some(scope) = this.tagging.list.scope.clone() {
                    crate::keynav::prev_within(&scope, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &TagLeave, window, cx| {
                this.leave_tag_list(window, cx);
            }))
            .on_action(cx.listener(|this, to: &MoveEarlier, _, cx| {
                this.move_tag_row(to.into(), cx);
            }))
            .on_action(cx.listener(|this, to: &MoveLater, _, cx| {
                this.move_tag_row(to.into(), cx);
            }))
            .on_action(cx.listener(|this, to: &MoveFirst, _, cx| {
                this.move_tag_row(to.into(), cx);
            }))
            .on_action(cx.listener(|this, to: &MoveLast, _, cx| {
                this.move_tag_row(to.into(), cx);
            }))
            .occlude()
            .on_hover(cx.listener(|this, on: &bool, window, cx| {
                this.tag_corner_hovered(Part::List, *on, window, cx);
            }))
            .map(|d| Self::follow_drags(d, Part::List, cx))
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                // On the pile the press closes it itself.
                if !this.tagging.list.on_pile {
                    this.close_tag_list(window, cx);
                }
            }))
            .child(body)
            .into_any_element()
    }

    fn render_tag_rows(
        &self,
        tags: &[Tag],
        aside: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list = &self.tagging.list;
        let rows = list.rows(cx);
        let current = list.current(&rows, cx);
        let counts = self.tag_counts(cx);
        let making = matches!(rows.last(), Some(Row::Make(_)));
        let count = rows.len();
        let hint = (tags.is_empty() && !making).then(|| {
            div()
                .px(theme::s_16())
                .py(theme::s_8())
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .child(t!("tag.empty"))
        });
        let drawn = rows.into_iter().enumerate().map(|(ix, row)| match row {
            Row::Tag(tag) => {
                let count = counts.get(&tag.id).copied().unwrap_or(0);
                if aside {
                    let pinned = self.tagging.pinned.contains(&tag.id);
                    return tag_row(ix, &tag, count, (false, pinned)).into_any_element();
                }
                self.render_tag_row(ix, tag, count, current == Some(ix), cx)
            }
            Row::Make(name) => {
                let color = list.color.unwrap_or_else(|| next_color(tags));
                Self::render_make_row(ix, &name, color, current == Some(ix), cx)
            }
        });
        let shown = div()
            .id("tag-rows")
            .role(gpui::Role::ListBox)
            .aria_label(t!("tag.list"))
            .aria_size_of_set(count)
            .max_h(theme::h_ctl_md() * ROWS)
            .overflow_y_scroll()
            .track_scroll(&list.scroll)
            .children(drawn);
        let names = SettingsStore::try_global(cx).is_some_and(|s| s.read(cx).settings.tag_names);
        let colors = making.then(|| {
            let picked = list.color.unwrap_or_else(|| next_color(tags));
            div().px(theme::s_12()).pt(theme::s_4()).child(color_row(
                picked,
                list.hues,
                list.colors.as_ref(),
                window,
                &Self::on_new_color(cx),
            ))
        });
        div()
            .flex()
            .flex_col()
            .children(list.find.as_ref().map(|(find, _)| {
                div()
                    .px(theme::s_8())
                    .pb(theme::s_4())
                    .child(crate::components::field(find, window, cx).w_full())
            }))
            .children(hint)
            .when(count > 0, |d| {
                d.child(crate::scrollbar::nested(
                    shown,
                    &list.scroll,
                    Rc::clone(&list.bar),
                ))
            })
            .children(colors)
            .child(div().my(theme::s_4()).h(px(1.)).bg(theme::line()))
            .child(
                MenuRow::new("tag-names", t!("tag.show_names"))
                    .checked(names)
                    .on_click(|_, _, cx| {
                        SettingsStore::global(cx).update(cx, |store, cx| {
                            store.update(|s| s.tag_names = !s.tag_names, cx);
                        });
                    })
                    .into_div()
                    .role(gpui::Role::CheckBox)
                    .aria_toggled(crate::a11y::toggled(names))
                    .key_stop(),
            )
            .into_any_element()
    }

    /// A row's brush and "...", which take the count's place under the pointer.
    fn render_tag_tools(
        ix: usize,
        id: TagId,
        current: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .right(theme::s_4())
            .flex()
            .items_center()
            .invisible()
            .group_hover(group_name(ix), Styled::visible)
            .when(current, Styled::visible)
            .child(
                IconButton::new(("tag-brush", ix), Icon::Brush, t!("tag.stick"))
                    .size(IconButtonSize::Compact)
                    .selector(format!("tag-brush-{ix}"))
                    .tooltip(crate::workspace::tooltip(t!("tag.stick")))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.start_sticking(id, window, cx);
                    })),
            )
            .child(
                IconButton::new(("tag-more", ix), Icon::More, t!("tag.edit"))
                    .size(IconButtonSize::Compact)
                    .selector(format!("tag-more-{ix}"))
                    .tooltip(crate::workspace::tooltip(t!("tag.edit")))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.edit_tag(id, window, cx);
                    })),
            )
    }

    fn render_tag_row(
        &self,
        ix: usize,
        tag: Tag,
        count: usize,
        current: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = tag.id;
        let pinned = self.tagging.pinned.contains(&id);
        let label = crate::a11y::active().then(|| self.tag_row_label(&tag, cx));
        let color = tag.color;
        let drag = TagDrag {
            id,
            name: tag.name.clone().into(),
            color,
        };
        let this = cx.entity().downgrade();
        let place = DropPlace::new(Target::Tag, Self::drop_tab(cx))
            .key(format!("tag:{}", id.0))
            .on_add(move |added, _, cx| {
                if let Added::Tagged(paths) = added {
                    let _ = this.update(cx, |this, cx| this.put_tag(id, &paths, cx));
                }
            });
        tag_row(ix, &tag, count, (current, pinned))
            .debug_selector(move || format!("tag-row-{ix}"))
            .a11y_lazy(gpui::Role::ListBoxOption, move || label.unwrap_or_default())
            .aria_selected(pinned)
            .when(
                current,
                gpui::StatefulInteractiveElement::aria_active_descendant,
            )
            .cursor_pointer()
            .when(!pinned, |d| d.hover(|s| s.bg(theme::wash())))
            .child(Self::render_tag_tools(ix, id, current, cx))
            .drop_target(place)
            .on_drag(drag, |drag, grab, _, cx| {
                cx.new(|_| TagPreview {
                    drag: drag.clone(),
                    grab,
                })
            })
            // Another tag let go on it takes its place in the list.
            .drag_over::<TagDrag>(|s, _, _, _| s.bg(theme::signal_wash()))
            .on_drop(cx.listener(move |_, dragged: &TagDrag, _, cx| {
                let to = crate::tags::tags(cx).iter().position(|tag| tag.id == id);
                if let Some(to) = to {
                    let dragged = dragged.id;
                    TagStore::global(cx).update(cx, |_, cx| TagStore::move_tag(dragged, to, cx));
                }
            }))
            .on_hover(cx.listener(move |this, on: &bool, _, cx| {
                this.point_at_tag(id, *on, cx);
            }))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                // The first click of the two pinned it, or let go of it.
                this.take_tag_row(Some(ix), window, cx);
                if event.click_count() == 2 {
                    this.start_sticking(id, window, cx);
                } else {
                    this.refocus_tag_list(window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.edit_tag(id, window, cx);
                }),
            )
            .into_any_element()
    }

    /// "Make “Work”", in the color it would get.
    fn render_make_row(
        ix: usize,
        name: &str,
        color: TagColor,
        current: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        MenuRow::new("tag-make", t!("tag.make", name = name))
            .icon_element(tag_mark(color, theme::scaled_px(8.)))
            .highlighted(current)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.take_tag_row(Some(ix), window, cx);
            }))
            .into_any_element()
    }

    fn on_new_color(cx: &Context<Self>) -> OnPick {
        let this = cx.entity().downgrade();
        Rc::new(move |pick, window, cx| {
            let _ = this.update(cx, |this, cx| {
                let list = &mut this.tagging.list;
                match pick {
                    Pick::Color(color) => list.color = Some(color),
                    Pick::Hues => list.hues = !list.hues,
                }
                this.keep_tag_keys(window, cx);
                cx.notify();
            });
        })
    }

    fn on_edit_color(cx: &Context<Self>) -> OnPick {
        let this = cx.entity().downgrade();
        Rc::new(move |pick, window, cx| {
            let _ = this.update(cx, |this, cx| {
                match pick {
                    Pick::Color(color) => {
                        this.name_tag(Some(color), cx);
                    }
                    Pick::Hues => this.tagging.list.hues = !this.tagging.list.hues,
                }
                this.keep_tag_keys(window, cx);
                cx.notify();
            });
        })
    }

    /// A color was picked: with the keyboard it stays on the colors, else in the text field.
    fn keep_tag_keys(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.last_input_was_keyboard() {
            self.refocus_tag_list(window, cx);
        }
    }

    /// A tag's name, color and Delete.
    fn render_tag_edit(
        &self,
        edit: &Edit,
        tag: &Tag,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = tag.id;
        let on = self.tagged_anywhere(id, cx);
        let delete = if on == 0 {
            t!("tag.delete").into_owned()
        } else {
            tn!("tag.delete_on", on).into_owned()
        };
        let back = IconButton::new("tag-back", Icon::ArrowLeft, t!("nav.back"))
            .size(IconButtonSize::Compact)
            .key_stop()
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                if this.name_tag(None, cx) {
                    this.stop_tag_edit(window, cx);
                }
            }));
        div()
            .flex()
            .flex_col()
            .gap(theme::s_8())
            .px(theme::s_8())
            .pb(theme::s_2())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_4())
                    .child(back)
                    .child(
                        crate::components::field(&edit.name, window, cx)
                            .debug_selector(|| "tag-name".to_owned())
                            .flex_1()
                            .min_w_0(),
                    ),
            )
            .when(edit.taken, |d| {
                let name = edit.name.read(cx).text().to_owned();
                d.child(crate::components::error_line(t!("tag.taken", name = name)))
            })
            .child(div().px(theme::s_4()).child(color_row(
                tag.color,
                self.tagging.list.hues,
                self.tagging.list.colors.as_ref(),
                window,
                &Self::on_edit_color(cx),
            )))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(theme::s_2())
                    .child(
                        Button::new("tag-stick", t!("tag.stick"))
                            .variant(ButtonVariant::Quiet)
                            .icon(Icon::Brush)
                            .key_stop()
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.name_tag(None, cx);
                                this.start_sticking(id, window, cx);
                            })),
                    )
                    .child(
                        Button::new("tag-delete", delete)
                            .variant(ButtonVariant::QuietDanger)
                            .icon(Icon::Trash)
                            .key_stop()
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.delete_tag(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

fn group_name(ix: usize) -> SharedString {
    format!("tag-row-{ix}").into()
}

/// A tag's row as it looks: its color and name, and how many items here have it. `current`: the
/// keyboard is on it.
fn tag_row(ix: usize, tag: &Tag, count: usize, (current, pinned): (bool, bool)) -> Stateful<Div> {
    div()
        .id(("tag-row", ix))
        .group(group_name(ix))
        .relative()
        .h(theme::h_ctl_md())
        .flex_none()
        .mx(theme::menu_inset())
        .px(theme::s_8())
        .flex()
        .items_center()
        .gap(theme::s_8())
        .rounded(theme::r_8())
        .when(pinned, |d| d.bg(theme::tag_wash(tag.color)))
        .when(current && !pinned, |d| d.bg(theme::wash_strong()))
        .child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(theme::s_8())
                // None here: still there to pin or stick, but quiet.
                .when(count == 0 && !pinned, |d| d.opacity(0.55))
                .child(tag_mark(tag.color, theme::scaled_px(8.)))
                .child(div().flex_1().min_w_0().truncate().child(tag.name.clone())),
        )
        .child(
            div()
                .flex_none()
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .group_hover(group_name(ix), Styled::invisible)
                .when(current, Styled::invisible)
                .when(count > 0, |d| {
                    d.child(arke_core::format::format_count(count))
                }),
        )
}

/// How an item a tag is dragged over looks: outlined, so the tags and the text it has stay as
/// they are.
pub(in crate::explorer) fn tag_over(s: StyleRefinement) -> StyleRefinement {
    s.bg(theme::wash()).border_color(theme::signal())
}

/// A tag dragged out of the list, onto an item.
#[derive(Clone)]
pub(in crate::explorer) struct TagDrag {
    pub(in crate::explorer) id: TagId,
    name: SharedString,
    color: TagColor,
}

/// What follows the pointer meanwhile, below and right of it: the item it is over can be read.
struct TagPreview {
    drag: TagDrag,
    /// Where in its row the tag was taken: GPUI draws this as far from the pointer.
    grab: Point<Pixels>,
}

impl Render for TagPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .pl(self.grab.x + theme::s_12())
            .pt(self.grab.y + theme::s_8())
            .child(
                div()
                    .ui_font()
                    .text_size(theme::fs_14())
                    .text_color(theme::text())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .w_auto()
                    .max_w(theme::width_for_text(240.))
                    .px(theme::s_12())
                    .py(theme::s_6())
                    .rounded(theme::r_8())
                    .bg(theme::overlay())
                    .shadow(theme::elev_3())
                    .child(tag_mark(self.drag.color, theme::scaled_px(10.)))
                    .child(div().truncate().child(self.drag.name.clone())),
            )
    }
}

impl Explorer {
    /// Puts `tag` on `paths`; the notice offers it back.
    pub(super) fn put_tag(&mut self, tag: TagId, paths: &[PathBuf], cx: &mut Context<Self>) {
        let name = names_of(crate::tags::tags(cx).iter().filter(|t| t.id == tag));
        let undo = TagStore::global(cx).update(cx, |store, cx| store.set(paths, tag, true, cx));
        if let Some(undo) = undo {
            self.tags_changed(undo.told(tag, &name), undo, cx);
        } else if paths.iter().any(|path| !crate::tags::can_tag(path)) {
            self.notice.text = Some(t!("tag.not_here").into_owned());
            cx.notify();
        }
    }

    /// A tag from the list let go on item `ix`: it gets it, with what is selected if it is part
    /// of that.
    pub(in crate::explorer) fn drop_tag_on(
        &mut self,
        tag: TagId,
        ix: usize,
        cx: &mut Context<Self>,
    ) {
        let paths = self.drag_paths(ix);
        self.put_tag(tag, &paths, cx);
    }

    /// A tag dragged out of the list left it: it stays in sight, out of the way.
    fn put_tag_list_aside(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_tag_list(window, cx) {
            let list = &mut self.tagging.list;
            list.aside = true;
            list.closing = None;
        }
    }

    /// Before a frame: the list put aside for a drag goes with it.
    pub(in crate::explorer) fn follow_tag_drag(&mut self, cx: &App) {
        if self.tagging.list.aside && !cx.has_active_drag() {
            self.tagging.list.aside = false;
        }
    }

    /// A drag is at `inside` the pile or the list, or not: it opens the list, and closes it, as
    /// the pointer alone does.
    fn tag_corner_dragged(
        &mut self,
        part: Part,
        inside: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let list = &self.tagging.list;
        let was = match part {
            Part::Pile => list.on_pile,
            Part::List => list.on_list,
        };
        // A held list goes as well: it would cover what the tag is for.
        if was && !inside && self.tagging.list.open == Some(Open::Held) {
            self.tagging.list.open = Some(Open::Hovered);
        }
        if was != inside {
            self.tag_corner_hovered(part, inside, window, cx);
        }
    }

    /// Follows drags over `el`, the pile or the list: the pointer's own hover isn't told then.
    fn follow_drags(el: Stateful<Div>, part: Part, cx: &Context<Self>) -> Stateful<Div> {
        el.on_drag_move(
            cx.listener(move |this, e: &DragMoveEvent<DraggedFiles>, window, cx| {
                let inside = e.bounds.contains(&e.event.position);
                this.tag_corner_dragged(part, inside, window, cx);
            }),
        )
        .on_drag_move(
            cx.listener(move |this, e: &DragMoveEvent<ExternalPaths>, window, cx| {
                let inside = e.bounds.contains(&e.event.position);
                this.tag_corner_dragged(part, inside, window, cx);
            }),
        )
        .on_drag_move(
            cx.listener(move |this, e: &DragMoveEvent<TagDrag>, window, cx| {
                let inside = e.bounds.contains(&e.event.position);
                if part == Part::List && !inside {
                    this.put_tag_list_aside(window, cx);
                }
            }),
        )
    }
}
