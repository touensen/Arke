// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The Shelf's card: a title line, the items in rows of two lines, and what Copy and Move do.
//!
//! - The items select as a folder's list does (the same [`press_selection`]), by their whole
//!   paths. Copy, Move and a drag take the selected ones, or all of them when none is.
//! - The rows are drawn as they come into view, so a full shelf costs no more to draw than a short
//!   one. What depends on all the items (the ones selected, the ones still there) is worked out
//!   when the shelf or the selection changes ([`ShelfPanel`]), never while drawing.
//! - The arrow keys go over the items one by one, drawn or not ([`Workspace::step_shelf`]).

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use arke_core::filetype::FileKind;
use arke_core::{Entry, EntryKind, Selection};
use gpui::{
    AnyElement, ClickEvent, Context, Entity, ListSizingBehavior, MouseButton, MouseDownEvent,
    Pixels, ScrollStrategy, SharedString, Stateful, Subscription, UniformListScrollHandle, Window,
    div, prelude::*, px, relative, uniform_list,
};
use rust_i18n::t;

use super::{SHELF_ROW, file_name, item_kind};
use crate::a11y::{self, A11yExt as _};
use crate::assets::Icon;
use crate::components::{Button, ButtonVariant, IconButton, IconButtonSize};
use crate::explorer::{
    DragPreview, DraggedFiles, OnRelease, ShelfDrag, TakesDrops as _, kind_icon, path_icon,
    press_selection,
};
use crate::folder_icon::folder_icon;
use crate::media::MediaStore;
use crate::press_guard::is_double_click;
use crate::shelf::{Shelf, ShelfItem, ShelfStore};
use crate::theme;
use crate::workspace::Workspace;
use crate::workspace::sidebar::{Sidebar, SidebarAction};
use crate::workspace::sidebar_keys::{NavRow, Part};

/// What an item's key among the sidebar's rows starts with; its path follows, so the cursor stays
/// on it when one before it goes.
const ITEM_KEY: &str = "shelf-item ";

/// How many folders of an item's path its second line names.
const FOLDERS_SHOWN: usize = 2;

/// Whether the sidebar's row `key` is an item of the Shelf's card.
pub(in crate::workspace) fn is_item(key: &str) -> bool {
    key.starts_with(ITEM_KEY)
}

fn item_key(name: &str) -> SharedString {
    format!("{ITEM_KEY}{name}").into()
}

/// An item's name for the selection and its key: its whole path.
fn item_name(path: &Path) -> Arc<str> {
    path.to_string_lossy().into()
}

/// Where the card is drawn, which decides how much room its list takes.
#[derive(Clone, Copy)]
pub(super) enum Room {
    /// In the sidebar's column, which it shares with the places and the tabs.
    Column,
    /// Under the Shelf's row, in a list that scrolls and shows this much.
    List(Pixels),
}

/// What the Shelf's card keeps: the selection, and what follows from it and the shelf.
pub(in crate::workspace) struct ShelfPanel {
    /// The shelf's items in its order, as the selection takes them.
    entries: Vec<Entry>,
    selection: Selection,
    /// What letting go of the press on this item does to the selection.
    on_release: Option<(Arc<str>, OnRelease)>,
    /// The items that still exist.
    pub(super) present: Arc<Vec<PathBuf>>,
    /// The selected items that still exist.
    chosen: Arc<Vec<PathBuf>>,
    scroll: UniformListScrollHandle,
    bar: crate::scrollbar::ScrollbarDrag,
    _follow: Subscription,
}

impl ShelfPanel {
    pub(in crate::workspace) fn new(cx: &mut Context<Sidebar>) -> Self {
        let store = ShelfStore::global(cx);
        let follow = cx.observe(&store, Sidebar::shelf_changed);
        let mut panel = Self {
            entries: Vec::new(),
            selection: Selection::default(),
            on_release: None,
            present: Arc::default(),
            chosen: Arc::default(),
            scroll: UniformListScrollHandle::new(),
            bar: crate::scrollbar::ScrollbarDrag::default(),
            _follow: follow,
        };
        panel.sync(store.read(cx).shelf());
        panel
    }

