// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The groups of favorites (#1272, #1026), under the ungrouped ones: each a block framed as the
//! tiles are, its title at the top and its favorites under it, drawn as they are outside of one.
//! Folded, it is one bar with how many it holds.
//!
//! Dropping anywhere in the frame puts a favorite, a tab's folder or files in the group, and the
//! whole block lights up for it. The frame itself listens for that and takes it at the end; what
//! is in it (a row, the title) hears of the same move after it and says better where. A title
//! drags its group among the others, live, as the favorites do (`pin_drag.rs`).

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, ClickEvent, Context, DragMoveEvent, Entity, MouseButton, MouseDownEvent,
    Pixels, Point, SharedString, Window, div, prelude::*, px,
};
use rust_i18n::t;

use super::sections::heading_chevron;
use super::tree::cut_off;
use super::{DraggedPin, Sidebar, SidebarAction, SidebarEvent, SidebarRow, row};
use crate::a11y::{A11yExt as _, item_label};
use crate::explorer::TakesDrops as _;
use crate::key_reorder::{KeyMove, position_text, target};
use crate::settings::{PinSlot, Settings, SettingsStore};
use crate::theme::{self, UiFont as _};
use crate::workspace::pindrop::PinDrops as _;
use crate::workspace::sidebar_keys::{Movable, NavRow};
use crate::workspace::tabdrag::{PinSnapshot, PlaceRow, crosses};
use crate::workspace::{DraggedTab, Workspace};

/// A group as the list draws it.
pub(super) struct GroupBlock {
    name: SharedString,
    /// Only its title is drawn.
    pub(super) folded: bool,
    /// Its favorites, among all in the list.
    pub(super) rows: Range<usize>,
}

/// A group being dragged by its title.
#[derive(Clone)]
struct DraggedGroup(SharedString);

/// What follows the pointer while a group is dragged: its title, where it was taken from.
struct GroupPreview(SharedString);

impl Render for GroupPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().flex().child(
            div()
                .debug_selector(|| "fav-group-lifted".to_owned())
                .max_w(theme::sidebar_full_width())
                .h(theme::h_row_side())
                .px(theme::s_12())
                .flex()
                .items_center()
                .rounded(theme::r_8())
                .bg(theme::overlay())
                .shadow(theme::elev_float())
                .ui_font()
                .text_size(theme::fs_14())
                .font_weight(theme::FW_STRONG)
                .text_color(theme::text())
                .child(div().min_w_0().truncate().child(self.0.clone())),
        )
    }
}

/// How far a row in a group is from the outside of its frame: the padding and the line.
pub(super) fn frame_inset() -> Pixels {
    theme::s_2() + px(1.)
}

/// The key of the title of the group called `name` among the sidebar's rows.
pub(super) fn group_key(name: &str) -> SharedString {
    format!("fav-group:{name}").into()
}

/// The menu of the title of the group called `name`.
fn group_menu(name: &str) -> Vec<SidebarRow> {
    vec![
        row(
            t!("menu.rename"),
            SidebarAction::RenameGroup(name.to_owned()),
        ),
        row(
            t!("sidebar.delete_group"),
            SidebarAction::DeleteGroup(name.to_owned()),
        ),
    ]
}

/// What a title does for the keyboard and screen readers: Enter folds the group or opens it, and
/// Shift+Alt with Up or Down moves it among the groups.
fn title_row(name: &SharedString, folded: bool) -> NavRow {
    let (open, expand, menu) = (name.clone(), name.clone(), name.clone());
    NavRow {
        depth: 1,
        expanded: Some(!folded),
        open: Rc::new(move |this, _, cx| this.toggle_group(&open, cx)),
        expand: Some(Rc::new(move |this, want, cx| {
            if want == folded {
                this.toggle_group(&expand, cx);
            }
        })),
        menu: Some(Rc::new(move |_, _| group_menu(&menu))),
        pin: Some(Movable::Group(name.to_string())),
        section: None,
    }
}

