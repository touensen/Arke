// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Search box scope: **this folder** (live filter), **subfolders** (background walk),
//! **this PC** (index).
//!
//! This is the only place to find files; scopes differ only in reach (Ctrl+T is just "go to").
//! While the box has focus the search panel shows below it: where to search, the filters
//! (`explorer/filters.rs`) and, for "this PC", index status (building, live updates, rebuild,
//! background service).
//!
//! Keyboard: Tab passes the panel by, from the box to the window's next stop, as in File
//! Explorer (#795). Alt+Down, or Enter in the empty box, moves into it on the selected scope;
//! arrows move inside it ([`PanelItem`], [`step`]), Tab leaves it for the next stop and Shift+Tab
//! for the box, Enter or Space activates, Delete removes a filter, Esc closes a menu and then the
//! panel. The scopes are a radio group: Left and Right select. Typing goes on into the box.
//!
//! "This PC" reuses the subfolder search result list with an empty root and the full path in `rel`,
//! so open, open location, context menu and preview need no separate code.

use std::borrow::Cow;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use arke_core::format::format_count;
use arke_core::index_query as iq;
use arke_core::index_query::Facet;
use arke_core::index_service::{Listed, OpenSearch};
use arke_core::{Entry, EntryKind, SearchHit, SearchResults};
use gpui::{
    AnyElement, App, ClickEvent, Context, FocusHandle, Focusable, KeyBinding, KeyDownEvent,
    MouseButton, MouseDownEvent, Pixels, SharedString, Window, actions, anchored, deferred, div,
    prelude::*, svg,
};

use super::filters::PanelGeometry;
use super::search_select::Fresh;
use super::{Explorer, ExplorerEvent};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::global_search::{Found, GlobalSearch};
use crate::keynav::step_around;
use crate::theme::{self, UiFont as _};
use crate::workspace::TooltipBelowExt as _;

actions!(
    explorer,
    [
        PanelEnter,
        BoxNext,
        PanelUp,
        PanelDown,
        PanelLeft,
        PanelRight,
        PanelHome,
        PanelEnd,
        PanelActivate,
        PanelClose,
        PanelNext,
        PanelPrev,
        PanelClear,
    ]
);

/// Key context of the search panel.
const PANEL_CONTEXT: &str = "SearchPanel";

pub(crate) fn bind_keys(cx: &mut App) {
    let filter = Some("FilterBar");
    let panel = Some(PANEL_CONTEXT);
    cx.bind_keys([
        // Tab in the filter box goes on to the window's next stop, past the search panel, as
        // File Explorer's search box does: the keyboard reaches the list without stopping in
        // the panel (#795). Alt+Down, the key that opens a drop-down, moves into the panel (and
        // so does Enter in the empty box, `on_filter_event`). Shift+Tab goes to the previous
        // stop (`workspace.rs`).
        KeyBinding::new("tab", BoxNext, filter),
        KeyBinding::new("alt-down", PanelEnter, filter),
        KeyBinding::new("up", PanelUp, panel),
        KeyBinding::new("down", PanelDown, panel),
        KeyBinding::new("left", PanelLeft, panel),
        KeyBinding::new("right", PanelRight, panel),
        KeyBinding::new("home", PanelHome, panel),
        KeyBinding::new("end", PanelEnd, panel),
        KeyBinding::new("enter", PanelActivate, panel),
        KeyBinding::new("space", PanelActivate, panel),
        KeyBinding::new("escape", PanelClose, panel),
        KeyBinding::new("tab", PanelNext, panel),
        KeyBinding::new("shift-tab", PanelPrev, panel),
        KeyBinding::new("delete", PanelClear, panel),
        KeyBinding::new("backspace", PanelClear, panel),
    ]);
}

/// A keyboard stop in the search panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PanelItem {
    Scope(Scope),
    /// "This PC": live updates (background service).
    IndexService,
    /// "This PC": rebuild the index.
    IndexRebuild,
    Filter(Facet),
    ClearFilters,
    Contents,
}

/// The search panel's own state: the filter menu open in it and its highlighted row, the
/// keyboard position, where it was drawn, and whether it is open or was dismissed.
pub(super) struct SearchPanel {
    /// Filter whose menu is open in the panel.
    pub(super) menu: Option<Facet>,
    /// Highlighted row of that menu.
    pub(super) menu_cursor: usize,
    /// Whether that row is lit: only once a key moved it or the menu was opened with the keys.
    /// Opened with the mouse, the row under the pointer is the only one lit.
    pub(super) menu_keys: bool,
    /// Keyboard focus inside the panel (Alt+Down from the box). Mouse use keeps focus in the box so
    /// typing goes on there.
    pub(super) focus: FocusHandle,
    /// Keyboard position in the panel.
    pub(super) cursor: PanelItem,
    /// Where the panel and its filter buttons were drawn (to place a filter's menu).
    pub(super) geometry: Rc<RefCell<PanelGeometry>>,
    /// Esc closed the panel; it stays closed until the box is focused again or Alt+Down.
    pub(super) dismissed: bool,
    /// The scope strip collapses once typing starts so it doesn't cover the list. Alt+Down or
    /// the scope chip reopens it.
    pub(super) strip_open: bool,
}

impl SearchPanel {
    pub(super) fn new(focus: FocusHandle) -> Self {
        Self {
            menu: None,
            menu_cursor: 0,
            menu_keys: false,
            focus,
            cursor: PanelItem::Scope(Scope::Here),
            geometry: Rc::default(),
            dismissed: false,
            strip_open: false,
        }
    }

    /// Opens the panel with the keyboard at `at` and no menu open.
    fn open_at(&mut self, at: PanelItem) {
        self.dismissed = false;
        self.strip_open = true;
        self.menu = None;
        self.cursor = at;
    }

    /// Esc: closed until the box is focused again or Alt+Down.
    const fn dismiss(&mut self) {
        self.dismissed = true;
        self.strip_open = false;
    }
}

/// A move inside the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Move {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    /// Tab: the next row's first item.
    NextRow,
    /// Shift+Tab: the previous row's first item.
    PrevRow,
}

/// Where `mv` from `at` lands in `rows` (non-empty rows, top to bottom); `None` leaves the panel
/// for the box (up from the first row, Tab past the last, Shift+Tab before the first). Left and
/// right stop at the ends of a row; up and down keep the column as far as the row reaches.
pub(crate) fn step(rows: &[Vec<PanelItem>], at: PanelItem, mv: Move) -> Option<PanelItem> {
    let (r, c) = rows
        .iter()
        .enumerate()
        .find_map(|(r, row)| row.iter().position(|i| *i == at).map(|c| (r, c)))?;
    let row = &rows[r];
    let column = |row: &[PanelItem]| row.get(c.min(row.len().saturating_sub(1))).copied();
    match mv {
        Move::Left => row.get(c.saturating_sub(1)).copied(),
        Move::Right => row.get((c + 1).min(row.len() - 1)).copied(),
        Move::Home => row.first().copied(),
        Move::End => row.last().copied(),
        Move::Up => r.checked_sub(1).and_then(|p| column(&rows[p])),
        Move::Down => rows.get(r + 1).map_or(Some(at), |n| column(n)),
        Move::NextRow => rows.get(r + 1).and_then(|n| n.first().copied()),
        Move::PrevRow => r.checked_sub(1).and_then(|p| rows[p].first().copied()),
    }
}

/// Section heading in the panel, with an optional control on the right.
pub(super) fn panel_heading(
    label: impl Into<SharedString>,
    trailing: Option<AnyElement>,
) -> impl IntoElement {
    let label = label.into();
    let id = SharedString::from(format!("panel-heading-{label}"));
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(theme::s_8())
        .min_h(theme::s_24())
        .child(
            div()
                .text_size(theme::fs_12())
                .font_weight(theme::FW_STRONG)
                .text_color(theme::text_muted())
                .child(crate::a11y::readable(id, label)),
        )
        .children(trailing)
}

