// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Path bar: breadcrumbs, the › and "…" folder menus, and autocomplete while typing a path.
//!
//! - The bar sits in each pane's first row, between Up and the view buttons (see
//!   `explorer/top_bar.rs`). Its width comes from the pane's, never from the path (#528, see
//!   `explorer/fold.rs`); a path too long for it collapses levels into "…", the drive and the
//!   current folder staying. It is always drawn as a field, the search box's (#646), so it
//!   reads as one box apart from the buttons beside it.
//! - A segment navigates; a click on the blank end of the bar starts editing (also Ctrl+L, Alt+D).
//! - A › between segments lists the folders in the level to its left (current one in bold) for
//!   jumping to siblings, and the archive the path goes through; the trailing › lists subfolders.
//!   The collapsed "…" lists the hidden levels. The › before the first segment lists Home,
//!   Documents, every drive with its free space and the network shares opened before (#354). The
//!   menu opens under the bar, or above it when there is no room below.
//! - While typing, matching folders show below: Up/Down to pick, Tab to complete, Enter to go.
//! - A ⌄ button ends the bar (Alt+Down or F4 in the box): the folders visited or typed lately,
//!   newest first, each once, up to 20, from the settings' `recent`; its last row clears them.
//! - With the tabs in the title bar, a magnifier ends the bar: it (or Ctrl+F) turns the same box
//!   into the pane's search box (`explorer/top_bar.rs`).
//! - The Home page has the bar too, reading "Home" (#479, `Explorer::render_home_path_row`): it
//!   edits the same way, and Esc gives the keyboard back to the page.
//!
//! Folder listing always runs on a background thread; results carry a request id and stale ones are
//! dropped.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arke_core::NavKind;
use arke_core::archive_path::ArchivePath;
use arke_core::entry::Entry;
use arke_core::filetype::FileKind;
use arke_core::path::{folder_of, shown_name, shown_text};
use gpui::{
    AnimationExt as _, AnyElement, App, Bounds, ClickEvent, Context, Entity, FocusHandle,
    KeyBinding, MouseDownEvent, Pixels, SharedString, Window, actions, anchored, canvas, deferred,
    div, point, prelude::*, px, svg,
};
use rust_i18n::t;

use super::drop_policy::{Role, Target as DropTarget};
use super::{
    AppEvent, DropPlace, Explorer, ExplorerEvent, Look, TakesDrops as _, kind_icon, spawn_thread,
};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::MenuRow;
use crate::folder_icon::folder_icon;
use crate::shell::Place;
use crate::text_input::TextInput;
use crate::theme::{self, UiFont as _};

actions!(
    explorer,
    [PathUp, PathDown, PathAccept, PathClose, PathRecent]
);

/// Empty space kept at the end of the path bar so there's always somewhere to click to edit the
/// path (the breadcrumbs collapse before eating into it).
fn path_blank_min() -> gpui::Pixels {
    crate::theme::scaled_px(40.)
}
/// The blank end of a bar too narrow for the current folder's name beside all of it.
fn path_blank_tight() -> gpui::Pixels {
    theme::s_8()
}
/// The path bar's fill and line (#646): the search box's (`components::search_field`), so both
/// read as the same kind of field. At rest the light wash with a clear line, set apart from the
/// buttons around it; while `editing`, the surface inside the accent's line, as the search box
/// being typed in.
fn path_field(editing: bool) -> (gpui::Rgba, gpui::Rgba) {
    crate::components::search_field(editing, false)
}
/// How much more readily the levels above the current folder shrink than the current folder
/// itself, once collapsing levels into "…" isn't enough (a single very long name).
const CRUMBS_GIVE_WAY: f32 = 1000.;
/// Max autocomplete entries
const MAX_SUGGESTIONS: usize = 8;
/// Folder menu width
fn popup_w() -> gpui::Pixels {
    crate::theme::width_for_text(260.)
}
/// The drive menu is wider: its rows also show free space.
fn roots_popup_w() -> gpui::Pixels {
    crate::theme::width_for_text(320.)
}
fn popup_max_h() -> gpui::Pixels {
    crate::theme::scaled_px(360.)
}

pub(super) fn bind_keys(cx: &mut App) {
    let bar = Some("PathBar");
    let popup = Some("PathPopup");
    cx.bind_keys([
        KeyBinding::new("up", PathUp, bar),
        KeyBinding::new("down", PathDown, bar),
        KeyBinding::new("tab", PathAccept, bar),
        // The list of recent locations, as File Explorer's address bar opens it.
        KeyBinding::new("alt-down", PathRecent, bar),
        KeyBinding::new("f4", PathRecent, bar),
        KeyBinding::new("up", PathUp, popup),
        KeyBinding::new("down", PathDown, popup),
        KeyBinding::new("enter", PathAccept, popup),
        KeyBinding::new("escape", PathClose, popup),
    ]);
}

/// Which button opened the path bar's menu (that button draws as open).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Menu {
    /// A › between segments (the folders of a level), or "…" (the collapsed levels).
    Levels,
    /// The trailing › (subfolders of the current folder).
    Tail,
    /// The › before the first segment: Home, Documents, the drives and network shares (#354).
    Roots,
    /// The button at the bar's end: the locations visited or typed lately, newest first.
    Recent,
}

/// What a menu row opens.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Go {
    Folder(PathBuf),
    /// Arke's Home page (the workspace opens it).
    Home,
    /// Not a place: forgets the recent locations.
    ClearHistory,
}

/// How many recent locations the list shows.
const RECENT_SHOWN: usize = 20;

/// The locations the recent list shows: `recent` (newest first, as the settings keep it) with each
/// place once, however it was spelled, and no more than [`RECENT_SHOWN`].
fn recent_locations(recent: &[PathBuf]) -> Vec<PathBuf> {
    let mut shown: Vec<PathBuf> = Vec::new();
    for path in recent {
        if shown.len() == RECENT_SHOWN {
            break;
        }
        if !shown.iter().any(|p| arke_core::path::same(p, path)) {
            shown.push(path.clone());
        }
    }
    shown
}

/// Columns of text a recent location gets in the menu before its middle is left out (a wide
/// character, as in Chinese, counts as two). The row still cuts what doesn't fit, so a font wider
/// than this guesses only loses the end.
const RECENT_COLUMNS: usize = 36;

/// Width of `text` in columns: wide characters count as two.
fn columns(text: &str) -> usize {
    text.chars()
        .map(|c| if u32::from(c) >= 0x2E80 { 2 } else { 1 })
        .sum()
}

/// `text`, a path, with its middle left out when it is longer than `max` columns: the drive (or
/// the first folder), "…" and the last folders that fit, so rows that start alike still tell their
/// folders apart. The last folder is always there, cut in its own middle when it alone is too long.
/// `None` when it fits as it is.
fn elide_path(text: &str, max: usize) -> Option<String> {
    if columns(text) <= max {
        return None;
    }
    let sep = if text.contains('\\') { '\\' } else { '/' };
    let parts: Vec<&str> = text.trim_end_matches(sep).split(sep).collect();
    // A root (`C:`, `\\server`, `/home`): the empty parts before the first name and that name.
    let first = parts.iter().take_while(|p| p.is_empty()).count() + 1;
    if parts.len() < first + 2 {
        return Some(super::elevate::shorten(text, max));
    }
    let mut head = parts[..first].join(sep.to_string().as_str());
    let room = max.saturating_sub(columns(&head) + 3).max(8);
    let last = parts[parts.len() - 1];
    let last = if columns(last) <= room {
        last.to_owned()
    } else {
        super::elevate::shorten(last, room)
    };
    let mut used = columns(&last);
    let mut start = parts.len() - 1;
    // Folders go back in from the end while they fit, never all of them.
    while start - 1 > first && used + columns(parts[start - 1]) < room {
        start -= 1;
        used += columns(parts[start]) + 1;
    }
    head.push(sep);
    head.push('…');
    head.push(sep);
    for part in &parts[start..parts.len() - 1] {
        head.push_str(part);
        head.push(sep);
    }
    head.push_str(&last);
    Some(head)
}

/// A row of the › and "…" menus.
#[derive(Clone, Debug)]
struct PopupItem {
    /// The whole text: what a screen reader reads and the tooltip of a shortened row.
    name: String,
    /// What the row draws when it isn't `name` (a long path with its middle left out).
    short: Option<String>,
    go: Go,
    /// `None`: the folder icon.
    icon: Option<Icon>,
    /// Muted text at the end of the row (a drive's free space).
    detail: Option<String>,
    /// Starts a group: a line above it.
    group: bool,
}

impl PopupItem {
    const fn folder(name: String, path: PathBuf) -> Self {
        Self {
            name,
            short: None,
            go: Go::Folder(path),
            icon: None,
            detail: None,
            group: false,
        }
    }

    /// [`Self::folder`] for any location: a drive or a server has the icon of its place.
    fn location(name: String, path: PathBuf, places: &[Place]) -> Self {
        Self {
            icon: crate::workspace::root_icon(&path, places),
            ..Self::folder(name, path)
        }
    }

    /// The archive the path goes through, when `current` is the top of one: a file among the
    /// folders beside it, after them as in the list.
    fn archive(current: &Path) -> Option<Self> {
        let place = ArchivePath::from_path(current).filter(ArchivePath::is_root)?;
        let mut item = Self::folder(place.name(), current.to_path_buf());
        item.icon = Some(Icon::Zip);
        Some(item)
    }

    fn path(&self) -> Option<&Path> {
        match &self.go {
            Go::Folder(path) => Some(path),
            Go::Home | Go::ClearHistory => None,
        }
    }
}

