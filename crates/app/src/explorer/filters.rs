// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! The filter section of the search panel (Type, Size, Date modified, Contents) and the content
//! search for "this folder".
//!
//! Each filter is a dropdown button showing its value ("Type: Images"); it opens a menu with a
//! check on the current choice, and a set filter is a token with an × to remove it. The buttons
//! are a view of the box text: picking writes the term (`type:image`, `size:>1mb`, `dm:thisweek`,
//! `content:"…"`) through `arke_core::index_query::set_facet`, and every render reads the state
//! back from the text, so typing a term sets its button and removing the button removes the term.
//!
//! Content search in "this folder" reads the folder's files on a background thread and streams
//! matches into the filtered list; "subfolders" does it in the search service. "This PC" can't
//! (the index has names only), which the Contents switch and the result area say.

use std::borrow::Cow;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use arke_core::content::{ContentReader, Outcome, worth_reading};
use arke_core::filter::NameHits;
use arke_core::index_query::{
    self as iq, DatePreset, Facet, FacetState, Query, SizePreset, TypeFilter,
};
use arke_core::site::{Site, site_of};
use arke_core::{Entry, Gen, SortSpec};
use gpui::{
    AnimationExt as _, AnyElement, App, Bounds, ClickEvent, Context, Focusable as _, MouseButton,
    MouseDownEvent, Pixels, Task, Window, canvas, div, prelude::*, svg,
};

use super::scope::{PanelItem, Scope};
use super::similar::SimilarRow;
use super::tagging::Among;
use super::{Explorer, spawn_thread};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::theme;

/// Minimum time between list updates while matches stream in.
const STREAM_EVERY: Duration = Duration::from_millis(80);
/// Files of a network folder read at once by a content search: each waits on a round trip to
/// the server, not on a disk here.
const NET_READERS: usize = 8;

/// Why the files in `dir` aren't read for their contents: on a server every one would be
/// downloaded, in an archive every one unpacked. `None` where they are.
fn no_contents(dir: &Path) -> Option<Cow<'static, str>> {
    match site_of(dir) {
        Site::Disk => None,
        Site::Archive(_) => Some(arke_core::archive_fs::not_available().into()),
        Site::Server(_) | Site::Unknown => Some(t!("filter.contents_remote")),
    }
}

/// The dropdown filters, in panel order.
pub(crate) const FACETS: [Facet; 3] = [Facet::Type, Facet::Size, Facet::Date];

/// Inputs a filter result depends on: directory, content version, sort, query, whether the names
/// similar to it are listed too, the tags revision when it asks for tags, and implicit content
/// search mode. Any change means recompute.
pub(super) type FilterKey = (Gen, u64, SortSpec, String, bool, Option<u64>, bool);

/// A filter result and the inputs it was made from.
pub(super) struct Filtered {
    pub(super) key: FilterKey,
    pub(super) entries: Arc<Vec<Entry>>,
    /// How many of `entries`, the last, are only similar to the query (`explorer/similar.rs`).
    similar: usize,
    /// Whether the query could have similar names at all.
    possible: bool,
}

impl Filtered {
    /// What was `found` for `query` with the inputs `key`.
    pub(super) fn new(key: FilterKey, query: &Query, found: NameHits) -> Self {
        Self {
            key,
            entries: Arc::new(found.entries),
            similar: found.similar,
            possible: iq::has_similar(&query.text),
        }
    }

    /// The extra row of this result, with the item it comes before.
    fn similar_row(&self) -> Option<(usize, SimilarRow)> {
        let opened = self.key.4;
        SimilarRow::of(self.entries.len(), self.similar, opened, || self.possible)
    }
}

/// The filter box's query applied to the folder shown: the last result, and the filter
/// computing the next one (in the background, or reading files for `content:`).
#[derive(Default)]
pub(super) struct ListFilter {
    /// The last result; shown while the next one is computed so the full list doesn't flash
    /// back.
    pub(super) result: Option<Filtered>,
    /// The inputs of the filter running now.
    pub(super) inflight: Option<FilterKey>,
    pub(super) task: Option<Task<()>>,
    /// Content search (`content:`) running over this folder's files.
    pub(super) content: Option<ContentFilter>,
}

impl ListFilter {
    /// No filter: the result goes, and a running filter or content search stops.
    pub(super) fn clear(&mut self) {
        self.result = None;
        self.inflight = None;
        self.task = None;
        self.content = None;
    }

    /// Takes the similar names off the result, which needs no new filter. Not while one is
    /// running: its own result, for what is asked now, comes instead.
    pub(super) fn drop_similar(&mut self) {
        if self.inflight.is_some() {
            return;
        }
        if let Some(result) = self.result.as_mut() {
            let exact = result.entries.len().saturating_sub(result.similar);
            result.entries = Arc::new(result.entries[..exact].to_vec());
            result.similar = 0;
            result.key.4 = false;
        }
    }
}

/// A running content search over the current folder. Dropping it stops the reader thread.
pub(crate) struct ContentFilter {
    cancel: Arc<AtomicBool>,
    /// Files read so far.
    read: Arc<AtomicUsize>,
    /// Files to read (known once the reader has applied the other filters).
    total: Arc<AtomicUsize>,
    reader: Arc<ContentReader<Match>>,
}