impl Sidebar {
    /// The groups as they are drawn now: one whose favorite is being renamed is open, so the box
    /// shows (Rename from Home).
    pub(super) fn group_blocks(&self, settings: &Settings) -> Vec<GroupBlock> {
        let mut end = settings.ungrouped();
        settings
            .favorite_groups
            .iter()
            .map(|group| {
                let rows = end..end + group.items.len();
                end = rows.end;
                GroupBlock {
                    name: group.name.clone().into(),
                    folded: group.collapsed && !self.renames_one_of(&group.items),
                    rows,
                }
            })
            .collect()
    }

    /// The groups `blocks` of the favorites `pinned`, each one item of the places' list, the first
    /// of them item `at`.
    pub(super) fn render_groups(
        &self,
        blocks: Vec<GroupBlock>,
        pinned: &[PathBuf],
        current: Option<&Path>,
        at: usize,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        blocks
            .into_iter()
            .enumerate()
            .map(|(ix, block)| {
                // A new group may be below the list's end: its box is brought into view.
                if self.group_rename_starts(&block.name) {
                    self.tiles_scroll().scroll_to_item(at + ix);
                }
                let key = PlaceRow::Group(block.name.to_string());
                let block = self.render_group(ix, &block, pinned, current, cx);
                self.favorite_drag.rows.item(key, block)
            })
            .collect()
    }

    /// Whether something dragged would go into group `ix`, whose favorites are `items`: it is over
    /// it, or it is a favorite that is in it already, its row the gap where it lands.
    fn group_takes(&self, ix: usize, items: &[PathBuf], cx: &App) -> bool {
        if let Some(slot) = self.pin_target.slot() {
            return slot.group() == Some(ix);
        }
        let drag = &self.favorite_drag;
        drag.pin_dragging
            && cx.has_active_drag()
            && !drag.is_tile_now()
            && !drag.pin_out()
            && drag
                .dragged_pin()
                .is_some_and(|pin| items.iter().any(|item| item == pin))
    }

    /// What is in the frame of a group: its title and, open, the rows of its favorites `items`.
    fn group_inside(
        &self,
        ix: usize,
        block: &GroupBlock,
        items: &[PathBuf],
        current: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut inside = vec![self.group_title(ix, block, cx)];
        if block.folded {
            return inside;
        }
        let rows = if items.is_empty() {
            vec![self.empty_hint(ix)]
        } else {
            let title = group_key(&block.name);
            self.list_rows(items, block.rows.start, Some(&title), current, cx)
        };
        // Just opened by its title: they drop in under it, like a section's.
        let (cued, cue) = &self.group_cue;
        let dropping = (cued.as_deref() == Some(&*block.name))
            .then(|| self.cue_progress(cue))
            .flatten();
        match dropping {
            Some(t) => inside.extend(crate::motion::drop_in(rows, t)),
            None => inside.extend(rows),
        }
        inside
    }

