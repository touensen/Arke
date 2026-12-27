// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Window root view: the frame (title row and sidebar) plus the active tab's panes.
//!
//! Layout is a frame with one sheet of paper: the sidebar and top bar are drawn on the frame and the
//! file list is the only paper. The sidebar holds favorite tiles, This PC, then Arc-style vertical tabs.
//!
//! A tab has one or two panes (dual pane, like Arc's split tabs). Each pane is an independent `Explorer`
//! with its own directory service, history and filter. Only the active tab renders; background tabs keep watching.
//!
//! Ctrl+T opens the location palette (`palette.rs`): Enter opens a new tab, Shift+Enter opens a split.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    App, Context, Entity, FocusHandle, Focusable, KeyBinding, SharedString, Subscription, Window,
    WindowControlArea, actions, div, prelude::*,
};

use crate::bench::Bench;
use crate::chrome::ChromeExt as _;
use crate::explorer::{Explorer, Services, StartClock};
use crate::palette::LocationPalette;
use crate::redraw::Stores;
use crate::settings::{SettingsStore, TabLayout};
use crate::theme::{self, UiFont as _};

mod arrange;
mod dialogs;
mod drag_watch;
mod edit_layout;
mod events;
mod follow_rename;
mod fresh;
mod full_page;
mod grain;
mod highlights_page;
mod home_page;
mod kept_search;
mod look;
mod menu_editor;
pub(crate) mod menuprefs;
mod nav;
mod pages;
mod palette_overlay;
pub(crate) use palette_overlay::new_tab_label;
mod panes;
pub(crate) mod pindrop;
mod place_rename;
mod rail;
mod recycle_page;
mod render;
mod report_page;
mod requests;
mod restore;
mod saved;
mod session_save;
mod settings_panel;
mod shelf_hint;
mod shelf_tab;
mod shelf_view;
mod sidebar;
mod sidebar_edge;
pub(crate) mod sidebar_keys;
mod sides;
mod status_read;
mod tab_rename;
mod tabdrag;
mod tabghost;
mod tabmove;
mod tabs;
mod tabstrip;
mod title_bar;
mod tooltips;
// The uninstaller is Windows-only (`crate::uninstall`).
#[cfg(windows)]
mod uninstall_page;
pub(crate) mod update_page;
mod welcome;
pub(crate) mod whats_new_page;
mod workspace_card;
pub(crate) use follow_rename::{
    Renames, folder_gone_everywhere, follow_own_renames, follow_rename_everywhere,
};
pub(crate) use home_page::home_on;
pub(crate) use look::{apply_theme, chosen_accent};
pub(crate) use report_page::{ReportDraft, ReportNote};
// Tests read the Settings page's own state.
#[cfg(test)]
pub(crate) use settings_panel::SettingsPanel;
pub(crate) use settings_panel::{OpenSettings, flyout_switch};
pub(crate) use sidebar::{
    DraggedPin, leave_drive_everywhere, place_icon, reload_places_everywhere,
    reload_remote_everywhere, root_icon,
};
pub(crate) use tabmove::MovedTab;
pub(crate) use tooltips::{
    Tooltip, TooltipBelowExt, below_pointer, heard, tooltip, tooltip_card, tooltip_text,
    tooltips_hidden, wraps_in_tooltip,
};

/// The Arke window used last, where folders from other programs open as tabs (#11). gpui has no
/// window order on Windows (`window_stack` is `None` there), so each window records activation.
#[derive(Default)]
pub(crate) struct LastActiveWindow(pub(crate) Option<gpui::AnyWindowHandle>);

impl gpui::Global for LastActiveWindow {}

