// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The pane bar as the user arranged it (`layout.rs`): the navigation group at its start when it
//! was moved here (#707), the menu each arrangeable button opens with a right click (Shift+F10 or
//! the Menu key from the keyboard), and Shift+Alt with Left or Right moving the button the
//! keyboard is on (R-2), with what screen readers are told ("Cut, 3 of 7").
//!
//! Both panes of a split tab draw the same arrangement. The menus themselves are the window's
//! (`workspace/arrange.rs`): the pane asks for one with [`ExplorerEvent::LayoutMenu`].

use gpui::{
    AnyElement, App, ClickEvent, Context, MouseButton, MouseDownEvent, Pixels, Point, Window, div,
    prelude::*,
};
use rust_i18n::t;

use super::view::buttons::{ghost_button, ghost_button_signal};
use super::{Explorer, ExplorerEvent, GoBack, GoForward, Refresh};
use crate::assets::Icon;
use crate::key_reorder::KeyMove;
use crate::layout::marks::{self, Mark};
use crate::layout::{EditLayout, Item, Region};
use crate::settings::SettingsStore;
use crate::theme;

/// The pen that opens the layout editor ([`EditLayout`]), last in the navigation group wherever
/// it is.
pub(crate) fn edit_layout_button() -> impl IntoElement {
    ghost_button(
        "edit-layout",
        Icon::Rename,
        true,
        t!("layout.edit"),
        |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            window.dispatch_action(Box::new(EditLayout), cx);
        },
    )
}

impl Explorer {
    /// Whether this pane notes where it draws what the layout editor arranges: the active side
    /// of a split tab only, which the editor's handles go over.
    pub(super) const fn marks_here(&self) -> bool {
        !self.pane.split || self.pane.active
    }

    /// `el`, noting where it is drawn as `mark` for the layout editor, from this pane only when
    /// it is the one the editor arranges ([`Self::marks_here`]).
    fn mark_here<E: ParentElement + Styled>(&self, el: E, mark: Mark) -> E {
        if self.marks_here() {
            marks::mark(el, mark)
        } else {
            el
        }
    }

    /// The pane's first row (`top_bar.rs`), after the navigation group while it was moved here
    /// (#707). The group's buttons are the row's first stops for the keyboard (`toolbar.rs`).
    pub(super) fn render_pane_bar(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bar = if self.display.bar.nav_in_pane(marks::on()) {
            let held = self.toolbar.focus.is_focused(window);
            self.toolbar
                .begin_lead(held, held && window.last_input_was_keyboard());
            let nav = self.render_pane_nav(cx);
            let row = self.render_pane_row(window, cx);
            div()
                .flex()
                .flex_none()
                .items_center()
                .pl(theme::s_8())
                .children(nav)
                // The row as it is drawn alone, stretched over the rest.
                .child(div().flex_1().min_w_0().flex().flex_col().child(row))
                .into_any_element()
        } else {
            self.render_pane_row(window, cx)
        };
        // Where the pages put their search box (`top_bar.rs`), from the bar's own edge.
        let measured = self.measure_pane_bar(cx);
        let wrap = || div().relative().flex().flex_col().flex_none();
        // The layout editor's place for the navigation group, and where it draws its own bar
        // (the other side of a split tab too, `layout/marks.rs`).
        if marks::on() {
            let mark = if self.marks_here() {
                Mark::PaneBar
            } else {
                Mark::OtherPaneBar
            };
            // As tall as the editor's bar over it, which wraps in a narrow pane, with the margin
            // it keeps above and below (`edit_layout.rs`, `bar_area`).
            let room = marks::bar_room() + theme::s_8();
            marks::mark(wrap().min_h(room).children(measured).child(bar), mark).into_any_element()
        } else if let Some(measured) = measured {
            wrap().child(measured).child(bar).into_any_element()
        } else {
            bar
        }
    }

