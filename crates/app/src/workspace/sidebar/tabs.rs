//! The tab list's rows (the strip on top draws them too): a tab, its halves and buttons,
//! the buttons of the Tabs heading, and a tab dropped past the last.

use arke_core::filetype::FileKind;
use gpui::{
    AnimationExt, AnyElement, App, ClickEvent, Context, Div, MouseButton, MouseDownEvent, Pixels,
    SharedString, Stateful, Window, div, prelude::*, px, svg,
};
use rust_i18n::t;

use super::{Sidebar, here_layer, here_look};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{IconButton, IconButtonSize};
use crate::explorer::{TakesDrops as _, kind_icon};
use crate::settings::SettingsStore;
use crate::theme;
use crate::workspace::{DraggedTab, TooltipBelowExt as _, Workspace};

/// How far the edges of the stacked tabs show under its card (#318).
const STACK_EDGES: Pixels = px(8.);
/// The strip under the stacked tabs with the arrow that lists them all.
const STACK_ARROW: Pixels = px(16.);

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
        let pitch = theme::h_row_side() + theme::s_2();
        let stacked = !below
            && count >= 2
            && room.is_some_and(|room| {
                // The space under the last tab keeps its own least height (`tab-list-end`).
                let list = room - theme::s_32();
                list < pitch * 2. && list < pitch * count as f32
            });
        if self.tabs_stacked.replace(stacked) != stacked {
            self.frame_wanted.set(true);
        }
        if !stacked {
            self.tab_peek.set(None);
        }
        stacked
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
        self.tabs_glide
            .rest(tabs.rows.get(tabs.active).map(|t| t.id).as_ref());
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
        // through, and the edges would cross the card's title (#1588). A split tab is taller and
        // takes their place.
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
        let split = tabs.rows.get(shown).is_some_and(super::TabRow::is_split);
        div()
            .flex_none()
            .flex()
            .flex_col()
            .h(theme::h_row_side() + STACK_EDGES)
            .child(card)
            .when(!split, |d| {
                d.child(edge(theme::s_6())).child(edge(theme::s_12()))
            })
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
                let items = this.all_tabs_menu(crate::workspace::tabstrip::TitleFold::KEPT, cx);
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
    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
        let layout = if horizontal {
            TabLayout::Vertical
        } else {
            TabLayout::Horizontal
        };
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.tab_layout = layout, cx));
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
        // The tab may already have moved during the drag; use its current index.
        let from = self.tab_drag.tab.take().unwrap_or(dragged.ix);
        let last = self.tabs.len().saturating_sub(1);
        // The tabs after it slide over, and it glides from under the pointer to the end.
        self.tab_drag.tabs.moving();
        if let Some(tab) = self.tabs.get(from) {
            self.tab_drag
                .tabs
                .settle(tab.id, window.mouse_position(), 1.);
        }
        self.move_tab(from, last, cx);
    }
}

impl Sidebar {
    /// "+" in the Tabs heading, beside the workspaces and layout buttons: Ctrl+T's "go to" (#301).
    /// It used to be a row of its own above the tabs.
    pub(super) fn new_tab_button(&self) -> Stateful<Div> {
        let tip = format!("{} (Ctrl+T)", t!("sidebar.new_tab"));
        IconButton::new("new-tab", Icon::Plus, t!("sidebar.new_tab").into_owned())
            .size(IconButtonSize::Compact)
            .icon_color(theme::text_subtle())
            .into_div()
            .aria_keyshortcuts("Ctrl+T")
            .on_click(self.on_window(|this, _: &ClickEvent, window, cx| {
                this.open_palette(&super::super::OpenPalette, window, cx);
            }))
            .tooltip_below(tip)
    }

    /// Dual-pane tab: one row split in half, the active half tinted; clicking a half focuses that pane.
    fn tab_halves(
        &self,
        ix: usize,
        active_pane: Option<usize>,
        titles: Vec<SharedString>,
    ) -> Vec<AnyElement> {
        titles
            .into_iter()
            .enumerate()
            .map(|(pane, title)| {
                div()
                    .id(("tab-half", ix * 2 + pane))
                    .flex_1()
                    .min_w_0()
                    .h(theme::h_ctl_sm())
                    // The tab's own 4 px and this 4 make the 8 a single tab's icon starts at, so the
                    // folder icons of the two line up (#1504).
                    .pl(theme::s_4())
                    .pr(theme::s_6())
                    .flex()
                    .items_center()
                    .gap(theme::s_6())
                    .rounded(theme::r_4())
                    .when(active_pane == Some(pane), |d| d.bg(theme::signal_wash()))
                    .child(kind_icon(FileKind::Folder, theme::icon()))
                    .child(div().min_w_0().truncate().child(title))
                    .on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.activate_pane(ix, pane, window, cx);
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
                this.close_tab_with_mouse(ix, window, cx);
            }))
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
        let split = tab.is_split();
        let group = SharedString::from(format!("tab-{ix}"));
        let titles = tab.titles.clone();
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
        // Keyed by the tab's identity rather than its place: GPUI keeps the hover and tooltip
        // state per id, so a place-based id left a moved tab with the tooltip of the tab that
        // used to sit there.
        let row = div()
            .id(gpui::ElementId::from(("tab", tab.id)))
            .debug_selector(|| format!("tab-{ix}"))
            .group(group.clone())
            .h(if split {
                row_h + theme::s_8()
            } else if tab.pinned {
                // Pinned tabs are a tighter group at the top (compact rows are already as tight).
                theme::h_row_tight().min(row_h)
            } else {
                row_h
            })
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
                let glide = &self.tabs_glide;
                d.when(!glide.moving(), |d| d.child(here_layer()))
                    .child(glide.mark(here_look()))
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
            .when(!active, |d| {
                d.text_color(theme::text_muted())
                    .hover(|s| s.bg(theme::wash()).text_color(theme::text()))
            })
            // Dragging another tab over this one reorders live (workspace/tabdrag.rs); dropping on the right half
            // of the content area opens it side by side. Files dropped on a tab go into its current folder (#32).
            .map(|d| {
                let place = self.tab_drop_place(ix);
                d.children(place.spring_bar(cx)).drop_target(place)
            })
            // A tab let go over the tabs: its slot takes it (`Self::tab_drag_shell`).
            .on_click(self.on_window(move |this, _: &ClickEvent, window, cx| {
                this.activate(ix, window, cx);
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
            );
        // Title on the drag preview; both sides for dual pane.
        let drag_title = tab.full_title();
        let workspace = self.workspace.clone();
        let row = row
            .a11y(gpui::Role::Tab, drag_title.clone())
            .aria_selected(active)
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
            row.children(self.tab_halves(ix, active.then_some(tab.active_pane), titles))
        } else {
            let title = titles.into_iter().next().unwrap_or_default();
            // Home, Settings and Recycle Bin use their own page icon.
            let icon = match tab.page {
                Some(icon) => svg()
                    .path(icon.path())
                    .size(theme::icon())
                    .flex_none()
                    .text_color(theme::text_muted())
                    .into_any_element(),
                None => kind_icon(FileKind::Folder, theme::icon()),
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
        let last_pinned = tab.pinned && tabs.rows.get(ix + 1).is_none_or(|t| !t.pinned);
        let shell = self.tab_drag_shell(ix, row);
        if last_pinned && !horizontal && ix + 1 < tabs.rows.len() {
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