impl Drop for ContentFilter {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

enum Found {
    /// A matching file.
    Match(Match),
    Progress,
    Done,
}

/// A file with the text looked for in it.
struct Match {
    /// Its name is only similar to the one typed with that text, and not as typed.
    similar: bool,
    /// Its place among the files read.
    at: usize,
    entry: Entry,
}

/// What a content search's reader threads share.
struct Reading {
    fs: Arc<dyn arke_core::Fs>,
    /// A file is the match it would be.
    reader: Arc<ContentReader<Match>>,
    dir: PathBuf,
    meta_cache: Option<Arc<arke_core::media_meta_cache::MediaMetaCache>>,
    cancel: Arc<AtomicBool>,
    /// Files read so far.
    read: Arc<AtomicUsize>,
    /// Files to read.
    total: Arc<AtomicUsize>,
    tx: flume::Sender<Found>,
}

/// Where the panel and its filter buttons were drawn last frame, so a filter's menu can open
/// right under its button inside the panel (screen readers then keep it in the panel's tree).
#[derive(Default)]
pub(crate) struct PanelGeometry {
    panel: Option<Bounds<Pixels>>,
    buttons: [Option<Bounds<Pixels>>; 3],
}

/// Which bounds a [`measure`] element records.
#[derive(Clone, Copy)]
enum Measured {
    Panel,
    Button(usize),
}

impl PanelGeometry {
    /// Records `bounds`; true when they moved (redraw so the menu follows).
    fn set(&mut self, what: Measured, bounds: Bounds<Pixels>) -> bool {
        let slot = match what {
            Measured::Panel => &mut self.panel,
            Measured::Button(ix) => &mut self.buttons[ix],
        };
        let moved = *slot != Some(bounds);
        *slot = Some(bounds);
        moved
    }
}

/// Invisible element recording where its parent was drawn.
fn measure(geometry: &Rc<RefCell<PanelGeometry>>, what: Measured) -> impl IntoElement {
    let geometry = Rc::clone(geometry);
    canvas(
        move |bounds, window, _| {
            if geometry.borrow_mut().set(what, bounds) {
                crate::redraw::after_this_frame(window);
            }
        },
        |_, (), _, _| {},
    )
    // Pinned to the corner: without insets an absolute child starts inside its parent's padding,
    // which put a filter's menu and the press that closes it off its button.
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Records the panel's bounds (place it inside the panel).
pub(crate) fn panel_measure(geometry: &Rc<RefCell<PanelGeometry>>) -> impl IntoElement {
    measure(geometry, Measured::Panel)
}

fn type_label(t: TypeFilter) -> Cow<'static, str> {
    match t {
        TypeFilter::Folder => t!("filter.type_folder"),
        TypeFilter::Document => t!("filter.type_document"),
        TypeFilter::Image => t!("filter.type_image"),
        TypeFilter::Audio => t!("filter.type_audio"),
        TypeFilter::Video => t!("filter.type_video"),
        TypeFilter::Archive => t!("filter.type_archive"),
        TypeFilter::Code => t!("filter.type_code"),
        TypeFilter::Executable => t!("filter.type_app"),
    }
}

fn size_label(p: SizePreset) -> Cow<'static, str> {
    match p {
        SizePreset::Over1Mb => t!("filter.size_over", size = "1 MB"),
        SizePreset::Over100Mb => t!("filter.size_over", size = "100 MB"),
        SizePreset::Over1Gb => t!("filter.size_over", size = "1 GB"),
        SizePreset::Empty => t!("filter.size_empty"),
    }
}

fn date_label(p: DatePreset) -> Cow<'static, str> {
    match p {
        DatePreset::Today => t!("filter.date_today"),
        DatePreset::ThisWeek => t!("filter.date_week"),
        DatePreset::ThisMonth => t!("filter.date_month"),
        DatePreset::ThisYear => t!("filter.date_year"),
    }
}

pub(crate) fn facet_name(facet: Facet) -> Cow<'static, str> {
    match facet {
        Facet::Type => t!("filter.type"),
        Facet::Size => t!("filter.size"),
        Facet::Date => t!("filter.date"),
        Facet::Content => t!("filter.contents"),
        Facet::Tag => t!("tag.word"),
    }
}

/// The "no filter" row of a menu.
fn any_label(facet: Facet) -> Cow<'static, str> {
    match facet {
        Facet::Size => t!("filter.any_size"),
        Facet::Date => t!("filter.any_date"),
        Facet::Type | Facet::Content | Facet::Tag => t!("filter.any_type"),
    }
}

const fn facet_id(facet: Facet) -> &'static str {
    match facet {
        Facet::Type => "filter-type",
        Facet::Size => "filter-size",
        Facet::Date => "filter-date",
        Facet::Content => "filter-contents",
        Facet::Tag => "filter-tag",
    }
}

const fn facet_slot(facet: Facet) -> usize {
    match facet {
        Facet::Type | Facet::Content | Facet::Tag => 0,
        Facet::Size => 1,
        Facet::Date => 2,
    }
}

/// What a set filter shows: the preset's name, or the terms as typed. `None` when off.
fn state_label<T: Copy>(
    state: &FacetState<T>,
    label: impl Fn(T) -> Cow<'static, str>,
) -> Option<String> {
    match state {
        FacetState::Off => None,
        FacetState::Preset(p) => Some(label(*p).into_owned()),
        FacetState::Custom(raw) => Some(raw.clone()),
    }
}

