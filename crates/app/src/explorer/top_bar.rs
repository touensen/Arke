// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The title row above the panes, and the first row of each pane.
//!
//! Title row: with tabs on top, back, forward and refresh on the left (with tabs on the side they
//! sit in the sidebar's header, which lines up with this row); the search box in the middle; the
//! progress ring and the window buttons on the right. It belongs to the window, not to a pane:
//! the active pane draws it with its own search box, so each pane keeps its own query, switching
//! panes swaps the query shown, and splitting the tab doesn't move anything.
//! - The search box rests at about [`SEARCH_SHARE`] of the row, centered on it. Long text grows it
//!   sideways into the row's empty space, never over the buttons.
//! - While it has focus, the pane it searches is outlined.
//! - It holds the conditions as tokens before the text, and the scope on its right.
//! - Every empty part of the row (between controls, above and below them) drags the window; a
//!   double click there maximizes it.
//!
//! With the tab strip in the title bar ([`tabs_in_title_bar`], tabs on top), the window draws the
//! title row itself (`workspace/title_bar.rs`) and this one isn't drawn: the search moves into
//! each pane's path box, as Files' Omnibar. The box shows the path with a magnifier at its end;
//! the magnifier or Ctrl+F turns the same box, at the same width, into the search box, with the
//! scope chip at its start and a × at its end that clears the search and brings the path back.
//! While it holds a query it stays the search; Esc in the empty box or Ctrl+L goes back to the
//! path. Each pane of a split has its own.
//!
//! Pane row (the first row of each pane's paper): Up, the path bar, the folder's or the
//! selection's buttons, and the view buttons. What the pane is filtered or searched for shows in
//! the search box (its tokens and scope, `explorer/search_tokens.rs`), not here. The item count and
//! the selection's summary are in the status row along the paper's bottom
//! (`explorer/status_chip.rs`, #528). The path bar keeps a share of the row set by the pane's
//! width, and takes what the rest leaves over; what folds beside it depends on the width alone,
//! never on the folder shown (see `explorer/fold.rs`).

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    AnyElement, Bounds, ClickEvent, Context, FocusHandle, Focusable as _, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Window, canvas, div, prelude::*,
    px,
};
use rust_i18n::t;

use super::layout::{self, SearchBox};
use super::scope::Scope;
use super::toolbar::ToolbarKeys;
use super::{Explorer, ExplorerEvent, FocusFilter, GoUp};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::chrome::ChromeExt as _;
use crate::theme;
use crate::workspace::TooltipBelowExt as _;

/// Set while this Arke runs as administrator beside a desktop that doesn't (#955). It never
/// becomes the resident Arke, so every folder another program opens as administrator gets a window
/// of its own: [`admin_mark`] says so.
pub(crate) struct AdminAlone;

impl gpui::Global for AdminAlone {}

/// Windows' shield in the title row, which says on hover that Arke runs as administrator and what
/// that means.
fn admin_mark() -> AnyElement {
    let text = t!("title.admin");
    div()
        .id("admin-mark")
        .debug_selector(|| "admin-mark".to_owned())
        .a11y(gpui::Role::Image, text.to_string())
        .relative()
        .flex_none()
        .size(theme::h_ctl())
        .flex()
        .items_center()
        .justify_center()
        .child(crate::components::uac_shield(theme::icon()))
        .tooltip_below(text.into_owned())
        .into_any_element()
}

/// The tab strip is drawn in the title bar (tabs on top, placed there): the window draws the
/// title row, and the search is in each pane's path box.
pub(crate) fn tabs_in_title_bar(cx: &gpui::App) -> bool {
    cx.try_global::<crate::settings::GlobalSettings>()
        .is_some_and(|g| tabs_in_title_bar_of(&g.0.read(cx).settings))
}

/// [`tabs_in_title_bar`] for `settings`.
pub(crate) fn tabs_in_title_bar_of(settings: &crate::settings::Settings) -> bool {
    settings.tab_layout == crate::settings::TabLayout::Horizontal
        && settings.tab_strip_place == crate::settings::TabStripPlace::TitleBar
}

/// Where the active pane's path box was drawn last, and its pane bar. The pages with a search box
/// of their own (Settings, Home, the Recycle Bin) draw it as far into their first row as the path
/// box is into the pane bar, with the tabs in the title bar ([`page_search_row`]): where a folder
/// tab's path box is, however far the sidebar reaches now.
/// And, with the tabs not in the title bar, where the active pane's search box was drawn last in
/// the title row (`title`: its distance from the row's start and its width), where the pages put
/// theirs in their own title row ([`title_search_place`]).
#[derive(Clone, Default)]
struct PathBoxSlot {
    path: Rc<Cell<Bounds<Pixels>>>,
    bar: Rc<Cell<Bounds<Pixels>>>,
    title: Rc<Cell<Option<TitlePlace>>>,
}

