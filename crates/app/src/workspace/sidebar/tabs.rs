// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The tab list's rows (the strip on top draws them too): a tab, its halves and buttons,
//! the buttons of the Tabs heading, and a tab dropped past the last.

use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnimationExt, AnyElement, App, ClickEvent, Context, Div, MouseButton, MouseDownEvent, Pixels,
    SharedString, Stateful, Window, canvas, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::{Sidebar, TabRow, beside_look, here_layer, here_look};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{IconButton, IconButtonSize};
use crate::explorer::TakesDrops as _;
use crate::settings::SettingsStore;
use crate::theme;
use crate::workspace::{DraggedTab, TooltipBelowExt as _, Workspace};

/// How far the edges of the stacked tabs show under its card (#318).
const STACK_EDGES: Pixels = px(8.);
/// The strip under the stacked tabs with the arrow that lists them all.
const STACK_ARROW: Pixels = px(16.);
/// How many tabs the list keeps room for when the tabs lead the sidebar and the line under them
/// wasn't dragged.
const TABS_LEAD_ROWS: usize = 5;

impl Sidebar {
    /// The active tab is scrolled into view in the vertical tab list each time it changes (opened,
    /// switched to with keys), and again when the list changes height. Only as far as needed: a
    /// tab already in view stays where it is. Uses last frame's layout, like the tab strip on top.
    pub(super) fn reveal_tab(&self, active: usize) {
        let scroll = &self.tabs_scroll;
        let reveal = (active, scroll.bounds().size.height);
        if self.tabs_revealed.get() == Some(reveal) || reveal.1 <= px(0.) {
            return;
        }
        if scroll.bounds_for_item(active).is_some() {
            self.tabs_revealed.set(Some(reveal));
            scroll.scroll_to_item(active);
        } else {
            // Just opened, so not laid out yet: once more next frame (the list is drawn, so it
            // will be, and this doesn't repeat).
            self.frame_wanted.set(true);
        }
    }

    /// Whether the vertical tabs are drawn as a stack (#318): the sidebar has less room for them
    /// than two rows and they don't all fit, so the places above keep theirs. Decided on the
    /// room the last frame gave the list, which is the same either way (`TabLayoutCache::
    /// list_room`). Not with sections below the tabs, which share that room. A change of mind
    /// asks for one more frame, drawn the new way.
    pub(super) fn tabs_stacked(&self, below: bool) -> bool {
        let count = self.props.tabs.rows.len();
        let room = self.props.tabs.layout.borrow().list_room();
        let stacked = !below && Self::stacks(count, room);
        if self.tabs_stacked.replace(stacked) != stacked {
            self.frame_wanted.set(true);
        }
        if !stacked {
            self.tab_peek.set(None);
        }
        stacked
    }

    /// Whether `count` tabs are a stack in `room` (see [`Self::tabs_stacked`]).
    fn stacks(count: usize, room: Option<Pixels>) -> bool {
        let pitch = theme::h_row_side() + theme::s_2();
        count >= 2
            && room.is_some_and(|room| {
                // The space under the last tab keeps its own least height (`tab-list-end`),
                // which is none once the tabs scroll.
                let list = room - Self::end_strip_least(count, Some(room));
                list < pitch * 2. && list < pitch * count as f32
            })
    }