    /// Group `ix`: its frame, and the room around it.
    fn render_group(
        &self,
        ix: usize,
        block: &GroupBlock,
        pinned: &[PathBuf],
        current: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let items = &pinned[block.rows.clone()];
        let folded = block.folded;
        let lit = self.group_takes(ix, items, cx);
        // Dragged itself: its place stays, drawn as the gap where it lands.
        let gap = cx.has_active_drag() && self.favorite_drag.dragged_group() == Some(&*block.name);
        let inside = self.group_inside(ix, block, items, current, cx);
        let end = PinSlot::Group {
            group: ix,
            at: usize::MAX,
        };
        let frame = div()
            .id(("fav-group", ix))
            .debug_selector(move || format!("fav-group-{ix}"))
            .relative()
            .px(theme::s_2())
            .when(!folded, |d| d.pb(theme::s_2()))
            .rounded(theme::r_8())
            .border_1()
            .when(gap, gpui::Styled::border_dashed)
            .map(|d| {
                if lit || gap {
                    d.border_color(theme::signal_line())
                        .bg(theme::signal_wash())
                } else {
                    d.border_color(theme::line()).bg(theme::tray())
                }
            })
            .when(lit, |d| {
                d.child(
                    div()
                        .absolute()
                        .debug_selector(move || format!("fav-group-lit-{ix}")),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_2())
                    .when(gap, gpui::Styled::invisible)
                    .children(inside),
            )
            .drop_target(Workspace::favorites_gap_place(
                end,
                &format!("fav-group-{ix}"),
                self.workspace.clone(),
            ))
            .on_drag_move(
                self.on_window(move |this, e: &DragMoveEvent<DraggedTab>, _, cx| {
                    this.pin_hover_at(end, e, cx);
                }),
            )
            .on_drag_move(
                self.on_window(move |this, e: &DragMoveEvent<DraggedPin>, _, cx| {
                    this.pin_hover_at(end, e, cx);
                }),
            )
            .with_pin_drops(&self.workspace)
            .on_drop(
                self.on_window(move |this, dragged: &DraggedPin, window, cx| {
                    this.drop_pin_in_list(dragged, end, window, cx);
                }),
            );
        div()
            .id(("fav-group-place", ix))
            // Not squeezed by a list that scrolls. The room around the frame is the group's too,
            // so a dragged one let go between two of them lands.
            .flex_none()
            .py(theme::s_2())
            .on_drag_move(
                self.on_window(move |this, e: &DragMoveEvent<DraggedGroup>, _, cx| {
                    this.group_over(ix, e, cx);
                }),
            )
            .on_drop(self.on_window(|this, _: &DraggedGroup, _, cx| {
                this.keep_pins(cx);
                cx.notify();
            }))
            .child(frame)
            .into_any_element()
    }

    /// The tooltip of a group's title that is cut off: all of it, as on the rows.
    fn title_tip(&self, name: &str, folded: bool, cx: &App) -> Option<SharedString> {
        let count = if folded { theme::s_20() } else { Pixels::ZERO };
        let chrome = theme::s_8() * 2. + theme::s_4() * 2. + theme::icon_sm() + count;
        let room = self.places_width() - frame_inset() * 2. - chrome;
        cut_off(name, theme::FW_STRONG, room, cx)
    }

    /// A group's title. A click folds the group or opens it (remembered), and it drags the group.
    fn group_title(&self, ix: usize, block: &GroupBlock, cx: &mut Context<Self>) -> AnyElement {
        let (name, folded, count) = (&block.name, block.folded, block.rows.len());
        let renaming = self.group_rename_box(name);
        let cut_tip = if renaming.is_none() {
            self.title_tip(name, folded, cx)
        } else {
            None
        };
        let (cued, cue) = &self.group_cue;
        let cue = (cued.as_deref() == Some(&**name)).then_some(cue);
        let key = group_key(name);
        let (toggled, menu_of) = (name.clone(), name.clone());
        let workspace = self.workspace.clone();
        let title = div()
            .id(key.clone())
            .debug_selector(move || format!("fav-group-title-{ix}"))
            .a11y_lazy(gpui::Role::TreeItem, || {
                item_label(name, &[tn!("info.items", count)])
            })
            .aria_level(0)
            .aria_expanded(!folded)
            // Its favorites' rows are read as under it.
            .a11y_tree_row(Some(&key), None)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_4())
            .h(theme::h_row_side())
            .px(theme::s_8())
            .rounded(theme::r_8())
            .cursor_pointer()
            .text_size(theme::fs_14())
            .child(match renaming {
                Some(input) => crate::place_names::rename_box(input),
                None => div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(theme::FW_STRONG)
                    .text_color(theme::text())
                    .child(name.clone())
                    .into_any_element(),
            })
            .when(folded, |d| {
                d.child(
                    div()
                        .debug_selector(move || format!("fav-group-count-{ix}"))
                        .flex_none()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(arke_core::format::format_count(count)),
                )
            })
            .child(heading_chevron(&format!("fav-group-{ix}"), folded, cue))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.toggle_group(&toggled, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |_, e: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(SidebarEvent::OpenMenu {
                        position: e.position,
                        items: group_menu(&menu_of),
                    });
                }),
            )
            .on_drag(DraggedGroup(name.clone()), move |dragged, grab, _, cx| {
                start_group_drag(&workspace, dragged, grab, cx)
            })
            .when(!folded, |d| self.title_drops(ix, d))
            .when_some(cut_tip, |d, tip| d.tooltip(crate::workspace::tooltip(tip)));
        let of = name.clone();
        self.nav_row(
            title,
            key,
            false,
            move || title_row(&of, folded),
            self.workspace.clone(),
        )
        .into_any_element()
    }

    /// Over the title of open group `ix`, what is dragged goes first in the group; the frame
    /// around it takes the drop.
    fn title_drops(
        &self,
        ix: usize,
        title: gpui::Stateful<gpui::Div>,
    ) -> gpui::Stateful<gpui::Div> {
        let first = PinSlot::Group { group: ix, at: 0 };
        title
            .drop_target(Workspace::favorites_gap_place(
                first,
                &format!("fav-group-title-{ix}"),
                self.workspace.clone(),
            ))
            .on_drag_move(
                self.on_window(move |this, e: &DragMoveEvent<DraggedTab>, _, cx| {
                    this.pin_hover_at(first, e, cx);
                }),
            )
            .on_drag_move(
                self.on_window(move |this, e: &DragMoveEvent<DraggedPin>, _, cx| {
                    this.pin_over_list(first, e, cx);
                }),
            )
    }

    /// What open group `ix` shows while it has no favorites.
    fn empty_hint(&self, ix: usize) -> AnyElement {
        let end = PinSlot::Group {
            group: ix,
            at: usize::MAX,
        };
        div()
            .id("fav-group-hint")
            .debug_selector(move || format!("fav-group-hint-{ix}"))
            .flex_none()
            .h(theme::h_row_side())
            .px(theme::s_8())
            .flex()
            .items_center()
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(t!("sidebar.group_empty").into_owned()),
            )
            .on_drag_move(
                self.on_window(move |this, e: &DragMoveEvent<DraggedPin>, _, cx| {
                    this.pin_over_list(end, e, cx);
                }),
            )
            .into_any_element()
    }

    /// Folds the group called `name` to its title, or opens it (remembered).
    fn toggle_group(&mut self, name: &str, cx: &mut Context<Self>) {
        self.group_cue.0 = Some(name.to_owned());
        self.group_cue.1.fire();
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.toggle_favorite_group(name), cx);
        });
        cx.notify();
    }
}