/// Max "this PC" results (top matches by score).
const MAX_COMPUTER_HITS: usize = 1_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Scope {
    #[default]
    Here,
    Subfolders,
    Computer,
}

impl Scope {
    const ALL: [Self; 3] = [Self::Here, Self::Subfolders, Self::Computer];

    pub(crate) fn label(self) -> Cow<'static, str> {
        match self {
            Self::Here => t!("scope.here"),
            Self::Subfolders => t!("scope.subfolders"),
            Self::Computer => t!("scope.computer"),
        }
    }

    pub(crate) const fn icon(self) -> Icon {
        match self {
            Self::Here => Icon::Folder,
            Self::Subfolders => Icon::Subfolders,
            Self::Computer => Icon::Drive,
        }
    }
}

/// Convert index hits to search results: empty root, full path in `rel` (`root.join(rel)` is the
/// path). Similar hits, when looked for, come after the exact ones (#396).
fn to_results(found: Found, generation: arke_core::service::Gen) -> SearchResults {
    let similar = found.similar.as_ref().map_or(0, Vec::len);
    let hits: Vec<Arc<SearchHit>> = found
        .exact
        .into_iter()
        .chain(found.similar.into_iter().flatten())
        .map(|hit| {
            let name = hit.path.file_name().map_or_else(
                || hit.path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            let kind = if hit.is_dir {
                EntryKind::Dir
            } else {
                EntryKind::File
            };
            Arc::new(SearchHit {
                rel: Arc::from(hit.path.to_string_lossy().as_ref()),
                entry: Entry::new(
                    name.as_str(),
                    kind,
                    hit.size,
                    hit.modified,
                    hit.attributes(),
                ),
                snippet: None,
            })
        })
        .collect();
    SearchResults {
        generation,
        root: PathBuf::new(),
        matched: u32::try_from(hits.len()).unwrap_or(u32::MAX),
        hits: Arc::new(hits),
        scanned: 0,
        errors: 0,
        searching: false,
        truncated: false,
        contents: false,
        read: 0,
        unread: 0,
        missing: 0,
        similar,
    }
}

/// The "this PC" scope's query against the index: its serial (stale results are dropped), the
/// task waiting for it, its place among the searches on screen, which the indexes tell of changes
/// that concern them (#2343), and the watch on the index's status. Only this module reads or
/// changes it; others cancel the query in flight or close the search.
#[derive(Default)]
pub(super) struct PcQuery {
    /// Queries run so far, cancelled ones included.
    serial: u64,
    /// The query running, until its results are in.
    task: Option<gpui::Task<()>>,
    /// From the first query to the end of the scope.
    open: Option<OnScreen>,
    /// More names matched the last query than it lists: as typed, and similar ones.
    full: (bool, bool),
    /// Which of the names that matched the last query lists, when it is full.
    best: iq::BestBy,
    /// The tab is behind another one, or its window isn't on screen (minimized): a change waits
    /// until it is back. A window in sight beside the program that makes the change keeps up.
    tab_behind: bool,
    window_hidden: bool,
    watch: Option<gpui::Subscription>,
}

/// A "this PC" search's place among the ones on screen.
struct OnScreen {
    search: OpenSearch,
    /// Asks again when the indexes say so.
    _wake: gpui::Task<()>,
}

/// Why "this PC" is asked ([`Explorer::query_pc`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ask {
    /// The user typed, or asked for it.
    Typed,
    /// The same query again: something it may list changed.
    Changed,
}

impl PcQuery {
    /// Drops the query in flight, so its results never land.
    fn cancel(&mut self) {
        self.serial += 1;
        self.task = None;
    }

    /// The scope is left: the query in flight goes, and no index tells of changes any more.
    pub(super) fn close(&mut self) {
        self.cancel();
        self.open = None;
    }

    /// Items an operation deleted or moved away: one made there again is listed again.
    pub(super) fn leave_out(&self, gone: &[PathBuf]) {
        if let Some(open) = &self.open {
            open.search.leave_out(gone);
        }
    }

    /// The query on screen should be asked again, and nothing keeps it from it.
    fn should_ask(&self) -> bool {
        !self.tab_behind
            && !self.window_hidden
            && self.task.is_none()
            && self.open.as_ref().is_some_and(|open| open.search.due())
    }
}

impl Explorer {
    /// The scope the box shows: the one waiting for the first character, else the one in use.
    pub(crate) const fn scope(&self) -> Scope {
        match self.search.waiting {
            Some(scope) => scope,
            None => self.active_scope(),
        }
    }

    /// The scope searched right now: `Here` while a chosen scope waits for something to search,
    /// and for the shelf's list, which the box narrows as it does a folder's.
    pub(crate) const fn active_scope(&self) -> Scope {
        if self.shows_shelf() {
            return Scope::Here;
        }
        match (self.search.mode, self.search.global) {
            (false, _) => Scope::Here,
            (true, false) => Scope::Subfolders,
            (true, true) => Scope::Computer,
        }
    }