    /// Drawn after the list and the space under it: the room they got just now, which is what
    /// [`Self::tabs_stacked`] goes by in the next frame. Where that comes to something else than
    /// what is being drawn, it asks for that frame: the places above may have changed height with
    /// nothing else to draw after it (the layout editor closing).
    pub(super) fn room_check(&self, stacked: bool) -> AnyElement {
        let count = self.props.tabs.rows.len();
        let layout = Rc::clone(&self.props.tabs.layout);
        let least = Self::end_strip_least(count, layout.borrow().list_room());
        canvas(
            move |_, window, _| {
                let room = layout.borrow().list_room();
                if Self::stacks(count, room) != stacked
                    || Self::end_strip_least(count, room) != least
                {
                    window.request_animation_frame();
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_0()
        .into_any_element()
    }

    /// The least height of the space under the last tab (`tab-list-end`, #1631): a strip to drop
    /// a tab on while there is room to spare, none once the tabs scroll, where it only cut the
    /// last tab short. Decided from the tabs' own height against the `room` (what
    /// `TabLayoutCache::list_room` says, the same with the strip or without), so it doesn't
    /// change its own answer.
    pub(super) fn end_strip_least(count: usize, room: Option<Pixels>) -> Pixels {
        let pitch = theme::h_row_side() + theme::s_2();
        match room {
            Some(room) if pitch * count as f32 > room - theme::s_32() => px(0.),
            _ => theme::s_32(),
        }
    }

    /// What [`Self::render_tab_stack`] shows of the tabs: one, and the edges of the others.
    fn tab_stack_front(&self, cx: &mut Context<Self>) -> Div {
        let tabs = &self.props.tabs;
        let count = tabs.rows.len();
        let peek = self
            .tab_peek
            .get()
            .filter(|&ix| ix < count && ix != tabs.active);
        self.tab_peek.set(peek);
        let shown = peek.unwrap_or(tabs.active);
        self.tabs_glide[0].rest(tabs.rows.get(tabs.active).map(|t| t.id).as_ref());
        let (turn, from_below) = self.tab_turn.get();
        // The active tab is a card by its highlight; one turned to gets an outline.
        let card = div()
            .relative()
            .flex_none()
            .when(peek.is_some(), |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(theme::r_8())
                        .border_1()
                        .border_color(theme::line_strong()),
                )
            })
            .child(self.render_tab(shown, false, cx));
        let card = if turn > 0 && crate::motion::enabled() {
            let dy = if from_below { 10. } else { -10. };
            gpui::AnimationExt::with_animation(
                card,
                gpui::ElementId::NamedInteger("tab-stack-turn".into(), turn),
                crate::motion::enter(),
                move |el, t| crate::motion::slide_in(el, t, 0., dy),
            )
            .into_any_element()
        } else {
            card.into_any_element()
        };
        // The tabs under the card: two edges, each a little narrower, showing below it as a stack
        // seen from the front does. Only what shows is drawn: the surfaces let what is under them
        // through, and the edges would cross the card's title (#1588).
        let edge = |inset: Pixels| {
            div()
                .relative()
                .flex_none()
                .h(STACK_EDGES / 2.)
                .overflow_hidden()
                .child(
                    div()
                        .absolute()
                        .left(inset)
                        .right(inset)
                        .bottom_0()
                        .h(theme::r_8() * 2.)
                        .rounded(theme::r_8())
                        .border_1()
                        .border_color(theme::line_strong())
                        .bg(theme::wash()),
                )
        };
        div()
            .flex_none()
            .flex()
            .flex_col()
            .h(theme::h_row_side() + STACK_EDGES)
            .child(card)
            .child(edge(theme::s_6()))
            .child(edge(theme::s_12()))
    }

    /// The vertical tabs as a stack: the tab shown as a card, the edges of the others under it,
    /// and under them an arrow that lists them all. The wheel over the stack turns its cards, a
    /// tab a notch, without switching: a click on the card switches to the tab it shows, and once
    /// the pointer leaves the card shows the active tab again.
    pub(super) fn render_tab_stack(&self, cx: &mut Context<Self>) -> AnyElement {
        // Under the edges: a slim strip with an arrow that lists every tab.
        let more = div()
            .id("tab-stack-more")
            .debug_selector(|| "tab-stack-more".to_owned())
            .a11y_button(t!("tabs.all"))
            .h(STACK_ARROW)
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::r_4())
            .cursor_pointer()
            .hover(|s| s.bg(theme::wash_strong()))
            .child(
                svg()
                    .path(Icon::ChevronRight.path())
                    .size(px(12.))
                    .text_color(theme::text_subtle())
                    .with_transformation(gpui::Transformation::rotate(gpui::radians(
                        std::f32::consts::FRAC_PI_2,
                    ))),
            )
            .tooltip_below(t!("tabs.all").into_owned())
            .on_click(self.on_window(|this, e: &ClickEvent, _, cx| {
                let fold = crate::workspace::tabstrip::TitleFold::KEPT;
                let items = this.all_tabs_menu(0..this.tabs.len(), fold, cx);
                this.open_sidebar_menu(e.position(), items, cx);
            }));
        div()
            .id("tab-stack")
            .debug_selector(|| "tab-stack".to_owned())
            .a11y(
                gpui::Role::TabList,
                super::super::saved::tabs_label_of(self.props.workspace_name.clone()),
            )
            .flex_none()
            .flex()
            .flex_col()
            .on_drop(self.on_window(Workspace::drop_tab_at_end))
            .on_scroll(cx.listener(|this, e: &gpui::ScrollEvent, _, cx| {
                cx.stop_propagation();
                let (later, steps) = this.wheel_steps(e);
                if steps > 0 {
                    this.turn_tabs(later, steps, cx);
                }
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered && let Some(peek) = this.tab_peek.take() {
                    // Back to the active tab, from the side it is on.
                    let (turn, _) = this.tab_turn.get();
                    this.tab_turn.set((turn + 1, this.props.tabs.active > peek));
                    this.tab_wheel.set(px(0.));
                    cx.notify();
                }
            }))
            .h(Workspace::tab_stack_height())
            .child(self.tab_stack_front(cx))
            .child(more)
            .into_any_element()
    }