actions!(
    workspace,
    [
        NewTab,
        /// Another tab on this tab's folder, next to it (the tab menu's "Duplicate", #632).
        DuplicateTab,
        /// A terminal in the current folder, as the menu's "Open in Terminal" with nothing
        /// selected (#632).
        OpenTerminal,
        /// Ctrl+N: another Arke window, on the folder of this tab.
        NewWindow,
        OpenPalette,
        /// Ctrl+Shift+P: the same box, searching commands.
        OpenCommandPalette,
        CloseTab,
        NextTab,
        PrevTab,
        ReopenClosedTab,
        /// Two panes beside each other, or back to one: the split button (#1960; no key by
        /// default, nor for the two after it).
        ToggleSplit,
        /// Dual pane: the left side goes to the right and the right one to the left (#2055).
        SwapPanes,
        /// Dual pane: the other pane opens this one's folder (#2055).
        SameFolderInOtherPane,
        /// Dual pane: browsing in one side repeats in the other (Ctrl+Shift+S).
        ToggleSyncBrowsing,
        /// Dual pane: mark what differs between the two folders (Ctrl+Shift+D).
        CompareFolders,
        /// Dual pane: select the items the comparison marked, in both panes.
        SelectDifferences,
        /// The list of the saved workspaces.
        OpenWorkspaces,
        /// Collapses the sidebar to a column of icons, or expands it (Ctrl+B, #91).
        ToggleSidebar,
        /// The welcome page (`workspace/welcome.rs`), again, in a tab of its own.
        OpenSetupGuide,
        /// "Open folders in Arke", on or off, as the notification area icon's menu has it (#2491).
        ToggleTakeover,
        /// Quits Arke, the resident one too, as the same menu does (#2491).
        Quit,
        /// Shows Home in this tab (#878; no key by default, as in File Explorer).
        GoHome,
        /// Reads the active pane's status line out to a screen reader (#2206; no key by default).
        ReadStatusLine,
        /// Opens the shelf in the sidebar, with the keyboard on it (#2203).
        ShowShelf,
        /// The shelf's "Copy here", "Move here" and "Clear shelf" (#2203).
        ShelfCopyHere,
        ShelfMoveHere,
        ClearShelf
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    crate::components::dialog::bind_keys(cx);
    settings_panel::bind_keys(cx);
    #[cfg(windows)]
    uninstall_page::bind_keys(cx);
    crate::net_dialog::bind_keys(cx);
    workspace_card::bind_keys(cx);
    crate::archive_password::bind_keys(cx);
    crate::recycle_bin::bind_keys(cx);
    crate::home::bind_keys(cx);
    crate::page_filter::bind_keys(cx);
    let ctx = Some("Workspace");
    cx.bind_keys([
        KeyBinding::new("ctrl-t", OpenPalette, ctx),
        KeyBinding::new("ctrl-n", NewWindow, ctx),
        KeyBinding::new("ctrl-shift-p", OpenCommandPalette, ctx),
        KeyBinding::new("ctrl-w", CloseTab, ctx),
        KeyBinding::new("ctrl-shift-t", ReopenClosedTab, ctx),
        KeyBinding::new("ctrl-f4", CloseTab, ctx),
        KeyBinding::new("ctrl-tab", NextTab, ctx),
        KeyBinding::new("ctrl-pagedown", NextTab, ctx),
        KeyBinding::new("ctrl-shift-tab", PrevTab, ctx),
        KeyBinding::new("ctrl-pageup", PrevTab, ctx),
        KeyBinding::new("ctrl-shift-s", ToggleSyncBrowsing, ctx),
        KeyBinding::new("ctrl-shift-d", CompareFolders, ctx),
        KeyBinding::new("ctrl-b", ToggleSidebar, ctx),
        KeyBinding::new("f6", sidebar_keys::FocusNextRegion, ctx),
        KeyBinding::new("shift-f6", sidebar_keys::FocusPrevRegion, ctx),
    ]);
    sidebar_keys::bind_keys(cx);
    // Shift+Alt with the arrows moves a favorite or a pinned command, as a drag does (#836).
    crate::key_reorder::bind_keys(cx, "Sidebar", crate::key_reorder::Layout::Tiles);
    crate::key_reorder::bind_keys(cx, "HomePage", crate::key_reorder::Layout::Grid);
    // Settings › Context menu: Delete removes a program's row; the menu order's rows move, and
    // go into the box and back (#1431).
    menuprefs::bind_keys(cx);
    menu_editor::bind_keys(cx);
    // The folder keys also work on the pages that cover a tab (Home, Settings, the Recycle Bin,
    // What's new), which step aside for the folder under them (#77).
    for page in ["HomePage", "SettingsPage", "RecycleBin", "WhatsNewPage"] {
        let page = Some(page);
        cx.bind_keys([
            KeyBinding::new("alt-left", crate::explorer::GoBack, page),
            KeyBinding::new("alt-right", crate::explorer::GoForward, page),
            KeyBinding::new("alt-up", crate::explorer::GoUp, page),
            KeyBinding::new("ctrl-l", crate::explorer::FocusPathBar, page),
            KeyBinding::new("alt-d", crate::explorer::FocusPathBar, page),
            KeyBinding::new("ctrl-f", crate::explorer::FocusFilter, page),
            KeyBinding::new("ctrl-shift-f", crate::explorer::FocusSearch, page),
            KeyBinding::new("ctrl-k", crate::explorer::FocusComputerSearch, page),
        ]);
    }
}

struct Pane {
    view: Entity<Explorer>,
    /// Folder this pane last finished opening, to tell what kind of move the next one was
    /// (synchronized browsing repeats it in the other pane).
    last: Option<PathBuf>,
    /// The folder "Open folders in Arke" opened here after ending File Explorer's launcher (#285),
    /// and the mark's place in order ([`requests::next_early_mark`]), until this side moves
    /// elsewhere or a File Explorer window that came anyway used it ([`Workspace::merge_early`]).
    early: Option<(PathBuf, u64)>,
    /// The side a pinned tab got by being split: the pin is for the folder the tab had, which the
    /// other side keeps, so this one goes anywhere (#1366). See [`Tab::keeps`].
    free: bool,
    _subscriptions: [Subscription; 2],
}

struct Tab {
    /// Stable identity across reorders.
    id: u64,
    /// One pane normally, two in dual pane.
    panes: Vec<Pane>,
    active_pane: usize,
    /// Tabs on top, the window split: this tab is on the right side (`sides.rs`). Says nothing
    /// while [`Workspace::sides`] is `None`.
    right: bool,
    /// What the panes of a split tab share.
    pair: sides::Pair,
    /// Pinned tabs sit at the top of the list (always a prefix of `Workspace::tabs`), look
    /// compact, and middle click, "Close other tabs" and "Close all tabs" leave them open.
    pinned: bool,
    /// A pinned tab's own name, shown instead of its folder's and saved with the pin. Only
    /// meaningful while `pinned`; `None` shows the folder's name.
    name: Option<String>,
    /// Dual pane put together from two tabs (`panes::Merged`, #1300).
    merged: Option<panes::Merged>,
}

impl Tab {
    fn view(&self) -> &Entity<Explorer> {
        &self.panes[self.active_pane].view
    }

    const fn is_split(&self) -> bool {
        self.panes.len() > 1
    }

    /// Whether pane `ix` stays on its folder: those of a pinned tab, but for the side it got by
    /// being split since. With the other side closed, that one is the pinned tab.
    fn keeps(&self, ix: usize) -> bool {
        self.pinned && !(self.is_split() && self.panes.get(ix).is_some_and(|pane| pane.free))
    }

    /// Pinned (or put together) as it is now: every side keeps its folder.
    fn hold_all(&mut self) {
        for pane in &mut self.panes {
            pane.free = false;
        }
    }

    /// A tab with one pane.
    fn new(pane: Pane) -> Self {
        Self {
            id: tabdrag::next_tab_id(),
            panes: vec![pane],
            active_pane: 0,
            right: false,
            pair: sides::Pair::default(),
            pinned: false,
            name: None,
            merged: None,
        }
    }
}

thread_local! {
    /// Folder just pinned to the list (tiles were full) and its serial, so the sidebar row flashes
    /// and shows where it went.
    static PIN_FLASH: std::cell::RefCell<Option<(PathBuf, u32)>> =
        const { std::cell::RefCell::new(None) };
    static PIN_FLASH_SERIAL: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Flashes this sidebar list row, e.g. after pinning overflowed from the tiles into the list.
pub(crate) fn flash_pin(path: PathBuf) {
    let serial = PIN_FLASH_SERIAL.with(|s| {
        s.set(s.get().wrapping_add(1));
        s.get()
    });
    PIN_FLASH.with(|f| *f.borrow_mut() = Some((path, serial)));
}

/// Animation serial if this row should flash.
pub(crate) fn pin_flash(path: &Path) -> Option<u32> {
    PIN_FLASH.with(|f| {
        f.borrow()
            .as_ref()
            .filter(|(p, _)| p == path)
            .map(|(_, serial)| *serial)
    })
}

/// A tab being dragged. Over another tab it reorders; over the right half of the content area it splits.
#[derive(Clone)]
struct DraggedTab {
    ix: usize,
    title: SharedString,
    /// The page it shows, if it shows one.
    page: Option<crate::assets::Icon>,
    /// The drive or server its active side is on.
    root: Option<sidebar::Root>,
}

impl Render for DraggedTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Past the window's edge the tab is drawn beside the pointer instead (`tabghost`).
        if tabghost::shown() {
            return div().into_any_element();
        }
        // Over the favorites (the tiles or the list): what dropping there does.
        let pin = pindrop::current(window, cx).map(|_| {
            div()
                .flex()
                .items_center()
                .gap(theme::s_4())
                .pl(theme::s_4())
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .child(
                    gpui::svg()
                        .path(crate::assets::Icon::Pin.path())
                        .size(theme::icon_sm())
                        .text_color(theme::signal()),
                )
                .child(pindrop::action_label())
        });
        div()
            .h(theme::h_row())
            .px(theme::s_8())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .rounded(theme::r_8())
            .bg(theme::overlay())
            .shadow(theme::elev_float())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .child(sidebar::page_or_root(self.page, self.root.as_ref()))
            .child(self.title.clone())
            .children(pin)
            .into_any_element()
    }
}