    /// Takes the shelf's items as they are now; ones that left it aren't selected any more.
    fn sync(&mut self, held: &Shelf) {
        self.entries = held
            .items()
            .iter()
            .map(|item| Entry::new(item_name(&item.path), EntryKind::File, 0, None, 0))
            .collect();
        self.selection.retain_visible(&self.entries);
        self.present = Arc::new(held.present());
        self.choose(held);
    }

    /// Works out which of the selected items a copy or a drag takes.
    fn choose(&mut self, held: &Shelf) {
        self.chosen = if self.selection.is_empty() {
            Arc::default()
        } else {
            Arc::new(self.selected(held, |item| !item.missing))
        };
    }

    /// The paths of the selected items `which` holds for, in the shelf's order.
    fn selected(&self, held: &Shelf, which: impl Fn(&ShelfItem) -> bool) -> Vec<PathBuf> {
        held.items()
            .iter()
            .zip(&self.entries)
            .filter(|(item, entry)| self.selection.contains(&entry.name) && which(item))
            .map(|(item, _)| item.path.clone())
            .collect()
    }

    fn index_of(&self, name: &str) -> Option<usize> {
        self.entries.iter().position(|e| &*e.name == name)
    }

    /// What Copy and Move act on: the selected items, or all of them when none is selected.
    pub(in crate::workspace) fn acts_on(&self) -> Arc<Vec<PathBuf>> {
        Arc::clone(if self.selection.is_empty() {
            &self.present
        } else {
            &self.chosen
        })
    }

    /// Forgets the selection. `false` when nothing was selected.
    pub(super) fn unselect(&mut self) -> bool {
        self.on_release = None;
        if self.selection.is_empty() {
            return false;
        }
        self.selection.clear();
        self.chosen = Arc::default();
        true
    }

    /// How many items there are, and how many of them are selected, in words.
    fn count_text(&self) -> String {
        let total = self.entries.len();
        match self.selection.len() {
            0 => tn!("info.items", total),
            picked => tn!(
                "shelf.picked",
                picked,
                total = arke_core::format::format_count(total)
            ),
        }
        .into_owned()
    }
}

/// An item's folder, by its last parts: `Pictures › 2026-12`. A folder with a name of its own
/// (`name_of`: Downloads, a mapped drive) is where the parts start.
fn folder_line(path: &Path, name_of: impl Fn(&Path) -> Option<String>) -> String {
    let Some(folder) = arke_core::path::folder_of(path) else {
        return String::new();
    };
    let mut parts = Vec::new();
    for (label, at) in arke_core::path::breadcrumbs(&folder).into_iter().rev() {
        if let Some(name) = name_of(&at) {
            parts.push(name);
            break;
        }
        parts.push(label);
        if parts.len() == FOLDERS_SHOWN {
            break;
        }
    }
    parts.reverse();
    parts.join(" › ")
}

/// Heights of the card's parts, which its least height adds up.
fn item_h() -> Pixels {
    theme::h_row_comfortable()
}

fn title_h() -> Pixels {
    theme::h_ctl_md()
}

fn target_h() -> Pixels {
    theme::h_ctl_xs()
}

fn buttons_h() -> Pixels {
    theme::h_ctl_sm()
}

/// The list's height with as many rows as it always shows: two, or its only one.
fn least_list_h(items: usize) -> Pixels {
    if items > 1 { item_h() * 2. } else { item_h() }
}

/// How tall a list in a `room` high scrolling one may get: half of it, so what follows it in the
/// sidebar isn't pushed out of sight. `None` until the room is known.
fn most_list_h(room: Pixels) -> Option<Pixels> {
    (room > Pixels::ZERO).then(|| (room / 2.).max(item_h() * 2.))
}

/// The state of the card, as the sidebar's own listeners change it.
impl Sidebar {
    /// The shelf changed, in this window or another: the count is told to screen readers while
    /// the card is open.
    fn shelf_changed(&mut self, store: Entity<ShelfStore>, cx: &mut Context<Self>) {
        let before = self.shelf.entries.len();
        self.shelf.sync(store.read(cx).shelf());
        if self.shelf_open && self.shelf.entries.len() != before {
            let count = self.shelf.count_text();
            self.keys
                .tell(a11y::item_label(&t!("shelf.title"), &[count]));
        }
        cx.notify();
    }