impl gpui::Global for PathBoxSlot {}

/// Where a folder tab drew its search box in the title row, and how wide the row and the window
/// were then.
#[derive(Clone, Copy, Debug, PartialEq)]
struct TitlePlace {
    /// From the row's start.
    inset: Pixels,
    width: Pixels,
    row: Pixels,
    window: Pixels,
}

/// Where a page's own title row puts its search box: as far into the row (from where the page's
/// name starts) and as wide as a folder tab's search box was drawn last, so switching between
/// them leaves it in place. `None` before a folder's title row was drawn.
///
/// A window resized on a page since (maximized there) has a wider or narrower row than the
/// folder's was: the box keeps to its middle as the folder's would, at the width the folder's
/// would have at rest, rather than stay where the old row had it.
pub(crate) fn title_search_place(window: &Window, cx: &gpui::App) -> Option<(Pixels, Pixels)> {
    let place = cx.try_global::<PathBoxSlot>()?.title.get()?;
    Some(place.resized(window.viewport_size().width))
}

impl TitlePlace {
    /// The place in a window `window` wide, the row wider or narrower by as much.
    fn resized(self, window: Pixels) -> (Pixels, Pixels) {
        let grown = window - self.window;
        if grown == px(0.) {
            return (self.inset, self.width);
        }
        let rest = |row: Pixels| (row * SEARCH_SHARE).clamp(search_rest_min(), search_rest_max());
        let row = (self.row + grown).max(px(0.));
        let at_rest = (self.width - rest(self.row)).abs() < px(0.5);
        let width = if at_rest { rest(row) } else { self.width };
        let inset = self.inset + (grown - (width - self.width)) / 2.;
        (inset.max(px(0.)), width)
    }
}

/// How wide a page's name is drawn in its title row (strong, at the row's text size).
pub(crate) fn title_name_width(name: &str, window: &Window) -> Pixels {
    text_width(name, theme::fs_14(), theme::FW_STRONG, window)
}

/// Where a page's search box goes with the tabs in the title bar: its distance from the page's
/// left edge and its width, those of the folder tab's path box in its pane bar as last drawn.
/// Before any folder was drawn, the pane row's usual start (padding, Up, gap) and a usual width.
fn page_search_slot(cx: &gpui::App) -> (Pixels, Pixels) {
    let bounds = cx
        .try_global::<PathBoxSlot>()
        .map(|slot| (slot.path.get(), slot.bar.get()))
        .filter(|(path, _)| path.size.width > px(0.));
    match bounds {
        Some((path, bar)) => ((path.left() - bar.left()).max(px(0.)), path.size.width),
        None => (
            theme::s_8() + theme::h_ctl() + theme::s_4(),
            theme::scaled_px(280.),
        ),
    }
}

/// A page's first row with the tabs in the title bar (the page draws it as the first row of its
/// paper): its `search` box where a folder tab's path box is, at the same left edge, height and
/// width, and `end` after it. Without the tabs in the title bar the page keeps its search box in
/// its own title row.
pub(crate) fn page_search_row(
    search: AnyElement,
    end: impl IntoIterator<Item = AnyElement>,
    cx: &gpui::App,
) -> gpui::Div {
    let (inset, width) = page_search_slot(cx);
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(theme::s_4())
        .h(theme::h_ctx())
        .pl(inset)
        .pr(theme::s_12())
        .child(
            div()
                .w(width)
                .min_w(theme::h_ctl() * 3.)
                .flex_shrink(1.)
                .child(search),
        )
        // What follows is pushed to the row's end.
        .child(div().flex_1().min_w_0())
        .children(end)
}

/// Share of the title row the search box takes at rest.
const SEARCH_SHARE: f32 = 0.45;
/// Narrowest and widest the search box rests at.
fn search_rest_min() -> gpui::Pixels {
    crate::theme::scaled_px(280.)
}
fn search_rest_max() -> gpui::Pixels {
    crate::theme::scaled_px(600.)
}
/// A path bar narrower than this shows only "… › current folder" (no trailing ›, little blank
/// end), so the current folder's name keeps some room. The selection's buttons fold into "⋯"
/// before they would push the path bar below its share of the row (`fold::path_bar_width`,
/// wider than this), so only a pane too narrow for that share gets here (#388, #528).
pub(super) fn path_compact_below() -> gpui::Pixels {
    crate::theme::scaled_px(200.)
}
/// The path bar keeps at least this much of the pane row even when the row has no room for its
/// share; the selection's buttons give way first.
fn path_min() -> gpui::Pixels {
    crate::theme::scaled_px(160.)
}
/// The same in a split pane, half as wide with more view buttons: still "… › current folder".
fn path_min_split() -> gpui::Pixels {
    crate::theme::scaled_px(64.)
}

