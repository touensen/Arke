// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The full sidebar's column: the places over the tab list, the line between them that
//! sets their heights, and the lists that scroll on their own. The sections come in the order
//! the user arranged (`layout.rs`); sections moved after the tabs are drawn below them, in a list
//! of their own.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, ClickEvent, Context, Div, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels,
    ScrollHandle, SharedString, Stateful, div, prelude::*, px,
};

use super::Sidebar;
use super::sections::{section_id, section_label, section_rule};
use super::tabs::tab_layout_button;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::drop_policy::Target as DropTarget;
use crate::layout::Item;
use crate::settings::{SettingsStore, SidebarSection};
use crate::splitter::{DragEnd, Splitter};
use crate::theme;
use crate::workspace::Workspace;
use crate::workspace::sidebar_keys::{NavRow, Part};
use crate::workspace::tabdrag::PlaceRow;

/// How much more readily the tab list shrinks than the places above it when the sidebar runs out
/// of room (flex shrink factors): it gives way to its minimum before the places shrink.
pub(in crate::workspace) const TABS_GIVE_WAY: f32 = 1000.;

/// `items` in `list`, scrolling on its own inside `frame` (which sets its size). A row cut off by the
/// bottom edge is dimmed, the more of it is hidden the more, so it reads as going on below rather
/// than broken. (A gradient over it can't match the Mica background.)
pub(in crate::workspace) fn scrolling(
    list: Stateful<Div>,
    items: Vec<AnyElement>,
    scroll: &ScrollHandle,
    frame: Div,
) -> Div {
    scrolling_over(None, list, items, scroll, frame)
}