    /// Change scope: keep the typed text and rerun for the new scope. With nothing typed yet,
    /// subfolders and this PC wait for the first character and the list stays the folder's, as
    /// File Explorer's search box does: the keyboard goes on from the box to the files (#795).
    /// The shelf's list has no other scope: what is on the shelf is all there is to search.
    pub(crate) fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if self.shows_shelf() {
            return;
        }
        let waited = self.search.waiting.take();
        if scope != Scope::Here && !self.search.mode && self.nothing_to_search() {
            self.search.waiting = Some(scope);
            if waited != Some(scope) {
                self.refresh_placeholders(&rust_i18n::locale(), cx);
                cx.notify();
            }
            return;
        }
        if waited.is_some() {
            self.refresh_placeholders(&rust_i18n::locale(), cx);
            cx.notify();
        }
        if scope == self.active_scope() {
            // "Subfolders" again while searching one folder ("Search in this folder"): back to
            // the whole folder shown.
            if scope == Scope::Subfolders && self.search.within.take().is_some() {
                self.search.root = None;
                self.refresh_placeholders(&rust_i18n::locale(), cx);
                self.update_search(cx);
                cx.notify();
            }
            return;
        }
        let global = scope == Scope::Computer;
        // Similar results open (or shown because nothing matched as typed) in one scope stay
        // closed in another until asked for there.
        self.similar.close();
        if self.search.mode && global != self.search.global {
            // Subfolders <-> this PC: old results can't stay.
            self.search.service.stop();
            self.search.root = None;
            self.search.results = None;
            self.search.cursor = None;
            self.reset_search_pick();
            self.pc_query.close();
        }
        self.search.global = global;
        if scope == Scope::Here {
            self.set_search_mode(false, cx);
        } else if self.search.mode {
            self.refresh_placeholders(&rust_i18n::locale(), cx);
            self.update_search(cx);
        } else {
            self.set_search_mode(true, cx);
        }
        cx.notify();
    }

    /// "Search in this folder" on a folder item: a subfolder search rooted at `dir`, with the
    /// cursor in the search box, like VS Code's "Find in Folder". The folder shown stays.
    pub(crate) fn search_in_folder(
        &mut self,
        dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir = arke_core::site::canonical(dir);
        let here = self.current_path() == Some(dir.as_path());
        self.search.within = (!here).then_some(dir);
        // Walk again from the new root.
        self.search.root = None;
        if self.active_scope() == Scope::Subfolders {
            self.refresh_placeholders(&rust_i18n::locale(), cx);
            self.update_search(cx);
        } else {
            self.set_scope(Scope::Subfolders, cx);
            // Already waiting for subfolders: the box names the new root all the same.
            self.refresh_placeholders(&rust_i18n::locale(), cx);
        }
        self.panel.cursor = PanelItem::Scope(Scope::Subfolders);
        self.focus_filter_input(window, cx);
    }

    /// The folder "Search in this folder" searches, as its path below the folder shown
    /// (`src\ui`), or its name when it isn't below it.
    pub(crate) fn search_in_name(&self) -> Option<String> {
        let dir = self.search.within.as_deref()?;
        Some(self.name_from_here(dir))
    }

    /// `dir` as its path below the folder shown, or its name when it isn't below it.
    fn name_from_here(&self, dir: &Path) -> String {
        let below = self
            .display_path()
            .and_then(|here| dir.strip_prefix(here).ok())
            .filter(|rel| !rel.as_os_str().is_empty());
        below.map_or_else(
            || {
                if let Some(name) = self.place_name(dir) {
                    return name;
                }
                arke_core::path::shown_name(dir)
            },
            |rel| rel.display().to_string(),
        )
    }

    /// Keep focus in the box after a scope change (without selecting all, so typing doesn't
    /// overwrite).
    pub(crate) fn keep_filter_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.filter_input.read(cx).focus_handle(cx);
        if !focus.is_focused(window) {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    pub(super) fn bind_scope_actions<E: InteractiveElement>(el: E, cx: &mut Context<Self>) -> E {
        el.on_action(cx.listener(|this, _: &PanelEnter, window, cx| {
            this.enter_panel(window, cx);
        }))
        .on_action(cx.listener(|_, _: &BoxNext, _, cx| {
            cx.emit(ExplorerEvent::StepStop(true));
        }))
    }

    /// Keyboard focus into the panel, on the selected scope (Alt+Down, or Enter in the empty
    /// box). The shelf's list has no panel.
    pub(super) fn enter_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shows_shelf() {
            return;
        }
        let at = PanelItem::Scope(self.scope());
        self.focus_panel(at, window, cx);
    }

    /// Keyboard stops of the panel, row by row, as drawn.
    pub(crate) fn panel_rows(&self, cx: &App) -> Vec<Vec<PanelItem>> {
        let mut rows = vec![Scope::ALL.map(PanelItem::Scope).to_vec()];
        if self.scope() == Scope::Computer {
            let (service, rebuild) = index_control_state(cx);
            let controls: Vec<PanelItem> = [
                service.map(|_| PanelItem::IndexService),
                rebuild.then_some(PanelItem::IndexRebuild),
            ]
            .into_iter()
            .flatten()
            .collect();
            if !controls.is_empty() {
                rows.push(controls);
            }
        }
        let mut filters: Vec<PanelItem> = super::filters::FACETS.map(PanelItem::Filter).to_vec();
        if self.any_filter() {
            filters.push(PanelItem::ClearFilters);
        }
        rows.push(filters);
        rows.push(vec![PanelItem::Contents]);
        rows
    }

    /// The keyboard position, moved to a neighbour when its item went away (Clear filters after
    /// clearing, index controls after leaving "this PC").
    pub(crate) fn panel_at(&self, rows: &[Vec<PanelItem>]) -> PanelItem {
        let at = self.panel.cursor;
        if rows.iter().any(|row| row.contains(&at)) {
            return at;
        }
        match at {
            PanelItem::ClearFilters => PanelItem::Filter(Facet::Date),
            _ => PanelItem::Scope(self.scope()),
        }
    }

    /// Moves keyboard focus into the panel at `at`, opening it.
    fn focus_panel(&mut self, at: PanelItem, window: &mut Window, cx: &mut Context<Self>) {
        self.panel.open_at(at);
        window.focus(&self.panel.focus, cx);
        cx.notify();
    }

    /// Back to the box, the panel staying open.
    fn panel_to_box(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panel.menu = None;
        self.keep_filter_focus(window, cx);
    }

    fn panel_move(&mut self, mv: Move, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(facet) = self.panel.menu {
            let count = self.menu_choices(facet).len().max(1);
            self.panel.menu_keys = true;
            match mv {
                Move::Up => {
                    self.panel.menu_cursor =
                        step_around(Some(self.panel.menu_cursor), count, false);
                }
                Move::Down => {
                    self.panel.menu_cursor = step_around(Some(self.panel.menu_cursor), count, true);
                }
                Move::Home => self.panel.menu_cursor = 0,
                Move::End => self.panel.menu_cursor = count - 1,
                // Like a menu bar: the neighbouring filter's menu opens instead.
                Move::Left | Move::Right => {
                    let rows = self.panel_rows(cx);
                    if let Some(PanelItem::Filter(next)) = step(&rows, PanelItem::Filter(facet), mv)
                        && next != facet
                    {
                        self.panel.menu = None;
                        self.toggle_filter_menu(next, true, window, cx);
                    }
                }
                Move::NextRow | Move::PrevRow => {
                    self.panel.menu = None;
                    self.panel_move(mv, window, cx);
                    return;
                }
            }
            cx.notify();
            return;
        }
        // The panel is one Tab stop (#322): Tab leaves it for the window's next stop and Shift+Tab
        // for the box; the arrows move inside (a row at a time, or along it).
        match mv {
            Move::NextRow => {
                cx.emit(ExplorerEvent::StepStop(true));
                return;
            }
            Move::PrevRow => {
                self.panel_to_box(window, cx);
                return;
            }
            _ => {}
        }
        let rows = self.panel_rows(cx);
        let at = self.panel_at(&rows);
        let Some(next) = step(&rows, at, mv) else {
            // Up from the first row goes back to the box.
            self.panel_to_box(window, cx);
            return;
        };
        match (next, mv) {
            // Scopes are radio buttons: Left, Right, Home and End select.
            (PanelItem::Scope(scope), Move::Left | Move::Right | Move::Home | Move::End) => {
                self.panel.cursor = next;
                self.set_scope(scope, cx);
            }
            // Coming into the scope row from another row: the selected one.
            (PanelItem::Scope(_), _) => self.panel.cursor = PanelItem::Scope(self.scope()),
            _ => self.panel.cursor = next,
        }
        cx.notify();
    }

    fn panel_activate(&mut self, _: &PanelActivate, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(facet) = self.panel.menu {
            let ix = self.panel.menu_cursor;
            self.pick_menu_choice(facet, ix, window, cx);
            return;
        }
        let rows = self.panel_rows(cx);
        match self.panel_at(&rows) {
            PanelItem::Scope(scope) => self.set_scope(scope, cx),
            PanelItem::Filter(facet) => self.toggle_filter_menu(facet, true, window, cx),
            PanelItem::ClearFilters => {
                self.clear_filters(window, cx);
                self.panel.cursor = PanelItem::Filter(Facet::Type);
            }
            PanelItem::Contents => {
                if self.contents_usable() {
                    self.toggle_contents(window, cx);
                }
            }
            PanelItem::IndexService => {
                let (service, _) = index_control_state(cx);
                if let (Some(global), Some((installed, false))) =
                    (GlobalSearch::global(cx), service)
                {
                    global.update(cx, |g, cx| g.set_service(!installed, cx));
                }
            }
            PanelItem::IndexRebuild => {
                if let Some(global) = GlobalSearch::global(cx) {
                    global.read(cx).rebuild();
                }
            }
        }
        cx.notify();
    }

    /// Esc: closes the open menu, else the panel (back to the box, which keeps its text).
    fn panel_close(&mut self, _: &PanelClose, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel.menu.take().is_some() {
            cx.notify();
            return;
        }
        self.panel.dismiss();
        self.keep_filter_focus(window, cx);
    }

    /// Delete on a filter removes it.
    fn panel_clear(&mut self, _: &PanelClear, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel.menu.is_none()
            && let PanelItem::Filter(facet) = self.panel.cursor
        {
            self.set_facet(facet, None, window, cx);
        }
    }

    /// A character typed while the panel has focus goes on into the box.
    fn panel_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keys = &event.keystroke;
        if keys.modifiers.control || keys.modifiers.alt || keys.modifiers.platform {
            return;
        }
        let Some(text) = keys.key_char.as_deref().filter(|c| !c.trim().is_empty()) else {
            return;
        };
        // Onto the box's text, after its tokens (`search_tokens.rs`).
        let typed = format!("{}{text}", self.filter_input.read(cx).text());
        let end = typed.len();
        self.filter_input.update(cx, |input, cx| {
            input.replace_text(typed.clone(), cx);
            input.select_range(end..end, cx);
        });
        self.query = arke_core::index_query::join_conditions(&self.filter_terms, &typed);
        self.panel.menu = None;
        self.panel.strip_open = false;
        self.on_query_changed(cx);
        self.keep_filter_focus(window, cx);
        cx.stop_propagation();
    }

    fn bind_panel_actions<E: InteractiveElement>(el: E, cx: &mut Context<Self>) -> E {
        let mover = |mv: Move| {
            move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                this.panel_move(mv, window, cx);
            }
        };
        let (up, down, left, right) = (
            mover(Move::Up),
            mover(Move::Down),
            mover(Move::Left),
            mover(Move::Right),
        );
        let (home, end, next, prev) = (
            mover(Move::Home),
            mover(Move::End),
            mover(Move::NextRow),
            mover(Move::PrevRow),
        );
        el.on_action(cx.listener(move |this, _: &PanelUp, w, cx| up(this, w, cx)))
            .on_action(cx.listener(move |this, _: &PanelDown, w, cx| down(this, w, cx)))
            .on_action(cx.listener(move |this, _: &PanelLeft, w, cx| left(this, w, cx)))
            .on_action(cx.listener(move |this, _: &PanelRight, w, cx| right(this, w, cx)))
            .on_action(cx.listener(move |this, _: &PanelHome, w, cx| home(this, w, cx)))
            .on_action(cx.listener(move |this, _: &PanelEnd, w, cx| end(this, w, cx)))
            .on_action(cx.listener(move |this, _: &PanelNext, w, cx| next(this, w, cx)))
            .on_action(cx.listener(move |this, _: &PanelPrev, w, cx| prev(this, w, cx)))
            .on_action(cx.listener(Self::panel_activate))
            .on_action(cx.listener(Self::panel_close))
            .on_action(cx.listener(Self::panel_clear))
            .on_key_down(cx.listener(Self::panel_key_down))
    }

    /// Query "this PC" in the background and swap in results when they arrive (dropped if the text
    /// or scope changed meanwhile). Old results stay until then to avoid flicker.
    pub(crate) fn run_global(&mut self, cx: &mut Context<Self>) {
        self.query_pc(Ask::Typed, cx);
    }

    /// [`Self::run_global`], or the query on screen again after a change, which leaves everything
    /// where it is: the cursor and the selection on their hits, the scroll position, the header's
    /// order, and similar results listed or not. Its results that are the same change nothing.
    fn query_pc(&mut self, ask: Ask, cx: &mut Context<Self>) {
        let why = match ask {
            Ask::Typed => Fresh::Query,
            Ask::Changed => Fresh::Changed,
        };
        if self.search_tagged(why, cx) {
            return;
        }
        self.watch_global(cx);
        self.join_open_searches(cx);
        self.pc_query.cancel();
        let serial = self.pc_query.serial;
        // The index has names only: `content:` is left out (the result area says so).
        let query = iq::without_content(&self.query).trim().to_string();
        // Before the query looks at an index: what is recorded from here on is told.
        let back = self
            .pc_query
            .open
            .as_ref()
            .map_or_default(|open| open.search.begin(&query, crate::platform::sys::clock()));
        if !back.is_empty() {
            self.search
                .gone
                .retain(|gone| !back.contains(&arke_core::path::key(gone)));
        }
        // Similar names (#396) only once asked for, or when none match as typed. Listed because
        // none did, they stay when a change brings one that does.
        let similar = self.similar_opened()
            || (ask == Ask::Changed && self.search.results.as_ref().is_some_and(|r| r.similar > 0));
        let global = GlobalSearch::global(cx).filter(|_| !query.is_empty());
        let on = global.as_ref().is_some_and(|g| g.read(cx).enabled());
        let best = iq::BestBy::from(self.search.sort);
        let search = global.filter(|_| on).and_then(|g| {
            g.read(cx)
                .search(query, MAX_COMPUTER_HITS, similar, best, cx)
        });
        let Some(search) = search else {
            // The index is being started again: what it found stays until it can be asked.
            if ask == Ask::Typed || !on {
                self.search.results = None;
                self.search.cursor = None;
                self.reset_search_pick();
                cx.notify();
            }
            self.pc_results_listed();
            return;
        };
        self.pc_query.best = best;
        self.pc_query.task = Some(cx.spawn(async move |this, cx| {
            let found = search.await;
            let _ = this.update(cx, |this, cx| {
                if this.pc_query.serial != serial {
                    return;
                }
                this.pc_query.task = None;
                if this.active_scope() != Scope::Computer {
                    return;
                }
                let full = |hits: usize| hits >= MAX_COMPUTER_HITS;
                this.pc_query.full = (
                    full(found.exact.len()),
                    full(found.similar.as_ref().map_or(0, Vec::len)),
                );
                let results = to_results(found, this.search.service.current_gen());
                if this.show_search_results(results, why) {
                    cx.notify();
                }
                this.pc_sorted(cx);
                // Something changed while it ran.
                this.ask_again_if_due(cx);
            });
        }));
    }

    /// Joins the searches on screen, for the indexes to tell this one when a change they recorded
    /// can alter what it lists (`arke_core::index_service::OpenSearches`).
    fn join_open_searches(&mut self, cx: &mut Context<Self>) {
        if self.pc_query.open.is_some() {
            return;
        }
        let Some(global) = GlobalSearch::global(cx) else {
            return;
        };
        let (tx, rx) = flume::bounded::<()>(1);
        let search = global.read(cx).searches().open(move || {
            // Full: told already.
            let _ = tx.try_send(());
        });
        search.leave_out(&self.search.gone);
        let wake = cx.spawn(async move |this, cx| {
            while rx.recv_async().await.is_ok() {
                if this.update(cx, Self::ask_again_if_due).is_err() {
                    return;
                }
            }
        });
        self.pc_query.open = Some(OnScreen {
            search,
            _wake: wake,
        });
    }

    /// Asks "this PC" again if something it may list changed since it was asked last. Not while it
    /// is still being asked or out of sight: then once that ends.
    fn ask_again_if_due(&mut self, cx: &mut Context<Self>) {
        if self.active_scope() == Scope::Computer && self.pc_query.should_ask() {
            self.query_pc(Ask::Changed, cx);
        }
    }

    /// The results are listed, or put in another order. When more matched than are listed, the order
    /// asks for others: the newest of all, not the newest of those that match best (D#1496). The
    /// ones here stay until those come. When all are listed, nothing is asked, except for the order
    /// by match, which only the index knows.
    pub(super) fn pc_sorted(&mut self, cx: &mut Context<Self>) {
        let best = iq::BestBy::from(self.search.sort);
        let some_left_out = self.pc_query.full.0 || self.pc_query.full.1;
        // A query running calls this once it ends.
        if self.pc_query.open.is_some()
            && self.pc_query.task.is_none()
            && best != self.pc_query.best
            && (some_left_out || best == iq::BestBy::Match)
        {
            self.query_pc(Ask::Changed, cx);
        } else {
            self.pc_results_listed();
        }
    }

    /// Tells the indexes what "this PC" lists now, by which they know what concerns it. Not while a
    /// query runs, whose results are still to come.
    pub(super) fn pc_results_listed(&self) {
        let Some(open) = &self.pc_query.open else {
            return;
        };
        if self.pc_query.task.is_some() {
            return;
        }
        let results = self.search.results.as_ref();
        open.search.found(Listed {
            hits: results.map_or_default(|r| Arc::clone(&r.hits)),
            // Opened, or looked for as nothing matched as typed.
            similar: self.similar_opened()
                || results.is_none_or(|r| r.similar > 0 || r.hits.is_empty()),
            full: self.pc_query.full,
            best: iq::BestBy::from(self.search.sort),
        });
    }

    /// The similar results were closed: a query in flight would bring them back.
    pub(super) fn pc_similar_closed(&mut self, cx: &mut Context<Self>) {
        if self.pc_query.task.is_some() {
            self.query_pc(Ask::Changed, cx);
        } else {
            self.pc_results_listed();
        }
    }

    /// The tab came to the front or went behind another one. What changed meanwhile is looked for
    /// when it is back.
    pub(crate) fn set_tab_behind(&mut self, behind: bool, cx: &mut Context<Self>) {
        self.pc_query.tab_behind = behind;
        self.ask_again_if_due(cx);
    }

    /// [`Self::set_tab_behind`] for the whole window, minimized or shown again.
    pub(super) fn set_window_hidden(&mut self, hidden: bool, cx: &mut Context<Self>) {
        self.pc_query.window_hidden = hidden;
        self.ask_again_if_due(cx);
    }

    /// Queries "this PC" was asked so far.
    #[cfg(test)]
    pub(crate) const fn pc_queries(&self) -> u64 {
        self.pc_query.serial
    }

    /// Something "this PC" may list changed since it was asked last.
    #[cfg(test)]
    pub(crate) fn pc_due(&self) -> bool {
        self.pc_query
            .open
            .as_ref()
            .is_some_and(|open| open.search.due())
    }

    /// "This PC" was asked, answered, and has nothing to ask again.
    #[cfg(test)]
    pub(crate) fn pc_settled(&self) -> bool {
        self.pc_query.open.is_some() && self.pc_query.task.is_none() && !self.pc_due()
    }

    /// Redraws with the index's status (build progress), from the first use of "this PC" on.
    fn watch_global(&mut self, cx: &mut Context<Self>) {
        if self.pc_query.watch.is_some() {
            return;
        }
        let Some(global) = GlobalSearch::global(cx) else {
            return;
        };
        self.pc_query.watch = Some(cx.observe(&global, |this: &mut Self, _, cx| {
            if this.active_scope() == Scope::Computer {
                cx.notify();
            }
        }));
    }

    fn computer_enabled(cx: &App) -> bool {
        GlobalSearch::global(cx).is_some_and(|g| g.read(cx).enabled())
    }

    /// Left side of the context bar (this PC): match count and index status.
    pub(super) fn computer_info(&self, cx: &App) -> Vec<String> {
        let mut parts = Vec::new();
        if let Some(r) = &self.search.results {
            // The index returns only the top matches, so the total is unknown. Exact and similar
            // matches are capped apart.
            let exact = r.hits.len() - r.similar;
            parts.push(
                if exact >= MAX_COMPUTER_HITS || r.similar >= MAX_COMPUTER_HITS {
                    t!("scope.top_hits", count = format_count(MAX_COMPUTER_HITS)).into_owned()
                } else {
                    tn!("info.matched", r.hits.len()).into_owned()
                },
            );
        }
        if let Some(status) = index_status_text(cx) {
            parts.push(status);
        }
        if self
            .search
            .results
            .as_ref()
            .is_some_and(|r| !r.hits.is_empty())
            && index_incomplete(cx)
        {
            parts.push(t!("scope.results_incomplete").into_owned());
        }
        parts
    }

    /// Whether "this PC" shows the "still indexing" state instead of results: the index is
    /// incomplete ([`index_incomplete`]) and nothing has been found yet (a search that finished
    /// empty would otherwise read as "no matches").
    pub(crate) fn shows_building_state(&self, cx: &App) -> bool {
        !self.searches_tags()
            && index_incomplete(cx)
            && self
                .search
                .results
                .as_ref()
                .is_none_or(|r| r.hits.is_empty() && !r.searching)
    }

    /// Placeholder for "this PC" when there's nothing to list yet (off, no text, still indexing);
    /// `None` once there are results.
    pub(super) fn computer_placeholder(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // What has a tag is known without the index.
        if !Self::computer_enabled(cx) && !self.searches_tags() {
            return Some(Self::computer_off_state(cx));
        }
        if iq::has_content_term(&self.query) {
            return Some(self.no_match_state(
                t!("scope.contents_unavailable").into_owned(),
                Some(t!("scope.contents_unavailable_hint").into_owned()),
                cx,
            ));
        }
        if self.query.trim().is_empty() {
            return Some(Self::empty_state(
                svg()
                    .path(Icon::Drive.path())
                    .size(theme::icon_empty())
                    .text_color(theme::text_subtle())
                    .into_any_element(),
                t!("scope.computer_prompt").into_owned(),
                Some(t!("search.syntax").into_owned()),
            ));
        }
        if self.shows_building_state(cx) {
            return Some(Self::empty_state(
                svg()
                    .path(Icon::Drive.path())
                    .size(theme::icon_empty())
                    .text_color(theme::text_subtle())
                    .into_any_element(),
                index_status_text(cx).unwrap_or_default(),
                Some(t!("scope.building_hint").into_owned()),
            ));
        }
        None
    }

    fn computer_off_state(cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(theme::s_8())
            .child(
                svg()
                    .path(Icon::Drive.path())
                    .size(theme::icon_empty())
                    .text_color(theme::text_subtle()),
            )
            .child(
                div()
                    .text_size(theme::fs_15())
                    .text_color(theme::text_muted())
                    .child(t!("scope.computer_off").to_string()),
            )
            .child(
                div()
                    .max_w(crate::theme::scaled_px(420.))
                    .text_center()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(t!("search.index_enable_tip").to_string()),
            )
            .child(Self::own_press(
                crate::components::Button::new(
                    "scope-enable-index",
                    t!("scope.enable").into_owned(),
                )
                .variant(crate::components::ButtonVariant::Primary)
                .size(crate::components::ButtonSize::Regular)
                .into_div()
                .mt(theme::s_8())
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    GlobalSearch::enable(cx);
                    this.run_global(cx);
                })),
                cx,
            ))
            .into_any_element()
    }

    /// No match in this folder: offer buttons to widen the scope directly.
    pub(crate) fn widen_buttons(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.shows_shelf() {
            return None;
        }
        let targets: &[(Scope, &'static str, Cow<'static, str>)] = match self.scope() {
            Scope::Here => &[
                (
                    Scope::Subfolders,
                    "widen-subfolders",
                    t!("scope.widen_subfolders"),
                ),
                (
                    Scope::Computer,
                    "widen-computer",
                    t!("scope.widen_computer"),
                ),
            ],
            Scope::Subfolders => &[(
                Scope::Computer,
                "widen-computer",
                t!("scope.widen_computer"),
            )],
            // Content search needs the files themselves: offer the scopes that read them.
            Scope::Computer if iq::has_content_term(&self.query) => &[
                (
                    Scope::Subfolders,
                    "narrow-subfolders",
                    t!("scope.widen_subfolders"),
                ),
                (Scope::Here, "narrow-here", t!("scope.search_here")),
            ],
            Scope::Computer => return None,
        };
        let mut row = div().mt(theme::s_8()).flex().gap(theme::s_8());
        for (target, id, label) in targets {
            let target = *target;
            row = row.child(Self::own_press(
                crate::components::Button::new(*id, label.to_string())
                    .icon(target.icon())
                    .size(crate::components::ButtonSize::Regular)
                    .into_div()
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.set_scope(target, cx);
                        this.keep_filter_focus(window, cx);
                    })),
                cx,
            ));
        }
        Some(row.into_any_element())
    }

    /// Small chip on the right of the box: shows the scope when it isn't "this folder", even
    /// without focus. Also shown while typing with the strip collapsed; click to reopen the strip.
    /// The scope chip's text: the folder searched (this pane's, or the one searched with its
    /// subfolders), or "This PC".
    pub(super) fn scope_chip_label(&self) -> String {
        let scope = self.scope();
        let folder = match scope {
            Scope::Here => self.folder_label(),
            Scope::Subfolders => self.search_in_name(),
            Scope::Computer => None,
        };
        folder.unwrap_or_else(|| scope.label().to_string())
    }

    /// While search results show in place of the folder (subfolders or this PC, with something
    /// typed): where they come from, which the tab and the path bar name (#562). The folder
    /// searched is named as its tab would be. A tab in the background is named for the search it
    /// was given back too, before it runs; one whose folder couldn't be opened is named for that.
    pub(crate) fn search_place(&self) -> Option<String> {
        let (scope, within) = if let Some(kept) = &self.search.kept {
            if kept.scope == Scope::Here || self.failed.is_some() {
                return None;
            }
            (kept.scope, kept.within.as_deref())
        } else if !self.search.mode || self.shows_shelf() || self.query.trim().is_empty() {
            return None;
        } else {
            (self.scope(), self.search.within.as_deref())
        };
        Some(match scope {
            Scope::Computer => Scope::Computer.label().into_owned(),
            Scope::Here | Scope::Subfolders => within.map_or_else(
                || self.folder_title().to_string(),
                |dir| self.name_from_here(dir),
            ),
        })
    }

    /// A search Home started: this pane searches `scope` for `text`, with the keyboard in its box
    /// to go on typing (#559).
    pub(crate) fn search_from_page(
        &mut self,
        scope: Scope,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_scope(scope, cx);
        self.write_query(text, None, true, window, cx);
        // Typed text closes the scope strip, as typing in the folder's own box does; `write_query`
        // opens it for the panel's own picks.
        self.panel.strip_open = false;
    }

    /// The name of the folder this pane shows ([`Self::path_label`]: a drive's full path, a known
    /// folder's own name wherever it was moved), or the shelf's.
    pub(super) fn folder_label(&self) -> Option<String> {
        if self.shows_shelf() {
            return Some(t!("shelf.title").into_owned());
        }
        self.display_path().map(|path| self.path_label(path))
    }

    /// The search box's placeholder for the scope in use, always starting with the same verb:
    /// "Search <folder> (Ctrl+F)", "Search subfolders of <folder>", "Search this PC". `short`
    /// drops the folder's name, for a box too narrow for it.
    pub(crate) fn filter_placeholder(&self, locale: &str, short: bool, cx: &App) -> String {
        let name = if short {
            None
        } else if self.scope() == Scope::Subfolders {
            self.search_in_name().or_else(|| self.folder_label())
        } else {
            self.folder_label()
        };
        match (self.scope(), name) {
            // Ctrl+F, or what the user gave "Find in this folder" instead.
            (Scope::Here, None) => {
                return crate::commands::with_key_in(
                    t!("filter.placeholder", locale = locale),
                    "focus_filter",
                    locale,
                    cx,
                );
            }
            (Scope::Here, Some(folder)) => {
                return crate::commands::with_key_in(
                    t!("filter.placeholder_in", folder = folder, locale = locale),
                    "focus_filter",
                    locale,
                    cx,
                );
            }
            (Scope::Subfolders, None) => t!("filter.search_placeholder", locale = locale),
            (Scope::Subfolders, Some(name)) => {
                t!("filter.search_in_placeholder", name = name, locale = locale)
            }
            (Scope::Computer, _) => t!("filter.computer_placeholder", locale = locale),
        }
        .into_owned()
    }

    /// `always`: the chip leading the search box in the path box (tabs in the title bar), shown
    /// whatever the scope, with a ▾ saying it opens the search panel.
    pub(super) fn render_scope_chip(
        &self,
        focused: bool,
        always: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let scope = self.scope();
        let here = scope == Scope::Here;
        // "This folder" shows while the box holds a query, so the box says where it filters.
        if here && self.query.is_empty() && !always {
            return None;
        }
        Some(
            div()
                .id("scope-chip")
                .a11y_button(t!("scope.chip_tip"))
                .aria_description(scope.label().to_string())
                .h(theme::s_20())
                .px(theme::s_6())
                .flex()
                .flex_none()
                .items_center()
                .gap(theme::s_4())
                .rounded(theme::r_4())
                .cursor_pointer()
                .when(here, |d| {
                    d.text_color(theme::text_muted())
                        .hover(|s| s.bg(theme::wash_strong()))
                })
                .when(!here, |d| {
                    d.bg(theme::signal_wash())
                        .text_color(theme::text())
                        .hover(|s| s.bg(theme::wash_strong()))
                })
                .text_size(theme::fs_12())
                .child(
                    svg()
                        .path(scope.icon().path())
                        .size(theme::icon_sm())
                        .text_color(if here {
                            theme::text_subtle()
                        } else {
                            theme::signal()
                        }),
                )
                .when(!always, |d| d.child(self.scope_chip_label()))
                // In the path box a long folder name is cut short, so the query keeps its room.
                .when(always, |d| {
                    d.max_w(crate::theme::width_for_text(160.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .child(self.scope_chip_label()),
                        )
                        .child(
                            svg()
                                .path(Icon::ChevronRight.path())
                                .size(theme::icon_sm())
                                .flex_none()
                                .with_transformation(gpui::Transformation::rotate(
                                    gpui::radians(std::f32::consts::FRAC_PI_2),
                                ))
                                .text_color(theme::text_subtle()),
                        )
                })
                // No tooltip while the strip it opens is showing: it would cover the strip.
                .when(
                    !(focused && (self.query.is_empty() || self.panel.strip_open)),
                    |d| d.tooltip_below(t!("scope.chip_tip")),
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    // Don't let the box's click select all text again.
                    cx.stop_propagation();
                    this.panel.strip_open = !this.panel.strip_open;
                    this.panel.dismissed = false;
                    this.keep_filter_focus(window, cx);
                }))
                .into_any_element(),
        )
    }

    /// One segment of the scope row; `at`: the keyboard is on it; `key`: the shortcut that picks
    /// it, which a screen reader gets as the segment's key shortcut (#1033).
    fn scope_segment(
        scope: Scope,
        on: bool,
        at: bool,
        key: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(match scope {
                Scope::Here => "scope-here",
                Scope::Subfolders => "scope-subfolders",
                Scope::Computer => "scope-computer",
            })
            .a11y_lazy(gpui::Role::RadioButton, || scope.label().to_string())
            .aria_toggled(crate::a11y::toggled(on))
            .when_some(key, gpui::StatefulInteractiveElement::aria_keyshortcuts)
            .when(at, gpui::StatefulInteractiveElement::aria_active_descendant)
            .flex_1()
            .min_w_0()
            .h(theme::h_ctl_md())
            .px(theme::s_8())
            .flex()
            .items_center()
            .justify_center()
            .gap(theme::s_6())
            .cursor_pointer()
            .text_size(theme::fs_12())
            .whitespace_nowrap()
            // The shared segmented control: a rounded raised segment inset in the track, in the
            // regular weight as every segmented control's chosen segment.
            .map(|d| crate::components::segment(d, on, theme::text_muted()))
            // The panel's keyboard cursor: the ring of a focused control, over the lift of the
            // chosen segment.
            .when(at, |d| {
                d.shadow(if on {
                    [theme::elev_thumb(), theme::focus_ring()].concat()
                } else {
                    theme::focus_ring()
                })
            })
            .child(
                svg()
                    .path(scope.icon().path())
                    .flex_none()
                    .size(theme::icon_sm())
                    .text_color(if on {
                        theme::signal()
                    } else {
                        theme::text_muted()
                    }),
            )
            .child(div().min_w_0().truncate().child(scope.label().to_string()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.set_scope(scope, cx);
                this.panel.cursor = PanelItem::Scope(scope);
                if !this.panel.focus.is_focused(window) {
                    this.keep_filter_focus(window, cx);
                }
            }))
            .into_any_element()
    }

    /// The keys that choose each scope, in the order of [`Scope::ALL`], as set in Settings
    /// (`None`: cleared).
    fn scope_keys(cx: &App) -> [Option<String>; 3] {
        let overrides = crate::settings::SettingsStore::try_global(cx)
            .map_or_else(Default::default, |s| s.read(cx).settings.shortcuts.clone());
        ["focus_filter", "focus_search", "focus_computer_search"].map(|id| {
            crate::commands::find(id)
                .and_then(|command| crate::commands::shown_key(command, &overrides, cx))
        })
    }

    /// The keys that choose each scope, under its segment, as they are set in Settings (#1033): a
    /// segment is too narrow to hold its name and "Ctrl+Shift+F" side by side. A scope whose key
    /// was cleared leaves its place empty, so the others stay under their segments.
    fn scope_keys_row(keys: [Option<String>; 3]) -> AnyElement {
        let cells = keys.into_iter().enumerate().map(|(ix, key)| {
            div().flex_1().min_w_0().flex().justify_center().children(
                key.map(|key| crate::components::Keycap::new(key).readable(("scope-key", ix))),
            )
        });
        // The track's padding and gap, so each key is centered under its segment.
        div()
            .debug_selector(|| "scope-keys".to_owned())
            .flex()
            .gap(theme::s_2())
            .px(theme::s_2())
            .children(cells)
            .into_any_element()
    }

    /// The search panel below the focused box (floats over the content): where to search, what
    /// that scope does (index status for "this PC"), the filters, and a keyboard hint.
    pub(super) fn render_scope_strip(
        &self,
        box_width: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current = self.scope();
        let keyboard = self.panel.focus.is_focused(window);
        let rows = self.panel_rows(cx);
        // The keyboard position, while the panel has focus and no menu is open.
        let cursor = (keyboard && self.panel.menu.is_none()).then(|| self.panel_at(&rows));
        let keys = Self::scope_keys(cx);
        let mut shortcuts = keys.clone().into_iter();
        let segments = Scope::ALL.map(|scope| {
            Self::scope_segment(
                scope,
                scope == current,
                cursor == Some(PanelItem::Scope(scope)),
                shortcuts.next().flatten(),
                cx,
            )
        });
        let hint = match current {
            Scope::Here => t!("scope.here_hint").to_string(),
            Scope::Subfolders => self.search_in_name().map_or_else(
                || t!("scope.subfolders_hint").to_string(),
                |name| t!("scope.search_in_hint", name = name).to_string(),
            ),
            Scope::Computer => {
                index_status_text(cx).unwrap_or_else(|| t!("scope.computer_off").into_owned())
            }
        };
        let status = div()
            .min_h(theme::s_24())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(crate::a11y::readable("scope-hint", hint)),
            )
            .when(current == Scope::Computer, |d| {
                d.children(index_controls(cursor, cx))
            });
        let footer = div()
            .flex()
            .justify_end()
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(crate::a11y::readable(
                "scope-keys-hint",
                if keyboard {
                    t!("scope.keys_hint").into_owned()
                } else {
                    t!("scope.open_hint").into_owned()
                },
            ));
        let panel = div()
            .id("search-panel")
            .key_context(PANEL_CONTEXT)
            .track_focus(&self.panel.focus)
            .a11y(gpui::Role::Group, t!("search.panel"))
            .relative()
            // At least as wide as the box above it, so the two line up.
            .w(panel_width(box_width))
            .p(theme::s_16())
            .flex()
            .flex_col()
            // Sections apart, their parts close: everything on one left edge.
            .gap(theme::s_16())
            // No border: GPUI draws it over the children, through an open filter menu.
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_3())
            .ui_font()
            .occlude()
            // Clicks on the panel must not start a marquee in the list below or move focus.
            .on_mouse_down(MouseButton::Left, |_: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
            })
            .child(super::filters::panel_measure(&self.panel.geometry))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_8())
                    .child(panel_heading(t!("scope.section"), None))
                    .child(
                        crate::components::Segmented::new()
                            .into_div()
                            .id("scope-group")
                            .debug_selector(|| "scope-group".to_owned())
                            .a11y(gpui::Role::RadioGroup, t!("scope.section"))
                            .children(segments),
                    )
                    .child(Self::scope_keys_row(keys))
                    .child(status),
            )
            .child(self.render_filter_section(cursor, cx))
            .child(footer)
            // Last, so it covers what is below its button.
            .children(self.render_filter_menu(keyboard, cx));
        let panel = Self::bind_panel_actions(panel, cx);
        float_under_box(
            box_width,
            crate::motion::appear(panel, "search-panel-appear", 0., -crate::motion::NUDGE),
        )
    }
}