/// Where the title row and the part of it between its buttons were at the last layout. The
/// window keeps one, since whichever pane is active draws the row.
#[derive(Clone, Default)]
pub(crate) struct TitleLayout {
    row: Rc<Cell<Bounds<Pixels>>>,
    middle: Rc<Cell<Bounds<Pixels>>>,
}

/// Title row state kept between frames.
#[derive(Default)]
pub(crate) struct TopRow {
    /// What the search box did at the last render, and the width it was drawn at.
    last: Option<(SearchBox, Pixels)>,
    /// A width change in progress: the offset from the new width it started at, and when.
    slide: Option<(Pixels, Instant)>,
    /// Where the search box's text was drawn while it showed its query without being used.
    summary_text: Rc<Cell<Bounds<Pixels>>>,
    /// The search box was focused on this press already (its magnifier, or its query): the
    /// click that ends the press leaves its text alone.
    pub(super) search_focused_on_press: bool,
    /// Where a press on the search box began while it wasn't being typed in: dragging away from
    /// it moves the window, like the rest of the title bar.
    search_press: Option<Point<Pixels>>,
    /// The search box was being typed in when the last press on it began.
    search_typing_on_press: bool,
    /// What the search box's placeholder was made for: the scope, the folder it names, and
    /// whether it is the short one, and the key it names (it may be changed in Settings).
    placeholder_for: Option<(Scope, Option<String>, bool, Option<String>)>,
    /// What the path box showed at the last frame (`true`: the search), to tell a screen reader
    /// when it switches.
    path_shown: Option<bool>,
    /// What a screen reader was told at the last switch.
    path_said: Option<String>,
}

/// Records `bounds` of the element it's drawn in; draws once more when they change (they don't
/// depend on what's drawn with them, so this settles at once).
impl Explorer {
    /// Notes where the pane bar is drawn, for the pages' search box ([`PathBoxSlot`]): the
    /// active pane's, with the search in the path box. Its parent must be `relative`.
    pub(super) fn measure_pane_bar(&self, cx: &mut gpui::App) -> Option<AnyElement> {
        (self.display.search_in_path && self.pane.active)
            .then(|| measure(&cx.default_global::<PathBoxSlot>().bar))
    }
}

fn measure(cell: &Rc<Cell<Bounds<Pixels>>>) -> AnyElement {
    let cell = Rc::clone(cell);
    canvas(
        move |b, window, _| {
            if cell.replace(b) != b {
                crate::redraw::after_this_frame(window);
            }
        },
        |_, (), _, _| {},
    )
    // From the element's corner, not where its padding starts its content.
    .absolute()
    .top_0()
    .left_0()
    .size_full()
    .into_any_element()
}