/// [`scrolling`], with `under` drawn before the list, under its rows (the highlight travelling
/// to the current row, [`crate::motion::Glide::layer`]).
fn scrolling_over(
    under: Option<AnyElement>,
    list: Stateful<Div>,
    items: Vec<AnyElement>,
    scroll: &ScrollHandle,
    frame: Div,
) -> Div {
    let dimmed = cut_rows(scroll, items.len());
    let items = items
        .into_iter()
        .zip(dimmed.clone())
        .map(|(item, cut)| match cut {
            Some(opacity) => div()
                .debug_selector(|| "cut-row".to_owned())
                .flex()
                .flex_col()
                .opacity(opacity)
                .child(item)
                .into_any_element(),
            None => item,
        });
    // Dimmed by where the rows were last frame: with the window another height, or more or fewer
    // rows, others are cut off now, so they are drawn once more. After the list, which it asks.
    let check = {
        let scroll = scroll.clone();
        gpui::canvas(
            move |_, window, _| {
                if cut_rows(&scroll, dimmed.len()) != dimmed {
                    window.request_animation_frame();
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_0()
    };
    frame
        .flex()
        .flex_col()
        .children(under)
        .child(
            list.flex_initial()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .children(items),
        )
        .child(check)
}

/// How each of the `count` rows of a scrolling list is dimmed, where it was laid out last
/// ([`cut_opacity`]).
fn cut_rows(scroll: &ScrollHandle, count: usize) -> Vec<Option<f32>> {
    // Row positions are laid out unscrolled; the edges in those terms follow the current scroll. A
    // row cut off at either edge fades by how much of it is hidden, so the top reads like the
    // bottom instead of a hard cut.
    // The wheel may have pushed the offset past the ends; it is only brought back as the list is
    // laid out (#1055).
    let offset = scroll.offset().y.clamp(-scroll.max_offset().y, px(0.));
    let view = (
        scroll.bounds().top() - offset,
        scroll.bounds().bottom() - offset,
    );
    // Only rows: the tiles are one item, which would fade whole with a sliver of it cut off.
    let tallest = theme::h_row_side() * 1.6;
    (0..count)
        .map(|ix| {
            scroll
                .bounds_for_item(ix)
                .filter(|b| b.size.height <= tallest)
                .and_then(|b| cut_opacity((b.top(), b.size.height), view))
        })
        .collect()
}

/// The opacity of a row (its top and height) that an edge of the view (top and bottom) cuts off;
/// `None` for one wholly in view or out of it.
pub(super) fn cut_opacity(row: (Pixels, Pixels), view: (Pixels, Pixels)) -> Option<f32> {
    let ((top, height), (above, below)) = (row, view);
    let bottom = top + height;
    let hidden = if top < below && bottom > below + px(0.5) {
        (bottom - below) / height
    } else if bottom > above && top < above - px(0.5) {
        (above - top) / height
    } else {
        return None;
    };
    Some(CUT_ROW_OPACITY.0 + CUT_ROW_OPACITY.1 * (1. - hidden.clamp(0., 1.)))
}

/// Opacity of a row cut off at the bottom of a scrolling list: base plus this much times the
/// visible fraction.
const CUT_ROW_OPACITY: (f32, f32) = (0.2, 0.5);

/// Under the sticky Home row while the places are scrolled down: a hairline with a soft shadow
/// below it, so the tiles and rows read as going on under it rather than starting cut off (on a
/// dark theme the shadow alone hardly shows). It takes no clicks.
fn scroll_shadow() -> AnyElement {
    let shade: gpui::Hsla = theme::scrim().into();
    div()
        .debug_selector(|| "sidebar-scroll-shadow".to_owned())
        .absolute()
        .top_0()
        // The sidebar's whole width, past its padding.
        .left(-theme::s_12())
        .right(-theme::s_8())
        .h(theme::s_8())
        .border_t_1()
        .border_color(theme::line())
        .bg(gpui::linear_gradient(
            180.,
            gpui::linear_color_stop(shade, 0.),
            gpui::linear_color_stop(gpui::Hsla { a: 0., ..shade }, 1.),
        ))
        .into_any_element()
}

/// Where the sidebar's sections go, in the order arranged (R-10): the tabs (in the sidebar) part
/// them into the places above the tabs and the ones below, each list scrolling on its own. The
/// Home row stays above the places, still while they scroll, while it is the first section shown.
pub(in crate::workspace) struct SectionRuns {
    /// The Home row is drawn above the places' list, not in it.
    pub(in crate::workspace) sticky_home: bool,
    /// The sections drawn above the tabs (or all of them, with the tabs on top), hidden ones too:
    /// each knows to draw nothing then.
    pub(in crate::workspace) above: Vec<Item>,
    /// The sections drawn below the tabs.
    pub(in crate::workspace) below: Vec<Item>,
    /// The list above the tabs is drawn: something there is shown, or nothing below them is
    /// either while the layout editor is open (the list keeps its place for a section dragged
    /// back). Otherwise, with nothing in it, it isn't: no empty room above the tabs.
    pub(in crate::workspace) above_drawn: bool,
    /// The list below the tabs is drawn: something there is shown.
    pub(in crate::workspace) below_drawn: bool,
}

impl SectionRuns {
    /// The runs as arranged now, with the tabs on top (`horizontal`) or in the sidebar.
    pub(in crate::workspace) fn of(horizontal: bool, cx: &App) -> Self {
        let Some(store) = SettingsStore::try_global(cx) else {
            return Self {
                sticky_home: true,
                above: crate::layout::Region::Sidebar
                    .items()
                    .iter()
                    .copied()
                    .filter(|i| !crate::layout::fits_foot(*i))
                    .collect(),
                below: Vec::new(),
                above_drawn: true,
                below_drawn: false,
            };
        };
        let s = &store.read(cx).settings;
        // The Shelf and the Recycle Bin have the bottom row (`foot.rs`), unless they were moved
        // among the sections.
        let order = crate::layout::sections(s);
        let shown = |item: &Item| !crate::layout::is_hidden(*item, s);
        let tabs_at = if horizontal {
            None
        } else {
            order.iter().position(|i| *i == Item::Tabs)
        };
        let (mut above, below): (Vec<Item>, Vec<Item>) = match tabs_at {
            Some(ix) => (order[..ix].to_vec(), order[ix + 1..].to_vec()),
            None => (
                order.iter().copied().filter(|i| *i != Item::Tabs).collect(),
                Vec::new(),
            ),
        };
        let first = order
            .iter()
            .find(|i| shown(i) && (**i != Item::Tabs || !horizontal))
            .copied();
        // While the layout editor is open Home is a row of the list like the other sections, so
        // dragging it doesn't change what the sidebar is made of under the drag.
        let editing = crate::layout::marks::on();
        let sticky_home = !editing && first == Some(Item::Home);
        if sticky_home {
            above.retain(|i| *i != Item::Home);
        }
        // With every section hidden the lists aren't drawn (no empty room above the tabs); while
        // the layout editor is open the hidden sections are drawn too, faded, where they are.
        let below_drawn = below.iter().any(shown) || (editing && !below.is_empty());
        let above_drawn = above.iter().any(shown) || (editing && !above.is_empty());
        Self {
            sticky_home,
            above,
            below,
            above_drawn,
            below_drawn,
        }
    }
}

/// A hidden section's place while the layout editor is open: its icon and name, faded, where
/// the editor puts its handle (`layout/marks.rs`), which shows it again.
fn hidden_section_row(item: Item) -> AnyElement {
    use crate::layout::marks::{Mark, mark};
    let key = item.key();
    mark(div(), Mark::Item(item))
        .debug_selector(move || format!("hidden-section-{key}"))
        .flex_none()
        .h(theme::h_row_side())
        .mx(theme::s_8())
        .px(theme::s_8())
        .flex()
        .items_center()
        .gap(theme::s_8())
        .opacity(0.4)
        .child(
            gpui::svg()
                .path(super::super::edit_layout::item_icon(item).path())
                .flex_none()
                .size(theme::icon())
                .text_color(theme::text_muted()),
        )
        .child(
            div()
                .text_size(theme::fs_13())
                .text_color(theme::text_muted())
                .child(item.name()),
        )
        .into_any_element()
}

impl Sidebar {
    /// Whether the Home row is drawn above the places, still while they scroll (see
    /// [`SectionRuns`]).
    pub(in crate::workspace) fn home_sticky(cx: &App) -> bool {
        SectionRuns::of(Workspace::horizontal_tabs(cx), cx).sticky_home
    }

    /// The rows of `sections`, in their order, for one of the places' lists. Only the first drawn
    /// has a rule above it, and only under the tabs when they have no line of their own
    /// (`below_tabs`): one line parts the places from the tabs, none parts a place from the next.
    #[expect(
        clippy::too_many_lines,
        reason = "each section in turn, with its rules, its rows and its faded place when hidden"
    )]
    fn place_rows(
        &self,
        sections: &[Item],
        below_tabs: bool,
        current: Option<&std::path::Path>,
        places: &[crate::shell::Place],
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let this_pc_collapsed = settings.is_collapsed(SidebarSection::ThisPc);
        let this_pc_hidden = settings.is_hidden(SidebarSection::ThisPc);
        let network_collapsed = settings.is_collapsed(SidebarSection::Network);
        let network_hidden = settings.is_hidden(SidebarSection::Network);
        let shelf_hidden = settings.is_hidden(SidebarSection::Shelf);
        let recycle_hidden = settings.is_hidden(SidebarSection::RecycleBin);
        let favorites_hidden = settings.is_hidden(SidebarSection::Favorites);
        // Whether the favorites draw a list of folder rows (not just tiles, or a heading folded).
        let favorites_listed = !favorites_hidden
            && !settings.is_collapsed(SidebarSection::Favorites)
            && !settings.pinned.is_empty();
        // While the layout editor is open, a hidden section keeps its place, faded, and a folded
        // one is open: its drives are arranged there too (#1262).
        let editing = crate::layout::marks::on();
        let this_pc_collapsed = this_pc_collapsed && !editing;
        let network_collapsed = network_collapsed && !editing;
        self.place_starts.borrow_mut().clear();
        let mut items: Vec<AnyElement> = Vec::new();
        let mut pins_end = None;
        // Where each section's rows start, for the layout editor's slides.
        let mut starts: Vec<(Item, usize)> = Vec::new();
        // The section drawn last: the Recycle Bin and the Shelf right under the favorites read as
        // theirs, as before they were sections of their own (#1026).
        let mut last: Option<Item> = None;
        // Whether the rows drawn last belong to the favorites' block: the favorites themselves, or
        // the Recycle Bin and the Shelf in a run that starts right under them. A run that starts
        // elsewhere (the Shelf moved to the top) stays top-level rows (#2040).
        let mut in_favorites_block = false;
        for section in sections {
            starts.push((*section, items.len()));
            let drawn_before = items.len();
            let rule = below_tabs && items.is_empty();
            let under_favorites = in_favorites_block
                && matches!(last, Some(Item::Favorites | Item::RecycleBin | Item::Shelf));
            // Their icon lines up with the favorites' rows (after a tree chevron's room) only
            // under a list of them; as a section of their own, with Home's and the headings'
            // (#1028).
            let indented = under_favorites && favorites_listed;
            match section {
                Item::Home => {
                    if let Some(row) = self.render_home_button(true, cx) {
                        if rule {
                            items.push(section_rule("open-home"));
                        }
                        items.push(row.into_any_element());
                    } else if editing {
                        items.push(hidden_section_row(Item::Home));
                    }
                }
                Item::Favorites => {
                    if favorites_hidden && editing {
                        items.push(hidden_section_row(Item::Favorites));
                    }
                    let offset = items.len();
                    let (pins, start) = self.render_pins(current, rule, offset, cx);
                    items.extend(pins);
                    if let Some(start) = start {
                        self.drop_in(SidebarSection::Favorites, &mut items, offset + start);
                    }
                    pins_end = Some(items.len());
                }
                Item::RecycleBin => {
                    if recycle_hidden {
                        if editing {
                            items.push(hidden_section_row(Item::RecycleBin));
                        }
                    } else {
                        if rule {
                            items.push(section_rule("open-recycle"));
                        }
                        items.push(self.render_recycle_section(indented, cx));
                    }
                }
                // The Shelf's rows (#323, #1028).
                Item::Shelf => {
                    if shelf_hidden {
                        if editing {
                            items.push(hidden_section_row(Item::Shelf));
                        }
                    } else {
                        if rule {
                            items.push(section_rule("shelf-row"));
                        }
                        items.extend(self.render_shelf(indented, cx));
                    }
                }
                Item::ThisPc => {
                    // Hidden (#323): no row of the current folder to scroll to.
                    if this_pc_hidden {
                        if editing {
                            items.push(hidden_section_row(Item::ThisPc));
                        }
                        continue;
                    }
                    if rule {
                        items.push(section_rule(section_id(SidebarSection::ThisPc).0));
                    }
                    items.push(
                        self.section_header(
                            SidebarSection::ThisPc,
                            this_pc_collapsed,
                            Vec::new(),
                            cx,
                        )
                        .into_any_element(),
                    );
                    if !this_pc_collapsed {
                        let start = items.len();
                        self.render_this_pc(places, current, network_hidden, &mut items, cx);
                        self.drop_in(SidebarSection::ThisPc, &mut items, start);
                    }
                }
                Item::Network => {
                    // Hidden (#387): no heading, rows or add button.
                    if !network_hidden {
                        self.render_network(
                            places,
                            current,
                            network_collapsed,
                            rule,
                            &mut items,
                            cx,
                        );
                    } else if editing {
                        items.push(hidden_section_row(Item::Network));
                    }
                }
                _ => {}
            }
            if items.len() > drawn_before {
                in_favorites_block = match section {
                    Item::Favorites => true,
                    Item::RecycleBin | Item::Shelf => under_favorites,
                    _ => false,
                };
                last = Some(*section);
            }
        }
        // Under the favorites, rows move with them: a row more or less in the list moves them all.
        if let Some(end) = pins_end
            && self.favorite_drag.rows.wanted()
        {
            let after: Vec<AnyElement> = items.drain(end..).collect();
            items.extend(
                after
                    .into_iter()
                    .enumerate()
                    .map(|(ix, row)| self.favorite_drag.rows.item(PlaceRow::After(ix), row)),
            );
        }
        // While the layout editor moves the sections, or the drives in one, each row slides with
        // its section or its drive.
        if self.sections_flip.wanted() {
            let places = self.place_starts.borrow();
            let section_of = |ix: usize| {
                let (section, start) = starts
                    .iter()
                    .rev()
                    .find(|(_, start)| *start <= ix)
                    .copied()
                    .unwrap_or((Item::Home, 0));
                places
                    .iter()
                    .rev()
                    .find(|(at, _)| *at <= ix)
                    .filter(|(at, _)| *at >= start)
                    .map_or((section, 0, ix - start), |(at, key)| {
                        (section, *key, ix - at)
                    })
            };
            items = items
                .into_iter()
                .enumerate()
                .map(|(ix, row)| self.sections_flip.row(section_of(ix), row))
                .collect();
        }
        items
    }

    /// The tabs' heading: its title and the saved workspace's name, New tab, the workspaces and
    /// the button that puts the tabs on top. A section of its own, which Shift+Alt with Up and
    /// Down and its menu move among the others (R-10). `count`: how many tabs there are, shown
    /// after the title while they are stacked.
    fn tabs_heading(&self, count: Option<usize>, cx: &gpui::App) -> AnyElement {
        let layout = &self.props.tabs.layout;
        let lists = crate::saved_workspaces::WorkspaceStore::try_global(cx)
            .is_some_and(|store| !store.read(cx).workspaces().list().is_empty());
        // The tabs don't collapse: they are what's open (hiding the whole sidebar makes room).
        // New tab is a button in the heading, so the row it took goes to the tabs (#301).
        let header = div()
            .id("tabs-header")
            .debug_selector(|| "tabs-header".to_owned())
            .a11y(
                gpui::Role::Heading,
                super::super::saved::tabs_label_of(self.props.workspace_name.clone()),
            )
            // With workspaces saved, a click lists them, as on the current one's icon at the foot.
            .when(lists, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(theme::wash()))
                    .child(self.heading_at.noted())
                    .on_click(self.on_window(|this, _: &ClickEvent, _, cx| {
                        this.open_workspace_list(super::foot::ListAt::Heading, cx);
                    }))
            })
            // Where the layout editor finds the tabs' section (`layout/marks.rs`).
            .map(|d| {
                use crate::layout::marks::{Mark, mark};
                mark(d, Mark::Item(Item::Tabs))
            })
            .relative()
            .flex()
            .flex_none()
            .items_center()
            // Fixed, so the pin zone taking its place doesn't move the tabs; a row tall in every
            // density, like the other headings.
            .h(theme::h_row_side())
            .rounded(theme::r_8())
            .child(super::super::tabmove::area_recorder(
                layout,
                super::super::tabmove::AreaPart::ListHead,
            ))
            .on_mouse_down(
                MouseButton::Right,
                self.on_window(|this, e: &MouseDownEvent, _, cx| {
                    let items = this.tabs_heading_menu(cx);
                    this.open_sidebar_menu(e.position, items, cx);
                }),
            )
            .map(|d| match self.pin_drop_zone() {
                // Dragging an unpinned tab: the heading turns into the pin zone.
                Some(zone) => d.child(zone.flex_1().min_w_0()),
                None => d
                    // The saved workspace this window shows is what the tabs are (#269). The line
                    // above is the split between the places and the tabs, so no rule here.
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .child(self.heading_workspace(cx).unwrap_or_else(|| {
                                section_label("tabs-header", Icon::TabsSide, t!("sidebar.tabs"))
                                    .into_any_element()
                            }))
                            .children(count.map(|n| {
                                div()
                                    .debug_selector(|| "tabs-count".to_owned())
                                    .ml(theme::s_4())
                                    .px(theme::s_6())
                                    .rounded(theme::R_FULL)
                                    .bg(theme::wash_strong())
                                    .text_size(theme::fs_12())
                                    .text_color(theme::text_subtle())
                                    .child(n.to_string())
                            })),
                    )
                    .child(self.new_tab_button(cx))
                    .child(tab_layout_button(false)),
            });
        self.nav_row(
            header,
            SharedString::from("section-tabs-header"),
            false,
            || NavRow {
                depth: 0,
                expanded: None,
                // The saved workspaces; without any, nothing: the tabs are the rows under it,
                // reached with the mouse or Ctrl+Tab.
                open: Rc::new(move |this, _, cx| {
                    if lists {
                        this.open_workspace_list(super::foot::ListAt::Heading, cx);
                    }
                }),
                expand: None,
                menu: Some(Rc::new(|this, cx| this.tabs_heading_menu(cx))),
                pin: None,
                section: Some(Item::Tabs),
            },
            self.workspace.clone(),
        )
        .into_any_element()
    }

    /// The places, then the tabs with their heading (with tabs in the sidebar), in the order the
    /// sections were arranged ([`SectionRuns`]).
    #[expect(
        clippy::too_many_lines,
        reason = "the places, then the tabs with their heading, read top to bottom"
    )]
    pub(in crate::workspace) fn render_places_and_tabs(
        &self,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let Some(view) = self.props.view.clone() else {
            return div().id("sidebar");
        };
        self.snap_tile_rows();
        if let Some((row, part)) = self.keys.start_frame() {
            self.reveal_row(row, part);
        }
        let current = self.here(cx);
        let places = Arc::clone(&view.read(cx).places);
        // Places (pins, This PC, Network) and the vertical tab list each scroll on their own. When
        // they don't both fit, the tab list gives way first, down to three tabs, so opening many
        // tabs doesn't squeeze the places; only then do the places shrink too. The tabs never
        // fall below the fold, where nothing showed they were there. With room to spare, nothing
        // changes: the places take their height and the tabs follow right under them.
        let horizontal = Workspace::horizontal_tabs(cx);
        let runs = SectionRuns::of(horizontal, cx);
        // The favorites, their list and the Shelf.
        self.favorite_drag
            .tiles
            .frame(self.favorite_drag.pin_dragging);
        self.favorite_drag
            .rows
            .frame(self.favorite_drag.pin_dragging);
        // The current folder's highlight travels to its row (or tile) when it changes (#605).
        self.places_glide.target(current.as_ref());
        self.tiles_below.set(runs.below.contains(&Item::Favorites));
        // This PC or Network sets it again where it is drawn.
        self.here_row.set(None);
        let items = self.place_rows(&runs.above, false, current.as_deref(), &places, cx);
        // The tabs come first: the line is under them and sets their height, not the places'. It
        // sets the sections apart from them, so the first has no rule of its own (#2267).
        let lead = Self::tabs_lead(cx);
        self.keys.enter(Part::Below);
        let below_items = self.place_rows(&runs.below, !lead, current.as_deref(), &places, cx);
        self.reveal_here();
        self.keys.enter(Part::Foot);
        let foot = self.render_foot(cx);
        self.keys.enter(Part::Above);
        // After the favorites are drawn: whether the current folder is one of them is known.
        let this_pc_open = {
            let settings = &SettingsStore::global(cx).read(cx).settings;
            !settings.is_collapsed(SidebarSection::ThisPc)
                && !settings.is_hidden(SidebarSection::ThisPc)
        };
        if this_pc_open {
            self.schedule_follow(current.as_ref(), &places, cx);
        }
        // The tiles and rows went under the Home row: a shadow there says so.
        let scrolled = self.places_scroll.offset().y < px(-0.5);
        let places_list = div()
            .id("sidebar-places")
            .flex()
            .flex_col()
            .gap(theme::s_2());
        // The line between the places and the tabs dragged (now, or before): the places take
        // at most that height, as far as the tabs' three rows leave room.
        let split = (!horizontal).then(|| self.places_split(cx)).flatten();
        let places_area = scrolling_over(
            Some(self.places_glide.layer(self.places_scroll.clone())),
            places_list,
            items,
            &self.places_scroll,
            div()
                .debug_selector(|| "sidebar-places-frame".to_owned())
                // The layout editor's sidebar region reaches to its rows (`layout/marks.rs`).
                .map(|d| {
                    use crate::layout::marks::{Mark, mark};
                    mark(d, Mark::SidebarPlaces)
                })
                // With tabs on top there is nothing below, so the places fill the sidebar.
                .when(horizontal, gpui::Styled::flex_1)
                .when(!horizontal, gpui::Styled::flex_initial)
                // The dragged height is an upper limit: shorter places leave the line right under
                // them (#453), and it goes back down as they grow. Style only, one layout pass.
                .when_some(split, gpui::Styled::max_h)
                // At least two rows stay visible, so it's clear this part scrolls too.
                .min_h(theme::h_row_side() * 2.),
        )
        .relative()
        .when(scrolled, |d| d.child(scroll_shadow()))
        // A drag resting near the top or bottom scrolls the places.
        .children(crate::explorer::places_edge_scroller(
            self.places_scroll.clone(),
            cx,
        ))
        // The same scrollbar as the tab list's (#427), in the gutter beside the rows, clear of the
        // tiles' frames when it widens, and only while the places don't fit.
        .child(
            crate::scrollbar::scrollbar(self.places_scroll.clone(), Rc::clone(&self.places_bar))
                .right(-theme::s_8()),
        );
        let sidebar = div().id("sidebar");
        // Where nothing under the pointer takes a drop in the sidebar, the drop policy says so.
        let sidebar = crate::explorer::report_nothing(sidebar, DropTarget::SidebarSpace)
            .a11y(gpui::Role::Tree, t!("a11y.sidebar"))
            .key_context("Sidebar")
            .track_focus(&self.focus)
            .on_action(self.on_window(Workspace::sidebar_up))
            .on_action(self.on_window(Workspace::sidebar_down))
            .on_action(self.on_window(Workspace::sidebar_first))
            .on_action(self.on_window(Workspace::sidebar_last))
            .on_action(self.on_window(Workspace::sidebar_in))
            .on_action(self.on_window(Workspace::sidebar_out))
            .on_action(crate::press_guard::once(
                self.on_window(Workspace::sidebar_open),
            ))
            .on_action(self.on_window(Workspace::sidebar_leave))
            .on_action(self.on_window(Workspace::sidebar_menu))
            .on_action(self.on_window(Workspace::sidebar_rename))
            // Shift+Alt with the arrows moves a favorite (#836) or a section (R-2), and screen
            // readers are told where it went.
            .on_action(self.on_window(Workspace::sidebar_move_earlier))
            .on_action(self.on_window(Workspace::sidebar_move_later))
            .on_action(self.on_window(Workspace::sidebar_move_first))
            .on_action(self.on_window(Workspace::sidebar_move_last))
            .a11y_announce(|| self.keys.said())
            .relative()
            .children(self.pin_out_watch(cx))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .pl(theme::s_12())
            .pr(theme::s_8())
            .gap(theme::s_2())
            // A right click that no row, tab or heading takes (the space below the tabs, between
            // rows): brings hidden sections back and resets them (#323, R-12), and opens the
            // layout editor, which can't be hidden away from here.
            .on_mouse_down(
                MouseButton::Right,
                self.on_window(|this, e: &MouseDownEvent, _, cx| {
                    let mut items = Workspace::sidebar_space_menu(cx);
                    items.push(crate::workspace::arrange::edit_row());
                    this.open_sidebar_menu(e.position, items, cx);
                }),
            )
            .when(runs.above_drawn, |d| d.child(places_area));
        if horizontal {
            return sidebar.children(foot);
        }
        // Too little room for two tabs: one card for them all (#318), with their count by the
        // heading.
        let stacked = self.tabs_stacked(runs.below_drawn);
        let sidebar = sidebar
            .when(runs.above_drawn, |d| d.child(self.render_places_split(cx)))
            .child(self.tabs_heading(stacked.then_some(self.props.tabs.rows.len()), cx));
        let sidebar = if stacked {
            sidebar.child(self.render_tab_stack(cx))
        } else {
            let tabs = &self.props.tabs;
            let active = tabs.rows.get(tabs.active).map(|t| t.id);
            self.tabs_glide[0].target(active.as_ref());
            let rows: Vec<AnyElement> = (0..tabs.rows.len())
                .map(|ix| self.render_tab(ix, false, cx))
                .collect();
            let tab_count = rows.len();
            self.reveal_tab(tabs.active);
            sidebar.child(
                scrolling_over(
                    Some(self.tabs_glide[0].layer(self.tabs_scroll.clone())),
                    div()
                        .id("tab-list")
                        .a11y(
                            gpui::Role::TabList,
                            super::super::saved::tabs_label_of(self.props.workspace_name.clone()),
                        )
                        .flex()
                        .flex_col()
                        .gap(theme::s_2())
                        // Dropping in the gaps between tabs moves the tab to the end.
                        .on_drop(self.on_window(Workspace::drop_tab_at_end)),
                    rows,
                    &self.tabs_scroll,
                    // Keeps a tab in view however short the window gets.
                    {
                        let frame = div()
                            .debug_selector(|| "sidebar-tabs-frame".to_owned())
                            .flex_initial();
                        let min = Workspace::tab_list_min_height(tab_count);
                        match (lead, split) {
                            // The line under the tabs dragged: the tabs take up to that height
                            // and the sections below give way first, as the places above the
                            // tabs do (#1866).
                            (true, Some(height)) => {
                                frame.flex_shrink(1.).max_h(height).min_h(min)
                            }
                            // Not dragged: the tabs keep room for a few before the sections below
                            // take theirs.
                            (true, None) => frame
                                .flex_shrink(TABS_GIVE_WAY)
                                .min_h(Workspace::tab_lead_min_height(tab_count)),
                            _ => frame.flex_shrink(TABS_GIVE_WAY).min_h(min),
                        }
                    },
                )
                .relative()
                // A drag resting near the top or bottom scrolls the tabs.
                .children(crate::explorer::edge_scroller(
                    self.tabs_scroll.clone(),
                    crate::explorer::ScrollAxis::Vertical,
                    cx,
                ))
                // The file list's scrollbar (#323), only while the tabs don't fit. It sits in the
                // gutter between the tabs and the sidebar's edge, so it doesn't cover their close
                // buttons.
                .child(
                    crate::scrollbar::scrollbar(
                        self.tabs_scroll.clone(),
                        Rc::clone(&self.tabs_bar),
                    )
                    .right(-theme::s_8()),
                ),
            )
        };
        // Dropping in the empty space below the last tab moves it to the end. With sections below
        // the tabs it is a strip: the room left over goes under them (#1091).
        let sidebar = sidebar.child(
            div()
                .id("tab-list-end")
                .debug_selector(|| "tab-list-end".to_owned())
                .relative()
                .child(super::super::tabmove::area_recorder(
                    &self.props.tabs.layout,
                    super::super::tabmove::AreaPart::ListEnd,
                ))
                .when(runs.below_drawn, |d| d.flex_none().h(theme::s_12()))
                // With the tabs first the strip lies over the line under them, not above it: the
                // line is as close to the last tab as it is to the places when the tabs are last
                // (#2267).
                .when(lead, |d| d.mb(-(theme::s_12() + theme::s_2())))
                // Stacked, a tab dropped on the stack goes to the end already: this space gives
                // its least height to the places (it only grows once they have all of theirs).
                // The same while the tabs scroll (#1631): a tab let go over the last one lands
                // last, and the gaps between rows take drops too.
                .when(!runs.below_drawn, |d| {
                    let room = self.props.tabs.layout.borrow().list_room();
                    let least = if stacked {
                        px(0.)
                    } else {
                        Self::end_strip_least(self.props.tabs.rows.len(), room)
                    };
                    // After the recorder above, whose room it reads.
                    d.flex_1().min_h(least).child(self.room_check(stacked))
                })
                .on_drop(self.on_window(Workspace::drop_tab_at_end)),
        );
        if !runs.below_drawn {
            return sidebar.children(foot);
        }
        // With the tabs first, the line that sets their height is under them (#1866).
        let sidebar = sidebar.when(lead, |d| d.child(self.render_places_split(cx)));
        // The sections moved below the tabs, right under them, scrolling on their own as the
        // places above do.
        let sidebar = sidebar.child(
            scrolling(
                div()
                    .id("sidebar-places-below")
                    .flex()
                    .flex_col()
                    .gap(theme::s_2()),
                below_items,
                &self.places_below_scroll,
                div()
                    .debug_selector(|| "sidebar-places-below".to_owned())
                    .flex_initial()
                    // Under tabs whose height was dragged, these give way first.
                    .when(lead && split.is_some(), |d| d.flex_shrink(TABS_GIVE_WAY))
                    .min_h(theme::h_row_side() * 2.),
            )
            .relative()
            .children(crate::explorer::places_edge_scroller(
                self.places_below_scroll.clone(),
                cx,
            ))
            .child(
                crate::scrollbar::scrollbar(
                    self.places_below_scroll.clone(),
                    Rc::clone(&self.places_below_bar),
                )
                .right(-theme::s_8()),
            ),
        );
        sidebar
            .child(div().debug_selector(|| "sidebar-space".to_owned()).flex_1())
            .children(foot)
    }

    /// The tabs are the first thing in the sidebar (vertical tabs with nothing drawn above them):
    /// the line that was above them is under them then, and sets their height (#1866).
    pub(in crate::workspace) fn tabs_lead(cx: &App) -> bool {
        let horizontal = Workspace::horizontal_tabs(cx);
        let runs = SectionRuns::of(horizontal, cx);
        !horizontal && !runs.above_drawn && runs.below_drawn
    }

    /// How tall the part the dividing line sets is drawn: the places above the tabs, or with the
    /// tabs first the tabs.
    pub(in crate::workspace) fn split_area_height(&self, cx: &App) -> Pixels {
        if Self::tabs_lead(cx) {
            self.tabs_scroll.bounds().size.height
        } else {
            self.places_scroll.bounds().size.height
        }
    }

    /// The height of the part above the line (the places, or with the tabs first the tabs) set by
    /// dragging it: while dragged, else as saved. `None`: the room is shared by itself.
    fn places_split(&self, cx: &mut App) -> Option<Pixels> {
        if let Some((_, _, height)) = self.places_divider {
            return Some(height);
        }
        let saved = SettingsStore::global(cx).read(cx).settings.sidebar_split;
        (saved > 0.).then(|| px(saved * theme::scale_pct() as f32 / 100.))
    }

    /// The line between the places and the tabs (vertical tabs): dragged, it sets how tall the
    /// places are, as the pinned tabs' line in Firefox does; double-clicked, the room is shared
    /// by itself again. Always a faint line, so it can be found; brighter under the mouse.
    fn render_places_split(&self, cx: &mut Context<Self>) -> AnyElement {
        // Easy to take hold of: the whole strip, not only the line drawn in it.
        let hit = div().flex_none().h(px(9.)).flex().items_center();
        let line = div()
            .w_full()
            .mx(theme::s_8())
            .h(px(2.))
            .rounded(theme::R_FULL)
            .bg(theme::line());
        Splitter::new("sidebar-split", gpui::CursorStyle::ResizeRow)
            .round(true)
            .dragging(self.places_divider.is_some())
            .on_start(cx.listener(|this, e: &MouseDownEvent, _, cx| {
                let height = this.split_area_height(cx);
                this.places_divider = Some((e.position.y, height, height));
                cx.notify();
            }))
            .on_double_click(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.places_divider = None;
                SettingsStore::global(cx)
                    .update(cx, |s, cx| s.update(|st| st.sidebar_split = 0., cx));
                cx.notify();
            }))
            .on_drag(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                if let Some((from_y, from_h, _)) = this.places_divider {
                    let height = (from_h + e.position.y - from_y).max(px(0.));
                    this.places_divider = Some((from_y, from_h, height));
                    cx.notify();
                }
            }))
            .on_end(self.on_window(|this, _: &DragEnd, _, cx| this.finish_split_drag(cx)))
            .render(hit, line)
            .into_any_element()
    }
}