/// A drag of a group starts, its title taken hold of at `grab`: the favorites as they are are
/// kept, for Esc to put back. Returns what follows the pointer.
fn start_group_drag(
    workspace: &gpui::WeakEntity<Workspace>,
    dragged: &DraggedGroup,
    grab: Point<Pixels>,
    cx: &mut App,
) -> Entity<GroupPreview> {
    let _ = workspace.update(cx, |ws, cx| {
        let origin = PinSnapshot::of(&SettingsStore::global(cx).read(cx).settings);
        ws.sidebar.update(cx, |s, cx| {
            let drag = &mut s.favorite_drag;
            drag.start_group(dragged.0.to_string(), grab);
            drag.pin_dragging = true;
            drag.origin = Some(origin);
            cx.notify();
        });
        cx.notify();
    });
    cx.new(|_| GroupPreview(dragged.0.clone()))
}

/// Moves the group called `name` to place `to` among the groups.
fn move_group(name: &str, to: usize, cx: &mut Context<Workspace>) {
    SettingsStore::global(cx).update(cx, |s, cx| {
        s.update(|st| st.move_favorite_group(name, to), cx);
    });
    cx.notify();
}

impl Workspace {
    /// A group dragged over group `over`: it takes that one's place once the pointer is past its
    /// middle, coming from where it is, as the rows do.
    fn group_over(&self, over: usize, e: &DragMoveEvent<DraggedGroup>, cx: &mut Context<Self>) {
        if !e.bounds.contains(&e.event.position) || self.sidebar.read(cx).favorite_drag.moved_now()
        {
            return;
        }
        let name = e.drag(cx).0.clone();
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let Some(from) = settings.group_named(&name) else {
            return;
        };
        let (at, block) = (e.event.position.y, e.bounds);
        let (start, len) = (block.top().into(), block.size.height.into());
        if !crosses(from, over, at.into(), start, len) {
            return;
        }
        self.sidebar.read(cx).favorite_drag.rows.moving();
        move_group(&name, over, cx);
        self.sidebar.update(cx, |s, _| s.favorite_drag.mark_moved());
    }

