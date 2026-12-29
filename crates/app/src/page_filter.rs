// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The search box as one interface every page plugs into (#559).
//!
//! A page says what the box does there and what it says ([`FilterPage`]): whether typing filters
//! the page's own items or searches from the folder under it (Home searches this PC), the scope it
//! names and its placeholder. The box ([`SearchBox`]) and its keys are shared: Ctrl+F reaches it,
//! Esc clears it and goes back to the list, Down and Enter go to the list's first item. A page whose
//! items the box filters ([`FilterItems`], the Recycle Bin) gives the fields to match, and
//! [`ItemFilter`] matches them: at once for a short list, in the background for a long one, as a
//! folder's filter does, so typing never waits on it.
//!
//! The folder list and its search results answer [`FilterPage`] too. Their box and matching are
//! still their own (`explorer/`): the query syntax (filters, content search) and the scopes are
//! folder things.

use std::sync::Arc;

use arke_core::filter::{FieldMatch, filter_fields};
use arke_core::name_words::NameWords;
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, EventEmitter, Focusable as _, KeyBinding,
    SharedString, Subscription, Task, WeakEntity, Window, actions, div, prelude::*, svg,
};

use crate::assets::Icon;
use crate::explorer::FILTER_PACE;
use crate::explorer::scope::Scope;
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

actions!(page_filter, [SearchBoxDown]);

const CONTEXT: &str = "PageSearch";

/// Widest a page's search box gets, as the folder's at rest.
fn rest_max() -> gpui::Pixels {
    theme::scaled_px(600.)
}
/// Share of the title row the box takes, as the folder's.
const REST_SHARE: f32 = 0.45;

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("down", SearchBoxDown, Some(CONTEXT))]);
}

/// What typing in a page's search box does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FilterTarget {
    /// Filters the page's own items ([`FilterItems`]).
    Items,
    /// The page has nothing to filter: what is typed searches from the folder under it, with this
    /// scope.
    Search(Scope),
}

/// A page the search box works on. The box, its keys and the matching are shared; the page only
/// answers these.
pub(crate) trait FilterPage {
    /// What the box does here; `None` while the page can't be filtered (Ctrl+F then goes to the
    /// folder under it).
    fn filter_target(&self) -> Option<FilterTarget>;
    /// The scope the box names, with its icon (the Recycle Bin, a folder, This PC).
    fn search_scope(&self) -> (Icon, SharedString);
    /// The box's text while empty.
    fn search_placeholder(&self, cx: &App) -> SharedString;
    /// The page's box, for the title row to draw and Ctrl+F to focus. `None`: the page draws its
    /// own (the folder list).
    fn search_box(&self) -> Option<Entity<SearchBox>>;
}

/// What the box tells its page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SearchBoxEvent {
    /// The text changed (read it with [`SearchBox::query`]).
    Changed,
    /// Enter.
    Confirm,
    /// The keyboard goes back to the page's list: Down (`select_first`), or Esc and × after
    /// clearing the box.
    ToList { select_first: bool },
}

/// What the box says, as its page answered on this frame.
struct Labels {
    target: FilterTarget,
    icon: Icon,
    scope: SharedString,
    placeholder: SharedString,
}

/// Reads a page's scope label and placeholder, for [`SearchBox`].
type LabelsOf = Box<dyn Fn(&App) -> Option<Labels>>;

/// Each item's fields to match, one row per item.
type FieldRows = Arc<[Box<[String]>]>;

/// A page's search box: magnifier, text, × while it holds text, and the scope it works on. It
/// looks like the folder's and reads what it says from its page through [`FilterPage`].
pub(crate) struct SearchBox {
    input: Entity<TextInput>,
    labels: LabelsOf,
    /// The placeholder given to the text box last: it's only set again when the page's changes
    /// (another language).
    placeholder: SharedString,
    _input: Subscription,
    /// The box draws what its page says (the scope, the placeholder), so it redraws when the
    /// page does. Set once the page exists: the page makes its box while it is being made.
    _page: Option<Subscription>,
    /// Where a press began that may still turn into moving the window ([`Self::press_moved`]).
    press: Option<gpui::Point<gpui::Pixels>>,
    /// The press became a window move: its release isn't a click into the box.
    moved_window: bool,
}