/// The path bar's own state: the box a path is typed in and whether it is, the folder menus of
/// its › and "…" buttons, the autocomplete under the box and where the bar was last drawn.
/// Mostly this module reads or changes it; the rest of the pane goes through the path bar's
/// methods on [`Explorer`], and the pane row measures the slot it fills.
pub(super) struct PathBar {
    /// The box a path is typed in.
    pub(super) input: Entity<TextInput>,
    /// What the box held when editing began: Tab completes only once it differs.
    entry: String,
    /// Folder dropdown opened from a breadcrumb chevron or the overflow button.
    popup: Option<PathPopup>,
    /// The folder dropdown a press outside it just closed.
    popup_dismissed: Option<Dismissed>,
    /// Autocomplete while typing a path.
    suggest: Suggest,
    /// Where the bar was last laid out (menus align to it).
    bounds: PathBounds,
    /// A path is being typed in the box (it shows instead of the breadcrumbs).
    pub(super) editing: bool,
    /// Set while the bar is drawn on the Home page shown over this pane rather than in the
    /// pane's own row (#479): the page's focus, where the keyboard goes back to instead of the
    /// list. The bar reads "Home" then, and a folder it opens goes through the workspace, which
    /// closes the page as for a folder picked on it. Set by whichever row draws the bar, and by
    /// Ctrl+L on Home.
    pub(super) home: Option<FocusHandle>,
    /// Width of the title bar slot the bar fills.
    pub(super) slot: SlotWidth,
    /// The width the slot gets in the frame being drawn, worked out from the row's layout (see
    /// [`Self::room`]); `None` while the row is squeezed or not measured yet.
    ahead: std::cell::Cell<Option<Pixels>>,
}

impl PathBar {
    /// The room the breadcrumbs fit in: the slot's width this frame when the row's layout says
    /// it, else the one measured on the frame before. The measured width is a frame late
    /// when the row's info changes with the folder (going up selects the folder left, which
    /// swaps the buttons), which made the levels fold wrongly for a frame (#2129).
    pub(super) fn room(&self) -> Pixels {
        self.ahead.get().unwrap_or_else(|| self.slot.get())
    }

    /// Records the slot's width for this frame from the row's layout, or forgets it.
    pub(super) fn set_ahead(&self, width: Option<Pixels>) {
        self.ahead.set(width);
    }

    pub(super) fn new(input: Entity<TextInput>) -> Self {
        Self {
            input,
            entry: String::new(),
            popup: None,
            popup_dismissed: None,
            suggest: Suggest::default(),
            bounds: PathBounds::default(),
            editing: false,
            home: None,
            slot: SlotWidth::default(),
            ahead: std::cell::Cell::new(None),
        }
    }

    /// The bar is drawn on the Home page (#479).
    pub(super) const fn on_home(&self) -> bool {
        self.home.is_some()
    }

    /// Starts editing with `text` in the box, all of it selected; Tab completes once it changes.
    pub(super) fn begin_edit(&mut self, text: String, cx: &mut App) {
        self.entry.clone_from(&text);
        self.input.update(cx, |input, cx| {
            input.set_text(text, cx);
            input.select_all_text(cx);
        });
    }
}

/// Folder menu opened from › or "…".
struct PathPopup {
    /// What it opens under (logical pixels): the bar's height, from just left of the › pressed,
    /// so it flips above the bar rather than over it when there is no room below.
    control: Bounds<Pixels>,
    /// None while reading
    items: Option<Vec<PopupItem>>,
    /// The entry on the current path (in bold)
    current: Option<PathBuf>,
    /// The keyboard row, on the current entry until an arrow key moves it.
    highlighted: Option<usize>,
    /// Whether the keyboard row is lit: once an arrow key moved it, or when opened with the keys.
    /// Opened with the mouse, the row under the pointer is the only one lit.
    keyboard: bool,
    menu: Menu,
    /// Opened by a drag held over the "…": drawn in the pane, and its rows take the drop. Closes
    /// when the drag ends.
    drag: bool,
    request: u64,
    focus: FocusHandle,
    /// The window it is drawn in (`popup.rs`).
    popup: crate::popup::Single,
    /// Where the list is scrolled, and its scrollbar's state (the same bar as the sidebar's).
    scroll: gpui::ScrollHandle,
    scrollbar: crate::scrollbar::ScrollbarDrag,
}

/// The › or "…" menu a press outside it closed: which one (`menu`, `current`) and where the
/// press was. The release of that press on the button that opened it would open it again; it
/// stays closed instead, as a menu does when its button is pressed again.
struct Dismissed {
    menu: Menu,
    current: Option<PathBuf>,
    at: gpui::Point<Pixels>,
}

/// Autocomplete while typing a path.
#[derive(Default)]
struct Suggest {
    items: Vec<(String, PathBuf)>,
    highlighted: Option<usize>,
    /// The folder whose whole name is typed. It isn't offered among the items, but Tab goes on
    /// into it (#2571).
    exact: Option<PathBuf>,
    /// Last listed folder, so typing doesn't reread on every keystroke. Whole entries are kept
    /// (not just names) so the hidden rules are applied at match time and a "Show hidden items"
    /// toggle while typing takes effect without relisting.
    listed: Option<(PathBuf, Arc<Vec<Entry>>)>,
    request: u64,
}

/// Path bar bounds after layout (menus align to it).
type PathBounds = Rc<Cell<Bounds<Pixels>>>;
/// Width of the title bar slot holding the path bar and the drag area after it, after layout (the
/// breadcrumbs collapse to fit it).
pub(crate) type SlotWidth = Rc<Cell<Pixels>>;

impl Suggest {
    /// No suggestions, and no listing in flight is wanted any more.
    fn clear(&mut self) {
        self.offer_none();
        self.request = 0;
    }

    /// Nothing to offer for what is typed now.
    fn offer_none(&mut self) {
        self.items.clear();
        self.highlighted = None;
        self.exact = None;
    }

    /// The highlighted suggestion.
    fn chosen(&self) -> Option<PathBuf> {
        let ix = self.highlighted?;
        self.items.get(ix).map(|(_, p)| p.clone())
    }
}

fn next_request() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Everything in `dir`, or a server's shares for `\\nas` (no folder there to list). Blocks; call
/// from a background thread.
pub(super) fn list_blocking(
    fs: &dyn arke_core::Fs,
    probe: Option<&dyn arke_core::net::NetProbe>,
    dir: &Path,
) -> std::io::Result<Vec<Entry>> {
    if let Some((probe, server)) = probe.zip(arke_core::net::share_server(dir)) {
        return probe
            .shares(server)
            .map(|shares| arke_core::net::share_entries(&shares));
    }
    if let Some(Err(err)) = probe.and_then(|probe| probe.reconnect(dir)) {
        return Err(err);
    }
    fs.read_dir(dir)
        .map(|iter| iter.filter_map(Result::ok).collect())
}

/// Split input into the folder to list and the name prefix. `C:\Users\Pu` -> (`C:\Users\`, `Pu`).
fn split_input(base: &Path, text: &str) -> Option<(PathBuf, String)> {
    let text = text.trim().trim_matches('"').replace('/', "\\");
    if text.is_empty() {
        return None;
    }
    // Drive letter only: list the drive root.
    if text.len() == 2 && text.ends_with(':') {
        return Some((PathBuf::from(format!("{text}\\")), String::new()));
    }
    match text.rfind('\\') {
        Some(i) => {
            let dir = arke_core::path::resolve_input(base, &text[..=i])?;
            // Only the start of an address so far (`https://`, `mtp://`): it names nothing to list.
            if arke_core::remote::names_no_target(&text[..=i]) {
                return None;
            }
            Some((dir, text[i + 1..].to_owned()))
        }
        None => Some((base.to_path_buf(), text)),
    }
}

/// Prefix matches first, then substring matches; exact matches are skipped (already typed).
///
/// `names` pairs each folder name with whether the list would hide it (see [`Entry::concealed`]).
/// Hidden folders are offered only when the typed prefix starts with `$` or `.` and the name starts
/// with it, so typing `$Win` still completes `$WinREAgent` the way File Explorer lets you type a
/// hidden name, while an empty or ordinary prefix never surfaces them.
fn matching<'a>(names: impl IntoIterator<Item = (&'a str, bool)>, prefix: &str) -> Vec<String> {
    let lower = prefix.to_lowercase();
    let reveal = lower.starts_with(['$', '.']);
    let mut starts: Vec<&str> = Vec::new();
    let mut contains: Vec<&str> = Vec::new();
    for (name, concealed) in names {
        let n = name.to_lowercase();
        if n == lower {
            continue;
        }
        if concealed {
            if reveal && n.starts_with(&lower) {
                starts.push(name);
            }
            continue;
        }
        if n.starts_with(&lower) {
            starts.push(name);
        } else if !lower.is_empty() && n.contains(&lower) {
            contains.push(name);
        }
    }
    starts
        .into_iter()
        .chain(contains)
        .take(MAX_SUGGESTIONS)
        .map(str::to_owned)
        .collect()
}

impl Explorer {
    // ───────────────────────── Folder menus (› and "…") ─────────────────────────

    /// List folders in `dir` in the background. Results go to `handle_path_folders`.
    /// Lists the folders in `dir` on a background thread. Hidden ones are kept: the › menu and
    /// autocomplete each apply the list's hidden rules when they use the result.
    fn list_folders(&self, dir: PathBuf, request: u64) {
        let fs = Arc::clone(&self.services.fs);
        let probe = self.services.shell.net_probe();
        let tx = self.events_tx.clone();
        spawn_thread("path-folders", move || {
            let listed = list_blocking(&*fs, probe.as_deref(), &dir).or_else(|e| {
                // Typed through an archive, as another program or the bar itself writes it.
                let place = ArchivePath::find(&*fs, &dir).ok_or(e)?;
                list_blocking(&*fs, None, &place.to_path())
            });
            let mut folders: Vec<Entry> = listed
                .unwrap_or_default()
                .into_iter()
                .filter(Entry::is_dir_like)
                .collect();
            folders.sort_by(arke_core::sort::name_cmp);
            let _ = tx.send(AppEvent::PathFolders {
                request,
                dir,
                folders,
            });
        });
    }

    fn open_path_popup(
        &mut self,
        items: Option<Vec<PopupItem>>,
        current: Option<PathBuf>,
        menu: Menu,
        at: Pixels,
        keys: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        let request = next_request();
        let bar = self.path_bar.bounds.get();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let highlighted = items
            .as_deref()
            .and_then(|items| current_row(items, current.as_deref()));
        self.path_bar.popup = Some(PathPopup {
            control: Bounds::from_corners(
                point(at - theme::s_8(), bar.top()),
                point(at + theme::s_8(), bar.bottom()),
            ),
            items,
            current,
            highlighted,
            keyboard: keys,
            menu,
            drag: false,
            request,
            focus,
            popup: crate::popup::Single::new(),
            scroll: gpui::ScrollHandle::new(),
            scrollbar: crate::scrollbar::ScrollbarDrag::default(),
        });
        cx.notify();
        request
    }