/// The folder list and its search results, as the search box's interface sees them
/// (`page_filter.rs`): the box filters the folder or searches the scope it names. Their box and
/// matching are drawn and run in this module and `filters.rs`.
impl crate::page_filter::FilterPage for Explorer {
    fn filter_target(&self) -> Option<crate::page_filter::FilterTarget> {
        Some(crate::page_filter::FilterTarget::Items)
    }

    fn search_scope(&self) -> (Icon, SharedString) {
        (self.scope().icon(), self.scope_chip_label().into())
    }

    fn search_placeholder(&self, cx: &App) -> SharedString {
        self.filter_placeholder(&rust_i18n::locale(), false, cx)
            .into()
    }

    fn search_box(&self) -> Option<gpui::Entity<crate::page_filter::SearchBox>> {
        None
    }
}

/// Width of the search panel under a box `box_width` wide: its own width, or the box's when
/// that is wider.
pub(super) fn panel_width(box_width: Pixels) -> Pixels {
    box_width.max(theme::search_panel_w())
}

/// The search panel's place: under the box `box_width` wide, centered on it (lined up with it
/// when the box is as wide), kept inside the window.
fn float_under_box(box_width: Pixels, panel: AnyElement) -> AnyElement {
    div()
        .absolute()
        .top(theme::h_ctl() + theme::s_4())
        .left((box_width - panel_width(box_width)) / 2.)
        .child(
            deferred(
                anchored()
                    .anchor(gpui::Anchor::TopLeft)
                    .snap_to_window_with_margin(theme::s_8())
                    .child(panel),
            )
            .with_priority(2),
        )
        .into_any_element()
}