/// What a condition token in the search box says (`search_tokens.rs`): the preset's name
/// ("Images", "This week"), or the term as typed.
pub(super) fn condition_label(term: &str) -> String {
    if let Some(names) = iq::tag_term_names(term) {
        return t!("tag.on_item", tags = names.join(&t!("tag.between"))).into_owned();
    }
    state_label(&iq::type_state(term), type_label)
        .or_else(|| state_label(&iq::size_state(term), size_label))
        .or_else(|| {
            state_label(
                &iq::date_state(term, crate::platform::sys::clock()),
                date_label,
            )
        })
        .unwrap_or_else(|| term.to_owned())
}

/// One row of a filter menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MenuChoice {
    pub(crate) label: String,
    /// The term it writes; `None` removes the filter.
    pub(crate) term: Option<String>,
    pub(crate) selected: bool,
}

/// Menu rows for one facet's state: "Any …" first, then terms typed by hand (kept as they are),
/// then the presets.
fn choices<T: Copy + PartialEq>(
    facet: Facet,
    state: &FacetState<T>,
    presets: &[T],
    label: impl Fn(T) -> Cow<'static, str>,
    term: impl Fn(T) -> &'static str,
) -> Vec<MenuChoice> {
    let mut out = vec![MenuChoice {
        label: any_label(facet).into_owned(),
        term: None,
        selected: *state == FacetState::Off,
    }];
    if let FacetState::Custom(raw) = state {
        out.push(MenuChoice {
            label: t!("filter.custom", term = raw).into_owned(),
            term: Some(raw.clone()),
            selected: true,
        });
    }
    out.extend(presets.iter().map(|p| MenuChoice {
        label: label(*p).into_owned(),
        term: Some(term(*p).to_owned()),
        selected: *state == FacetState::Preset(*p),
    }));
    out
}

impl Explorer {
    /// Replaces the box text the way a filter does and reruns the search, keeping the panel open.
    /// `arke.exe --search <text>`: a whole computer search for `text`, the box filled in and focused.
    pub(crate) fn search_computer(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_scope(crate::explorer::scope::Scope::Computer, cx);
        self.write_query(text, None, true, window, cx);
    }

    /// Focus stays in the panel when it has it (keyboard use); `focus_box` moves it to the box
    /// with the caret at `caret` (default: the end), for terms that need typing.
    pub(super) fn write_query(
        &mut self,
        text: String,
        caret: Option<usize>,
        focus_box: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The conditions become the box's tokens, the rest its text (`search_tokens.rs`); a caret
        // keeps its distance from the end, where `content:"…"` is.
        let (terms, rest) = iq::take_conditions(&text, false);
        let caret = caret.map(|at| rest.len().saturating_sub(text.len().saturating_sub(at)));
        self.filter_terms = terms;
        // Ctrl+Z in the box takes the filter back out.
        self.filter_input.update(cx, |input, cx| {
            input.replace_text(rest.clone(), cx);
            let at = caret.unwrap_or(rest.len());
            input.select_range(at..at, cx);
        });
        self.query = iq::join_conditions(&self.filter_terms, &rest);
        self.panel.strip_open = true;
        self.on_query_changed(cx);
        let focus = self.filter_input.read(cx).focus_handle(cx);
        if focus_box || !self.panel.focus.is_focused(window) {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    pub(crate) fn set_facet(
        &mut self,
        facet: Facet,
        term: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = iq::set_facet(&self.query, facet, term);
        self.panel.menu = None;
        self.write_query(text, None, false, window, cx);
    }

    /// Implicit content search mode is active for plain text in the current scope/location.
    pub(crate) fn content_mode_active(&self) -> bool {
        self.content_search && self.contents_unavailable().is_none()
    }

    /// Whether content search is currently on (either by mode toggle or explicit `content:` text).
    pub(crate) fn contents_on(&self) -> bool {
        self.content_mode_active() || iq::has_content_term(&self.query)
    }

    /// Parses `self.query`, applying implicit content search when active.
    pub(crate) fn parsed_query(&self, clock: iq::Clock) -> Query {
        let q = Query::parse(&self.query, clock);
        if self.content_mode_active() {
            q.with_implicit_content()
        } else {
            q
        }
    }

    pub(crate) fn toggle_contents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on = !self.contents_on();
        self.content_search = on;
        self.similar.close();
        self.panel.menu = None;
        if !on && iq::has_content_term(&self.query) {
            let was_open = self.panel.strip_open;
            let text = iq::set_content_search(&self.query, false);
            self.write_query(text, None, false, window, cx);
            self.panel.strip_open = was_open;
            cx.notify();
            return;
        }
        self.on_query_changed(cx);
        if !self.panel.focus.is_focused(window) {
            self.keep_filter_focus(window, cx);
        }
        cx.notify();
    }

    /// Removes every filter (the name text stays; content text becomes name text again).
    pub(crate) fn clear_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut text = iq::set_content_search(&self.query, false);
        for facet in FACETS.into_iter().chain([Facet::Tag]) {
            text = iq::set_facet(&text, facet, None);
        }
        self.panel.menu = None;
        self.write_query(text, None, false, window, cx);
    }