    /// A drag held over the "…" long enough: list the hidden `levels` as drop targets under the
    /// pointer. Nothing is focused or navigated.
    pub(crate) fn open_levels_for_drag(
        &mut self,
        levels: Vec<(String, PathBuf)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = levels
            .into_iter()
            .map(|(name, path)| PopupItem::location(name, path, &self.places))
            .collect();
        let at = window.mouse_position().x;
        // The keyboard stays where the drag started: the list is for the pointer (#795).
        let keys = window.focused(cx);
        self.open_path_popup(Some(items), None, Menu::Levels, at, false, window, cx);
        if let Some(keys) = keys {
            window.focus(&keys, cx);
        }
        if let Some(popup) = self.path_bar.popup.as_mut() {
            popup.drag = true;
        }
    }

    /// › clicked (with the keys: `keys`): list folders in `dir` with `current` in bold.
    pub(crate) fn show_folders(
        &mut self,
        dir: PathBuf,
        current: Option<PathBuf>,
        at: Pixels,
        keys: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let menu = if current.is_none() {
            Menu::Tail
        } else {
            Menu::Levels
        };
        let request = self.open_path_popup(None, current, menu, at, keys, window, cx);
        self.list_folders(dir, request);
    }

    /// The first segment of the current path (the drive, or `\\server`). None on Home, which is
    /// on no drive.
    fn current_root(&self) -> Option<PathBuf> {
        if self.path_bar.on_home() {
            return None;
        }
        self.display_path()
            .map_or_default(arke_core::path::breadcrumbs)
            .into_iter()
            .next()
            .map(|(_, path)| path)
    }

    /// The › before the first segment clicked (with the keys: `keys`): Home unless it is off,
    /// Documents, every drive with its free space, and the network shares opened before, the drive
    /// the path is on in bold. All of it is already loaded (the sidebar's places), so nothing is
    /// read here.
    pub(crate) fn show_roots(
        &mut self,
        at: Pixels,
        keys: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = self.root_items(cx);
        let current = self.current_root();
        self.open_path_popup(Some(items), current, Menu::Roots, at, keys, window, cx);
    }

    fn root_items(&self, cx: &mut App) -> Vec<PopupItem> {
        use crate::shell::{KnownFolder, PlaceKind};
        let mut items = Vec::new();
        if crate::workspace::home_on(cx) {
            items.push(PopupItem {
                name: t!("home.title").into_owned(),
                short: None,
                go: Go::Home,
                icon: Some(Icon::KfHome),
                detail: None,
                group: false,
            });
        }
        if let Some(docs) = self
            .places
            .iter()
            .find(|p| p.kind == PlaceKind::Folder(KnownFolder::Documents))
        {
            items.push(PopupItem {
                icon: Some(Icon::KfDocuments),
                ..PopupItem::folder(docs.label.clone(), docs.path.clone())
            });
        }
        let mut group = true;
        // In the order arranged in the sidebar (#1262).
        let settings = &crate::settings::SettingsStore::global(cx).read(cx).settings;
        for place in crate::layout::places::arranged(&self.places, settings) {
            let PlaceKind::Drive { remote, space } = place.kind else {
                continue;
            };
            let detail = crate::drive_looks::state_text(&place.path).or_else(|| {
                let (free, total) = space.filter(|&(_, total)| total > 0)?;
                Some(
                    t!(
                        "home.space",
                        free = arke_core::format::format_size(free),
                        total = arke_core::format::format_size(total)
                    )
                    .into_owned(),
                )
            });
            items.push(PopupItem {
                icon: Some(if remote { Icon::NetDrive } else { Icon::Drive }),
                detail,
                group: std::mem::take(&mut group),
                ..PopupItem::folder(
                    crate::place_names::place_label(&self.display.place_names, place),
                    place.path.clone(),
                )
            });
        }
        // Network: the shares opened before, by name, as the sidebar's Network lists them.
        let mut shares: Vec<std::path::PathBuf> = crate::settings::SettingsStore::global(cx)
            .read(cx)
            .state
            .get()
            .net_places
            .iter()
            .filter(|s| !crate::place_names::listed_among(&self.places, s))
            .cloned()
            .collect();
        shares.sort_by_cached_key(|s| arke_core::sort::NameKey::new(&s.to_string_lossy()));
        let mut group = true;
        for share in shares {
            let name = crate::place_names::shown_name(&self.display.place_names, &share)
                .unwrap_or_else(|| crate::place_names::share_label(&share));
            items.push(PopupItem {
                icon: Some(Icon::NetDrive),
                group: std::mem::take(&mut group),
                ..PopupItem::folder(name, share)
            });
        }
        items
    }

    /// Whether click `e` on the button of the menu (`menu`, `current`) releases the press that
    /// just closed that same menu: then it stays closed.
    fn reopens_dismissed(&mut self, menu: Menu, current: Option<&Path>, e: &ClickEvent) -> bool {
        let dismissed = self.path_bar.popup_dismissed.take();
        match (dismissed, e) {
            (Some(d), ClickEvent::Mouse(click)) => {
                d.menu == menu && d.current.as_deref() == current && d.at == click.down.position
            }
            _ => false,
        }
    }