#[cfg(test)]
impl Explorer {
    /// The folder the subfolder search walks (`None` before the first walk), and whether the
    /// search box has focus.
    pub(crate) fn search_walk_for_test(
        &self,
        window: &Window,
        cx: &App,
    ) -> (Option<PathBuf>, bool) {
        let focused = self
            .filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        (
            self.search.root.as_ref().map(|(root, _)| root.clone()),
            focused,
        )
    }

    /// Whether the open filter menu's keyboard row is lit.
    pub(crate) const fn filter_menu_keys_for_test(&self) -> bool {
        self.panel.menu_keys
    }
}

/// The whole-PC index is being built with no finished one to answer from (first run, or after
/// an update changed its format): searches only see what the walk has found so far.
fn index_incomplete(cx: &App) -> bool {
    GlobalSearch::global(cx).is_some_and(|g| {
        let g = g.read(cx);
        g.enabled() && g.status.count.is_none()
    })
}

/// Index status ("this PC N items · live updates…"); `None` when off.
fn index_status_text(cx: &App) -> Option<String> {
    let global = GlobalSearch::global(cx)?;
    let global = global.read(cx);
    if !global.enabled() {
        return None;
    }
    let status = global.status;
    let text = match (status.count, status.scanning) {
        (None, scanned) => t!(
            "search.index_building",
            count = format_count(scanned.unwrap_or(0))
        ),
        (Some(n), Some(_)) => t!("search.index_updating", count = format_count(n)),
        (Some(n), None) if status.live => t!("search.index_live", count = format_count(n)),
        (Some(n), None) => t!("search.index_ready", count = format_count(n)),
    };
    let mut text = text.into_owned();
    if status.waiting {
        text.push_str(&t!("search.index_waiting"));
    }
    // Live but not everywhere: Linux without the background service, more folders than inotify
    // can watch. Not while building, when the walk is what's being shown.
    if status.partial && status.scanning.is_none() {
        text.push_str(&t!("search.index_partial"));
    }
    // Network locations: total count; unreachable ones are named (results are from last time).
    let count: usize = global.net.iter().filter_map(|n| n.status.count).sum();
    // No network results yet (none added or never opened): don't write "0 network items".
    if count > 0 {
        text.push_str(" · ");
        text.push_str(&tn!("search.index_network_total", count));
        let offline = global.net.iter().filter(|n| n.offline).count();
        if offline > 0 {
            text.push_str(&t!("search.index_network_offline", count = offline));
        }
    }
    Some(text)
}