/// What a window does once settings are read ([`Workspace::start_from_settings`]); its tabs aren't
/// saved in the session before that, so the last session isn't overwritten.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Startup {
    /// Nothing, or done.
    Done,
    /// Opened without a path: go where "New windows open to" says.
    Default,
    /// The first window, opened on a folder before the settings were read, or a window opened for
    /// a search: with "Last tabs" the last session comes back around it, otherwise only the pinned
    /// tabs.
    AroundAsked,
}

/// The window's dividers being dragged. Each drag starts on its divider's press and ends with
/// the drag; the window shows the resize cursor meanwhile.
#[derive(Default)]
pub(crate) struct Dividers {
    /// Dragging the sidebar edge: the live width is kept in the theme and saved on release.
    pub(crate) sidebar: bool,
    /// The sidebar's dragged width (at 100%, 0 for the default) when the drag of its edge began:
    /// a drag that collapses it keeps that width for when it expands again (#772).
    sidebar_from: f32,
    /// Dragging the divider between the panes.
    panes: bool,
}

/// The Ctrl+T palette over the window: the one open (and the window's subscription to it), and
/// a dismissed one fading out.
#[derive(Default)]
pub(crate) struct PaletteOverlay {
    pub(crate) open: Option<(Entity<LocationPalette>, Subscription)>,
    /// The dismissed palette fading out (see `motion::Leaving`).
    closing: Option<crate::motion::Leaving<Entity<LocationPalette>>>,
}