    pub(super) fn close_path_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.path_bar.popup.take().is_some() {
            self.path_bar_done(window, cx);
            cx.notify();
        }
    }

    /// The keyboard leaves the path bar or its menu: back to the list, or on Home to the page.
    pub(super) fn path_bar_done(&self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.path_bar.home.as_ref().unwrap_or(&self.list_focus);
        window.focus(focus, cx);
    }

    /// Opens `target` picked or typed in the path bar: here, or on Home through the workspace,
    /// which closes the page as for a folder picked on it (#479).
    pub(super) fn open_from_path_bar(&mut self, target: PathBuf, cx: &mut Context<Self>) {
        if self.path_bar.on_home() {
            cx.emit(ExplorerEvent::PathFromHome(target));
        } else {
            self.navigate(target, NavKind::New, cx);
        }
    }

    pub(super) fn handle_path_folders(
        &mut self,
        request: u64,
        dir: &Path,
        folders: Vec<Entry>,
        cx: &mut Context<Self>,
    ) {
        let show_hidden = self.display.show_hidden;
        if let Some(popup) = self
            .path_bar
            .popup
            .as_mut()
            .filter(|p| p.request == request)
        {
            // Same rules as the list, so protected system folders and dot folders follow their
            // settings here too.
            let items: Vec<PopupItem> = folders
                .iter()
                .filter(|e| !e.concealed(show_hidden))
                .map(|e| {
                    let name = e.name.to_string();
                    let path = dir.join(&name);
                    PopupItem::folder(name, path)
                })
                .chain(popup.current.as_deref().and_then(PopupItem::archive))
                .collect();
            popup.highlighted = current_row(&items, popup.current.as_deref());
            popup.items = Some(items);
            cx.notify();
        } else if self.path_bar.suggest.request == request {
            self.path_bar.suggest.listed = Some((dir.to_path_buf(), Arc::new(folders)));
            self.refresh_suggestions(cx);
        }
    }

    fn popup_go(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let target = self
            .path_bar
            .popup
            .as_ref()
            .and_then(|p| p.items.as_ref()?.get(ix).map(|item| item.go.clone()));
        self.close_path_popup(window, cx);
        match target {
            Some(Go::Folder(target)) => self.open_from_path_bar(target, cx),
            Some(Go::Home) => cx.emit(super::ExplorerEvent::OpenHome),
            // The same history "Clear history" in the bar's right-click menu forgets.
            Some(Go::ClearHistory) => crate::session_state::clear_recent_folders(cx),
            None => {}
        }
    }

    /// The button at the bar's end (or Alt+Down, F4) opens the list of recent locations: the
    /// folders visited or typed lately, newest first, each once, with a row that forgets them.
    /// While the path is being typed the typing ends: the list takes the keyboard, and choosing a
    /// place goes there.
    pub(crate) fn show_recent(
        &mut self,
        at: Pixels,
        keys: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.path_bar.editing = false;
        self.clear_suggestions();
        let recent = crate::settings::SettingsStore::global(cx)
            .read(cx)
            .state
            .get()
            .recent
            .clone();
        let mut items: Vec<PopupItem> = recent_locations(&recent)
            .into_iter()
            .map(|path| {
                let name = shown_text(&path);
                // A long path loses its middle, so the folders that look alike can be told apart;
                // the whole path is the row's tooltip.
                let short = elide_path(&name, RECENT_COLUMNS);
                PopupItem {
                    short,
                    ..PopupItem::location(name, path, &self.places)
                }
            })
            .collect();
        if !items.is_empty() {
            items.push(PopupItem {
                name: t!("menu.clear_history").into_owned(),
                short: None,
                go: Go::ClearHistory,
                icon: Some(Icon::Trash),
                detail: None,
                group: true,
            });
        }
        self.open_path_popup(Some(items), None, Menu::Recent, at, keys, window, cx);
    }

    /// Alt+Down or F4 in the path box: the recent locations, under the bar's end.
    pub(super) fn path_recent(
        &mut self,
        _: &PathRecent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = self.path_bar.bounds.get().right() - theme::s_16();
        self.show_recent(at, true, window, cx);
    }

    // ───────────────────────── Autocomplete ─────────────────────────

    /// Input changed: filter the cached listing right away, or list in the background if not
    /// cached.
    pub(super) fn refresh_suggestions(&mut self, cx: &mut Context<Self>) {
        let text = self.path_bar.input.read(cx).text().to_owned();
        let expanded = self.services.shell.expand_env(&text);
        let base = self
            .display_path()
            .map_or_else(|| PathBuf::from("C:\\"), Path::to_path_buf);
        // A web page has no folders to offer, and its site isn't asked for any (#1627).
        let input = (self.typed_web_page(&text, cx).is_none())
            .then(|| split_input(&base, &expanded))
            .flatten();
        let Some((dir, prefix)) = input else {
            self.path_bar.suggest.offer_none();
            cx.notify();
            return;
        };
        match &self.path_bar.suggest.listed {
            Some((listed, folders)) if *listed == dir => {
                let show_hidden = self.display.show_hidden;
                let names = folders.iter().map(|e| (&*e.name, e.concealed(show_hidden)));
                let lower = prefix.to_lowercase();
                let exact = folders
                    .iter()
                    .find(|e| e.name.to_lowercase() == lower)
                    .map(|e| dir.join(&*e.name));
                self.path_bar.suggest.exact = exact;
                self.path_bar.suggest.items = matching(names, &prefix)
                    .into_iter()
                    .map(|n| {
                        let path = dir.join(&n);
                        (n, path)
                    })
                    .collect();
                self.path_bar.suggest.highlighted = None;
            }
            _ => {
                self.path_bar.suggest.offer_none();
                self.path_bar.suggest.request = next_request();
                self.list_folders(dir, self.path_bar.suggest.request);
            }
        }
        cx.notify();
    }

    pub(super) fn clear_suggestions(&mut self) {
        self.path_bar.suggest.clear();
    }

    /// Selected suggestion (Enter goes there).
    pub(super) fn chosen_suggestion(&self) -> Option<PathBuf> {
        self.path_bar.suggest.chosen()
    }

    /// Tab: complete the selected suggestion (or the folder whose whole name is typed, or the
    /// first suggestion) and append `\` for the next level.
    fn complete_suggestion(&mut self, cx: &mut Context<Self>) {
        let suggest = &self.path_bar.suggest;
        let Some(path) = suggest
            .chosen()
            .or_else(|| suggest.exact.clone())
            .or_else(|| suggest.items.first().map(|(_, path)| path.clone()))
        else {
            return;
        };
        let mut text = shown_text(&path);
        if !text.ends_with('\\') {
            text.push('\\');
        }
        // Already completed: Tab moves on instead of repeating it.
        if self.path_bar.input.read(cx).text() == text {
            cx.emit(ExplorerEvent::StepStop(true));
            return;
        }
        // Completes what was typed: Ctrl+Z takes it back to that.
        self.path_bar
            .input
            .update(cx, |input, cx| input.replace_text(text, cx));
        self.refresh_suggestions(cx);
    }

    // ───────────────────────── Keyboard ─────────────────────────

    fn move_path_highlight(&mut self, forward: bool, cx: &mut Context<Self>) {
        let (len, current) = match &self.path_bar.popup {
            Some(p) => (p.items.as_ref().map_or(0, Vec::len), p.highlighted),
            None => (
                self.path_bar.suggest.items.len(),
                self.path_bar.suggest.highlighted,
            ),
        };
        if len == 0 {
            return;
        }
        let next = match (current, forward) {
            (None, true) => 0,
            (None, false) => len - 1,
            (Some(i), true) => (i + 1) % len,
            (Some(i), false) => (i + len - 1) % len,
        };
        match self.path_bar.popup.as_mut() {
            Some(p) => {
                p.highlighted = Some(next);
                p.keyboard = true;
            }
            None => self.path_bar.suggest.highlighted = Some(next),
        }
        cx.notify();
    }

    pub(super) fn path_up(&mut self, _: &PathUp, _: &mut Window, cx: &mut Context<Self>) {
        self.move_path_highlight(false, cx);
    }

    pub(super) fn path_down(&mut self, _: &PathDown, _: &mut Window, cx: &mut Context<Self>) {
        self.move_path_highlight(true, cx);
    }

    /// Nothing was typed since the keyboard came to the box (whatever it showed), or no folder
    /// matches what was typed.
    fn nothing_to_complete(&self, cx: &Context<Self>) -> bool {
        let suggest = &self.path_bar.suggest;
        (suggest.items.is_empty() && suggest.exact.is_none())
            || self.path_bar.input.read(cx).text() == self.path_bar.entry
    }

    pub(super) fn path_accept(
        &mut self,
        _: &PathAccept,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.path_bar.popup.as_ref().and_then(|p| p.highlighted) {
            Some(ix) => self.popup_go(ix, window, cx),
            // Nothing typed, or nothing to complete: Tab is the window's, and moves on to the
            // next stop.
            None if self.path_bar.popup.is_none() && self.nothing_to_complete(cx) => {
                cx.emit(ExplorerEvent::StepStop(true));
            }
            None if self.path_bar.popup.is_none() => self.complete_suggestion(cx),
            None => {}
        }
    }

    pub(super) fn path_close(
        &mut self,
        _: &PathClose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_path_popup(window, cx);
    }

    // ───────────────────────── Rendering ─────────────────────────

    /// The folder's breadcrumbs, a renamed drive or network place under its name.
    fn display_crumbs(&self) -> Vec<(String, PathBuf)> {
        let mut crumbs = self
            .display_path()
            .map_or_default(arke_core::path::breadcrumbs);
        for (label, path) in &mut crumbs {
            if let Some(name) = self.place_name(path) {
                *label = name;
            }
        }
        crumbs
    }

    /// The drawn width of each breadcrumb (with its leading ›), and of the "…" piece.
    fn crumb_widths(crumbs: &[(String, PathBuf)], window: &Window) -> (Vec<Pixels>, Pixels) {
        // Laid out rounded up to whole pixels, as every text is.
        let text_w = |text: &str, size: Pixels, weight: gpui::FontWeight| {
            super::top_bar::text_width(text, size, weight, window).ceil()
        };
        let pad = theme::s_6() * 2.;
        let last = crumbs.len().saturating_sub(1);
        let widths = crumbs
            .iter()
            .enumerate()
            .map(|(i, (label, _))| {
                // Same sizes as `crumb_piece`: the current folder is larger and semibold.
                let (size, weight) = if i == last {
                    (theme::fs_15(), theme::FW_STRONG)
                } else {
                    (theme::fs_14(), gpui::FontWeight::NORMAL)
                };
                let chevron = if i > 0 { theme::s_20() } else { px(0.) };
                chevron + text_w(label, size, weight) + pad
            })
            .collect();
        let more = theme::s_20() + text_w("…", theme::fs_14(), gpui::FontWeight::NORMAL) + pad;
        (widths, more)
    }

    /// The tag after the breadcrumbs, and whether it is a filter's. While search results show in
    /// place of the folder it says so (#562), with the place searched. A filtered pane beside the
    /// active one says its query: the search box shows the active pane's, and this keeps a
    /// filtered pane standing out at a glance (#216); a click brings it back to the box.
    fn path_tag(&self) -> Option<(String, bool)> {
        if let Some(place) = self.search_place() {
            return Some((t!("search.results_in", place = place).into_owned(), false));
        }
        let filtered = self.pane.split && !self.pane.active && !self.query.trim().is_empty();
        filtered.then(|| (self.query.clone(), true))
    }

    /// The room [`Self::path_tag`] takes after the breadcrumbs (none without a tag).
    fn search_tag_width(&self, window: &Window) -> Pixels {
        self.path_tag().map_or(Pixels::ZERO, |(label, filter)| {
            let text = super::top_bar::text_width(
                &label,
                theme::fs_12(),
                gpui::FontWeight::NORMAL,
                window,
            )
            .ceil()
            .min(tag_text_max());
            let clear = if filter {
                theme::s_16() + theme::s_2()
            } else {
                Pixels::ZERO
            };
            theme::s_4() + theme::s_6() * 2. + theme::icon_sm() + theme::s_4() + text + clear
        })
    }

    /// The path bar's room outside its breadcrumbs: the bar's line and padding, the leading and
    /// trailing › and the blank area for clicking to edit, and with the search in the path box
    /// (tabs in the title bar) its magnifier.
    fn path_chrome(&self) -> Pixels {
        let magnifier = if self.display.search_in_path {
            theme::h_ctl_xs()
        } else {
            Pixels::ZERO
        };
        // The two ›, and the button of the recent locations.
        px(2.) + theme::s_4() * 2. + theme::s_20() * 3. + path_blank_min() + magnifier
    }

    /// Segments to draw (index, name and path; None is the collapsed "…"), total count, the
    /// collapsed segments, and the least blank end after them.
    ///
    /// The whole path shows whenever it fits the bar; only when it doesn't do levels collapse
    /// into "…", from the middle outwards (see [`super::layout::collapse_crumbs`]), keeping the
    /// drive and the current folder. The bar's width doesn't depend on the path (#528).
    #[expect(
        clippy::type_complexity,
        reason = "crumbs with their collapsed levels, taken apart right at the call"
    )]
    fn shown_crumbs(
        &self,
        compact: bool,
        window: &Window,
    ) -> (
        Vec<(usize, Option<(String, PathBuf)>)>,
        usize,
        Vec<(String, PathBuf)>,
        Pixels,
    ) {
        let crumbs = self.display_crumbs();
        let total = crumbs.len();
        // Too narrow even for "… › current folder" (a split pane in a small window): just the
        // current folder. Up still goes up.
        let slot = self.path_bar.room();
        if compact && total > 1 && slot > px(0.) && slot < theme::scaled_px(140.) {
            let hidden = crumbs[..total - 1].to_vec();
            let current = crumbs.into_iter().last();
            return (
                vec![(total - 1, current)],
                total,
                hidden,
                path_blank_tight(),
            );
        }
        let (hide, tight) = self.crumbs_to_hide(&crumbs, compact, window);
        let blank = if tight {
            path_blank_tight()
        } else {
            path_blank_min()
        };
        let Some(hide) = hide else {
            let shown = crumbs
                .into_iter()
                .enumerate()
                .map(|(i, c)| (i, Some(c)))
                .collect();
            return (shown, total, Vec::new(), blank);
        };
        let hidden = crumbs[hide.clone()].to_vec();
        let mut shown = Vec::with_capacity(total - hidden.len() + 1);
        for (i, crumb) in crumbs.into_iter().enumerate() {
            if i == hide.start {
                shown.push((i, None));
            }
            if !hide.contains(&i) {
                shown.push((i, Some(crumb)));
            }
        }
        (shown, total, hidden, blank)
    }

    /// Levels to collapse so the breadcrumbs fit the path bar as laid out on the last frame
    /// (`None`: everything fits, or the bar hasn't been measured yet), and whether the blank end
    /// gives them its room. `compact`: the bar is shrunk for the search box, so only the current
    /// folder shows.
    fn crumbs_to_hide(
        &self,
        crumbs: &[(String, PathBuf)],
        compact: bool,
        window: &Window,
    ) -> (Option<std::ops::Range<usize>>, bool) {
        let slot = self.path_bar.room();
        if slot <= px(0.) {
            return (None, compact);
        }
        // Shrunk for the search box: just "… › current folder".
        if compact {
            return ((crumbs.len() > 1).then(|| 0..crumbs.len() - 1), true);
        }
        // The slot is the bar's share of the pane row and what the rest left over, the same in
        // every folder (`Explorer::row_layout`, #528): the levels fold to fit it. Search results
        // shown here take the room of their tag too (#562).
        let avail = slot - self.path_chrome() - self.search_tag_width(window);
        let (widths, more) = Self::crumb_widths(crumbs, window);
        super::layout::fit_crumbs(&widths, avail, more, path_blank_min() - path_blank_tight())
    }

    /// The path bar's slot in the pane row: the bar fills it. `compact`: the slot is narrow, so it
    /// shows only the current folder. `search`: tabs in the title bar, the slot shows the search
    /// box instead, at the same width (`explorer/top_bar.rs`), so nothing in the row moves.
    pub(super) fn render_path_slot(
        &mut self,
        compact: bool,
        search: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let content = if search {
            let state = self.search_box_state(window, cx);
            let width = self.path_bar.slot.get();
            self.sync_search_placeholder(width, window, cx);
            self.render_filter_box(state, width, true, window, cx)
                .into_any_element()
        } else {
            self.render_path_bar(compact, window, cx)
        };
        let slot = Rc::clone(&self.path_bar.slot);
        // The breadcrumbs collapse based on this width: when it changes, draw once more with the
        // new value (the slot's width doesn't depend on its content, so this settles at once).
        // On the next frame: a refresh while drawing is dropped, which left the row a resize
        // step behind (#528).
        let capture = canvas(
            move |b, window, _| {
                if slot.replace(b.size.width) != b.size.width {
                    crate::redraw::after_this_frame(window);
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full();
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .child(capture)
            .child(content)
            .into_any_element()
    }

    /// The › before the first segment: Home, Documents, the drives and network shares (#354).
    fn roots_chevron(open: bool, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        chevron("crumb-roots", open, t!("a11y.roots"))
            .debug_selector(|| "crumb-roots".to_owned())
            .a11y_on_expand(crumb_roots(cx.entity().downgrade()))
            .on_click(cx.listener(|this, e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                let root = this.current_root();
                if this.reopens_dismissed(Menu::Roots, root.as_deref(), e) {
                    return;
                }
                this.show_roots(e.position().x, e.is_keyboard(), window, cx);
            }))
    }

    /// The › after the last segment: the subfolders of the folder shown.
    fn tail_chevron(dir: PathBuf, open: bool, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        chevron_button("crumb-tail", open, Some(&dir))
            .a11y_on_expand(crumb_folders(
                cx.entity().downgrade(),
                Some(dir.clone()),
                None,
            ))
            .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                if this.reopens_dismissed(Menu::Tail, None, e) {
                    return;
                }
                this.show_folders(
                    dir.clone(),
                    None,
                    e.position().x,
                    e.is_keyboard(),
                    window,
                    cx,
                );
            }))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the path bar's parts in order, with its search mode"
    )]
    fn render_path_bar(
        &mut self,
        compact: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bounds = Rc::clone(&self.path_bar.bounds);
        // Menus and autocomplete line up with the bar: draw once more when it moves or resizes.
        let capture = canvas(
            move |b, window, _| {
                if bounds.replace(b) != b {
                    crate::redraw::after_this_frame(window);
                }
            },
            |_, (), _, _| {},
        )
        // Pinned to the corner: without insets it starts inside the bar's padding, and the
        // suggestions under the bar sat that far right of it.
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        // Always a field, as the search box is (#646): one box with the same fill, set apart from
        // the buttons around it. Its line is there in every state, clear at rest, so nothing
        // moves when it shows.
        let (fill, line) = path_field(self.path_bar.editing);
        let bar = div()
            .id("path-bar")
            .debug_selector(|| "path-bar".to_owned())
            .a11y(gpui::Role::Toolbar, t!("a11y.address"))
            .relative()
            .flex_1()
            .min_w_0()
            .h(theme::h_ctl())
            .flex()
            .items_center()
            .px(theme::s_4())
            .rounded(theme::r_8())
            .border_1()
            .bg(fill)
            .border_color(line)
            .child(capture);
        if self.path_bar.editing {
            return bar
                .key_context("PathBar")
                .on_action(cx.listener(Self::path_up))
                .on_action(cx.listener(Self::path_down))
                .on_action(cx.listener(Self::path_accept))
                .on_action(cx.listener(Self::path_recent))
                // A press anywhere else ends editing, as clicking the list does, even on parts that
                // don't take focus (header rows, the sidebar, the title row). Not while the input's
                // own edit menu is open: that press is for the menu.
                .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    if this.path_bar.editing && !this.path_bar.input.read(cx).menu_open() {
                        this.stop_edit_path(window, cx);
                    }
                }))
                .px(theme::s_8())
                .child(div().flex_1().min_w_0().child(self.path_bar.input.clone()))
                .child(Self::recent_button(false, cx))
                .into_any_element();
        }
        // On Home (#479) the bar reads "Home": no folder, so no levels, no trailing › and no
        // tag; the leading › still lists the drives and places to jump to. So it does for the
        // shelf's list, which has a search box as a folder does.
        let on_home = self.path_bar.on_home();
        let no_folder = on_home || self.shows_shelf();
        let (crumbs, blank) = if on_home {
            let home = lone_crumb("crumb-home", t!("home.title").into_owned());
            (vec![home], path_blank_min())
        } else if no_folder {
            let crumb = lone_crumb("crumb-shelf", t!("shelf.title").into_owned());
            (vec![crumb], path_blank_min())
        } else {
            self.crumb_elements(compact, window, cx)
        };
        let current_dir = self
            .display_path()
            .filter(|_| !on_home)
            .map(Path::to_path_buf);
        let open_menu = self.path_bar.popup.as_ref().map(|p| p.menu);
        // Leading ›: Home, Documents, the drives and network shares (left out while the bar is
        // shrunk).
        let lead = ((no_folder || current_dir.is_some()) && !compact)
            .then(|| Self::roots_chevron(open_menu == Some(Menu::Roots), cx));
        // Search results shown in place of the folder: a tag saying so takes the place of the
        // trailing › (#562), as File Explorer's address bar ends in "Search results in …".
        let search_tag = self
            .path_tag()
            .filter(|_| !on_home)
            .map(|(label, filter)| path_tag_element(label, filter, cx));
        // Trailing ›: subfolders of the current folder (left out while the bar is shrunk).
        let tail_open = open_menu == Some(Menu::Tail);
        let tail = current_dir
            .filter(|_| !compact && search_tag.is_none())
            .map(|dir| Self::tail_chevron(dir, tail_open, cx));
        // Tabs in the title bar: the magnifier at the bar's end turns it into the search box.
        let magnifier =
            (self.display.search_in_path && !on_home).then(|| Self::path_search_magnifier(cx));
        // The bar fills its slot. Pointed at, its hairline shows, as a text box's at rest; the
        // crumbs light up inside it.
        bar.cursor_text()
            .hover(|s| s.border_color(theme::line()))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.start_edit_path(window, cx);
            }))
            // Right click: copy address, copy path, edit address, clear history. Not on Home or
            // the shelf's list, which have no address to copy (and the menu is drawn with the
            // pane's list, which Home covers).
            .when(!no_folder, |bar| {
                bar.on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(|this, e: &gpui::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_path_menu(e.position, window, cx);
                    }),
                )
            })
            .children(lead)
            .child(div().flex().items_center().min_w_0().children(crumbs))
            .children(search_tag)
            .children(tail)
            // The blank end: a click edits the path. Tooltip only here, so it doesn't cover the
            // menus from segments and ›.
            .child(
                div()
                    .id("path-blank")
                    .debug_selector(|| "path-blank".to_owned())
                    .a11y_button(crate::commands::with_key(
                        t!("path.edit_tip"),
                        "focus_path_bar",
                        cx,
                    ))
                    // The bar's own press handling starts the edit; a screen reader's Enter
                    // comes here.
                    .a11y_on_click(edit_path(cx.entity().downgrade()))
                    .flex_1()
                    .min_w(if compact { path_blank_tight() } else { blank })
                    .h_full()
                    .tooltip(|window, cx| {
                        let tip =
                            crate::commands::with_key(t!("path.edit_tip"), "focus_path_bar", cx);
                        crate::workspace::Tooltip::view(tip, window, cx)
                    }),
            )
            .when(!compact, |bar| {
                bar.child(Self::recent_button(open_menu == Some(Menu::Recent), cx))
            })
            .children(magnifier)
            .into_any_element()
    }

    /// The button at the bar's end: the recent locations (Alt+Down, F4), its arrow turned down
    /// while the list is open.
    fn recent_button(open: bool, cx: &mut Context<Self>) -> AnyElement {
        crate::components::IconButton::new("path-recent", Icon::ChevronRight, t!("path.history"))
            .size(crate::components::IconButtonSize::Small)
            .icon_color(theme::text_subtle())
            .selected(open)
            .expanded(open)
            .turn(std::f32::consts::FRAC_PI_2)
            .into_div()
            .debug_selector(|| "path-recent".to_owned())
            .aria_keyshortcuts("Alt+Down")
            .a11y_on_expand(crumb_recent(cx.entity().downgrade()))
            .on_click(cx.listener(|this, e: &ClickEvent, window, cx| {
                // Not a click on the bar, which would start editing the path.
                cx.stop_propagation();
                if this.reopens_dismissed(Menu::Recent, None, e) {
                    return;
                }
                this.show_recent(e.position().x, e.is_keyboard(), window, cx);
            }))
            .into_any_element()
    }

    /// Path segments, each preceded by ›, and the least blank end after them.
    fn crumb_elements(
        &self,
        compact: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> (Vec<AnyElement>, Pixels) {
        let (shown, total, hidden, blank) = self.shown_crumbs(compact, window);
        let last = total.saturating_sub(1);
        let popup_parent = self
            .path_bar
            .popup
            .as_ref()
            .filter(|p| p.menu == Menu::Levels)
            .and_then(|p| p.current.clone());
        let elements = shown
            .into_iter()
            .enumerate()
            .map(|(pos, (i, crumb))| {
                let is_last = i == last;
                // The › before a segment lists the folders of the level to its left, with this one
                // highlighted.
                let here = crumb
                    .as_ref()
                    .map(|(_, p)| p.clone())
                    .or_else(|| hidden.first().map(|(_, p)| p.clone()));
                // Not before the first piece shown (the root, "…", or the current folder alone).
                let chevron = (pos > 0).then(|| {
                    let open = here.is_some() && popup_parent == here;
                    chevron_button(
                        ("crumb-sep", i),
                        open,
                        here.as_deref().and_then(folder_of).as_deref(),
                    )
                    .a11y_on_expand(crumb_folders(cx.entity().downgrade(), None, here.clone()))
                    .on_click(cx.listener({
                        let here = here.clone();
                        move |this, e: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            if let Some(here) = here.clone()
                                && !this.reopens_dismissed(Menu::Levels, Some(&here), e)
                                && let Some(parent) = folder_of(&here)
                            {
                                this.show_folders(
                                    parent,
                                    Some(here),
                                    e.position().x,
                                    e.is_keyboard(),
                                    window,
                                    cx,
                                );
                            }
                        }
                    }))
                });
                // Every level can shrink, so a name too long for the bar truncates instead of
                // running over what's next to it; the current folder gives way last. The "…"
                // never shrinks: squeezed, it would leave a stray ›. Nor does the drive (the
                // first level), which stays only while it fits whole (`collapse_crumbs`): the
                // levels are decided from the bar's width on the frame before, so while the bar
                // narrows (a resize, the preview pane sliding in) they come out a few pixels
                // over, and the drive's short name, squeezed by them, blinked out (#538).
                let shrink = match crumb {
                    None => 0.,
                    Some(_) if is_last => 1.,
                    Some(_) if i == 0 => 0.,
                    Some(_) => CRUMBS_GIVE_WAY,
                };
                let piece = match crumb {
                    // Collapsed levels: list them for direct jumps.
                    None => more_piece(i, hidden.clone(), cx),
                    Some((label, target)) => crumb_piece(i, label, target, is_last, cx),
                };
                div()
                    .debug_selector(move || format!("crumb-{i}"))
                    .flex()
                    .items_center()
                    .min_w_0()
                    .flex_shrink(shrink)
                    .children(chevron)
                    .child(piece)
                    .into_any_element()
            })
            .collect();
        (elements, blank)
    }

    /// Overlays below the path bar: the › folder menu or autocomplete while typing.
    pub(super) fn render_path_overlays(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if let Some(popup) = &self.path_bar.popup {
            if popup.drag {
                if !cx.has_active_drag() {
                    // Dropped or cancelled.
                    self.close_path_popup(window, cx);
                    return None;
                }
                return self.render_drag_levels(cx);
            }
            return self.render_path_popup(window, cx);
        }
        if self.path_bar.editing && !self.path_bar.suggest.items.is_empty() {
            return Some(self.render_suggestions(cx));
        }
        None
    }

    /// The › folder menu is drawn in a window of its own (`popup.rs`); what stays here is its
    /// keys and focus, and closing it on a press anywhere in the window.
    fn render_path_popup(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let popup = self.path_bar.popup.as_mut()?;
        let control = crate::popup::rect_to_screen(window, popup.control);
        // The recent locations hang from the bar's end: their right edge lines up with the button.
        let align_right = popup.menu == Menu::Recent;
        popup.popup.ensure(
            || crate::popup::Anchor::Below {
                control,
                align_right,
            },
            |this: &mut Self| this.path_bar.popup.as_mut().map(|p| &mut p.popup),
            Self::path_popup_panel,
            Self::close_path_popup,
            window,
            cx,
        );
        Some(
            div()
                .absolute()
                .size_0()
                .key_context("PathPopup")
                .track_focus(&popup.focus)
                .on_action(cx.listener(Self::path_up))
                .on_action(cx.listener(Self::path_down))
                .on_action(cx.listener(Self::path_accept))
                .on_action(cx.listener(Self::path_close))
                .on_mouse_down_out(cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    this.path_bar.popup_dismissed =
                        this.path_bar.popup.as_ref().map(|p| Dismissed {
                            menu: p.menu,
                            current: p.current.clone(),
                            at: e.position,
                        });
                    this.close_path_popup(window, cx);
                }))
                .into_any_element(),
        )
    }

    /// The "…" menu opened by a drag, drawn in the pane and not in a popup window: during a drag
    /// the main window holds the mouse capture, so a popup window would never hear the pointer
    /// over its rows or the drop. Each level is a drop target like a breadcrumb.
    fn render_drag_levels(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let popup = self.path_bar.popup.as_ref()?;
        let bar = self.path_bar.bounds.get();
        let target = cx.entity();
        let rows = popup
            .items
            .as_deref()?
            .iter()
            .enumerate()
            .filter_map(|(ix, item)| {
                let dest = item.path()?.to_path_buf();
                let glyph = item
                    .icon
                    .unwrap_or_else(|| crate::assets::folder_glyph(&dest));
                let (size, color) = (theme::icon(), theme::text_muted());
                let icon = if glyph == Icon::Folder {
                    folder_icon(&self.media, dest.as_path(), size).into_any_element()
                } else {
                    crate::assets::place_visual(&dest, glyph, size, color)
                };
                let row = MenuRow::new(("path-drop-row", ix), item.name.clone())
                    .icon_element(icon)
                    .selector(format!("path-drop-row-{ix}"))
                    .into_div();
                Some(super::columns::accept_drops(
                    row,
                    dest,
                    super::drop_policy::Role::Levels,
                    super::Look::Itself,
                    &target,
                ))
            });
        Some(
            deferred(
                anchored()
                    .position(point(popup.control.left(), bar.bottom() + theme::s_4()))
                    .snap_to_window_with_margin(theme::s_8())
                    .child(menu_panel("path-drop-panel").w(popup_w()).children(rows)),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// The › folder menu's panel, drawn in its own window.
    fn path_popup_panel(
        &mut self,
        _: Pixels,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let popup = self.path_bar.popup.as_ref()?;
        let owner = popup.popup.owner();
        let media = &self.media;
        // The popup's window is a new view each time: its icons are asked for under one that
        // stays.
        let asker = self.path_bar.input.entity_id();
        let body: AnyElement = match &popup.items {
            None => note(t!("info.loading").into_owned()),
            Some(items) if items.is_empty() => note(
                if popup.menu == Menu::Recent {
                    t!("path.no_history")
                } else {
                    t!("path.no_folders")
                }
                .into_owned(),
            ),
            Some(items) => div()
                .relative()
                .child(
                    div()
                        .id("path-popup-list")
                        .debug_selector(|| "path-popup-list".to_owned())
                        .flex()
                        .flex_col()
                        .max_h(popup_max_h())
                        .overflow_y_scroll()
                        .track_scroll(&popup.scroll)
                        .children(items.iter().enumerate().flat_map(|(ix, item)| {
                    let current =
                        popup.current.is_some() && item.path() == popup.current.as_deref();
                    let icon = match (item.icon, item.path()) {
                        (None, Some(path)) => folder_icon(media, path, theme::icon())
                            .asked_as(asker)
                            .into_any_element(),
                        (None, None) => kind_icon(FileKind::Folder, theme::icon()),
                        (Some(icon), Some(path)) => crate::assets::place_visual(
                            path,
                            icon,
                            theme::icon(),
                            theme::text_muted(),
                        ),
                        (Some(icon), None) => {
                            crate::assets::tinted(icon, theme::icon(), theme::text_muted())
                        }
                    };
                    let line = (item.group && ix > 0).then(|| {
                        div()
                            .h(px(1.))
                            .my(theme::s_4())
                            .mx(theme::s_8())
                            .bg(theme::line())
                            .into_any_element()
                    });
                    let row = MenuRow::new(("path-popup-row", ix), item.name.clone())
                        .icon_element(icon)
                        .when_some(item.detail.clone(), MenuRow::detail)
                        .when_some(item.short.clone(), MenuRow::label_element)
                        .highlighted(popup.keyboard && popup.highlighted == Some(ix))
                        .bold(current)
                        .on_click(crate::popup::listener_in(
                            owner,
                            cx,
                            move |this, _: &ClickEvent, window, cx| {
                                this.popup_go(ix, window, cx);
                            },
                        ))
                        .into_div()
                        .when(item.short.is_some(), |row| {
                            row.tooltip(crate::workspace::tooltip(item.name.clone()))
                        })
                        .into_any_element();
                    line.into_iter().chain([row])
                })),
                )
                // The same scrollbar as the sidebar's places (#427, #558), only while the list is
                // longer than the menu.
                .child(crate::scrollbar::scrollbar(
                    popup.scroll.clone(),
                    Rc::clone(&popup.scrollbar),
                ))
                .into_any_element(),
        };
        // The drives and the recent locations list wider names than a folder's.
        let wide = matches!(popup.menu, Menu::Roots | Menu::Recent);
        let panel = menu_panel("path-popup")
            .aria_label(match popup.menu {
                Menu::Roots => t!("a11y.roots"),
                Menu::Recent => t!("path.history"),
                Menu::Levels | Menu::Tail => t!("a11y.subfolders"),
            })
            .w(if wide { roots_popup_w() } else { popup_w() })
            .child(body);
        // A menu: a short fade where it is, as the context menus.
        if !crate::motion::enabled() {
            return Some(panel.into_any_element());
        }
        Some(
            panel
                .with_animation(
                    "path-popup-appear",
                    crate::motion::menu_enter(),
                    crate::motion::fade_in,
                )
                .into_any_element(),
        )
    }

    fn render_suggestions(&self, cx: &mut Context<Self>) -> AnyElement {
        let bar = self.path_bar.bounds.get();
        let rows = self
            .path_bar
            .suggest
            .items
            .iter()
            .enumerate()
            .map(|(ix, (name, path))| {
                let path = path.clone();
                folder_row(
                    ("path-suggest", ix),
                    name.clone(),
                    folder_icon(&self.media, path.as_path(), theme::icon()),
                    self.path_bar.suggest.highlighted == Some(ix),
                    false,
                )
                // Navigate on mouse down; on click the input has already lost focus and the list is
                // gone.
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.stop_edit_path(window, cx);
                        this.open_from_path_bar(path.clone(), cx);
                    }),
                )
            });
        deferred(
            anchored()
                .position(point(bar.left(), bar.bottom() + theme::s_4()))
                .snap_to_window_with_margin(theme::s_8())
                .child(
                    menu_panel("path-suggest-panel")
                        .aria_label(t!("a11y.subfolders"))
                        .w(bar.size.width.max(popup_w()))
                        .children(rows)
                        .child(note(t!("path.suggest_hint").into_owned())),
                ),
        )
        .with_priority(1)
        .into_any_element()
    }
}