    /// The selection changed.
    fn shelf_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(store) = ShelfStore::global_ref(cx) {
            self.shelf.choose(store.shelf());
        }
        cx.notify();
    }

    fn press_shelf_item(
        &mut self,
        name: &Arc<str>,
        event: &MouseDownEvent,
        cx: &mut Context<Self>,
    ) {
        // The card's own press, on what isn't an item, unselects.
        cx.stop_propagation();
        let Some(ix) = self.shelf.index_of(name) else {
            return;
        };
        let then = press_selection(
            &mut self.shelf.selection,
            &self.shelf.entries,
            ix,
            event.modifiers,
            event.click_count,
        );
        self.shelf.on_release = then.map(|then| (Arc::clone(name), then));
        self.shelf_selected(cx);
    }

    /// The press on the item was let go without a drag, the `clicks`th time in a row.
    fn release_shelf_item(&mut self, name: &str, clicks: usize, cx: &mut Context<Self>) {
        let Some((on, then)) = self.shelf.on_release.take() else {
            return;
        };
        let Some(ix) = self.shelf.index_of(name).filter(|_| &*on == name) else {
            return;
        };
        let panel = &mut self.shelf;
        match then {
            OnRelease::Narrow if clicks != 1 => return,
            OnRelease::Narrow => panel.selection.select_only(&panel.entries, ix),
            OnRelease::Unselect => panel.selection.toggle(&panel.entries, ix),
        }
        self.shelf_selected(cx);
    }

    /// Its menu opens on the item: one that isn't selected is then the only one selected, as in
    /// the file list.
    fn select_shelf_item_for_menu(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.shelf.selection.contains(name) {
            return;
        }
        if let Some(ix) = self.shelf.index_of(name) {
            let panel = &mut self.shelf;
            panel.selection.select_only(&panel.entries, ix);
            self.shelf_selected(cx);
        }
    }

    pub(in crate::workspace) fn unselect_shelf(&mut self, cx: &mut Context<Self>) -> bool {
        let any = self.shelf.unselect();
        if any {
            cx.notify();
        }
        any
    }

    /// `path` and, when it is one of the selected items, the others.
    pub(super) fn shelf_items_with(&self, path: &Path, cx: &gpui::App) -> Vec<PathBuf> {
        match ShelfStore::global_ref(cx) {
            Some(store) if self.shelf.selection.contains(&item_name(path)) => {
                self.shelf.selected(store.shelf(), |_| true)
            }
            _ => vec![path.to_path_buf()],
        }
    }

    /// The place among the items of the one under the keyboard's cursor, while the card is open.
    fn shelf_cursor(&self) -> Option<usize> {
        if !self.shelf_open {
            return None;
        }
        let cursor = self.keys.cursor.borrow().clone()?;
        self.shelf.index_of(cursor.strip_prefix(ITEM_KEY)?)
    }

    /// Puts the keyboard's cursor on item `ix`, in view.
    pub(super) fn go_to_shelf_item(&self, ix: usize) -> bool {
        let Some(entry) = self.shelf.entries.get(ix) else {
            return false;
        };
        self.keys.go_to(item_key(&entry.name));
        self.shelf
            .scroll
            .scroll_to_item(ix, ScrollStrategy::Nearest);
        true
    }
}