    /// Which way and by how many cards the wheel event `e` turns the stack (down: `later`): a
    /// line a card, and with smooth scrolling a card a row's height, the rest kept for the next
    /// event.
    fn wheel_steps(&self, e: &gpui::ScrollEvent) -> (bool, usize) {
        match e.delta {
            gpui::ScrollDelta::Lines(lines) => {
                self.tab_wheel.set(px(0.));
                (lines.y < 0., usize::from(lines.y != 0.))
            }
            gpui::ScrollDelta::Pixels(p) => {
                let row = theme::h_row_side();
                let mut moved = self.tab_wheel.get() - p.y;
                let later = moved > px(0.);
                let mut steps = 0;
                while moved.abs() >= row {
                    moved = if later { moved - row } else { moved + row };
                    steps += 1;
                }
                self.tab_wheel.set(moved);
                (later, steps)
            }
        }
    }

    /// Turns the stack's cards by `steps` tabs, to later ones or earlier, not past the first or
    /// the last.
    fn turn_tabs(&mut self, later: bool, steps: usize, cx: &mut Context<Self>) {
        let tabs = &self.props.tabs;
        let last = tabs.rows.len().saturating_sub(1);
        let from = self.tab_peek.get().unwrap_or(tabs.active);
        let to = if later {
            from.saturating_add(steps).min(last)
        } else {
            from.saturating_sub(steps)
        };
        if to == from {
            return;
        }
        self.tab_peek.set((to != tabs.active).then_some(to));
        let (turn, _) = self.tab_turn.get();
        self.tab_turn.set((turn + 1, later));
        cx.notify();
    }
}

/// Moves the tabs to `layout`, the one place a click on a tab layout button or menu item goes
/// through. Nothing else writes the layout while the window runs (splitting a tab, resizing the
/// window and folding the strip's buttons only draw differently), so the log line says which
/// control changed it when a report says the tabs moved on their own (#2105).
pub(in crate::workspace) fn set_tab_layout(
    layout: crate::settings::TabLayout,
    from: &str,
    cx: &mut App,
) {
    log::info!("tabs moved to {layout:?} from {from}");
    SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.tab_layout = layout, cx));
}

/// Toggles tabs between the sidebar and the top. `horizontal` is the current layout.
pub(in crate::workspace) fn tab_layout_button(horizontal: bool) -> Stateful<Div> {
    use crate::settings::TabLayout;
    let tip = if horizontal {
        t!("sidebar.tabs_to_side")
    } else {
        t!("sidebar.tabs_to_top")
    }
    .to_string();
    IconButton::new(
        "toggle-tab-layout",
        if horizontal {
            Icon::TabsSide
        } else {
            Icon::TabsTop
        },
        tip.clone(),
    )
    .size(IconButtonSize::Compact)
    .icon_color(theme::text_subtle())
    .into_div()
    // Apart from the Workspaces button beside it (two overlapping windows, which reads as a
    // split view): a click a little off it moved the tabs instead of opening the workspaces.
    .ml(theme::s_6())
    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
        let layout = if horizontal {
            TabLayout::Vertical
        } else {
            TabLayout::Horizontal
        };
        set_tab_layout(layout, "the tab layout button", cx);
    })
    .tooltip_below(tip)
}