/// The collapsed "…": click to list the hidden levels and jump to one.
fn more_piece(i: usize, hidden: Vec<(String, PathBuf)>, cx: &mut Context<Explorer>) -> AnyElement {
    // A drag held here lists the levels as drop targets, as the drop policy says (`spring.rs`).
    let place = DropPlace::new(DropTarget::MoreLevels, Explorer::drop_tab(cx))
        .key("crumb-more")
        .levels(hidden.clone())
        .look(Look::Not);
    let spring_bar = place.spring_bar(cx);
    div()
        .id(("crumb-more", i))
        .debug_selector(|| "crumb-more".to_owned())
        .a11y_button(t!("a11y.more_folders"))
        .relative()
        .flex_none()
        .px(theme::s_6())
        .rounded(theme::r_4())
        .cursor_pointer()
        .text_color(theme::text_subtle())
        .hover(|s| s.bg(theme::wash_strong()).text_color(theme::text()))
        .child("…")
        .drop_target(place)
        .children(spring_bar)
        .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            if this.reopens_dismissed(Menu::Levels, None, e) {
                return;
            }
            let items = hidden
                .iter()
                .map(|(name, path)| PopupItem::location(name.clone(), path.clone(), &this.places))
                .collect();
            this.open_path_popup(
                Some(items),
                None,
                Menu::Levels,
                e.position().x,
                e.is_keyboard(),
                window,
                cx,
            );
        }))
        .into_any_element()
}