    /// Why Contents can't be used here: whole-PC search only knows names, and elsewhere see
    /// [`no_contents`].
    fn contents_unavailable(&self) -> Option<Cow<'static, str>> {
        if self.scope() == Scope::Computer {
            Some(t!("filter.contents_unavailable"))
        } else {
            self.display_path().and_then(no_contents)
        }
    }

    /// Contents can be switched now (it can always be turned off).
    pub(crate) fn contents_usable(&self) -> bool {
        self.contents_unavailable().is_none() || iq::has_content_term(&self.query)
    }

    /// The value a Type, Size or Date filter shows; `None` when off.
    pub(crate) fn facet_value(&self, facet: Facet) -> Option<String> {
        let text = self.query.as_str();
        match facet {
            Facet::Type => state_label(&iq::type_state(text), type_label),
            Facet::Size => state_label(&iq::size_state(text), size_label),
            Facet::Date => state_label(
                &iq::date_state(text, crate::platform::sys::clock()),
                date_label,
            ),
            Facet::Content => self.contents_on().then(|| facet_name(facet).into_owned()),
            Facet::Tag => iq::has_tag_term(text).then(|| facet_name(facet).into_owned()),
        }
    }

    /// Some filter is set (Clear filters shows).
    pub(crate) fn any_filter(&self) -> bool {
        FACETS
            .into_iter()
            .chain([Facet::Tag, Facet::Content])
            .any(|facet| self.facet_value(facet).is_some())
    }

    /// Rows of `facet`'s menu for the current text.
    pub(crate) fn menu_choices(&self, facet: Facet) -> Vec<MenuChoice> {
        let text = self.query.as_str();
        match facet {
            Facet::Type => choices(
                facet,
                &iq::type_state(text),
                &TypeFilter::ALL,
                type_label,
                type_term,
            ),
            Facet::Size => choices(
                facet,
                &iq::size_state(text),
                &SizePreset::ALL,
                size_label,
                SizePreset::term,
            ),
            Facet::Date => choices(
                facet,
                &iq::date_state(text, crate::platform::sys::clock()),
                &DatePreset::ALL,
                date_label,
                DatePreset::term,
            ),
            Facet::Content | Facet::Tag => Vec::new(),
        }
    }

    /// Opens `facet`'s menu (or closes it when open) with the cursor on the current choice, shown
    /// when opened with the keys (`keys`). The panel takes keyboard focus so the arrows move in the
    /// menu.
    pub(crate) fn toggle_filter_menu(
        &mut self,
        facet: Facet,
        keys: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panel.menu == Some(facet) {
            self.panel.menu = None;
        } else {
            self.panel.menu = Some(facet);
            self.panel.menu_keys = keys;
            self.panel.menu_cursor = self
                .menu_choices(facet)
                .iter()
                .position(|c| c.selected)
                .unwrap_or(0);
        }
        self.panel.cursor = PanelItem::Filter(facet);
        self.panel.strip_open = true;
        window.focus(&self.panel.focus, cx);
        cx.notify();
    }

    /// Picks row `ix` of `facet`'s menu and closes it.
    pub(crate) fn pick_menu_choice(
        &mut self,
        facet: Facet,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(choice) = self.menu_choices(facet).into_iter().nth(ix) {
            self.set_facet(facet, choice.term.as_deref(), window, cx);
        }
        self.panel.menu = None;
        cx.notify();
    }

    /// The Filters section of the panel: heading (with Clear filters), the three dropdowns and the
    /// Contents switch. `cursor` is the keyboard position while the panel has focus.
    pub(super) fn render_filter_section(
        &self,
        cursor: Option<PanelItem>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let clear = self.any_filter().then(|| {
            let at = cursor == Some(PanelItem::ClearFilters);
            crate::components::Button::new("filter-clear-all", t!("filter.clear_all").into_owned())
                .variant(crate::components::ButtonVariant::Subtle)
                .into_div()
                // The panel's keyboard cursor: the ring of a focused control (the panel keeps the
                // real focus in its search box).
                .when(at, |d| {
                    d.aria_active_descendant().shadow(theme::focus_ring())
                })
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.clear_filters(window, cx);
                }))
                .into_any_element()
        });
        let buttons = FACETS.map(|facet| {
            let at = cursor == Some(PanelItem::Filter(facet));
            self.filter_button(facet, at, cx)
        });
        div()
            .flex()
            .flex_col()
            .gap(theme::s_8())
            .child(super::scope::panel_heading(t!("filter.section"), clear))
            .child(
                div()
                    .id("filter-group")
                    .a11y(gpui::Role::Group, t!("filter.section"))
                    .flex()
                    .flex_wrap()
                    .gap(theme::s_8())
                    .children(buttons),
            )
            .child(self.contents_row(cursor == Some(PanelItem::Contents), cx))
            .into_any_element()
    }

    /// A Type / Size / Date dropdown: "Type ⌄" when off; when set, a token "Type: Images ×".
    fn filter_button(&self, facet: Facet, at: bool, cx: &mut Context<Self>) -> AnyElement {
        use crate::workspace::TooltipBelowExt as _;
        let value = self.facet_value(facet);
        let set = value.is_some();
        let open = self.panel.menu == Some(facet);
        let name = facet_name(facet).into_owned();
        let spoken = value
            .clone()
            .unwrap_or_else(|| any_label(facet).into_owned());
        let remove = value.as_ref().map(|v| {
            let label = t!("filter.remove_named", name = format!("{name}: {v}")).into_owned();
            crate::components::IconButton::new(
                match facet {
                    Facet::Type => "filter-type-clear",
                    Facet::Size => "filter-size-clear",
                    Facet::Date | Facet::Content | Facet::Tag => "filter-date-clear",
                },
                Icon::Close,
                label,
            )
            .size(crate::components::IconButtonSize::Small)
            .into_div()
            // A button in the panel's row of filters: its tooltip below it.
            .tooltip_below(t!("filter.remove").into_owned())
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.set_facet(facet, None, window, cx);
            }))
        });
        div()
            .id(facet_id(facet))
            .a11y_combo_named(name.clone(), spoken, open)
            .a11y_open_close(open, cx.entity().downgrade(), move |this, window, cx| {
                this.toggle_filter_menu(facet, true, window, cx);
            })
            .when(set, |d| d.aria_keyshortcuts("Delete"))
            .when(
                at && !open,
                gpui::StatefulInteractiveElement::aria_active_descendant,
            )
            .relative()
            .flex_none()
            .h(theme::h_ctl_md())
            .pl(theme::s_12())
            // The ×'s center sits 14 px from the edge.
            .pr(if set { theme::s_4() } else { theme::s_8() })
            .flex()
            .items_center()
            .gap(theme::s_6())
            .rounded(theme::r_8())
            .border_1()
            .cursor_pointer()
            .text_size(theme::fs_12())
            .text_color(theme::text())
            .whitespace_nowrap()
            .border_color(if set {
                theme::clear()
            } else {
                theme::line_strong()
            })
            .when(at, |d| d.shadow(theme::focus_ring()))
            .when(set, |d| d.bg(theme::signal_wash()))
            .when(!set, |d| {
                d.bg(if open {
                    theme::wash_strong()
                } else {
                    theme::wash()
                })
                .hover(|s| s.bg(theme::wash_strong()))
            })
            .child(measure(
                &self.panel.geometry,
                Measured::Button(facet_slot(facet)),
            ))
            .child(div().child(if set { format!("{name}:") } else { name }))
            .when_some(value, |d, v| {
                d.child(
                    div()
                        .min_w_0()
                        .max_w(theme::filter_value_max_w())
                        .truncate()
                        .font_weight(theme::FW_STRONG)
                        .child(v),
                )
            })
            .when(!set, |d| d.child(chevron()))
            .children(remove)
            .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                this.toggle_filter_menu(facet, e.is_keyboard(), window, cx);
            }))
            .into_any_element()
    }

    /// Row `ix` of `facet`'s menu (`count` rows): a check on the current choice, `at` the
    /// keyboard row (`focused`: reported as focused).
    fn menu_option(
        facet: Facet,
        ix: usize,
        count: usize,
        choice: MenuChoice,
        focused: bool,
        at: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        crate::components::DropdownOption::new((facet_id(facet), ix), choice.label)
            .selected(choice.selected)
            .highlighted(at)
            .focused(focused)
            .position(ix, count)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.pick_menu_choice(facet, ix, window, cx);
            }))
            .into_any_element()
    }

    /// The open filter's menu, placed under its button. Drawn last inside the panel so it covers
    /// what is below; `keyboard`: the panel has focus (the cursor row is reported as focused).
    pub(super) fn render_filter_menu(
        &self,
        keyboard: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let facet = self.panel.menu?;
        let (left, top) = {
            let g = self.panel.geometry.borrow();
            let (panel, button) = (g.panel?, g.buttons[facet_slot(facet)]?);
            // Under the button, but not past the panel's right edge (the window edge may be
            // right there).
            let room = (panel.size.width - theme::filter_menu_w()).max(gpui::px(0.));
            (
                (button.left() - panel.left()).min(room),
                button.bottom() - panel.top() + theme::s_4(),
            )
        };
        let choices = self.menu_choices(facet);
        let count = choices.len();
        let mut rows: Vec<AnyElement> = Vec::with_capacity(count + 1);
        for (ix, choice) in choices.into_iter().enumerate() {
            let at = ix == self.panel.menu_cursor;
            rows.push(Self::menu_option(
                facet,
                ix,
                count,
                choice,
                keyboard && at,
                self.panel.menu_keys && at,
                cx,
            ));
            // "Any …" stands apart from the choices.
            if ix == 0 {
                rows.push(crate::components::dropdown_divider().into_any_element());
            }
        }
        Some(
            div()
                .absolute()
                .left(left)
                .top(top)
                .child(
                    crate::components::Dropdown::new(("filter-menu", facet_slot(facet)), count)
                        .label(facet_name(facet).into_owned())
                        .min_w(theme::filter_menu_w())
                        .children(rows)
                        .into_div()
                        .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                        })
                        // A press anywhere else closes it, like any menu. Its own button is left
                        // to the button's click, which closes it (closing here would reopen it).
                        .on_mouse_down_out({
                            let geometry = Rc::clone(&self.panel.geometry);
                            cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                let on_button = geometry.borrow().buttons[facet_slot(facet)]
                                    .is_some_and(|b| b.contains(&e.position));
                                if !on_button && this.panel.menu == Some(facet) {
                                    this.panel.menu = None;
                                    cx.notify();
                                }
                            })
                        })
                        // A dropdown's list appears as a menu does: a short fade in place.
                        .with_animation(
                            ("filter-menu-appear", facet_slot(facet)),
                            crate::motion::menu_enter(),
                            crate::motion::fade_in,
                        ),
                )
                .into_any_element(),
        )
    }

    /// Compact toggle chip inside the search box for switching content search on/off.
    pub(super) fn render_contents_chip(
        &self,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        use crate::workspace::TooltipBelowExt as _;
        if !self.contents_usable() {
            return None;
        }
        let on = self.contents_on();
        Some(
            div()
                .id("contents-chip")
                .a11y_button(t!("filter.contents_tip"))
                .aria_toggled(crate::a11y::toggled(on))
                .h(theme::s_20())
                .px(theme::s_6())
                .flex()
                .flex_none()
                .items_center()
                .gap(theme::s_4())
                .rounded(theme::r_4())
                .cursor_pointer()
                .when(on, |d| {
                    d.bg(theme::signal_wash())
                        .text_color(theme::text())
                        .hover(|s| s.bg(theme::wash_strong()))
                })
                .when(!on, |d| {
                    d.text_color(theme::text_muted())
                        .hover(|s| s.bg(theme::wash_strong()))
                })
                .text_size(theme::fs_12())
                .child(
                    svg()
                        .path(Icon::KfDocuments.path())
                        .size(theme::icon_sm())
                        .text_color(if on {
                            theme::signal()
                        } else {
                            theme::text_subtle()
                        }),
                )
                .child(t!("filter.contents").to_string())
                .when(
                    !(focused && (self.query.is_empty() || self.panel.strip_open)),
                    |d| d.tooltip_below(t!("filter.contents_tip")),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.clear_search_press();
                        cx.stop_propagation();
                    }),
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    if !this.contents_usable() {
                        return;
                    }
                    let in_box = this
                        .filter_input
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window);
                    if let Some(wanted) = this.scope_on_entering(in_box, cx) {
                        this.set_scope(wanted, cx);
                    }
                    this.toggle_contents(window, cx);
                }))
                .into_any_element(),
        )
    }

    /// "Search file contents" switch, with what it does or why it can't be used here.
    fn contents_row(&self, at: bool, cx: &mut Context<Self>) -> AnyElement {
        let on = self.contents_on();
        let usable = self.contents_usable();
        let label = t!("filter.contents_tip").into_owned();
        let detail = self
            .contents_unavailable()
            .unwrap_or_else(|| t!("filter.contents_desc"))
            .into_owned();
        div()
            .id("filter-contents")
            .a11y(gpui::Role::Switch, label.clone())
            .aria_toggled(crate::a11y::toggled(on))
            .aria_description(detail.clone())
            .a11y_disabled(!usable)
            .when(at, gpui::StatefulInteractiveElement::aria_active_descendant)
            .min_h(theme::h_ctl())
            // The text lines up with the rest of the panel; hover and focus reach past it.
            .mx(-theme::s_8())
            .px(theme::s_8())
            .py(theme::s_4())
            .flex()
            .items_center()
            .gap(theme::s_12())
            .rounded(theme::r_8())
            .when(at, |d| d.shadow(theme::focus_ring()))
            .when(usable, |d| {
                d.cursor_pointer().hover(|s| s.bg(theme::wash()))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(theme::fs_13())
                            .text_color(if usable {
                                theme::text()
                            } else {
                                theme::text_muted()
                            })
                            .child(label),
                    )
                    .child(
                        div()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_subtle())
                            .child(detail),
                    ),
            )
            // The row takes the click and tells screen readers about the switch.
            .child(crate::components::Switch::look(on, usable))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                if this.contents_usable() {
                    this.panel.cursor = PanelItem::Contents;
                    this.toggle_contents(window, cx);
                }
            }))
            .into_any_element()
    }

    /// Content search in this folder is running.
    pub(crate) const fn content_searching(&self) -> bool {
        self.filter.content.is_some() && self.filter.inflight.is_some()
    }

    /// Context bar texts for a content search in this folder.
    pub(super) fn content_info(&self) -> Vec<String> {
        let Some(filter) = &self.filter.content else {
            return Vec::new();
        };
        let read = filter.read.load(Ordering::Relaxed);
        let total = filter.total.load(Ordering::Relaxed);
        let progress = if self.content_searching() {
            t!(
                "info.content_reading",
                read = arke_core::format::format_count(read),
                total = arke_core::format::format_count(total)
            )
            .into_owned()
        } else {
            tn!("info.content_read", total).into_owned()
        };
        std::iter::once(progress)
            .chain(unread_info(filter.reader.unread()))
            .collect()
    }

    /// The inputs of the filter of the list as it is now.
    pub(super) fn filter_key(&self, cx: &App) -> Option<FilterKey> {
        let model = self.model.as_ref()?;
        Some((
            model.generation,
            model.version,
            model.sorted_by,
            self.query.clone(),
            self.similar_opened(),
            self.tags_revision(cx),
            self.content_mode_active(),
        ))
    }

    /// The filter result on show; `None` without a filter, and before the folder's first result.
    pub(super) fn shown_filter(&self) -> Option<&Filtered> {
        let generation = self.model.as_ref()?.generation;
        self.filter
            .result
            .as_ref()
            .filter(|f| self.is_filtering() && f.key.0 == generation)
    }

    /// The extra row of the folder's filtered list, with the item it comes before.
    pub(super) fn filter_similar_row(&self) -> Option<(usize, SimilarRow)> {
        self.shown_filter()?.similar_row()
    }

    /// Starts reading this folder's files for `query`'s content text; matches stream into the
    /// filtered list. Replacing or dropping `filter.content` stops it. The files are those whose
    /// name is as typed, and then the similar ones once they were opened or when none of the
    /// others has the text; only those `among` when tags are asked for too.
    pub(super) fn start_content_filter(
        &mut self,
        key: FilterKey,
        entries: Arc<Vec<Entry>>,
        query: Query,
        among: Option<Among>,
        cx: &mut Context<Self>,
    ) {
        let (Some(reader), Some(dir)) = (
            query.content_needle().and_then(ContentReader::new),
            self.model.as_ref().map(|m| m.path.clone()),
        ) else {
            return;
        };
        // No matches, and say why.
        if let Some(why) = no_contents(&dir) {
            self.filter.content = None;
            self.filter.inflight = None;
            self.filter.result = Some(Filtered::new(key, &query, NameHits::default()));
            self.notice.text = Some(why.into_owned());
            cx.notify();
            return;
        }
        let filter = ContentFilter {
            cancel: Arc::new(AtomicBool::new(false)),
            read: Arc::new(AtomicUsize::new(0)),
            total: Arc::new(AtomicUsize::new(0)),
            reader: Arc::new(reader),
        };
        let (tx, rx) = flume::unbounded::<Found>();
        let reading = Reading {
            fs: Arc::clone(&self.services.fs),
            reader: Arc::clone(&filter.reader),
            dir,
            meta_cache: super::media_meta_cache(),
            cancel: Arc::clone(&filter.cancel),
            read: Arc::clone(&filter.read),
            total: Arc::clone(&filter.total),
            tx,
        };
        self.filter.content = Some(filter);
        // Start empty: the last query's matches would be wrong for this one.
        self.filter.result = Some(Filtered::new(key.clone(), &query, NameHits::default()));
        self.filter.inflight = Some(key.clone());
        let (asked, similar) = (query.clone(), key.4);
        spawn_thread("content-filter", move || {
            reading.run(&entries, &asked, among.as_ref(), similar);
        });
        self.filter.task = Some(cx.spawn(async move |this, cx| {
            let mut found: Vec<Match> = Vec::new();
            loop {
                let mut done = rx
                    .recv_async()
                    .await
                    .map_or(true, |msg| take(msg, &mut found));
                // Take whatever else is ready, so matches arrive in batches.
                while !done && let Ok(msg) = rx.try_recv() {
                    done = take(msg, &mut found);
                }
                let hits = NameHits {
                    entries: found.iter().map(|m| m.entry.clone()).collect(),
                    similar: found.iter().filter(|m| m.similar).count(),
                };
                let current = this
                    .update(cx, |this, cx| {
                        if this.filter.inflight.as_ref() != Some(&key) {
                            return false;
                        }
                        this.filter.result = Some(Filtered::new(key.clone(), &query, hits));
                        if done {
                            this.filter.inflight = None;
                        }
                        this.drop_filtered_out();
                        this.resolve_cursor();
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !current || done {
                    return;
                }
                cx.background_executor().timer(STREAM_EVERY).await;
            }
        }));
    }
}

impl Reading {
    /// Reads the files among `entries` that `query` is for: those named as typed, then the
    /// similar ones if `similar` asks for them or none of the others has the text (as a search
    /// of the subfolders falls back to them).
    fn run(&self, entries: &[Entry], query: &Query, among: Option<&Among>, similar: bool) {
        let (names, mut others) = candidates(entries, query, among, similar);
        let mut found = self.read_files(names, false);
        if others.is_empty() {
            found |= self.read_set_aside();
        }
        found |= self.cancel.load(Ordering::Relaxed);
        if !(found || similar) && others.is_empty() && iq::has_similar(&query.text) {
            others = candidates(entries, query, among, true).1;
        }
        self.read_files(others, true);
        self.read_set_aside();
        if let Some(cache) = &self.meta_cache {
            cache.maybe_compact();
        }
        if !self.cancel.load(Ordering::Relaxed) {
            let _ = self.tx.send(Found::Done);
        }
    }

    /// Reads those of `files` worth it but the ones the reader sets aside, sending matches and
    /// progress. Matches carry their place in the folder, so the list keeps the folder's order.
    /// Whether there was a match.
    fn read_files(&self, files: Vec<Entry>, similar: bool) -> bool {
        let files: Vec<Entry> = files.into_iter().filter(worth_reading).collect();
        self.total.fetch_add(files.len(), Ordering::Relaxed);
        let _ = self.tx.send(Found::Progress);
        let next = AtomicUsize::new(0);
        self.on_readers(files.len(), |cache_worker| {
            let at = next.fetch_add(1, Ordering::Relaxed);
            let entry = files.get(at)?.clone();
            if self.cancel.load(Ordering::Relaxed) {
                return None;
            }
            let path = self.dir.join(&*entry.name);
            if let Some(kind) = arke_core::media_meta_text::media_meta_kind(&entry.name)
                && let Some(worker) = cache_worker.as_mut()
            {
                let hit = worker.search_file(
                    &*self.fs,
                    &path,
                    &entry,
                    kind,
                    self.reader.matcher(),
                    &self.cancel,
                );
                let file = Match { similar, at, entry };
                return Some(match hit {
                    Some(line) => Outcome::Match(file, line),
                    None => Outcome::Done,
                });
            }
            let size = entry.size;
            let file = Match { similar, at, entry };
            Some(self.reader.read(&*self.fs, path, size, file, &self.cancel))
        })
    }

    /// Reads the files set aside: the big ones, and those that take long. Whether there was a
    /// match.
    fn read_set_aside(&self) -> bool {
        self.on_readers(usize::MAX, |_| {
            self.reader.read_later(&*self.fs, &self.cancel)
        })
    }

    /// Calls `read` until it has no more, and passes on what it comes to. On a file server each
    /// file waits on a round trip: several of the at most `files` are read at once.
    fn on_readers(
        &self,
        files: usize,
        read: impl Fn(&mut Option<arke_core::media_meta_cache::CacheWorker>) -> Option<Outcome<Match>>
            + Sync,
    ) -> bool {
        let readers = if arke_core::fs::is_network_path(&self.dir) {
            NET_READERS
        } else {
            4
        };
        let found = AtomicBool::new(false);
        std::thread::scope(|scope| {
            for _ in 0..readers.min(files) {
                scope.spawn(|| {
                    let mut cache_worker = self
                        .meta_cache
                        .as_ref()
                        .map(arke_core::media_meta_cache::MediaMetaCache::worker);
                    let mut last = Instant::now();
                    while let Some(outcome) = read(&mut cache_worker) {
                        if !matches!(outcome, Outcome::Later) {
                            self.read.fetch_add(1, Ordering::Relaxed);
                        }
                        if let Outcome::Match(hit, _line) = outcome {
                            found.store(true, Ordering::Relaxed);
                            let _ = self.tx.send(Found::Match(hit));
                        } else if last.elapsed() >= STREAM_EVERY {
                            let _ = self.tx.send(Found::Progress);
                            last = Instant::now();
                        }
                    }
                });
            }
        });
        found.into_inner()
    }
}

/// Context bar text for files a content search couldn't search.
pub(super) fn unread_info(files: u64) -> Option<String> {
    let files = usize::try_from(files).unwrap_or(usize::MAX);
    (files > 0).then(|| tn!("info.unsearched", files).into_owned())
}

/// The entries `query`'s name text and conditions leave: those named as typed, and the similar
/// ones.
fn candidates(
    entries: &[Entry],
    query: &Query,
    among: Option<&Among>,
    similar: bool,
) -> (Vec<Entry>, Vec<Entry>) {
    let mut names = super::tagging::find(entries, query, among, similar);
    let exact = names.entries.len() - names.similar;
    let others = names.entries.split_off(exact);
    (names.entries, others)
}

/// Adds a match in its place in the folder, the similar names after the others; true once the
/// readers are done.
fn take(msg: Found, found: &mut Vec<Match>) -> bool {
    match msg {
        Found::Match(hit) => {
            let place = found.partition_point(|m| (m.similar, m.at) < (hit.similar, hit.at));
            found.insert(place, hit);
            false
        }
        Found::Progress => false,
        Found::Done => true,
    }
}

/// The term a Type choice writes.
const fn type_term(t: TypeFilter) -> &'static str {
    match t {
        TypeFilter::Folder => "type:folder",
        TypeFilter::Document => "type:document",
        TypeFilter::Image => "type:image",
        TypeFilter::Audio => "type:audio",
        TypeFilter::Video => "type:video",
        TypeFilter::Archive => "type:archive",
        TypeFilter::Code => "type:code",
        TypeFilter::Executable => "type:app",
    }
}