    fn toggle_group(&self, name: &str, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |s, cx| s.toggle_group(name, cx));
        cx.notify();
    }

    /// Shift+Alt with the arrows on a group's title: it moves among the groups, and screen readers
    /// are told where it went.
    pub(in crate::workspace) fn move_group_by_key(
        &self,
        name: &str,
        to: KeyMove,
        cx: &mut Context<Self>,
    ) {
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let count = settings.favorite_groups.len();
        let Some(place) = settings
            .group_named(name)
            .and_then(|at| target(at, count, to))
        else {
            return;
        };
        move_group(name, place, cx);
        self.moved_by_key(item_label(name, &[position_text(place, count)]), cx);
    }

    /// The same on the favorite `path` of the list, at `slot`: within its group or among the
    /// ungrouped ones, and past the end of those on into the next open group. Screen readers are
    /// told the group too when it is another one.
    pub(in crate::workspace) fn move_listed_by_key(
        &mut self,
        path: &Path,
        slot: PinSlot,
        to: KeyMove,
        cx: &mut Context<Self>,
    ) {
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let Some(to) = settings.key_slot(slot, to) else {
            return;
        };
        self.move_pin(path, to, cx);
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let Some(now) = settings.listed_slot(path) else {
            return;
        };
        let (PinSlot::Tile(at) | PinSlot::List(at) | PinSlot::Group { at, .. }) = now;
        let place = position_text(at, settings.beside(now));
        let said = if now.group() == slot.group() {
            place
        } else {
            match settings.favorite_group(path) {
                Some(group) => item_label(&group.name, &[place]),
                None => item_label(&t!("sidebar.no_group"), &[place]),
            }
        };
        self.moved_by_key(said, cx);
    }

    /// "New group…" in a favorite's menu: a group with the favorite at `path` in it, whose title is
    /// at once the box to name it in. Left as it is, it keeps the name it was made with.
    pub(super) fn new_favorite_group(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let places = Arc::clone(&self.active_view().read(cx).places);
        let mut name = String::new();
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| name = st.add_favorite_group(&t!("sidebar.new_group_name"), path, &places),
                cx,
            );
        });
        self.start_group_rename(&name, window, cx);
    }

    /// Gives the group called `name` the name `typed`; the keyboard's cursor stays on its title.
    pub(super) fn rename_group(&self, name: &str, typed: &str, cx: &mut Context<Self>) {
        let mut now = None;
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| now = st.rename_favorite_group(name, typed), cx);
        });
        let mut cursor = self.sidebar.read(cx).keys.cursor.borrow_mut();
        if let Some(now) = now
            && *cursor == Some(group_key(name))
        {
            *cursor = Some(group_key(&now));
        }
    }

    /// Moves the favorite at `path` into the group called `group`, or out of the one it is in.
    pub(super) fn move_favorite_to_group(
        &self,
        path: PathBuf,
        group: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let places = Arc::clone(&self.active_view().read(cx).places);
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.move_to_group(&path, group, &places), cx);
        });
        crate::workspace::flash_pin(path);
        cx.notify();
    }
}

/// "Move to group ›" of the favorite at `path`: the groups, the one it is in checked, then "No
/// group" while it is in one, and "New group…".
pub(super) fn group_rows(path: &Path, settings: &Settings) -> Vec<SidebarRow> {
    let is_in = settings.favorite_group(path).map(|group| &*group.name);
    let to = |group: Option<&str>| SidebarAction::MoveToGroup {
        path: path.to_path_buf(),
        now: group == is_in,
        group: group.map(str::to_owned),
    };
    let groups = settings.favorite_groups.iter();
    let mut rows: Vec<SidebarRow> = groups
        .map(|group| row((&*group.name).into(), to(Some(&group.name))))
        .collect();
    if is_in.is_some() {
        rows.push(row(t!("sidebar.no_group"), to(None)));
    }
    rows.push(row(
        t!("sidebar.new_group"),
        SidebarAction::NewGroup(path.to_path_buf()),
    ));
    rows
}