    /// The navigation group's buttons put at the start of the pane bar, before Up (#707), in
    /// their order: Back and Forward for this pane's own history, Refresh and the pen, each
    /// unless hidden (while the layout editor is open the hidden ones too, faded). Their right
    /// click is the history (Back, Forward) or the group's menu, as in the sidebar.
    pub(super) fn render_pane_nav(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let editing = marks::on();
        let drawn = self.display.bar.nav_drawn(editing);
        if drawn.is_empty() {
            return None;
        }
        let (can_back, can_forward, can_refresh) = self.nav_state();
        let history = |back: bool| {
            cx.listener(move |_, e: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                cx.emit(ExplorerEvent::HistoryMenu {
                    back,
                    position: e.position,
                });
            })
        };
        let buttons: Vec<AnyElement> = drawn
            .into_iter()
            .map(|item| {
                let el = match item {
                    Item::Back => self
                        .mark_here(div(), Mark::Item(Item::Back))
                        .on_mouse_down(MouseButton::Right, history(true))
                        .child(ghost_button(
                            "back",
                            Icon::ArrowLeft,
                            can_back,
                            crate::commands::with_key(t!("nav.back"), "go_back", cx),
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.go_back(&GoBack, window, cx);
                            }),
                        ))
                        .into_any_element(),
                    Item::Forward => self
                        .mark_here(div(), Mark::Item(Item::Forward))
                        .on_mouse_down(MouseButton::Right, history(false))
                        .child(ghost_button(
                            "forward",
                            Icon::ArrowRight,
                            can_forward,
                            crate::commands::with_key(t!("nav.forward"), "go_forward", cx),
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.go_forward(&GoForward, window, cx);
                            }),
                        ))
                        .into_any_element(),
                    Item::Refresh => self.bar_item(
                        Item::Refresh,
                        ghost_button_signal(
                            "refresh",
                            Icon::Refresh,
                            self.refresh_tinted(),
                            can_refresh,
                            crate::commands::with_key(t!("nav.refresh"), "refresh", cx),
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.refresh(&Refresh, window, cx);
                            }),
                        ),
                        cx,
                    ),
                    _ => self.bar_item(Item::EditLayout, edit_layout_button(), cx),
                };
                if self.display.bar.shows(item) {
                    el
                } else {
                    div().opacity(0.35).child(el).into_any_element()
                }
            })
            .collect();
        Some(
            div()
                .debug_selector(|| "pane-nav".to_owned())
                .flex()
                .flex_none()
                .items_center()
                .gap(theme::s_2())
                .children(buttons)
                .into_any_element(),
        )
    }

    /// `el`, the pane bar's button for `item`, with the right click that opens its menu.
    pub(super) fn bar_item(
        &self,
        item: Item,
        el: impl IntoElement,
        cx: &Context<Self>,
    ) -> AnyElement {
        // Where the layout editor finds it (`layout/marks.rs`).
        self.mark_here(div(), Mark::Item(item))
            .flex()
            .flex_none()
            .items_center()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.open_bar_menu(Some(item), e.position, false, cx);
                }),
            )
            .child(el)
            .into_any_element()
    }

    /// A right click on the pane bar where no button of its own takes it (the room between its
    /// buttons, View options, "⋯"): the bar's menu, without the rows for one button.
    pub(super) fn bar_space(el: gpui::Div, cx: &Context<Self>) -> gpui::Div {
        el.on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, e: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.open_bar_menu(None, e.position, false, cx);
            }),
        )
    }

    /// The buttons of `region` drawn in this pane now, in their order, whether or not they fit
    /// (what folds into "⋯" keeps its place): where Shift+Alt and "Move left" or "Move right"
    /// move a button among them.
    pub(super) fn bar_shown(&self, region: Region) -> Vec<Item> {
        let bar = &self.display.bar;
        match region {
            Region::PaneActions => {
                let present = self.actions_present();
                bar.actions
                    .iter()
                    .copied()
                    .filter(|item| present.contains(item) && bar.shows(*item))
                    .collect()
            }
            Region::PaneTools => bar
                .tools
                .iter()
                .copied()
                .filter(|item| {
                    let present = match item {
                        Item::Sort => !self.search.mode,
                        Item::Sync => self.pane.pair_toggles && self.pane.syncable,
                        Item::Compare => self.pane.pair_toggles,
                        _ => true,
                    };
                    // Hidden, the view switcher still has View options in its place.
                    present && (bar.shows(*item) || *item == Item::View)
                })
                .collect(),
            // The navigation group's buttons put here, which move among themselves.
            Region::Nav => bar.nav.iter().copied().filter(|i| bar.shows(*i)).collect(),
            Region::Sidebar => Vec::new(),
        }
    }

    /// Asks the window for the pane bar's menu at `position`, for `item` (or the bar itself).
    pub(super) fn open_bar_menu(
        &mut self,
        item: Option<Item>,
        position: Point<Pixels>,
        by_key: bool,
        cx: &mut Context<Self>,
    ) {
        let shown = item.map_or_else(Vec::new, |item| self.bar_shown(item.region()));
        cx.emit(ExplorerEvent::LayoutMenu {
            item,
            shown,
            position,
            by_key,
        });
    }

    /// Shift+Alt with Left, Right, Home or End on the pane bar's button `id`: it moves among the
    /// buttons of its segment drawn now, the keyboard stays on it, and screen readers are told
    /// where it went. `false` for a button that doesn't move (Up, the navigation group, "⋯").
    pub(super) fn move_bar_button(
        &mut self,
        id: &'static str,
        to: KeyMove,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(item) = Item::of_button(id).filter(|item| item.orderable()) else {
            return false;
        };
        let shown = self.bar_shown(item.region());
        let mut moved = None;
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| moved = crate::layout::move_among(st, item, &shown, to),
                cx,
            );
        });
        if let Some((place, count)) = moved {
            self.tell_bar(crate::layout::moved_text(item, place, count), cx);
        }
        true
    }

    /// Tells screen readers `text` from the pane bar (a button moved, hidden or shown, the bar
    /// reset).
    pub(crate) fn tell_bar(&mut self, text: String, cx: &mut Context<Self>) {
        self.toolbar.said = Some(text);
        cx.notify();
    }
}