impl EventEmitter<SearchBoxEvent> for SearchBox {}

impl SearchBox {
    /// The box of `page`, which answers what it says.
    pub(crate) fn new<P: FilterPage + 'static>(
        page: WeakEntity<P>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| TextInput::new(SharedString::default(), cx));
        let events = cx.subscribe_in(&input, window, Self::on_input);
        let watched = page.clone();
        #[expect(
            clippy::used_underscore_binding,
            reason = "the subscription is only kept so it lives as long as the box"
        )]
        cx.defer_in(window, move |this: &mut Self, _, cx| {
            if let Some(page) = watched.upgrade() {
                this._page = Some(cx.observe(&page, |_, _, cx| cx.notify()));
            }
        });
        let labels = Box::new(move |cx: &App| {
            let entity = page.upgrade()?;
            let page = entity.read(cx);
            let (icon, scope) = page.search_scope();
            Some(Labels {
                target: page.filter_target()?,
                icon,
                scope,
                placeholder: page.search_placeholder(cx),
            })
        });
        Self {
            input,
            labels,
            placeholder: SharedString::default(),
            _input: events,
            _page: None,
            press: None,
            moved_window: false,
        }
    }

    /// The pointer moved with a press that began while the box wasn't being typed in, in the
    /// window's title row (the tabs not in the title bar, so the page's row is the window's):
    /// past the system's drag threshold it moves the window, as dragging a folder's search box
    /// there does. Typing, a drag selects text instead.
    fn press_moved(
        &mut self,
        e: &gpui::MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(start) = self.press else {
            return;
        };
        if e.pressed_button != Some(gpui::MouseButton::Left) {
            self.press = None;
            return;
        }
        let moved = e.position - start;
        let threshold = cx.drag_threshold();
        if moved.x.abs() <= threshold.width && moved.y.abs() <= threshold.height {
            return;
        }
        self.press = None;
        self.moved_window = true;
        // The text box took the keyboard on the press; a drag isn't a click into it.
        cx.emit(SearchBoxEvent::ToList {
            select_first: false,
        });
        window.start_window_move();
    }

    /// The text typed (without an IME composition in progress, except a Korean syllable, see
    /// `TextInput::query_text`).
    pub(crate) fn query(&self, cx: &App) -> String {
        self.input.read(cx).query_text()
    }

    /// Whether the keyboard is in the box.
    pub(crate) fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.input.read(cx).focus_handle(cx).is_focused(window)
    }

    /// Ctrl+F: the keyboard goes to the box with its text selected, so typing replaces it.
    pub(crate) fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, TextInput::select_all_text);
        let focus = self.input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Empties the box (the page hears it as a change).
    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        if self.input.read(cx).text().is_empty() {
            return;
        }
        self.input.update(cx, |input, cx| input.set_text("", cx));
        cx.emit(SearchBoxEvent::Changed);
        cx.notify();
    }

    fn on_input(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Changed => cx.emit(SearchBoxEvent::Changed),
            InputEvent::Confirm => cx.emit(SearchBoxEvent::Confirm),
            // Esc: the box empties and the keyboard goes back to the list, as in a folder.
            InputEvent::Cancel => {
                self.clear(cx);
                cx.emit(SearchBoxEvent::ToList {
                    select_first: false,
                });
            }
        }
        cx.notify();
    }

    /// The scope on the right of the box: always while typing searches elsewhere (This PC), as
    /// the folder's box shows a scope other than "this folder"; otherwise while there is text.
    fn scope_chip(labels: &Labels) -> AnyElement {
        let elsewhere = matches!(labels.target, FilterTarget::Search(_));
        div()
            .debug_selector(|| "page-search-scope".to_owned())
            .h(theme::s_20())
            .px(theme::s_6())
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_4())
            .rounded(theme::r_4())
            .text_size(theme::fs_12())
            .when(elsewhere, |d| {
                d.bg(theme::signal_wash()).text_color(theme::text())
            })
            .when(!elsewhere, |d| d.text_color(theme::text_muted()))
            .child(
                svg()
                    .path(labels.icon.path())
                    .size(theme::icon_sm())
                    .flex_none()
                    .text_color(if elsewhere {
                        theme::signal()
                    } else {
                        theme::text_subtle()
                    }),
            )
            .child(labels.scope.clone())
            .into_any_element()
    }

    /// The × in the box: empties it, and the keyboard goes back to the list.
    fn clear_button(cx: &mut Context<Self>) -> AnyElement {
        crate::components::IconButton::new(
            "page-search-clear",
            Icon::Close,
            t!("a11y.clear_filter"),
        )
        .size(crate::components::IconButtonSize::Small)
        .into_div()
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            this.clear(cx);
            cx.emit(SearchBoxEvent::ToList {
                select_first: false,
            });
        }))
        .into_any_element()
    }
}