impl Workspace {
    /// Height the vertical tab list keeps when the sidebar runs out of room: what the stack they
    /// turn into takes (#318), so the places above get the same room either way and the choice
    /// between list and stack doesn't change what it is decided on (`Sidebar::tabs_stacked`).
    /// A single tab keeps its row.
    pub(super) fn tab_list_min_height(tabs: usize) -> Pixels {
        match tabs {
            0 => px(0.),
            1 => theme::h_row_side() + theme::s_2(),
            _ => Self::tab_stack_height(),
        }
    }

    /// Height the tab list keeps with the tabs first in the sidebar and its line not dragged: up
    /// to [`TABS_LEAD_ROWS`] tabs, so the sections below them don't squeeze the list to three
    /// rows (#1866).
    pub(super) fn tab_lead_min_height(tabs: usize) -> Pixels {
        let rows = (theme::h_row_side() + theme::s_2()) * tabs.min(TABS_LEAD_ROWS) as f32;
        Self::tab_list_min_height(tabs).max(rows)
    }

    /// The tab stack's height: the card, the edges under it and the strip with the arrow.
    pub(super) fn tab_stack_height() -> Pixels {
        theme::h_row_side() + STACK_EDGES + STACK_ARROW
    }

    /// Drops a tab onto empty space in the tab strip or list: moves it to the end.
    pub(in crate::workspace) fn drop_tab_at_end(
        &mut self,
        dragged: &DraggedTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_tab_on_strip(None, true, dragged, window, cx);
    }
}

impl Sidebar {
    /// "+" in the Tabs heading, beside the workspaces and layout buttons: Ctrl+T's "go to" (#301).
    /// It used to be a row of its own above the tabs.
    pub(super) fn new_tab_button(&self, cx: &gpui::App) -> Stateful<Div> {
        let (name, command) = crate::workspace::palette_overlay::new_tab_button_hint(cx);
        let tip = crate::commands::with_key(&name, command, cx);
        IconButton::new("new-tab", Icon::Plus, name)
            .size(IconButtonSize::Compact)
            .icon_color(theme::text_subtle())
            .into_div()
            .when_some(crate::commands::key_now(command, cx), |d, key| {
                d.aria_keyshortcuts(key)
            })
            .on_click(self.on_window(|this, _: &ClickEvent, window, cx| {
                this.open_palette(&super::super::OpenPalette, window, cx);
            }))
            .tooltip_below(tip)
    }

    /// The folder's own icon of each side of `tab` (#1176), as its favorite has it (#274): asked
    /// of the same cache each frame the tab is drawn, which reads it in the background. `None`
    /// under a page, in an archive, off the local disks, or until it is in.
    pub(in crate::workspace) fn tab_icons(
        &self,
        tab: &TabRow,
        cx: &mut Context<Self>,
    ) -> Vec<Option<Arc<gpui::RenderImage>>> {
        let asked: Vec<Option<&Path>> = tab
            .folders
            .iter()
            .zip(&tab.archives)
            .map(|(folder, archive)| folder.as_deref().filter(|_| archive.is_none()))
            .collect();
        if asked.iter().all(Option::is_none) {
            return vec![None; asked.len()];
        }
        let owner = cx.entity_id();
        let paths = asked.iter().flatten().copied();
        let mut found = self
            .folder_icons(owner, paths, theme::icon(), cx)
            .into_iter();
        asked
            .iter()
            .map(|folder| folder.and_then(|_| found.next().flatten()))
            .collect()
    }

    /// What side `pane` of `tab` is drawn with: its folder's own icon (`custom`), else the icon
    /// of a folder or of an archive.
    pub(in crate::workspace) fn tab_icon(
        tab: &TabRow,
        pane: usize,
        custom: Option<Arc<gpui::RenderImage>>,
    ) -> AnyElement {
        match custom {
            Some(image) => crate::explorer::file_icon(image, theme::icon()),
            None => tab.folder_icon(pane),
        }
    }