/// The card as it is drawn.
impl Sidebar {
    /// The card in the sidebar's column, above its bottom row: it takes the height of its items,
    /// up to half the column, and gives way down to two of them; its list scrolls.
    pub(in crate::workspace) fn render_shelf_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let card = self.shelf_card(Room::Column, cx);
        match self.cue_progress(&self.shelf_cue) {
            Some(t) => crate::motion::fade_in(card, crate::motion::ease_out(t)),
            None => card,
        }
        .into_any_element()
    }

    pub(super) fn shelf_card(&self, room: Room, cx: &mut Context<Self>) -> Stateful<gpui::Div> {
        let items = self.shelf.entries.len();
        // The rows' gaps, the padding and the edge.
        let frame = theme::s_4() * 5. + px(2.);
        let least = title_h() + least_list_h(items) + target_h() + buttons_h() + frame;
        div()
            .id("shelf-card")
            .debug_selector(|| "shelf-card".to_owned())
            .a11y(gpui::Role::Group, t!("shelf.title"))
            .flex()
            .flex_col()
            .gap(theme::s_4())
            .p(theme::s_4())
            .rounded(theme::r_12())
            .border_1()
            .border_color(theme::line())
            .bg(theme::paper())
            .shadow(theme::elev_1())
            .map(|d| match room {
                Room::Column if items > 0 => d.flex_initial().min_h(least).max_h(relative(0.5)),
                _ => d.flex_none(),
            })
            // At the bottom of the column, on the row under it.
            .when(matches!(room, Room::Column), gpui::Styled::mt_auto)
            // A press on the card but not on an item or a button.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.unselect_shelf(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                self.on_window(|this, e: &MouseDownEvent, _, cx| {
                    this.open_shelf_menu(e.position, cx);
                }),
            )
            .drop_target(Workspace::shelf_drop_place(
                "shelf-card",
                self.workspace.clone(),
            ))
            .child(self.shelf_title(items))
            .map(|d| {
                if items == 0 {
                    d.child(
                        div()
                            .px(theme::s_8())
                            .pb(theme::s_8())
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(t!("shelf.empty").into_owned()),
                    )
                } else {
                    d.child(self.shelf_list(items, room, cx))
                        .child(self.shelf_footer(cx))
                }
            })
    }

    /// The name and the count, then the buttons that open the items in a tab and close the card.
    fn shelf_title(&self, items: usize) -> AnyElement {
        let button = |id, icon, size, label: String| {
            IconButton::new(id, icon, label.clone())
                .size(size)
                .into_div()
                .tooltip(crate::workspace::tooltip(label))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        };
        div()
            .h(title_h())
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_8())
            .pl(theme::s_8())
            .pr(theme::s_2())
            .child(
                div()
                    .flex_none()
                    .text_size(theme::fs_13())
                    .font_weight(theme::FW_STRONG)
                    .child(t!("shelf.title").into_owned()),
            )
            .child(
                div()
                    .debug_selector(|| "shelf-count".to_owned())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_muted())
                    .when(items > 0, |d| d.child(self.shelf.count_text())),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .when(items > 0, |d| {
                        d.child(
                            button(
                                "shelf-open-tab",
                                Icon::TabOpen,
                                IconButtonSize::Compact,
                                t!("shelf.open_tab").into_owned(),
                            )
                            .on_click(self.on_window(
                                |this, _: &ClickEvent, window, cx| this.open_shelf_tab(window, cx),
                            )),
                        )
                    })
                    .child(
                        button(
                            "shelf-close",
                            Icon::Close,
                            IconButtonSize::Small,
                            t!("shelf.close").into_owned(),
                        )
                        .on_click(self.on_window(
                            |this, _: &ClickEvent, window, cx| this.close_shelf(window, cx),
                        )),
                    ),
            )
            .into_any_element()
    }

    fn shelf_list(&self, items: usize, room: Room, cx: &mut Context<Self>) -> AnyElement {
        // The rows are made once the list knows which it shows, after the rest of the sidebar:
        // they are told then which part of it they are in.
        let part = match room {
            Room::Column => Part::Foot,
            Room::List(_) => self.keys.part(),
        };
        let list = uniform_list(
            "shelf-items",
            items,
            cx.processor(move |this: &mut Self, range: Range<usize>, _, cx| {
                let before = this.keys.enter(part);
                let rows = this.shelf_rows(range, cx);
                this.keys.enter(before);
                rows
            }),
        )
        .track_scroll(&self.shelf.scroll)
        .with_sizing_behavior(ListSizingBehavior::Infer)
        .min_h_0();
        let handle = self.shelf.scroll.0.borrow().base_handle.clone();
        let most = match room {
            Room::Column => None,
            Room::List(shown) => most_list_h(shown),
        };
        div()
            .id("shelf-list")
            .debug_selector(|| "shelf-list".to_owned())
            .a11y_list(|| t!("shelf.title").into_owned(), items)
            .relative()
            .flex()
            .flex_col()
            .flex_initial()
            .min_h(least_list_h(items))
            .when_some(most, gpui::Styled::max_h)
            .child(list)
            .child(crate::scrollbar::scrollbar(
                handle,
                Rc::clone(&self.shelf.bar),
            ))
            .into_any_element()
    }

    fn shelf_rows(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let items: Vec<ShelfItem> = ShelfStore::global_ref(cx)
            .and_then(|store| store.shelf().items().get(range.clone()))
            .map_or_default(<[ShelfItem]>::to_vec);
        let media = (self.props.view.as_ref()).map(|view| view.read(cx).media.clone());
        range
            .zip(items)
            .map(|(ix, item)| self.shelf_item_row(ix, &item, media.as_ref(), cx))
            .collect()
    }

    fn shelf_item_row(
        &self,
        ix: usize,
        item: &ShelfItem,
        media: Option<&Entity<MediaStore>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = item_name(&item.path);
        let selected = self.shelf.selection.contains(&name);
        let group: SharedString = format!("shelf-item-{ix}").into();
        let shown = file_name(&item.path);
        let folder = if item.missing {
            t!("shelf.missing_short").into_owned()
        } else {
            let view = self.props.view.as_ref().map(|view| view.read(cx));
            folder_line(&item.path, |at| view?.place_name(at))
        };
        let tip = if item.missing {
            let at = arke_core::path::shown(&item.path);
            t!("shelf.missing", path = at.display()).into_owned()
        } else {
            arke_core::path::shown_text(&item.path)
        };
        let icon = match media {
            // A folder that is gone has nothing to read.
            Some(media) if item.is_dir && !item.missing => {
                folder_icon(media, item.path.as_path(), theme::icon()).into_any_element()
            }
            _ if item.is_dir => kind_icon(FileKind::Folder, theme::icon()),
            _ => path_icon(&item.path, theme::icon()),
        };
        let row = Self::shelf_row_frame(ix, item, selected, group.clone())
            .child(icon)
            .child(Self::shelf_row_text(shown, folder, item))
            .child(Self::shelf_row_remove(ix, item.path.clone(), group))
            .tooltip(crate::workspace::tooltip(tip))
            .on_mouse_down(MouseButton::Left, {
                let name = Arc::clone(&name);
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    this.press_shelf_item(&name, e, cx);
                })
            })
            .on_click(self.on_window({
                let path = item.path.clone();
                move |this, e: &ClickEvent, window, cx| this.click_shelf_item(&path, e, window, cx)
            }))
            .on_mouse_down(
                MouseButton::Right,
                self.on_window({
                    let path = item.path.clone();
                    move |this, e: &MouseDownEvent, _, cx| {
                        let menu = this.shelf_item_menu(&path, cx);
                        this.open_sidebar_menu(e.position, menu, cx);
                    }
                }),
            );
        let (open, menu) = (item.path.clone(), item.path.clone());
        let row = self.nav_row(
            row,
            item_key(&name),
            false,
            move || NavRow {
                depth: 1,
                expanded: None,
                open: Rc::new(move |this, window, cx| this.open_from_shelf(&open, window, cx)),
                expand: None,
                menu: Some(Rc::new(move |this, cx| this.shelf_item_menu(&menu, cx))),
                pin: None,
                section: None,
            },
            self.workspace.clone(),
        );
        match self.props.view.as_ref() {
            Some(view) if !item.missing => {
                let dragged = DraggedFiles::from_shelf(
                    view.downgrade(),
                    self.shelf_drag_from(item, selected),
                );
                row.on_drag(dragged, |dragged, grab, _, cx| {
                    let preview = DragPreview::start(dragged, grab, cx);
                    cx.new(|_| preview)
                })
                .into_any_element()
            }
            _ => row.into_any_element(),
        }
    }

    /// What a drag of `item` carries: the selected items when it is one of them, else it alone.
    fn shelf_drag_from(&self, item: &ShelfItem, selected: bool) -> ShelfDrag {
        if selected && self.shelf.chosen.len() > 1 {
            ShelfDrag {
                paths: Arc::clone(&self.shelf.chosen),
                kind: FileKind::Other,
            }
        } else {
            ShelfDrag {
                paths: Arc::new(vec![item.path.clone()]),
                kind: item_kind(item),
            }
        }
    }

    /// An item's row.
    fn shelf_row_frame(
        ix: usize,
        item: &ShelfItem,
        selected: bool,
        group: SharedString,
    ) -> Stateful<gpui::Div> {
        let spoken = item.path.clone();
        let missing = item.missing;
        div()
            .id(("shelf-item", ix))
            .debug_selector({
                let name = file_name(&item.path);
                move || format!("shelf-item:{name}")
            })
            .a11y_item(ix, selected, false, move || {
                let state = if missing {
                    t!("shelf.missing_short").into_owned()
                } else {
                    String::new()
                };
                a11y::item_label(&file_name(&spoken), &[super::folder_name(&spoken), state])
            })
            .group(group)
            .h(item_h())
            .w_full()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_8())
            .pl(theme::s_8())
            .pr(theme::s_4())
            .rounded(theme::r_8())
            .map(|d| {
                if selected {
                    d.bg(theme::list_selection(true))
                } else {
                    d.hover(|s| s.bg(theme::wash()))
                }
            })
            .when(missing, |d| d.opacity(0.5))
    }

    /// An item's name over its folder. Each has a line of its own, so a long folder takes nothing
    /// from the name; it loses its middle.
    fn shelf_row_text(name: String, folder: String, item: &ShelfItem) -> gpui::Div {
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .truncate()
                    .text_size(theme::fs_13())
                    .when(item.missing, gpui::Styled::line_through)
                    .child(name),
            )
            .child(
                div()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_middle()
                    .text_size(theme::fs_11())
                    .text_color(theme::text_subtle())
                    .child(folder),
            )
    }

    /// The × under the pointer, which takes this item alone off the shelf.
    fn shelf_row_remove(ix: usize, path: PathBuf, group: SharedString) -> Stateful<gpui::Div> {
        IconButton::new(("shelf-remove", ix), Icon::Close, t!("shelf.remove"))
            .size(IconButtonSize::Small)
            .into_div()
            .invisible()
            .group_hover(group, gpui::Styled::visible)
            .tooltip(crate::workspace::tooltip(t!("shelf.remove").into_owned()))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_: &ClickEvent, _, cx| {
                cx.stop_propagation();
                ShelfStore::global(cx).update(cx, |s, cx| s.remove(&path, cx));
            })
    }

    /// Where the items go and how many, over the buttons that copy and move them there.
    fn shelf_footer(&self, cx: &Context<Self>) -> AnyElement {
        let dest = self.shelf_destination(cx).and_then(|dest| {
            let view = self.props.view.as_ref()?;
            Some(view.read(cx).path_label(&dest))
        });
        let can = dest.is_some() && !self.shelf.acts_on().is_empty();
        let target = match (&dest, self.shelf.selection.len()) {
            (None, _) => t!("shelf.no_folder"),
            (Some(name), 0) => t!("shelf.put_all", name = name),
            (Some(name), picked) => tn!("shelf.put_picked", picked, name = name),
        };
        let button = |is_move: bool| {
            let (id, icon, label) = if is_move {
                ("shelf-move-here", Icon::Cut, t!("op.move"))
            } else {
                ("shelf-copy-here", Icon::Copy, t!("op.copy"))
            };
            // The whole of the folder's name, which the line above may cut short.
            let tip = match &dest {
                Some(name) if is_move => t!("shelf.move_to", name = name),
                Some(name) => t!("shelf.copy_to", name = name),
                None => t!("shelf.no_folder"),
            };
            Button::new(id, label.into_owned())
                .icon(icon)
                .variant(ButtonVariant::Soft)
                .disabled(!can)
                .tooltip(crate::workspace::tooltip(tip.into_owned()))
                .on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
                    this.run_shelf_action(&SidebarAction::ShelfToHere { is_move }, window, cx);
                }))
                .flex_1()
                .min_w_0()
        };
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(theme::s_4())
            .child(
                div()
                    .debug_selector(|| "shelf-target".to_owned())
                    .h(target_h())
                    .flex()
                    .items_center()
                    .px(theme::s_8())
                    .text_size(theme::fs_12())
                    .text_color(theme::text_muted())
                    .child(div().min_w_0().truncate().child(target.into_owned())),
            )
            .child(
                div()
                    .flex()
                    .gap(theme::s_4())
                    // A press on a button keeps the selection it acts on.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(button(false))
                    .child(button(true)),
            )
            .into_any_element()
    }
}