/// Widest the text of the tag after the breadcrumbs gets (cut off with "…").
fn tag_text_max() -> Pixels {
    crate::theme::width_for_text(180.)
}

/// The tag after the breadcrumbs ([`Explorer::path_tag`]): the scope chip's look, so it reads as
/// the search box's. A filter's (`filter`) brings the pane back to the box when clicked, and its
/// × clears the filter.
fn path_tag_element(label: String, filter: bool, cx: &mut Context<Explorer>) -> AnyElement {
    let tag = div()
        .id(if filter {
            "path-filter-tag"
        } else {
            "path-search-tag"
        })
        .debug_selector(move || {
            if filter {
                "path-filter-tag".to_owned()
            } else {
                "path-search-tag".to_owned()
            }
        })
        .flex()
        .flex_shrink(1.)
        .min_w_0()
        .items_center()
        .gap(theme::s_4())
        .ml(theme::s_4())
        .h(theme::s_20())
        .px(theme::s_6())
        .rounded(theme::r_4())
        .bg(theme::signal_wash())
        .text_size(theme::fs_12())
        .text_color(theme::text())
        .child(
            svg()
                .path(Icon::Search.path())
                .size(theme::icon_sm())
                .flex_none()
                .text_color(theme::signal()),
        )
        .child(
            div()
                .min_w_0()
                .max_w(tag_text_max())
                .truncate()
                .child(label),
        );
    if !filter {
        return tag.into_any_element();
    }
    tag.cursor_pointer()
        .a11y_button(t!("filter.chip_tip"))
        // The press is the tag's: the bar around it would start editing the path.
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|_, _: &ClickEvent, window, cx| {
            cx.stop_propagation();
            cx.emit(ExplorerEvent::Activated);
            // After the workspace has handled the activation, which focuses the pane's list.
            cx.defer_in(window, Explorer::focus_filter_input);
        }))
        .child(
            div()
                .id("path-filter-tag-clear")
                .debug_selector(|| "path-filter-tag-clear".to_owned())
                .a11y_button(t!("a11y.clear_filter"))
                .size(theme::s_16())
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(theme::r_4())
                .hover(|s| s.bg(theme::wash_strong()))
                .child(
                    svg()
                        .path(Icon::Close.path())
                        .size(theme::icon_sm())
                        .text_color(theme::text_muted()),
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.reset_filter(cx);
                    cx.notify();
                })),
        )
        .into_any_element()
}