/// The keys an open sidebar, tab or history menu takes while it has the keyboard; any other key
/// closes it first.
/// Nothing in `window` has the keyboard any more, after something had it. In tests that is a
/// failure: whatever took the keyboard away should have put it somewhere (#795). A test that
/// means it (closing what had the keys on purpose) says so with [`allow_focus_loss`].
#[cfg(test)]
pub(crate) fn focus_lost(window: &Window) {
    assert!(
        FOCUS_LOSS_ALLOWED.get(),
        "the keyboard went nowhere in window {:?}: the last step left nothing focused",
        window.window_handle().window_id()
    );
}

/// See the test build's: outside tests the caller puts the keyboard back.
#[cfg(not(test))]
pub(crate) const fn focus_lost(_: &Window) {}

#[cfg(test)]
thread_local! {
    static FOCUS_LOSS_ALLOWED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// For the rest of this test, a window losing the keyboard is not a failure.
#[cfg(test)]
pub(crate) fn allow_focus_loss() {
    FOCUS_LOSS_ALLOWED.set(true);
}

const MENU_KEYS: &[&str] = &[
    "up", "down", "home", "end", "left", "right", "enter", "escape",
];

pub(crate) struct Workspace {
    services: Services,
    tabs: Vec<Tab>,
    pub(crate) active: usize,
    /// Tabs on top, the window split: its two sides, each with tabs of its own (`sides.rs`).
    sides: Option<sides::Sides>,
    /// The split tabs taken apart when the tabs moved to the top (`sides.rs`).
    parted: Option<sides::Parted>,
    /// Recently closed tabs, newest last (Ctrl+Shift+T).
    closed: Vec<tabs::ClosedTab>,
    /// The sidebar's own state: trees, menu, scrolling, keyboard, peek (`sidebar.rs` keeps it).
    sidebar: Entity<sidebar::Sidebar>,
    /// The window's small menu while open: a heading's or a bar's, a tab's, or the
    /// back or forward history. Drawn in a window of its own, which finds it here (`popup.rs`).
    menu: Option<sidebar::SidebarMenu>,
    /// The submenu open beside one of its rows.
    sub_menu: Option<sidebar::SubMenu>,
    /// The open menu of a folder, a drive or a file outside the file list, which a pane draws.
    place_menu: Option<sidebar::OpenPlaceMenu>,
    /// Where the keyboard was when that menu took it, given back once it closes (#795), and the
    /// menu's own focus, which the keyboard may still be on then.
    menu_return: Option<(gpui::FocusHandle, gpui::FocusHandle)>,
    /// A tab was just split: the new right pane (its view) slides in from the right as it fades in.
    split_cue: (Option<gpui::EntityId>, crate::motion::Cue),
    /// The window a settings dropdown's list was drawn in last frame, drawn again after this one.
    /// The Settings page sets it as it draws; it stays here so the list goes once the page does.
    dropdown_window: Rc<std::cell::Cell<Option<gpui::AnyWindowHandle>>>,
    /// The dividers being dragged: the sidebar's edge and the one between the panes (the line
    /// above the sidebar's tabs is the sidebar's own).
    pub(crate) dividers: Dividers,
    /// A tab that flashes once (its id, and a serial so each flash animates anew): the folder a
    /// middle click asked for is already open there.
    tab_flash: Option<(u64, u32)>,
    /// Tabs opened in the background from the active tab's content, as a browser's "opener" run:
    /// the tab they were opened from and the last of them, so the next goes right after it. Cleared
    /// when another tab is shown.
    opener_run: Option<(u64, u64)>,
    /// The Ctrl+T palette, open or fading out.
    pub(crate) palette: PaletteOverlay,
    /// The network sign-in dialog and the archive password dialog (`dialogs.rs` keeps them).
    dialogs: dialogs::Dialogs,
    /// The card of a workspace and the saved one this window shows (`saved.rs` keeps it).
    saved: saved::Saved,
    /// The pages open in this window's tabs: Home, Settings, Recycle Bin, What's new
    /// (`pages.rs` keeps them).
    pages: pages::Pages,
    /// What this window does once settings load.
    startup: Startup,
    /// It starts in two sides once it is where the settings say (`start_split`).
    split_at_start: bool,
    /// Opened at the default place, before the settings were read: they say where it goes.
    opened_before_settings: bool,
    /// Opened on a folder asked for (on the command line, by another program): a first run's
    /// welcome page opens in a tab beside it instead of over it.
    opened_on_folder: bool,
    /// Where the title row above the panes was laid out (the active pane draws it).
    title_layout: crate::explorer::TitleLayout,
    /// Mouse buttons pressed in this window, to end presses whose release went elsewhere.
    held_buttons: crate::press_guard::HeldButtons,
    /// A finger pressed and held on a touch screen, working as the mouse (#378).
    touch_hold: crate::touch_hold::TouchHold,
    /// The dragged tab beside the pointer once it is outside the window.
    tab_ghost: Option<tabghost::TabGhost>,
    /// The tab being dragged, and the animation and hit testing that reorder the tabs
    /// (`tabdrag.rs` keeps it; the favorites' drag is the sidebar's).
    tab_drag: tabdrag::TabDrag,
    /// Where the tabs were drawn last, for a tab dropped here from another window.
    tab_layout: Rc<std::cell::RefCell<tabmove::TabLayoutCache>>,
    /// Tabs on top: the strip's scroll and hover (`tabstrip.rs` keeps it).
    /// The strip on top, and the second one while the window has two sides (`StripPart`).
    strips: [tabstrip::Strip; 2],
    /// Where the title row was laid out, with the tabs in the title bar.
    title_cells: tabstrip::TitleCells,
    /// The layout editor while it is open (`edit_layout.rs`).
    edit: Option<edit_layout::Editor>,
    /// Redraws when the shared state the window draws from changes (any window may change it):
    /// the shelf, the saved workspaces (the sidebar and Ctrl+T), the preview's width, the update
    /// notice.
    _redraw: Vec<Subscription>,
    last_viewport_width: gpui::Pixels,
    /// What the window's title was last set to: it follows the active tab, so it's kept per
    /// window, not per pane.
    window_title: String,
    /// The active tab's shared preview at the last render (split view with the preview on).
    shared_preview: Option<crate::explorer::SharedPreview>,
    /// The panes drawn last frame ([`Self::sync_panes`]): one that isn't any more is told so.
    panes_drawn: Vec<gpui::WeakEntity<Explorer>>,
    /// What the active tab showed last frame, as the place that takes the keyboard there (the
    /// page's, or the list's): when it gives way to another with the keyboard on it, the
    /// keyboard follows ([`Self::keys_follow_content`]).
    content_keys: Option<gpui::FocusHandle>,
    _appearance: Subscription,
    /// Rechecks network folders when Arke regains focus.
    _activation: Subscription,
    /// Any key in this window closes the sidebar, tab or history menu, wherever the focus is.
    _menu_keys: Subscription,
    /// Nothing left with the keyboard: it goes back where it can (`focus_lost`).
    _focus_lost: Subscription,
    _settings: Subscription,
    /// What the sidebar asks of the window.
    _sidebar_events: Subscription,
    /// Back and forward across tabs.
    nav: nav::NavState,
    /// What this window last saved of its tabs and place (`save_session_if_changed`,
    /// `remember_bounds`).
    session: session_save::SessionSave,
    /// Look version this window last rendered ([`theme::look`]).
    look_seen: u32,
    /// How this window's start is timed; handed to the pane its first frame shows.
    start_clock: StartClock,
    /// What "Read status line" said last (`status_read.rs`).
    status_said: status_read::StatusSaid,
}

impl Workspace {
    /// Rechecks disk space in every tab's sidebar; each tab has its own place list.
    pub(crate) fn refresh_disk_space(&self, cx: &App) {
        for tab in &self.tabs {
            for pane in &tab.panes {
                pane.view.read(cx).refresh_disk_space();
            }
        }
    }

    /// Reads the places once for every pane of this window.
    pub(crate) fn reload_all_places(&self, cx: &App) {
        crate::explorer::reload_places_of(self.places_targets(cx));
    }

    /// Where each pane of this window takes a list of places.
    pub(crate) fn places_targets(&self, cx: &App) -> Vec<crate::explorer::PlacesTarget> {
        self.tabs
            .iter()
            .flat_map(|tab| &tab.panes)
            .map(|pane| pane.view.read(cx).places_target())
            .collect()
    }
}

impl Workspace {
    #[expect(
        clippy::too_many_lines,
        reason = "one initializer per field of the window's state"
    )]
    pub(crate) fn new(
        services: Services,
        start_path: PathBuf,
        start_default: bool,
        restore: Option<crate::settings::Session>,
        bench: Option<Bench>,
        started_at: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Mode priority: ARKE_THEME (for screenshots and tests), then settings, then system.
        apply_theme(window, cx);
        crate::window_place::follow_scale(window, cx);
        let appearance =
            cx.observe_window_appearance(window, move |this: &mut Self, window, cx| {
                this.sync_look(window, cx);
                window.refresh();
                cx.notify();
            });
        // Any key closes the sidebar, tab or history menu first: what it does (Ctrl+W, Alt+Left,
        // Backspace) may change the tabs or history the menu's rows point at. Taken before the key
        // is dispatched, so it also works with the focus outside the workspace's elements.
        let this_window = window.window_handle();
        let weak = cx.entity().downgrade();
        let menu_keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != this_window {
                return;
            }
            // Esc during a drag cancels it; spring-opened folders go back to where they were.
            // Taken here, before the list's or a menu's own Esc binding can take the key.
            if event.keystroke.key == "escape" && cx.has_active_drag() {
                // Live reorders go back to how they were when the drag started.
                let _ = weak.update(cx, Self::cancel_reorders);
                crate::explorer::stop_drag(window, cx);
                window.refresh();
                cx.stop_propagation();
                return;
            }
            // Ctrl, Shift or Alt pressed and let go on its own runs nothing, so the menu stays, as
            // the file list's does: a screen reader user presses Ctrl to quiet the speech (#795).
            if event.keystroke.is_modifier_key() {
                return;
            }
            // The window may be closing; then there is no menu to close. A menu with the keys
            // keeps its own (#795): the arrows, Enter and Esc walk, run and close it, and a
            // letter or digit runs the row it is the access key of.
            let key = event.keystroke.key.as_str();
            let mut chars = key.chars();
            let letter =
                matches!((chars.next(), chars.next()), (Some(c), None) if c.is_alphanumeric());
            let own_key =
                (MENU_KEYS.contains(&key) || letter) && !event.keystroke.modifiers.modified();
            let _ = weak.update(cx, |this, cx| {
                // The layout editor takes the keys while it is open (`edit_layout.rs`).
                if this.layout_editor_key(&event.keystroke, window, cx) {
                    cx.stop_propagation();
                    return;
                }
                if own_key && this.menu_has_keys(window, cx) {
                    return;
                }
                if this.menu.take().is_some() {
                    cx.notify();
                }
            });
        });
        // The control with the keyboard went away (replaced, closed, collapsed) and left nothing
        // focused: Tab and the shortcuts would have nowhere to start, and a screen reader says
        // nothing. The keyboard goes to the nearest place that is still there, else the folder
        // (#795). Tests fail instead (`focus_lost`), so each case gets its proper place.
        let focus_lost = cx.on_focus_lost(window, |this: &mut Self, window, cx| {
            let near = window.focus_lost_restore_target(cx);
            // A control that went away inside the page shown (a status line's Fix once fixed)
            // leaves the keyboard on the page, as a dialog keeps it: Tab goes on from there.
            if let Some(near) = near.as_ref()
                && this.page_focus(cx).as_ref() == Some(near)
            {
                window.focus(near, cx);
                return;
            }
            focus_lost(window);
            match near {
                Some(near) => window.focus(&near, cx),
                None => this.focus_active(window, cx),
            }
        });
        // On window activation, recheck visible network folders once. No polling; watchers cover the rest.
        let activation = cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            if !window.is_window_active() {
                // Told after the window taking over was activated: none of Arke's is active
                // when another program came in front, and the session is saved then (not when
                // moving between Arke's own windows).
                if cx.active_window().is_none() {
                    crate::session_state::save_soon(cx);
                }
                return;
            }
            crate::session::activated(window.window_handle(), cx);
            crate::platform::sys::sync_ui_settings(cx);
            // A package manager may have upgraded Arke while it ran in the background (#1920).
            crate::update::landed_while_resident(cx);
            // "Follow Windows" accent: the system color may have just changed.
            this.sync_look(window, cx);
            this.recycle_refresh(cx);
            // Windows' recent files and Quick Access's pins are read again only when they changed
            // since they were (`recent_watch.rs`), not at every activation.
            crate::recent_watch::start(&this.services, cx);
            this.home_refresh(cx);
            // A drive may have come or gone without a notice (#1782).
            crate::drive_check::check(&this.services.shell, cx);
            // A folder pinned to Quick Access in File Explorer shows up in the favorites (#45).
            if crate::recent_watch::pins_unread(cx) {
                let places = this.active_view().read(cx).places.to_vec();
                crate::quick_access::refresh(&this.services.shell, places, cx);
            }
            // Another program may have added or deleted files.
            this.refresh_disk_space(cx);
            // Shelf items may have been moved or deleted outside Arke.
            let fs = Arc::clone(&this.services.fs);
            crate::shelf::ShelfStore::global(cx).update(cx, |s, cx| s.recheck(fs, cx));
            // Global search: probe network locations that were unreachable last time.
            if let Some(global) = crate::global_search::GlobalSearch::global(cx) {
                global.update(cx, super::global_search::GlobalSearch::recheck_network);
            }
            for spot in this.shown().spots() {
                this.view_at(spot).read(cx).recheck_network();
            }
        });
        // Repaint when settings change (pins, favorites, tab layout, ...).
        let store = SettingsStore::global(cx);
        let settings = cx.observe_in(&store, window, |this: &mut Self, store, window, cx| {
            this.sync_look(window, cx);
            this.start_from_settings(&store, window, cx);
            this.sync_nav_buttons(cx);
            this.tree_rehide(cx);
            this.check_pinned_leaves(cx);
            cx.notify();
        });
        let redraw = crate::redraw::follow(
            Stores::SHELF
                | Stores::WORKSPACES
                | Stores::PREFS
                | Stores::UPDATE
                | Stores::ADMIN_PROGRAMS
                | Stores::DRIVES,
            cx,
        );
        // Remember window position and size as they change (in memory, `session_state.rs`).
        let bounds = cx.observe_window_bounds(window, |this: &mut Self, window, cx| {
            // Before the frame that has no sidebar for the keyboard any more.
            if this.squeeze_sidebar(window, cx) {
                this.focus_active(window, cx);
            }
            Self::remember_bounds(window, cx);
        });
        // The sidebar's state is its own; what it asks of the window comes as events.
        let this_ws = cx.entity().downgrade();
        let sidebar = cx.new(|cx| sidebar::Sidebar::new(this_ws, cx));
        let sidebar_events = cx.subscribe_in(&sidebar, window, Self::on_sidebar_event);
        let mut this = Self {
            closed: Vec::new(),
            services,
            tabs: Vec::new(),
            active: 0,
            sides: None,
            parted: None,
            sidebar,
            menu: None,
            sub_menu: None,
            place_menu: None,
            menu_return: None,
            split_cue: (None, crate::motion::Cue::default()),
            dropdown_window: Rc::default(),
            tab_flash: None,
            opener_run: None,
            palette: PaletteOverlay::default(),
            dialogs: dialogs::Dialogs::default(),
            saved: saved::Saved::new(),
            pages: pages::Pages::default(),
            startup: if start_default {
                Startup::Default
            } else {
                Startup::Done
            },
            split_at_start: false,
            opened_before_settings: bench.is_none() && !store.read(cx).loaded,
            opened_on_folder: false,
            dividers: Dividers::default(),
            title_layout: crate::explorer::TitleLayout::default(),
            held_buttons: crate::press_guard::HeldButtons::default(),
            touch_hold: crate::touch_hold::TouchHold::default(),
            tab_ghost: None,
            tab_drag: tabdrag::TabDrag::default(),
            tab_layout: Rc::default(),
            strips: Default::default(),
            title_cells: tabstrip::TitleCells::default(),
            edit: None,
            _redraw: redraw,
            last_viewport_width: crate::theme::scaled_px(1200.),
            window_title: String::new(),
            shared_preview: None,
            panes_drawn: Vec::new(),
            content_keys: None,
            _appearance: appearance,
            _activation: activation,
            _menu_keys: menu_keys,
            _focus_lost: focus_lost,
            _settings: settings,
            _sidebar_events: sidebar_events,
            nav: nav::NavState::default(),
            session: session_save::SessionSave::new(bounds, cx),
            look_seen: theme::look(),
            start_clock: StartClock::for_window(started_at),
            status_said: status_read::StatusSaid::default(),
        };
        let pane = this.make_pane(start_path, bench, started_at, window, cx);
        this.tabs.push(Tab::new(pane));
        if let Some(session) = restore {
            this.restore_session(&session, window, cx);
        }
        // Settings may already be read (a resident Arke), or finish reading before the observer
        // above was in place: then no notification comes, and the window would stay on the user
        // folder whatever Startup says (#116). Check once now; the observer covers a later read.
        if this.startup == Startup::Default {
            cx.defer_in(window, |this, window, cx| {
                let store = SettingsStore::global(cx);
                this.start_from_settings(&store, window, cx);
            });
        }
        // The folders pinned to the sidebar's list are checked for subfolders (#1585), once the
        // settings are there.
        cx.defer_in(window, |this, _, cx| this.check_pinned_leaves(cx));
        // The first switch to another tab is a step back to this one.
        this.note_active(cx);
        this
    }

    /// Active pane of each tab.
    #[cfg(test)]
    pub(crate) fn tab_views(&self) -> impl Iterator<Item = &Entity<Explorer>> {
        self.tabs.iter().map(Tab::view)
    }

    /// Tests: the active tab's shared preview at the last render.
    #[cfg(test)]
    pub(crate) const fn shared_preview_for_test(&self) -> Option<crate::explorer::SharedPreview> {
        self.shared_preview
    }

    /// The panes shown: the active tab's, or what each side of the window shows.
    #[cfg(test)]
    pub(crate) fn pane_views(&self) -> Vec<Entity<Explorer>> {
        self.shown()
            .spots()
            .map(|spot| self.view_at(spot).clone())
            .collect()
    }

    /// Which of [`Self::pane_views`] is in use.
    #[cfg(test)]
    pub(crate) fn active_pane(&self) -> usize {
        self.shown().active()
    }

    pub(crate) fn active_view(&self) -> &Entity<Explorer> {
        self.tabs[self.active].view()
    }

    /// Tab and pane index of this `Explorer`.
    fn locate(&self, view: &Entity<Explorer>) -> Option<(usize, usize)> {
        self.tabs.iter().enumerate().find_map(|(t, tab)| {
            tab.panes
                .iter()
                .position(|p| p.view == *view)
                .map(|pane| (t, pane))
        })
    }

    fn make_pane(
        &mut self,
        path: PathBuf,
        bench: Option<Bench>,
        started_at: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Pane {
        let services = self.services.clone();
        // The sidebar and Home draw the active tab's places: a new tab starts with the ones
        // already known, not an empty list that shows for the frames until its own load ends
        // (#588).
        let known = self
            .tabs
            .get(self.active)
            .and_then(|tab| tab.panes.get(tab.active_pane))
            .map(|pane| Arc::clone(&pane.view.read(cx).places));
        let view = cx.new(|cx| {
            let mut explorer = Explorer::new(services, path, bench, started_at, window, cx);
            if let Some(known) = known {
                explorer.set_places(known);
            }
            explorer
        });
        let events = cx.subscribe_in(&view, window, Self::on_explorer_event);
        // Tab titles and the sidebar follow the current folder.
        let observe = cx.observe(&view, |_, _, cx| cx.notify());
        Pane {
            view,
            last: None,
            early: None,
            free: false,
            _subscriptions: [events, observe],
        }
    }

    /// Tabs are on top (setting).
    fn horizontal_tabs(cx: &App) -> bool {
        cx.try_global::<crate::settings::GlobalSettings>()
            .is_some_and(|g| g.0.read(cx).settings.tab_layout == TabLayout::Horizontal)
    }
}