impl Render for SearchBox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let labels = {
            let app: &App = cx;
            (self.labels)(app)
        };
        if let Some(labels) = &labels
            && self.placeholder != labels.placeholder
        {
            self.placeholder = labels.placeholder.clone();
            let text = labels.placeholder.clone();
            self.input
                .update(cx, |input, cx| input.set_placeholder(text, cx));
        }
        let focused = self
            .input
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx);
        let text = !self.input.read(cx).text().is_empty();
        let elsewhere = labels
            .as_ref()
            .is_some_and(|l| matches!(l.target, FilterTarget::Search(_)));
        let chip = labels
            .as_ref()
            .filter(|_| elsewhere || (focused && text))
            .map(Self::scope_chip);
        crate::components::search_frame(focused, text)
            .id("page-search")
            .debug_selector(|| "page-search".to_owned())
            .key_context(CONTEXT)
            .on_action(cx.listener(|_, _: &SearchBoxDown, _, cx| {
                cx.emit(SearchBoxEvent::ToList { select_first: true });
            }))
            .w_full()
            .overflow_hidden()
            .cursor_text()
            // Whether the box was being typed in is read before the press reaches the text box,
            // which takes the keyboard on it.
            .capture_any_mouse_down(cx.listener(|this, e: &gpui::MouseDownEvent, window, cx| {
                if e.button == gpui::MouseButton::Left {
                    let in_title_row = !crate::explorer::tabs_in_title_bar(cx);
                    let typing = this.is_focused(window, cx);
                    this.press = (in_title_row && !typing).then_some(e.position);
                    this.moved_window = false;
                }
            }))
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, window, cx| {
                this.press_moved(e, window, cx);
            }))
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _: &gpui::MouseUpEvent, _, _| this.press = None),
            )
            .on_mouse_up_out(
                gpui::MouseButton::Left,
                cx.listener(|this, _: &gpui::MouseUpEvent, _, _| this.press = None),
            )
            // A press on the magnifier or around the text: into the box (the text box takes
            // presses on itself).
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                if std::mem::take(&mut this.moved_window) {
                    return;
                }
                if !this.is_focused(window, cx) {
                    this.focus(window, cx);
                }
            }))
            .child(
                svg()
                    .path(Icon::Search.path())
                    .size(theme::icon())
                    .flex_none()
                    .text_color(if text || elsewhere {
                        theme::text_muted()
                    } else {
                        theme::text_subtle()
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(self.input.clone()),
            )
            .when(text, |d| d.child(Self::clear_button(cx)))
            .children(chip)
    }
}

/// A page's search box in its title row, as wide as the folder's at rest.
/// Before a folder's title row was drawn (`workspace::title_bar`, `page_title_middle`); the box
/// fills it.
pub(crate) fn title_slot(search: impl IntoElement) -> AnyElement {
    div()
        .flex_shrink(1.)
        .w(gpui::relative(REST_SHARE))
        // A narrow window squeezes it before the title and the window buttons.
        .min_w(theme::h_ctl() * 3.)
        .max_w(rest_max())
        .child(search)
        .into_any_element()
}

/// A page whose own items the search box filters. The page keeps its items and their order; it
/// gives the fields to match and shows the rows it's told to.
pub(crate) trait FilterItems: FilterPage + Sized + 'static {
    /// How each field of a row matches: the name first (fuzzily, as in a folder), then the rest.
    const FIELDS: &'static [FieldMatch];
    /// The page's filter state.
    fn item_filter(&mut self) -> &mut ItemFilter;
    /// Changes whenever the items or their order do (a new listing, another sort).
    fn filter_revision(&self) -> u64;
    /// The fields of each item, in the list's order. Asked again only for a new revision.
    fn filter_rows(&self) -> Vec<Box<[String]>>;
    /// The rows to show: indexes into the items in ascending order, or `None` for all of them.
    /// `new_query`: the text changed (rather than the items), so the list goes back to its top.
    fn show_filtered(
        &mut self,
        shown: Option<Arc<[usize]>>,
        new_query: bool,
        cx: &mut Context<Self>,
    );
    /// Enter in the box.
    fn filter_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>);
    /// The keyboard goes from the box to the list; `select_first`: the first row is picked when
    /// nothing is (Down).
    fn filter_to_list(&mut self, select_first: bool, window: &mut Window, cx: &mut Context<Self>);
}