/// What the items' clicks and keys ask of the window.
impl Workspace {
    /// A click on an item, its press already seen to ([`Sidebar::press_shelf_item`]): it opens
    /// where the file list's click would open one, and the keyboard goes to it.
    fn click_shelf_item(
        &mut self,
        path: &Path,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clicks = event.click_count();
        let m = event.modifiers();
        let opens = if crate::prefs::single_click() {
            clicks == 1
        } else {
            is_double_click(clicks)
        };
        if opens && !m.control && !m.shift && !m.alt {
            self.sidebar.update(cx, |s, _| s.shelf.on_release = None);
            self.open_from_shelf(path, window, cx);
            return;
        }
        let name = item_name(path);
        self.sidebar
            .update(cx, |s, cx| s.release_shelf_item(&name, clicks, cx));
        // So that Ctrl+A, Esc and Delete are the shelf's now, not the file list's. The collapsed
        // sidebar, open over the content while the pointer is on it, takes no keys.
        if self.sidebar_takes_keys() {
            self.focus_sidebar_row(item_key(&name), window, cx);
        }
    }

    /// Opens an item as a favorite opens: a folder in the active tab, a file with its program.
    pub(super) fn open_from_shelf(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let found = ShelfStore::global(cx)
            .read(cx)
            .shelf()
            .items()
            .iter()
            .find(|item| item.path == path)
            .cloned();
        match found {
            Some(item) if item.missing => {
                let at = arke_core::path::shown(path);
                self.say(t!("shelf.missing", path = at.display()).into_owned(), cx);
            }
            Some(item) if item.is_dir => {
                self.open_clicked(item.path, gpui::Modifiers::default(), window, cx);
            }
            Some(item) => self.open_with_shell(item.path, cx),
            None => {}
        }
    }