/// Down chevron of a closed dropdown.
fn chevron() -> impl IntoElement {
    svg()
        .path(Icon::ChevronRight.path())
        .flex_none()
        .size(theme::icon_sm())
        .text_color(theme::text_muted())
        .with_transformation(gpui::Transformation::rotate(gpui::radians(
            std::f32::consts::FRAC_PI_2,
        )))
}

#[cfg(test)]
impl Explorer {
    /// The search panel's bounds and `facet`'s button, as last drawn.
    pub(crate) fn panel_geometry_for_test(
        &self,
        facet: Facet,
    ) -> (Option<Bounds<Pixels>>, Option<Bounds<Pixels>>) {
        let g = self.panel.geometry.borrow();
        (g.panel, g.buttons[facet_slot(facet)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_start_with_any_and_keep_typed_terms() {
        let off = choices(
            Facet::Size,
            &FacetState::<SizePreset>::Off,
            &SizePreset::ALL,
            size_label,
            SizePreset::term,
        );
        assert_eq!(off.len(), 1 + SizePreset::ALL.len());
        assert!(off[0].selected && off[0].term.is_none());
        let preset = choices(
            Facet::Size,
            &FacetState::Preset(SizePreset::Over1Gb),
            &SizePreset::ALL,
            size_label,
            SizePreset::term,
        );
        let picked: Vec<Option<&str>> = preset
            .iter()
            .filter(|c| c.selected)
            .map(|c| c.term.as_deref())
            .collect();
        assert_eq!(picked, [Some("size:>1gb")]);
        let custom = choices(
            Facet::Size,
            &FacetState::<SizePreset>::Custom("size:>5mb".into()),
            &SizePreset::ALL,
            size_label,
            SizePreset::term,
        );
        assert_eq!(custom[1].term.as_deref(), Some("size:>5mb"));
        assert!(custom[1].selected && !custom[0].selected);
    }

    #[test]
    fn type_terms_round_trip_through_the_query() {
        for t in TypeFilter::ALL {
            assert_eq!(iq::type_state(type_term(t)), FacetState::Preset(t), "{t:?}");
        }
    }
}