/// The matching for a [`FilterItems`] page: its query, the fields it last matched, and the match
/// running in the background.
#[derive(Default)]
pub(crate) struct ItemFilter {
    query: String,
    /// The query the rows shown were matched with.
    shown_for: String,
    /// The items' fields, with the revision they were given at.
    rows: Option<(u64, FieldRows)>,
    task: Option<Task<()>>,
}

impl ItemFilter {
    /// Whether the box holds a query (the page shows only what matches).
    pub(crate) fn is_active(&self) -> bool {
        !self.query.trim().is_empty()
    }

    /// The words typed, to mark in the names they are found in. All of it is words: a page's box
    /// has none of a folder's filters.
    pub(crate) fn words(&self) -> Option<NameWords> {
        NameWords::of(&self.query)
    }

    /// The page's subscription to its box: what the box's events do on every such page.
    pub(crate) fn on_box_event<P: FilterItems>(
        page: &mut P,
        search: &Entity<SearchBox>,
        event: &SearchBoxEvent,
        window: &mut Window,
        cx: &mut Context<P>,
    ) {
        match *event {
            SearchBoxEvent::Changed => {
                let query = search.read(cx).query(cx);
                if query != page.item_filter().query {
                    page.item_filter().query = query;
                    Self::refilter(page, cx);
                }
            }
            SearchBoxEvent::Confirm => page.filter_confirm(window, cx),
            SearchBoxEvent::ToList { select_first } => {
                page.filter_to_list(select_first, window, cx);
            }
        }
    }

    /// Matches the items with the query again: the query changed, or the items did (the page
    /// calls this after a new listing or order). Up to the size a folder filters at once this
    /// runs here; longer lists match in the background and the rows shown stay until then.
    pub(crate) fn refilter<P: FilterItems>(page: &mut P, cx: &mut Context<P>) {
        let query = page.item_filter().query.clone();
        let new_query = query != page.item_filter().shown_for;
        if query.trim().is_empty() {
            let filter = page.item_filter();
            filter.task = None;
            filter.shown_for = query;
            page.show_filtered(None, new_query, cx);
            return;
        }
        let revision = page.filter_revision();
        let cached = page
            .item_filter()
            .rows
            .as_ref()
            .filter(|(at, _)| *at == revision)
            .map(|(_, rows)| Arc::clone(rows));
        let rows = if let Some(rows) = cached {
            rows
        } else {
            let rows: FieldRows = page.filter_rows().into();
            page.item_filter().rows = Some((revision, Arc::clone(&rows)));
            rows
        };
        let how = P::FIELDS;
        if FILTER_PACE.fits(rows.len()) {
            let shown = FILTER_PACE
                .time(rows.len(), || filter_fields(&rows[..], how, &query))
                .map(Arc::<[usize]>::from);
            let filter = page.item_filter();
            filter.task = None;
            filter.shown_for = query;
            page.show_filtered(shown, new_query, cx);
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            let matched = query.clone();
            let shown = cx
                .background_executor()
                .spawn(async move {
                    FILTER_PACE.time(rows.len(), || filter_fields(&rows[..], how, &matched))
                })
                .await;
            let _ = this.update(cx, |page, cx| {
                // Typed on meanwhile, or the items changed: match again.
                if page.item_filter().query != query || page.filter_revision() != revision {
                    Self::refilter(page, cx);
                    return;
                }
                let filter = page.item_filter();
                filter.task = None;
                let new_query = filter.shown_for != query;
                filter.shown_for = query;
                page.show_filtered(shown.map(Arc::<[usize]>::from), new_query, cx);
            });
        });
        page.item_filter().task = Some(task);
    }
}