/// "This PC" index controls: the background service (`Some((installed, busy))` once known) and
/// whether a rebuild can be started (only once built: changes made while off need it).
fn index_control_state(cx: &App) -> (Option<(bool, bool)>, bool) {
    let Some(global) = GlobalSearch::global(cx) else {
        return (None, false);
    };
    let g = global.read(cx);
    if !g.enabled() {
        return (None, false);
    }
    let status = g.status;
    (
        g.service_installed
            .map(|installed| (installed, g.service_busy)),
        status.scanning.is_none() && status.count.is_some(),
    )
}

/// Controls for "this PC" in the panel: live updates (background service), rebuild index.
fn index_controls(cursor: Option<PanelItem>, cx: &mut Context<Explorer>) -> Vec<AnyElement> {
    let Some(global) = GlobalSearch::global(cx) else {
        return Vec::new();
    };
    let (service, rebuild) = index_control_state(cx);
    let status = global.read(cx).status;
    // NixOS: the button can't install it; it says how to.
    let from_config = crate::global_search::service_from_config();
    let mut out = Vec::new();
    if let Some((installed, busy)) = service {
        let tip = if busy {
            t!("search.service_busy")
        } else if !installed && from_config {
            t!("settings.service_from_config")
        } else if !installed {
            t!("search.service_install")
        } else if status.live {
            t!("search.service_live")
        } else if status.scanning.is_some() || status.count.is_none() {
            // Rebuilding and not yet following the journal; not a disconnect.
            t!("search.service_building")
        } else {
            t!("search.service_offline")
        };
        let color = if installed && status.live {
            theme::signal()
        } else {
            theme::text_muted()
        };
        let global = global.clone();
        out.push(
            panel_icon_button(
                "scope-index-service",
                Icon::Bolt,
                color,
                tip,
                busy,
                cursor == Some(PanelItem::IndexService),
            )
            .on_click(move |_: &ClickEvent, _, cx| {
                if !busy {
                    global.update(cx, |g, cx| g.set_service(!installed, cx));
                }
            })
            .into_any_element(),
        );
    }
    if rebuild {
        let tip = if status.live {
            t!("search.index_rebuild_live")
        } else {
            t!("search.index_rebuild")
        };
        out.push(
            panel_icon_button(
                "scope-index-rebuild",
                Icon::Refresh,
                theme::text_muted(),
                tip,
                false,
                cursor == Some(PanelItem::IndexRebuild),
            )
            .on_click(move |_: &ClickEvent, _, cx| global.read(cx).rebuild())
            .into_any_element(),
        );
    }
    out
}