/// The one breadcrumb of what is no folder (Home, #479, and the shelf's list), drawn as the
/// current folder's is. It is no link: a click on it edits the path, as on the bar's blank end.
fn lone_crumb(selector: &'static str, name: String) -> AnyElement {
    div()
        .debug_selector(move || selector.to_owned())
        .flex()
        .items_center()
        .min_w_0()
        .child(
            div()
                .px(theme::s_6())
                .py(theme::s_2())
                .whitespace_nowrap()
                .min_w_0()
                .truncate()
                .text_size(theme::fs_15())
                .font_weight(theme::FW_STRONG)
                .text_color(theme::text())
                .child(name),
        )
        .into_any_element()
}

fn crumb_piece(
    i: usize,
    label: String,
    target: PathBuf,
    is_last: bool,
    cx: &mut Context<Explorer>,
) -> AnyElement {
    // Takes drops into its folder, and a drag resting on it opens it (all but the last, which is
    // open), as the drop policy says.
    let place = DropPlace::folder(
        target.as_path(),
        Role::Crumb { current: is_last },
        Explorer::drop_tab(cx),
    )
    .key(format!("crumb:{}", target.display()));
    let spring_bar = place.spring_bar(cx);
    div()
        .id(("crumb", i))
        .a11y_lazy(gpui::Role::Link, || label.clone())
        .relative()
        .px(theme::s_6())
        .py(theme::s_2())
        .rounded(theme::r_4())
        .cursor_pointer()
        .whitespace_nowrap()
        // When space runs out earlier segments truncate first; the current folder truncates last.
        .min_w_0()
        .truncate()
        .when(is_last, |d| {
            d.text_size(theme::fs_15())
                .font_weight(theme::FW_STRONG)
                .text_color(theme::text())
        })
        .when(!is_last, |d| d.text_color(theme::text_muted()))
        .hover(|s| s.bg(theme::wash_strong()).text_color(theme::text()))
        .drop_target(place)
        .child(label)
        .children(spring_bar)
        // The folder's own menu, not the bar's (copy address, edit, ...) (#257).
        .on_mouse_down(
            gpui::MouseButton::Right,
            cx.listener({
                let target = target.clone();
                move |_, e: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(super::ExplorerEvent::FolderMenu {
                        path: target.clone(),
                        position: e.position,
                    });
                }
            }),
        )
        .on_click(cx.listener({
            let target = target.clone();
            move |this, e: &ClickEvent, _, cx| {
                cx.stop_propagation();
                // Ctrl: a new tab (in front with Shift too), as a link in a browser (#291).
                if e.modifiers().control {
                    cx.emit(super::ExplorerEvent::OpenInNewTab {
                        path: target.clone(),
                        activate: e.modifiers().shift,
                    });
                } else {
                    this.navigate(target.clone(), NavKind::New, cx);
                }
            }
        }))
        .on_mouse_down(
            gpui::MouseButton::Middle,
            cx.listener(move |_, e: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                cx.emit(super::ExplorerEvent::OpenInNewTab {
                    path: target.clone(),
                    activate: e.modifiers.control,
                });
            }),
        )
        .into_any_element()
}

/// What a screen reader's Enter does on the bar's blank end: edit the path, like Ctrl+L.
fn edit_path(view: gpui::WeakEntity<super::Explorer>) -> impl Fn(&mut Window, &mut App) + 'static {
    move |window, cx| {
        let _ = view.update(cx, |this, cx| {
            this.focus_path_bar(&crate::explorer::FocusPathBar, window, cx);
        });
    }
}

/// What a screen reader's expand and collapse do on a ›: list the folders in `dir` (the trailing
/// ›), or next to `here` (the › before it), or close the list.
fn crumb_folders(
    view: gpui::WeakEntity<super::Explorer>,
    dir: Option<PathBuf>,
    here: Option<PathBuf>,
) -> impl Fn(bool, &mut Window, &mut App) + 'static {
    move |want, window, cx| {
        let _ = view.update(cx, |this, cx| {
            if !want {
                this.close_path_popup(window, cx);
            } else if let Some(dir) = dir.clone() {
                this.show_folders(dir, None, px(0.), true, window, cx);
            } else if let Some(here) = here.clone()
                && let Some(parent) = folder_of(&here)
            {
                this.show_folders(parent, Some(here), px(0.), true, window, cx);
            }
        });
    }
}

/// What a screen reader's expand and collapse do on the leading ›: list the drives and places,
/// or close the list.
fn crumb_roots(
    view: gpui::WeakEntity<super::Explorer>,
) -> impl Fn(bool, &mut Window, &mut App) + 'static {
    move |want, window, cx| {
        let _ = view.update(cx, |this, cx| {
            if want {
                this.show_roots(px(0.), true, window, cx);
            } else {
                this.close_path_popup(window, cx);
            }
        });
    }
}

/// What a screen reader's expand and collapse do on the button of the recent locations: list
/// them, or close the list.
fn crumb_recent(
    view: gpui::WeakEntity<super::Explorer>,
) -> impl Fn(bool, &mut Window, &mut App) + 'static {
    move |want, window, cx| {
        let _ = view.update(cx, |this, cx| {
            if want {
                let at = this.path_bar.bounds.get().right() - theme::s_16();
                this.show_recent(at, true, window, cx);
            } else {
                this.close_path_popup(window, cx);
            }
        });
    }
}

/// The › between segments: clickable (lists folders) and rotates to ⌄ while open.
fn chevron_button(
    id: impl Into<gpui::ElementId>,
    open: bool,
    of: Option<&Path>,
) -> gpui::Stateful<gpui::Div> {
    // Every › reads differently: "Subfolders of Users" (#322).
    // A drive root has no name of its own: "C:".
    let name = of.map(|p| shown_name(p).trim_end_matches('\\').to_owned());
    let label = if let Some(name) = name {
        t!("a11y.subfolders_of", name = name)
    } else {
        t!("a11y.subfolders")
    };
    chevron(id, open, label)
}

/// A › of the path bar: rotates to ⌄ while its menu is open.
fn chevron(
    id: impl Into<gpui::ElementId>,
    open: bool,
    label: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    // A small icon button that stays pressed while its menu is open, its › turned down.
    crate::components::IconButton::new(id, Icon::ChevronRight, label)
        .size(crate::components::IconButtonSize::Small)
        .icon_color(theme::text_subtle())
        .selected(open)
        .expanded(open)
        .turn(if open {
            std::f32::consts::FRAC_PI_2
        } else {
            0.
        })
        .into_div()
}