impl Explorer {
    /// What the search box is doing now.
    pub(super) fn search_box_state(&self, window: &Window, cx: &gpui::App) -> SearchBox {
        let in_box = self
            .filter_input
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx);
        // The search panel below counts as part of the box.
        if in_box || self.panel.focus.contains_focused(window, cx) {
            return SearchBox::Typing;
        }
        SearchBox::Idle {
            text: !self.query.is_empty() || self.searching() || self.search.waiting.is_some(),
        }
    }

    /// Width the search box needs to show all its text and tokens with its magnifier, clear
    /// button and scope chip (zero while empty).
    fn search_content_width(&self, window: &Window, cx: &gpui::App) -> Pixels {
        let input = self.filter_input.read(cx);
        let text = input.text();
        if text.is_empty() && self.filter_terms.is_empty() {
            return px(0.);
        }
        self.search_chrome_width(window)
            + self.tokens_width(false, window)
            + text_width(text, theme::fs_14(), gpui::FontWeight::NORMAL, window)
    }

    /// Clears a pending title-bar window-drag start on the search box (used by chips inside it).
    pub(super) fn clear_search_press(&mut self) {
        self.top_row.search_press = None;
    }

    /// Room the contents toggle chip takes inside the search box (with its leading gap).
    fn contents_chip_width(&self, window: &Window) -> Pixels {
        if !self.contents_usable() {
            return px(0.);
        }
        theme::s_6()
            + theme::s_6() * 2.
            + theme::icon_sm()
            + theme::s_4()
            + text_width(
                &t!("filter.contents"),
                theme::fs_12(),
                gpui::FontWeight::NORMAL,
                window,
            )
    }

    /// The search box's room outside its text and tokens: padding and border, the magnifier, the
    /// gaps between the parts, the clear button, the scope chip and room for the caret.
    pub(super) fn search_chrome_width(&self, window: &Window) -> Pixels {
        let chip = theme::s_6() * 2.
            + theme::icon_sm()
            + theme::s_4()
            + text_width(
                &self.scope_chip_label(),
                theme::fs_12(),
                gpui::FontWeight::NORMAL,
                window,
            );
        theme::s_12()
            + theme::s_4()
            + px(2.)
            + theme::icon()
            + theme::s_6() * 3.
            + theme::s_20()
            + self.contents_chip_width(window)
            + chip
            + theme::s_8()
    }

    /// The search box's width for `state` (`content`: what its text needs) in the title row as
    /// laid out last, easing toward it when the state changes.
    fn search_box_width(
        &mut self,
        state: SearchBox,
        content: Pixels,
        title: &TitleLayout,
        window: &Window,
    ) -> Pixels {
        let row = title.row.get().size.width;
        let rest = (row * SEARCH_SHARE).clamp(search_rest_min(), search_rest_max());
        let target = layout::search_width(title.middle.get().size.width, state, rest, content);
        let now = Instant::now();
        if let Some((last, drawn)) = self.top_row.last
            && last != state
            && row > px(0.)
            && crate::motion::enabled()
        {
            self.top_row.slide = Some((drawn - target, now));
        }
        let width = match self.top_row.slide {
            Some((offset, started)) => {
                let left = crate::motion::remaining(now.saturating_duration_since(started));
                if left > 0. {
                    window.request_animation_frame();
                    target + offset * left
                } else {
                    self.top_row.slide = None;
                    target
                }
            }
            None => target,
        };
        self.top_row.last = Some((state, width));
        width
    }

    /// Makes the next frame fit the search box's placeholder to its width again.
    pub(super) fn reset_placeholder_fit(&mut self) {
        self.top_row.placeholder_for = None;
    }

    /// The search box's placeholder for the scope in use (see [`Self::filter_placeholder`]); a
    /// box too narrow for the full one shows the short one.
    pub(super) fn sync_search_placeholder(
        &mut self,
        width: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let locale = rust_i18n::locale();
        let full = self.filter_placeholder(&locale, false, cx);
        let normal = gpui::FontWeight::NORMAL;
        // Padding and border, the magnifier and the gaps around the text, and the scope chip.
        let chrome = theme::s_12()
            + theme::s_4()
            + px(2.)
            + theme::icon()
            + theme::s_6() * 3.
            + self.contents_chip_width(window)
            + theme::s_6() * 2.
            + theme::icon_sm()
            + theme::s_4()
            + text_width(&self.scope_chip_label(), theme::fs_12(), normal, window)
            + theme::s_8();
        let short =
            width > px(0.) && chrome + text_width(&full, theme::fs_14(), normal, window) > width;
        let key = (
            self.scope(),
            self.search_in_name().or_else(|| self.folder_label()),
            short,
            crate::commands::key_now("focus_filter", cx),
        );
        if self.top_row.placeholder_for.as_ref() == Some(&key) {
            return;
        }
        let text = if short {
            self.filter_placeholder(&locale, true, cx)
        } else {
            full
        };
        self.filter_input
            .update(cx, |input, cx| input.set_placeholder(text, cx));
        self.top_row.placeholder_for = Some(key);
    }

    /// The window's title row, drawn by the active pane (see the module docs). With tabs on top
    /// it is the same; the tab strip goes under it.
    pub(crate) fn render_title_row(
        &mut self,
        title: &TitleLayout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.search_box_state(window, cx);
        let content = self.search_content_width(window, cx);
        let width = self.search_box_width(state, content, title, window);
        self.sync_search_placeholder(width, window, cx);
        // Centered on the row, kept between the buttons on either side.
        let row = title.row.get();
        let middle = title.middle.get();
        let lead = (row.size.width > px(0.) && middle.size.width > px(0.)).then(|| {
            let centered = row.left() + (row.size.width - width) / 2.;
            let last = (middle.right() - width).max(middle.left());
            centered.clamp(middle.left(), last) - middle.left()
        });
        // Where the pages put their search box in their own title row (`title_search_place`).
        if let Some(lead) = lead {
            let place = TitlePlace {
                inset: middle.left() - row.left() + lead,
                width,
                row: row.size.width,
                window: window.viewport_size().width,
            };
            cx.default_global::<PathBoxSlot>().title.set(Some(place));
        }
        let mut controls: Vec<AnyElement> = Vec::new();
        controls.push(
            div()
                .id("title-middle")
                .relative()
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .child(measure(&title.middle))
                .child(match lead {
                    Some(lead) => Self::title_drag("search-lead", cx).w(lead),
                    None => Self::title_drag("search-lead", cx).flex_1(),
                })
                .child(self.render_search(state, width, window, cx))
                .child(Self::title_drag("search-trail", cx).flex_1())
                .into_any_element(),
        );
        controls.extend(
            self.render_op_center(window, cx)
                .map(IntoElement::into_any_element),
        );
        controls.extend(cx.has_global::<AdminAlone>().then(admin_mark));
        // The window buttons and the space after them, which the bands above and below the
        // controls leave alone (maximized, the buttons reach up to the screen edge).
        let caption_w = theme::h_ctl() * 3. + theme::s_2() * 2. + theme::s_8();
        let mut bar = div()
            .id("title-row")
            .debug_selector(|| "title-row".to_owned())
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .h(theme::h_bar())
            .child(measure(&title.row))
            .children(Self::title_drag_bands(caption_w, cx));
        for (i, control) in controls.into_iter().enumerate() {
            if i > 0 {
                bar = bar.child(Self::title_drag(("title-gap", i), cx).w(theme::s_2()));
            }
            bar = bar.child(control);
        }
        bar.child(
            Self::title_drag("caption-lead", cx)
                .debug_selector(|| "caption-lead".to_owned())
                .w(theme::s_8()),
        )
        .child(super::view::buttons::caption_group(window))
        .child(Self::title_drag("title-end", cx).w(theme::s_8()))
        .into_any_element()
    }

    /// The operations button (the progress ring and its list) for the window's own title row,
    /// with the tab strip in the title bar (`workspace/title_bar.rs`), and [`admin_mark`]; none
    /// without jobs or the mark.
    pub(crate) fn render_title_ops(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ops = self.render_op_center(window, cx);
        if !cx.has_global::<AdminAlone>() {
            return ops;
        }
        let both = div().flex().flex_none().items_center().gap(theme::s_2());
        Some(both.children(ops).child(admin_mark()).into_any_element())
    }

    /// The search box with the pane's commands (it's drawn in the title row, outside the pane).
    fn render_search(
        &mut self,
        state: SearchBox,
        width: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id("title-search")
            .key_context("Explorer")
            .map(|d| Self::root_actions(d, cx))
            .flex_none()
            .child(self.render_filter_box(state, width, false, window, cx))
            .into_any_element()
    }

    /// Empty title bar between controls: drags the window and maximizes on double click
    /// (`chrome::ChromeExt::caption_area`); right click opens the window menu.
    ///
    /// Only ever a sibling of controls: the system asks GPUI about the topmost window control
    /// area under the pointer, so a drag area around a control would take its clicks.
    fn title_drag(
        id: impl Into<gpui::ElementId>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .flex_none()
            .h_full()
            .caption_area(gpui::WindowControlArea::Drag)
            // Click on empty title bar space ends path editing (not consumed, so the window still
            // drags).
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    this.cancel_path_edit(window, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|_, e: &MouseUpEvent, _, cx| {
                    cx.emit(ExplorerEvent::WindowMenu(e.position));
                    cx.stop_propagation();
                }),
            )
    }

    /// Empty title bar above and below the controls (they're shorter than the row), as drag
    /// areas. They stop `right` short of the row's end, where the window buttons sit.
    fn title_drag_bands(right: Pixels, cx: &mut Context<Self>) -> [AnyElement; 2] {
        let band = (theme::h_bar() - theme::h_ctl()) / 2.;
        [
            Self::title_drag("title-band-top", cx)
                .absolute()
                .top_0()
                .left_0()
                .right(right)
                .h(band)
                .into_any_element(),
            Self::title_drag("title-band-bottom", cx)
                .absolute()
                .bottom_0()
                .left_0()
                .right(right)
                .h(band)
                .into_any_element(),
        ]
    }

    // ───────────────────────── Pane row ─────────────────────────

    /// The pane's first row: Up, the path bar, the folder's or the selection's buttons, and the
    /// view buttons. What the pane is searched for is the search box's (`search_tokens.rs`).
    pub(super) fn render_pane_row(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The bar is the pane's own again, not Home's.
        self.path_bar.home = None;
        // From a drive's root Up goes to Home (#878).
        let can_up = self.can_go_up(cx);
        // How the row fits (#388, #474, #528), from the pane's width alone: the path bar keeps
        // its share whatever folder it shows, and collapses levels to fit its box.
        let selecting = !self.search.mode && !self.selection.is_empty();
        let fold = self.row_layout(selecting, window);
        self.row_fold.row = Some(fold);
        // A path bar squeezed narrow (as laid out on the last frame) keeps only the current
        // folder.
        let slot = self.path_bar.room();
        let compact = fold.squeezed && slot > px(0.) && slot < path_compact_below();
        // Tabs in the title bar: the path box doubles as the search box, in the same slot.
        let search = self.path_shows_search(window, cx);
        self.note_path_mode(self.display.search_in_path.then_some(search));
        // What screen readers are told: a button of the row moved or was hidden (R-2), else the
        // path box switched between the path and the search.
        let said = self
            .toolbar
            .said
            .clone()
            .or_else(|| self.top_row.path_said.clone());
        // The path bar is a stop of its own: built before the row's buttons are recorded.
        let path = self.render_path_slot(compact, search, window, cx);
        // The active pane's path box is where the pages put their search box (tabs in the title
        // bar).
        let path_box = (self.display.search_in_path && self.pane.active)
            .then(|| cx.default_global::<PathBoxSlot>().clone());
        // The row's buttons are recorded as they are built (see `explorer/toolbar.rs`).
        let held = self.toolbar.focus.is_focused(window);
        self.toolbar
            .begin(held, held && window.last_input_was_keyboard());
        // Up, the folder's or the selection's actions, the view buttons.
        let up = super::ghost_button(
            "up",
            Icon::ArrowUp,
            can_up,
            crate::commands::with_key(t!("nav.up"), "go_up", cx),
            cx.listener(|this, _: &ClickEvent, w, cx| this.go_up(&GoUp, w, cx)),
        )
        .into_any_element();
        let info = match fold.selection {
            Some(layout) if selecting => self.render_selection_actions(layout, cx),
            _ => self.render_folder_actions(self.compact_bar(), cx),
        };
        let view = self
            .render_view_controls(&fold, window, cx)
            .into_any_element();
        if self.toolbar.end() {
            window.request_animation_frame();
        }
        let this = cx.entity().downgrade();
        // A right click no button of the row takes (Up, the room around it) opens the bar's menu
        // too, so "Edit layout…" is within reach of the whole bar.
        Self::bar_space(div(), cx)
            .id("pane-row")
            .debug_selector(|| "pane-row".to_owned())
            .a11y(gpui::Role::Toolbar, t!("a11y.toolbar"))
            .a11y_announce(|| said)
            // Only while F6 put the keyboard here, so a click leaves it where it was.
            .when(held, |d| {
                d.key_context("Toolbar")
                    .track_focus(&self.toolbar.focus)
                    .on_key_down(cx.listener(Self::toolbar_key))
                    .on_click(move |event, window, cx| {
                        ToolbarKeys::press(&this, |pane| &pane.toolbar, event, window, cx);
                    })
            })
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_4())
            .h(theme::h_ctx())
            .pl(theme::s_8())
            .pr(theme::s_12())
            .child(up)
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_1()
                    .min_w(if self.pane.split {
                        path_min_split()
                    } else {
                        path_min()
                    })
                    .h_full()
                    // The path box keeps its own menus: what it doesn't take stays its own.
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .children(path_box.as_ref().map(|slot| measure(&slot.path)))
                    .child(path),
            )
            .child(info)
            .child(super::view::buttons::vertical_divider())
            .child(view)
            .into_any_element()
    }

    /// The Home page's first row (#479), drawn by the workspace over this pane: the pane row's Up
    /// (off, as Home has no parent) and its path bar, reading "Home", at the same place and
    /// height. Typing a path there and pressing Enter opens it in this tab, as a folder picked
    /// on Home does; leaving the bar gives the keyboard back to the page (its focus is `home`).
    /// With the bar's menus and suggestions, which the pane draws with its list otherwise.
    /// `search`: Home's own search box, at the end of the row as File Explorer has it after its
    /// address bar (with the tabs in the title bar, where Home has no title row of its own).
    pub(crate) fn render_home_path_row(
        &mut self,
        home: FocusHandle,
        search: Option<AnyElement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.path_bar.home = Some(home);
        let path = self.render_path_slot(false, false, window, cx);
        let overlays = self.render_path_overlays(window, cx);
        let up = super::ghost_button(
            "up",
            Icon::ArrowUp,
            false,
            crate::commands::with_key(t!("nav.up"), "go_up", cx),
            |_, _, _| {},
        )
        .into_any_element();
        // The navigation group where a folder's pane bar has it (moved there, or there because
        // the sidebar isn't drawn): Back steps through the pane's history, Home included, as
        // Alt+Left does here. Not while the layout editor is open, which arranges the pane bar.
        let nav = (self.display.bar.nav_in_pane(false) && !crate::layout::marks::on())
            .then(|| self.render_pane_nav(cx))
            .flatten();
        let row = div()
            .id("home-path-row")
            .debug_selector(|| "home-path-row".to_owned())
            .a11y(gpui::Role::Toolbar, t!("a11y.toolbar"))
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_4())
            .h(theme::h_ctx())
            .pl(theme::s_8())
            .pr(theme::s_12())
            .child(up)
            .child(div().flex().flex_1().min_w(path_min()).h_full().child(path))
            .children(search.map(crate::page_filter::title_slot))
            .children(overlays);
        match nav {
            // Laid out as the pane bar lays out the group and its row, so the path box is where
            // a folder's is.
            Some(nav) => div()
                .flex()
                .flex_none()
                .items_center()
                .pl(theme::s_8())
                .child(nav)
                .child(div().flex_1().min_w_0().flex().flex_col().child(row))
                .into_any_element(),
            None => row.into_any_element(),
        }
    }

    // ───────────────────────── The search in the path box ─────────────────────────

    /// The search holds something: text, conditions, results, or a scope waiting for the first
    /// character.
    pub(super) const fn search_held(&self) -> bool {
        !self.query.is_empty()
            || !self.filter_terms.is_empty()
            || self.searching()
            || self.search.waiting.is_some()
    }

    /// Tabs in the title bar: whether this pane's path box shows the search box now (see the
    /// module docs). It does while the search has the keyboard (its magnifier, Ctrl+F and the
    /// other keys that search put it there) or holds a query; not while the path is being typed.
    /// Left with nothing in it, it goes back to the path.
    fn path_shows_search(&self, window: &Window, cx: &gpui::App) -> bool {
        if !self.display.search_in_path || self.path_bar.editing {
            return false;
        }
        let in_use = self.search_box_state(window, cx) == SearchBox::Typing
            || self.filter_input.read(cx).menu_open();
        in_use || self.search_held()
    }

    /// Records what the path box shows this frame (`search`, or the path) and, when that just
    /// switched, what a screen reader is told: "Search in Downloads", or the address bar's name.
    /// Without the search in the path box there is nothing to switch.
    fn note_path_mode(&mut self, search: Option<bool>) {
        let Some(search) = search else {
            self.top_row.path_shown = None;
            self.top_row.path_said = None;
            return;
        };
        let was = self.top_row.path_shown.replace(search);
        if was.is_some_and(|was| was != search) {
            self.top_row.path_said = Some(if search {
                self.search_in_label()
            } else {
                t!("a11y.address").into_owned()
            });
        }
    }

    /// What the search box in the path box is read as: where it searches ("Search in
    /// Downloads").
    pub(super) fn search_in_label(&self) -> String {
        t!("search.in_place", place = self.scope_chip_label()).into_owned()
    }

    /// The magnifier at the end of the path box (tabs in the title bar): opens the search in the
    /// same box, as Ctrl+F does.
    pub(super) fn path_search_magnifier(cx: &mut Context<Self>) -> AnyElement {
        let tip = crate::commands::with_key(t!("filter.placeholder"), "focus_filter", cx);
        let key = crate::commands::key_now("focus_filter", cx);
        crate::components::IconButton::new("path-search", Icon::Search, tip.clone())
            .size(crate::components::IconButtonSize::Compact)
            .into_div()
            .when_some(key, gpui::StatefulInteractiveElement::aria_keyshortcuts)
            .tooltip_below(tip)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                // Not a click on the bar, which would start editing the path.
                cx.stop_propagation();
                this.focus_filter(&FocusFilter, window, cx);
            }))
            .into_any_element()
    }

    /// The × at the end of the search box in the path box: clears the search and brings the path
    /// back, the keyboard going to the list.
    pub(super) fn path_search_close(cx: &mut Context<Self>) -> AnyElement {
        crate::components::IconButton::new(
            "path-search-close",
            Icon::Close,
            t!("search.close_to_path"),
        )
        .size(crate::components::IconButtonSize::Compact)
        .into_div()
        .tooltip_below(t!("search.close_to_path").into_owned())
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
            // Not a click on the box, which would focus it again.
            cx.stop_propagation();
            this.close_path_search(window, cx);
        }))
        .into_any_element()
    }

    /// Clears the search in the path box and shows the path again; the keyboard goes to the
    /// list.
    pub(super) fn close_path_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_filter(cx);
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    // ───────────────────────── The search box holding a query ─────────────────────────

    /// Presses on the search box while it isn't being typed in. Just the magnifier (`collapsed`):
    /// focus on the press, so typing right away goes into the box. Holding a query (`summary`):
    /// the caret goes where it was pressed, as in the box being typed in, and a right-click gives
    /// its edit menu. `moves_window`: the box is in the title row, where dragging it moves the
    /// window, as the rest of the title bar does; in a pane's path box a drag is a click.
    pub(super) fn search_box_presses(
        el: gpui::Stateful<gpui::Div>,
        collapsed: bool,
        summary: bool,
        moves_window: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        // Whether the box was being typed in is read before the press reaches the text box,
        // which takes the focus on it.
        el.capture_any_mouse_down(cx.listener(move |this, e: &MouseDownEvent, window, cx| {
            if e.button == MouseButton::Left {
                let typing = this
                    .filter_input
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window);
                this.top_row.search_press = (!typing && moves_window).then_some(e.position);
                this.top_row.search_typing_on_press = typing;
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                // A press in the box already being typed in only moves the caret; the click
                // must not select everything over it.
                let typing = this.top_row.search_typing_on_press;
                this.top_row.search_focused_on_press = collapsed || summary || typing;
                if collapsed {
                    this.enter_search_box(typing, window, cx);
                } else if summary {
                    this.search_summary_pressed(e.position, false, window, cx);
                }
            }),
        )
        .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
            this.search_press_moved(e, window, cx);
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _: &MouseUpEvent, _, _| this.top_row.search_press = None),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this, _: &MouseUpEvent, _, _| this.top_row.search_press = None),
        )
        .when(summary, |d| {
            d.on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.search_summary_pressed(e.position, true, window, cx);
                }),
            )
        })
        .on_click(cx.listener(|this, _: &gpui::ClickEvent, window, cx| {
            // The press already took the focus into the text box, so "was it in the box" is
            // what the press recorded: not typing, or this wouldn't be the entering click.
            if !std::mem::take(&mut this.top_row.search_focused_on_press) {
                this.enter_search_box(false, window, cx);
            }
        }))
    }

    /// The pointer moved over the search box: with a press that began while the box wasn't being
    /// typed in, going past the system's drag threshold moves the window, as a drag on the empty
    /// title bar does (the click that would have entered the search doesn't). Typing, a drag
    /// selects text instead (#410).
    fn search_press_moved(
        &mut self,
        e: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(start) = self.top_row.search_press else {
            return;
        };
        if e.pressed_button != Some(MouseButton::Left) {
            self.top_row.search_press = None;
            return;
        }
        let moved = e.position - start;
        let threshold = cx.drag_threshold();
        if moved.x.abs() <= threshold.width && moved.y.abs() <= threshold.height {
            return;
        }
        self.top_row.search_press = None;
        self.top_row.search_focused_on_press = true;
        // The text box took the focus on the press; a drag isn't a click into it, so the
        // keyboard goes back to the list it was on.
        window.focus(&self.list_focus, cx);
        window.start_window_move();
    }

    /// Records where the search box's text is drawn while it shows its query without being used
    /// (the text box itself isn't drawn then).
    pub(super) fn search_summary_measure(&self) -> AnyElement {
        let drawn = Rc::clone(&self.top_row.summary_text);
        canvas(move |bounds, _, _| drawn.set(bounds), |_, (), _, _| {})
            .absolute()
            .size_full()
            .into_any_element()
    }

    /// A press on the search box showing its query: it's focused with the caret where the press
    /// was, as in a box being typed in, not with everything selected. With the right button
    /// (`menu`) its edit menu opens there too.
    pub(super) fn search_summary_pressed(
        &mut self,
        at: Point<Pixels>,
        menu: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.filter_input.read(cx).text().to_owned();
        let left = self.top_row.summary_text.get().left();
        let offset = text_offset(&text, at.x - left, theme::fs_14(), window);
        self.panel.dismissed = false;
        self.filter_input.update(cx, |input, cx| {
            input.select_range(offset..offset, cx);
            if menu {
                input.open_menu_at(at, window, cx);
            }
        });
        if !menu {
            let focus = self.filter_input.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    /// Test helper: where the search box's query was drawn while it wasn't in use.
    #[cfg(test)]
    pub(crate) fn search_summary_for_test(&self) -> Bounds<Pixels> {
        self.top_row.summary_text.get()
    }
}

/// The character boundary in `text` (UI font at `size`) closest to `x` from its start.
fn text_offset(text: &str, x: Pixels, size: Pixels, window: &Window) -> usize {
    let run = gpui::TextRun {
        len: text.len(),
        font: theme::ui_font_at(gpui::FontWeight::NORMAL),
        color: gpui::Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window.text_system().shape_line(
        gpui::SharedString::from(text.to_owned()),
        size,
        &[run],
        None,
    );
    // Right-to-left text is drawn out of text order (#868).
    let (offset, _) = crate::text_input::offset_for_x(&line, x.max(px(0.)));
    text.floor_char_boundary(offset)
}

/// Width of `text` in the UI font.
pub(super) fn text_width(
    text: &str,
    size: Pixels,
    weight: gpui::FontWeight,
    window: &Window,
) -> Pixels {
    let run = gpui::TextRun {
        len: text.len(),
        font: theme::ui_font_at(weight),
        color: gpui::Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(
            gpui::SharedString::from(text.to_owned()),
            size,
            &[run],
            None,
        )
        .width
}