/// An icon button of the search panel's index row; `at`: the panel's keyboard cursor is on it
/// (the ring, as on a focused control: the panel keeps the real focus in its search box).
fn panel_icon_button(
    id: &'static str,
    icon: Icon,
    color: gpui::Rgba,
    tip: Cow<'static, str>,
    busy: bool,
    at: bool,
) -> gpui::Stateful<gpui::Div> {
    crate::components::IconButton::new(id, icon, tip.clone())
        .size(crate::components::IconButtonSize::Compact)
        .icon_color(color)
        .disabled(busy)
        .into_div()
        .when(at, |d| {
            d.aria_active_descendant().shadow(theme::focus_ring())
        })
        // A button in a row: its tooltip below it.
        .tooltip_below(tip)
}

#[cfg(test)]
mod tests {
    use super::{Move, PanelItem, Scope, step};
    use arke_core::index_query::Facet;

    #[test]
    fn panel_moves_by_row_and_column_and_leaves_at_the_edges() {
        use PanelItem::{ClearFilters, Contents, Filter};
        let rows = vec![
            Scope::ALL.map(PanelItem::Scope).to_vec(),
            vec![
                Filter(Facet::Type),
                Filter(Facet::Size),
                Filter(Facet::Date),
                ClearFilters,
            ],
            vec![Contents],
        ];
        let here = PanelItem::Scope(Scope::Here);
        let computer = PanelItem::Scope(Scope::Computer);
        assert_eq!(
            step(&rows, here, Move::Right),
            Some(PanelItem::Scope(Scope::Subfolders))
        );
        assert_eq!(
            step(&rows, here, Move::Left),
            Some(here),
            "stops at the start"
        );
        assert_eq!(
            step(&rows, computer, Move::Right),
            Some(computer),
            "stops at the end"
        );
        assert_eq!(step(&rows, here, Move::End), Some(computer));
        // Down keeps the column; a shorter row takes its last item.
        assert_eq!(step(&rows, computer, Move::Down), Some(Filter(Facet::Date)));
        assert_eq!(step(&rows, ClearFilters, Move::Down), Some(Contents));
        assert_eq!(step(&rows, Contents, Move::Down), Some(Contents));
        assert_eq!(step(&rows, Contents, Move::Up), Some(Filter(Facet::Type)));
        // Up from the first row, Tab past the last and Shift+Tab before the first: the box.
        assert_eq!(step(&rows, here, Move::Up), None);
        assert_eq!(step(&rows, Contents, Move::NextRow), None);
        assert_eq!(step(&rows, here, Move::PrevRow), None);
        assert_eq!(
            step(&rows, computer, Move::NextRow),
            Some(Filter(Facet::Type))
        );
        assert_eq!(
            step(&rows, Contents, Move::PrevRow),
            Some(Filter(Facet::Type))
        );
        // Gone from the rows (Clear filters after clearing): no move.
        assert_eq!(step(&rows[..1], ClearFilters, Move::Left), None);
    }
}