fn menu_panel(id: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .role(gpui::Role::Menu)
        .occlude()
        .flex()
        .flex_col()
        .py(theme::s_4())
        .rounded(theme::r_12())
        .bg(theme::overlay())
        .shadow(theme::elev_menu())
        .ui_font()
        .text_size(theme::fs_14())
        .text_color(theme::text())
}

fn folder_row(
    id: impl Into<gpui::ElementId>,
    name: String,
    icon: impl IntoElement,
    highlighted: bool,
    current: bool,
) -> gpui::Stateful<gpui::Div> {
    MenuRow::new(id, name)
        .icon_element(icon)
        .highlighted(highlighted)
        .bold(current)
        .into_div()
        // The keys stay in the path bar (or with what opened the menu), which isn't around the
        // menu: a screen reader reads the row the arrows are on (#795).
        .when(highlighted, gpui::StatefulInteractiveElement::a11y_focus_override)
}

/// The row of `current` in `items`, if it is there.
fn current_row(items: &[PopupItem], current: Option<&Path>) -> Option<usize> {
    let current = current?;
    items.iter().position(|item| item.path() == Some(current))
}

fn note(text: String) -> AnyElement {
    div()
        .px(theme::s_12())
        .py(theme::s_6())
        .text_size(theme::fs_12())
        .text_color(theme::text_subtle())
        .child(text)
        .into_any_element()
}

#[cfg(test)]
impl Explorer {
    /// Tests: the open › menu's place on the screen, its keyboard row and whether that is lit.
    pub(crate) fn path_popup_for_test(
        &self,
    ) -> Option<(Option<crate::popup::ScreenRect>, Option<usize>, bool)> {
        let popup = self.path_bar.popup.as_ref()?;
        Some((popup.popup.placed(), popup.highlighted, popup.keyboard))
    }

    /// Tests: how far the open › menu's list is scrolled down, and how far it can be.
    pub(crate) fn path_popup_scroll_for_test(&self) -> Option<(Pixels, Pixels)> {
        let popup = self.path_bar.popup.as_ref()?;
        Some((-popup.scroll.offset().y, popup.scroll.max_offset().y))
    }

    /// Tests: the open › menu's rows as (name, detail, in bold).
    pub(crate) fn path_popup_rows_for_test(&self) -> Option<Vec<(String, Option<String>, bool)>> {
        let popup = self.path_bar.popup.as_ref()?;
        let current = popup.current.as_deref();
        Some(
            popup
                .items
                .as_ref()?
                .iter()
                .map(|item| {
                    let bold = current.is_some() && item.path() == current;
                    (item.name.clone(), item.detail.clone(), bold)
                })
                .collect(),
        )
    }

    /// Tests: where the path bar was drawn.
    pub(crate) fn path_bar_bounds_for_test(&self) -> Bounds<Pixels> {
        self.path_bar.bounds.get()
    }

    /// Tests: the fill and line the path bar draws now (resting or being edited).
    pub(crate) fn path_field_for_test(&self) -> (gpui::Rgba, gpui::Rgba) {
        path_field(self.path_bar.editing)
    }

    /// Tests: current autocomplete entries.
    pub(crate) fn suggestion_names(&self) -> Vec<String> {
        self.path_bar
            .suggest
            .items
            .iter()
            .map(|(n, _)| n.clone())
            .collect()
    }

    /// Tests: the folder the autocomplete entries were last read from.
    pub(crate) fn suggestions_from(&self) -> Option<&Path> {
        self.path_bar
            .suggest
            .listed
            .as_ref()
            .map(|(dir, _)| dir.as_path())
    }

    /// Tests: the search box's input.
    pub(crate) fn filter_input_for_test(&self) -> gpui::Entity<crate::text_input::TextInput> {
        self.filter_input.clone()
    }

    /// Tests: path input text.
    #[cfg(test)]
    pub(crate) fn path_input_for_test(&self) -> gpui::Entity<crate::text_input::TextInput> {
        self.path_bar.input.clone()
    }

    pub(crate) fn path_text(&self, cx: &App) -> String {
        self.path_bar.input.read(cx).text().to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows folder names ignore case")]
    fn the_recent_list_shows_each_place_once_and_at_most_twenty() {
        let paths = |list: &[&str]| list.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(
            recent_locations(&paths(&[r"C:\a", r"c:\A\", r"C:\b", r"C:\a"])),
            paths(&[r"C:\a", r"C:\b"])
        );
        let many: Vec<PathBuf> = (0..50)
            .map(|n| PathBuf::from(format!(r"D:\f{n}")))
            .collect();
        let shown = recent_locations(&many);
        assert_eq!(shown.len(), RECENT_SHOWN);
        assert_eq!(shown[0], many[0], "newest first, as kept");
        assert!(recent_locations(&[]).is_empty());
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows drive letters")]
    fn splits_typed_paths() {
        let base = Path::new(r"C:\home");
        assert_eq!(
            split_input(base, r"C:\Users\al"),
            Some((PathBuf::from(r"C:\Users\"), "al".to_owned()))
        );
        assert_eq!(
            split_input(base, "D:"),
            Some((PathBuf::from(r"D:\"), String::new()))
        );
        assert_eq!(
            split_input(base, "docs"),
            Some((PathBuf::from(r"C:\home"), "docs".to_owned()))
        );
        assert_eq!(split_input(base, "  "), None);
        // An address that names no server yet has nothing to list.
        for start in ["https://", "mtp://", "sftp:///"] {
            assert_eq!(split_input(base, start), None, "{start}");
        }
    }

    #[test]
    fn prefix_matches_come_first() {
        let names = ["Downloads", "Documents", "My Docs", "docs"].map(|n| (n, false));
        assert_eq!(
            matching(names, "do"),
            ["Downloads", "Documents", "docs", "My Docs"]
        );
        // Exact matches are skipped (already typed).
        assert_eq!(matching(names, "docs"), ["My Docs"]);
        assert_eq!(matching(names, "").len(), 4);
    }

    #[test]
    fn hidden_folders_need_a_typed_hidden_prefix() {
        // (name, hidden under the list's current rules)
        let names = [
            ("$Recycle.Bin", true),
            ("$WinREAgent", true),
            ("$Visible", false),
            (".git", true),
            ("ProgramData", true),
            ("Program Files", false),
            ("Windows", false),
        ];
        // Nothing typed or an ordinary prefix: hidden folders stay out, as in the list.
        assert_eq!(
            matching(names, ""),
            ["$Visible", "Program Files", "Windows"]
        );
        assert_eq!(matching(names, "pro"), ["Program Files"]);
        // A substring match never reveals a hidden folder.
        assert!(matching(names, "data").is_empty());
        // Typing the start of a hidden name that begins with $ or . completes it.
        assert_eq!(matching(names, "$win"), ["$WinREAgent"]);
        assert_eq!(
            matching(names, "$"),
            ["$Recycle.Bin", "$WinREAgent", "$Visible"]
        );
        assert_eq!(matching(names, ".g"), [".git"]);
    }

    #[test]
    fn hidden_rules_follow_the_list() {
        use arke_core::entry::EntryKind;
        // Hidden, and Hidden + System (protected), as Windows reports them.
        let hidden = Entry::new("ProgramData", EntryKind::Dir, 0, None, 0x2);
        let protected = Entry::new("System Volume Information", EntryKind::Dir, 0, None, 0x6);
        let plain = Entry::new("Users", EntryKind::Dir, 0, None, 0);
        let names = |show_hidden: bool, show_protected: bool| {
            let flags: Vec<(&str, bool)> = [&hidden, &protected, &plain]
                .iter()
                .map(|e| {
                    (
                        &*e.name,
                        e.concealed_with(show_hidden, true, show_protected),
                    )
                })
                .collect();
            matching(flags, "")
        };
        assert_eq!(names(false, false), ["Users"]);
        // "Show hidden items" alone still keeps protected system folders out.
        assert_eq!(names(true, false), ["ProgramData", "Users"]);
        assert_eq!(
            names(true, true),
            ["ProgramData", "System Volume Information", "Users"]
        );
    }

    #[test]
    fn a_long_location_keeps_its_drive_and_its_last_folders() {
        // Fits: as it is.
        assert_eq!(elide_path(r"D:\Projects\Reports", 30), None);
        // The folders that tell the rows apart are the last ones.
        assert_eq!(
            elide_path(r"D:\Projects\Reports\2026\Quarterly\Final", 30).as_deref(),
            Some(r"D:\…\2026\Quarterly\Final")
        );
        assert_eq!(
            elide_path("/home/user/projects/arke/crates/app", 20).as_deref(),
            Some("/home/…/crates/app")
        );
        // A network share keeps its server name.
        assert_eq!(
            elide_path(r"\\server\share\a\b\c\d\e\f", 20).as_deref(),
            Some(r"\\server\…\b\c\d\e\f")
        );
    }

    #[test]
    fn the_last_folder_stays_readable_even_when_it_is_long() {
        let long = "x".repeat(60);
        let text = format!(r"D:\a\b\{long}");
        let short = elide_path(&text, 30).expect("too long for 30 columns");
        assert!(short.starts_with(r"D:\…\"), "{short}");
        assert!(short.ends_with(&long[long.len() - 8..]), "{short}");
        assert!(columns(&short) <= 30, "{short}");
        // Two parts only: nothing between to leave out, the text is cut in the middle.
        let short = elide_path(r"C:\a-folder-with-a-long-name", 12).expect("too long");
        assert!(short.contains('…') && columns(&short) <= 12, "{short}");
    }

    #[test]
    fn wide_characters_count_twice() {
        assert_eq!(columns("資料夾"), 6);
        assert_eq!(columns("abc"), 3);
        // 35 columns still fit in 36; 44 don't.
        let fits = format!(r"D:\{}", "資".repeat(16));
        assert_eq!(elide_path(&fits, 36), None);
        let more = format!(r"D:\{}\{}", "資".repeat(10), "料".repeat(10));
        let short = elide_path(&more, 36).expect("too long for 36 columns");
        assert!(short.starts_with(r"D:\…\"), "{short}");
    }
}