fn home() -> PathBuf {
    crate::platform::paths::home()
}

/// Window drag area (the system handles double click to maximize); right click opens Arke's window menu.
fn drag_area(id: &'static str, cx: &mut Context<Workspace>) -> gpui::Stateful<gpui::Div> {
    drag_area_of(id, cx.entity().downgrade())
}

/// [`drag_area`] of window `ws`, for what draws itself apart from the window (the sidebar).
fn drag_area_of(id: &'static str, ws: gpui::WeakEntity<Workspace>) -> gpui::Stateful<gpui::Div> {
    drag_area_opening(id, ws, Workspace::open_window_menu)
}

/// The tab strip's own row after its tabs: a drag area whose right click is the window menu with
/// "Edit layout…" at its end, so the editor is reachable from a place that can't be hidden.
fn strip_drag_area(cx: &mut Context<Workspace>) -> gpui::Stateful<gpui::Div> {
    drag_area_opening(
        "strip-drag",
        cx.entity().downgrade(),
        Workspace::open_strip_menu,
    )
}

/// What a right click on a drag area opens: the menu at the pointer.
type OpenMenu = fn(&mut Workspace, gpui::Point<gpui::Pixels>, &Window, &mut Context<Workspace>);

/// A window drag area whose right click opens a menu with `open`.
fn drag_area_opening(
    id: &'static str,
    ws: gpui::WeakEntity<Workspace>,
    open: OpenMenu,
) -> gpui::Stateful<gpui::Div> {
    let up = ws.clone();
    div()
        .id(id)
        .caption_area(WindowControlArea::Drag)
        // Clicking empty title bar space ends path editing without blocking the window drag.
        .on_mouse_down(
            gpui::MouseButton::Left,
            move |_: &gpui::MouseDownEvent, window: &mut Window, cx: &mut App| {
                let _ = ws.update(cx, |this, cx| {
                    let view = this.active_view().clone();
                    view.update(cx, |v, cx| v.cancel_path_edit(window, cx));
                });
            },
        )
        .on_mouse_up(
            gpui::MouseButton::Right,
            move |e: &gpui::MouseUpEvent, window: &mut Window, cx: &mut App| {
                let _ = up.update(cx, |this, cx| {
                    open(this, e.position, window, cx);
                });
            },
        )
}

impl Focusable for Workspace {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.page_focus(cx)
            .unwrap_or_else(|| self.active_view().read(cx).focus_handle(cx))
    }
}