    /// The menu of an item, and of the ones selected with it.
    fn shelf_item_menu(
        &self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Vec<(SharedString, SidebarAction)> {
        self.sidebar.update(cx, |s, cx| {
            s.select_shelf_item_for_menu(&item_name(path), cx);
        });
        let missing = !self
            .sidebar
            .read(cx)
            .shelf
            .present
            .iter()
            .any(|p| p == path);
        let mut items = Vec::new();
        if !missing {
            items.push((
                t!("menu.open").into_owned().into(),
                SidebarAction::ShelfOpen(path.to_path_buf()),
            ));
        }
        items.push((
            t!("shelf.show_in_folder").into_owned().into(),
            SidebarAction::ShelfReveal(path.to_path_buf()),
        ));
        items.extend(self.shelf_to_here_menu(cx));
        items.push((
            t!("shelf.remove").into_owned().into(),
            SidebarAction::ShelfRemove(path.to_path_buf()),
        ));
        items.push((
            t!("shelf.clear").into_owned().into(),
            SidebarAction::ShelfClear,
        ));
        items
    }

    /// The card's ×. With the keyboard in it, the keyboard goes back to the list.
    fn close_shelf(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sidebar.read(cx).shelf_open {
            self.toggle_shelf(cx);
        }
        if self.sidebar.read(cx).focus.is_focused(window) {
            self.focus_active(window, cx);
        }
    }

    /// Puts the cursor on the last item of the card; `false` when it is closed or empty.
    pub(in crate::workspace) fn to_last_on_shelf(&self, cx: &mut Context<Self>) -> bool {
        self.sidebar.update(cx, |s, cx| {
            let last = s.shelf.entries.len().checked_sub(1);
            let went = s.shelf_open && last.is_some_and(|ix| s.go_to_shelf_item(ix));
            if went {
                cx.notify();
            }
            went
        })
    }

    /// Up and Down on an item: the next one, drawn or not, with the selection reaching from where
    /// it started to there when `extend` (Shift). `false` when the cursor isn't on an item, or
    /// leaves them.
    pub(in crate::workspace) fn step_shelf(
        &self,
        forward: bool,
        extend: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.sidebar.update(cx, |s, cx| {
            let Some(at) = s.shelf_cursor() else {
                return false;
            };
            let next = if forward {
                at.checked_add(1)
            } else {
                at.checked_sub(1)
            };
            let Some(next) = next.filter(|&ix| s.go_to_shelf_item(ix)) else {
                // The selection stops at the ends; the cursor goes on to the rows around them.
                return extend;
            };
            if extend {
                let panel = &mut s.shelf;
                if panel.selection.is_empty() {
                    panel.selection.select_only(&panel.entries, at);
                }
                panel.selection.extend_to(&panel.entries, next, false);
                s.shelf_selected(cx);
            }
            cx.notify();
            true
        })
    }

    /// Space on an item: selects it or takes it out of the selection. `false` when the cursor is
    /// on another row.
    pub(in crate::workspace) fn toggle_shelf_item(&self, cx: &mut Context<Self>) -> bool {
        self.sidebar.update(cx, |s, cx| {
            let Some(at) = s.shelf_cursor() else {
                return false;
            };
            let panel = &mut s.shelf;
            panel.selection.toggle(&panel.entries, at);
            s.shelf_selected(cx);
            true
        })
    }

    /// Ctrl+A on an item. `false` when the cursor is on another row.
    pub(in crate::workspace) fn select_all_on_shelf(&self, cx: &mut Context<Self>) -> bool {
        self.sidebar.update(cx, |s, cx| {
            if s.shelf_cursor().is_none() {
                return false;
            }
            let panel = &mut s.shelf;
            panel.selection.select_all(&panel.entries);
            s.shelf_selected(cx);
            true
        })
    }

    /// Delete on an item: the selected items leave the shelf, or that one when none is selected.
    /// Their files stay where they are. The cursor goes to the item that takes its place. `false`
    /// when the cursor is on another row.
    pub(in crate::workspace) fn take_off_shelf(&self, cx: &mut Context<Self>) -> bool {
        let store = ShelfStore::global(cx);
        let paths = self.sidebar.update(cx, |s, cx| {
            let at = s.shelf_cursor()?;
            let held = store.read(cx).shelf();
            let paths = if s.shelf.selection.is_empty() {
                vec![held.items().get(at)?.path.clone()]
            } else {
                s.shelf.selected(held, |_| true)
            };
            let going: std::collections::HashSet<&Path> =
                paths.iter().map(PathBuf::as_path).collect();
            let stays = |ix: &usize| {
                let item = held.items().get(*ix);
                item.is_some_and(|item| !going.contains(item.path.as_path()))
            };
            let next = (at..s.shelf.entries.len())
                .find(stays)
                .or_else(|| (0..at).rev().find(stays));
            if !next.is_some_and(|ix| s.go_to_shelf_item(ix)) {
                s.keys.go_to(SHELF_ROW.into());
            }
            Some(paths)
        });
        let Some(paths) = paths else {
            return false;
        };
        store.update(cx, |s, cx| s.remove_all(&paths, cx));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn the_folder_line_names_the_last_parts() {
        let none = |_: &Path| None;
        let line = |path: &str| folder_line(Path::new(path), none);
        assert_eq!(line(r"D:\site\contracts\2026.docx"), "site › contracts");
        assert_eq!(
            line(r"D:\work\site\contracts\2026.docx"),
            "site › contracts"
        );
        assert_eq!(line(r"D:\site\2026.docx"), "D: › site");
        assert_eq!(line(r"D:\2026.docx"), "D:");
        // From a folder with a name of its own.
        let downloads =
            |at: &Path| (at == Path::new(r"C:\Users\me\Downloads")).then(|| "Downloads".to_owned());
        let line = |path: &str| folder_line(Path::new(path), downloads);
        assert_eq!(line(r"C:\Users\me\Downloads\a.png"), "Downloads");
        assert_eq!(line(r"C:\Users\me\Downloads\b\a.png"), "Downloads › b");
    }
}