    /// Dual-pane tab: one row split in half, the active half tinted; clicking a half focuses that
    /// pane. The row is as tall as any other (#2394), so a half is a small control's height, or
    /// the row's where that is lower (compact density).
    fn tab_halves(
        &self,
        ix: usize,
        row_h: Pixels,
        active_pane: Option<usize>,
        tab: &TabRow,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut icons = self.tab_icons(tab, cx).into_iter();
        tab.titles
            .iter()
            .cloned()
            .enumerate()
            .map(|(pane, title)| {
                let icon = Self::tab_icon(tab, pane, icons.next().flatten());
                div()
                    .id(("tab-half", ix * 2 + pane))
                    .debug_selector(move || format!("tab-half-{ix}-{pane}"))
                    .flex_1()
                    .min_w_0()
                    .h(theme::h_ctl_sm().min(row_h))
                    // The tab's own 4 px and this 4 make the 8 a single tab's icon starts at, so the
                    // folder icons of the two line up (#1504).
                    .pl(theme::s_4())
                    .pr(theme::s_6())
                    .flex()
                    .items_center()
                    .gap(theme::s_6())
                    .rounded(theme::r_4())
                    .when(active_pane == Some(pane), |d| d.bg(theme::signal_wash()))
                    .child(icon)
                    .child(div().min_w_0().truncate().child(title))
                    .on_click(self.on_window(move |this, e: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.tab_clicked(ix, Some(pane), e.click_count(), window, cx);
                    }))
                    .into_any_element()
            })
            .collect()
    }

    fn tab_pin_button(&self, ix: usize) -> IconButton {
        IconButton::new(
            ("tab-pin", ix),
            Icon::Pin,
            t!("sidebar.unpin_tab").into_owned(),
        )
        .size(IconButtonSize::Small)
        .icon_color(theme::text_subtle())
        .tooltip(crate::workspace::tooltip(
            t!("sidebar.unpin_tab").to_string(),
        ))
        .on_click(self.on_window(move |this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            this.toggle_pin(ix, cx);
        }))
    }

    fn tab_close_button(&self, ix: usize) -> IconButton {
        IconButton::new(("tab-close", ix), Icon::Close, t!("sidebar.close_tab").into_owned())
            .size(IconButtonSize::Small)
            .icon_color(theme::text_subtle())
            // Every icon-only button says what it does, as the pin beside it does.
            .tooltip(crate::workspace::tooltip(
                t!("sidebar.close_tab").to_string(),
            ))
            .on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                // The next tab comes under the pointer: a second click there isn't a double
                // click on it (#471).
                this.tab_drag.clicked = None;
                this.close_tab_with_mouse(ix, window, cx);
            }))
    }

    /// What a press on tab `ix` does, wherever on it: go to it, close it (middle button) or open
    /// its menu.
    fn tab_presses(&self, ix: usize, el: Stateful<Div>) -> Stateful<Div> {
        el.on_click(self.on_window(move |this, e: &ClickEvent, window, cx| {
            this.tab_clicked(ix, None, e.click_count(), window, cx);
        }))
        .on_mouse_down(
            MouseButton::Middle,
            self.on_window(move |this, _: &MouseDownEvent, window, cx| {
                // Pinned tabs don't close by accident; unpin first.
                if !this.tabs.get(ix).is_some_and(|t| t.pinned) {
                    this.close_tab_with_mouse(ix, window, cx);
                }
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            self.on_window(move |this, e: &MouseDownEvent, _, cx| {
                let items = this.tab_menu(ix, cx);
                this.open_sidebar_menu(e.position, items, cx);
            }),
        )
    }

    /// A sidebar tab with the space under it, which takes presses as the tab does and lights it,
    /// so nothing between two tabs is dead (#2414). The space is laid over the list's own gap:
    /// the tabs stay where they are. The `last` one has none under it, or the list would scroll by
    /// that much.
    fn with_gap(&self, ix: usize, id: u64, last: bool, tab: AnyElement) -> AnyElement {
        let group = SharedString::from(format!("tab-{ix}"));
        if last {
            return div().group(group).child(tab).into_any_element();
        }
        let gap = theme::s_2();
        let space = div()
            .id(("tab-gap", id))
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .h(gap)
            .cursor_pointer();
        div()
            .relative()
            .group(group)
            .pb(gap)
            .mb(-gap)
            .child(tab)
            .child(self.tab_presses(ix, space))
            .into_any_element()
    }

    /// One tab, in the sidebar's list or on the strip on top (tabs on top: the strip's style,
    /// wider, joined to the paper at the bottom). `strip_close` says the strip shows its close
    /// button (it is the active tab, or under the pointer).
    #[expect(
        clippy::too_many_lines,
        reason = "one tab's look, drag and menu together"
    )]
    pub(in crate::workspace) fn render_tab(
        &self,
        ix: usize,
        strip_close: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tabs = &self.props.tabs;
        let Some(tab) = tabs.rows.get(ix) else {
            return div().into_any_element();
        };
        let active = ix == tabs.active;
        let beside = tabs.beside == Some(ix);
        let split = tab.is_split();
        let group = SharedString::from(format!("tab-{ix}"));
        let close_button = self.tab_close_button(ix);
        let horizontal = Workspace::horizontal_tabs(cx);
        // Tabs on top: the close button sits over the end of the tab and takes its room from the
        // title only where it shows (the active tab, the one under the pointer), so the other
        // titles keep it (#533). The title doesn't move, its end is cut sooner.
        let floating_close = horizontal && !tab.pinned;
        let close_shown = floating_close && strip_close;
        // Sidebar tabs follow the density like the other sidebar rows (#438); the top strip's
        // tabs fill its bar and keep their height.
        let row_h = if horizontal {
            theme::h_row()
        } else {
            theme::h_row_side()
        };
        // Pinned tabs are a tighter group at the top (compact rows are already as tight). A split
        // tab is as tall as the others, so splitting moves no tab below it (#2394).
        let row_h = if tab.pinned {
            theme::h_row_tight().min(row_h)
        } else {
            row_h
        };
        // Keyed by the tab's identity rather than its place: GPUI keeps the hover and tooltip
        // state per id, so a place-based id left a moved tab with the tooltip of the tab that
        // used to sit there.
        let row = div()
            .id(gpui::ElementId::from(("tab", tab.id)))
            .debug_selector(|| format!("tab-{ix}"))
            // In the sidebar the space under the tab is of the group too (`Self::with_gap`).
            .when(horizontal, |d| d.group(group.clone()))
            .h(row_h)
            .when(tab.pinned, |d| d.text_size(theme::fs_13()))
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_4())
            .pl(if split { theme::s_4() } else { theme::s_8() })
            .pr(if close_shown {
                theme::s_6() + super::super::tabstrip::close_room()
            } else {
                theme::s_6()
            })
            .rounded(theme::r_8())
            .cursor_pointer()
            // Slides from the old position after a reorder (the offset is relative).
            .relative()
            // The active tab shares the paper surface with the list.
            .when(active, |d| {
                // Drawn by the tab once its highlight has travelled here (#605).
                let glide = &self.tabs_glide[usize::from(tabs.beside.is_some_and(|b| b < ix))];
                d.when(!glide.moving(), |d| d.child(here_layer()))
                    .child(glide.mark(here_look()))
                    .text_color(theme::text())
            })
            // The tab the other side shows, the same way, quieter: it isn't the one in use.
            .when(beside, |d| {
                let glide = &self.tabs_glide[usize::from(tabs.active < ix)];
                d.when(!glide.moving(), |d| {
                    d.child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(theme::r_8())
                            .bg(beside_look().fill),
                    )
                })
                .child(glide.mark(beside_look()))
                .text_color(theme::text())
            })
            // Asked for again in the background (middle click): fades out from the accent color.
            .when_some(tab.flash, |d, serial| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(theme::r_8())
                        .with_animation(
                            ("tab-flash", serial as usize),
                            gpui::Animation::new(crate::motion::FLASH),
                            |el, t| el.bg(theme::blend(theme::signal_wash(), theme::clear(), t)),
                        ),
                )
            })
            .when(!active && !beside, |d| {
                let lit = |s: gpui::StyleRefinement| s.bg(theme::wash()).text_color(theme::text());
                d.text_color(theme::text_muted()).map(|d| {
                    if horizontal {
                        d.hover(lit)
                    } else {
                        d.group_hover(group.clone(), lit)
                    }
                })
            })
            // Dragging another tab over this one reorders live (workspace/tabdrag.rs); dropping on the right half
            // of the content area opens it side by side. Files dropped on a tab go into its current folder (#32).
            .map(|d| {
                let place = self.tab_drop_place(ix);
                d.children(place.spring_bar(cx)).drop_target(place)
            })
            // A tab let go over the tabs: its slot takes it (`Self::tab_drag_shell`).
            .map(|d| self.tab_presses(ix, d));
        // Title on the drag preview; both sides for dual pane.
        let drag_title = tab.full_title();
        let workspace = self.workspace.clone();
        let row = row
            .a11y(gpui::Role::Tab, drag_title.clone())
            .aria_selected(active || beside)
            // A tab's title is only the folder's name (cut off in a narrow tab): the full path is
            // on hover, in the sidebar and on the strip alike. A pinned tab, drawn narrow, shows
            // its full title there too (#873) and tells a screen reader that it is pinned.
            .when_some(
                tab.description(),
                gpui::StatefulInteractiveElement::aria_description,
            )
            .when_some(tab.hover_text(), |d, tip| {
                d.tooltip(crate::workspace::tooltip(tip))
            });
        let row = row.on_drag(
            DraggedTab {
                ix,
                title: drag_title,
                page: tab.page,
                root: tab.root(tab.active_pane).cloned(),
            },
            move |dragged, grab, _, cx| {
                let _ = workspace.update(cx, |ws, cx| {
                    ws.note_tabs_origin();
                    ws.tab_drag.tab = Some(dragged.ix);
                    if let Some(tab) = ws.tabs.get(dragged.ix) {
                        ws.tab_drag.tabs.lift(tab.id, grab);
                    }
                    cx.notify();
                });
                cx.new(|_| dragged.clone())
            },
        );
        let row = if split {
            let active_pane = active.then_some(tab.active_pane);
            row.children(self.tab_halves(ix, row_h, active_pane, tab, cx))
        } else {
            let title = tab.titles.first().cloned().unwrap_or_default();
            // Home, Settings and Recycle Bin use their own page icon.
            let icon = if let Some(icon) = tab.page {
                super::page_visual(icon)
            } else {
                let custom = self.tab_icons(tab, cx).into_iter().next().flatten();
                Self::tab_icon(tab, 0, custom)
            };
            // A pinned tab being renamed: the title is the box it is typed in.
            let title = match self.tab_rename_input(tab.id) {
                Some(input) => crate::place_names::rename_box(input),
                None => div()
                    .debug_selector(move || format!("tab-title-{ix}"))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(title)
                    .into_any_element(),
            };
            row.gap(theme::s_8()).child(icon).child(title)
        };
        let row = if tab.pinned {
            // Pinned: a pin instead of the close button, always shown; clicking it unpins.
            row.child(self.tab_pin_button(ix))
        } else if floating_close {
            row.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(theme::s_6())
                    .flex()
                    .items_center()
                    // Shown at once where hover styles see the pointer; the title gives way from
                    // the next frame, once the strip saw the pointer there too (`strip_watch`).
                    .when(!close_shown, |d| {
                        d.invisible().group_hover(group, gpui::Styled::visible)
                    })
                    .child(close_button),
            )
        } else {
            row.child(
                // Close button only on the active tab or on hover.
                div()
                    .flex_none()
                    .when(!active, |d| {
                        d.invisible().group_hover(group, gpui::Styled::visible)
                    })
                    .child(close_button),
            )
        };
        let last = ix + 1 >= tabs.rows.len();
        let last_pinned = tab.pinned && tabs.rows.get(ix + 1).is_none_or(|t| !t.pinned);
        let shell = self.tab_drag_shell(ix, row);
        let shell = if horizontal {
            shell
        } else {
            self.with_gap(ix, tab.id, last, shell)
        };
        if last_pinned && !horizontal && !last {
            // A hairline under the pinned group sets it apart from the other tabs.
            div()
                .flex()
                .flex_col()
                .gap(theme::s_2())
                .child(shell)
                .child(
                    div()
                        .h(px(1.))
                        .mx(theme::s_8())
                        .my(theme::s_2())
                        .bg(theme::line()),
                )
                .into_any_element()
        } else {
            shell
        }
    }
}
