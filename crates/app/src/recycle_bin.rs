// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Recycle Bin (Arke's own page, opened from the sidebar in place of the pane).
//!
//! Lists the recycle bins of all drives: name, original location, deletion date, size. Restore or
//! permanently delete the selection, restore all, or empty. Permanent delete always asks first
//! (Arke's own dialog) and then runs as Arke's own operation, with no Windows dialogs: progress and
//! Cancel in a toast, listed in the operation center, items that fail named in an error toast while
//! the rest go. Name conflicts on restore are left to Windows. Listing, restore and delete run in
//! the background.
//!
//! A big bin (tens of thousands of items) is listed a batch at a time (#660): the first items show
//! as soon as they are read, and the rest are sorted in as they come, a few times a second. Only
//! Restore all and Empty wait for the whole list, since they act on all of it. A listing that
//! fails or dies ends the loading with what went wrong, never leaving "Loading" up.
//!
//! Items can also be moved out of the bin as File Explorer does (#739): dragged to a folder (the
//! sidebar, a tab, the desktop: a drag that leaves the window goes on in Windows with the shell's
//! own items, offered as a move only), or cut (Ctrl+X) and pasted into a folder, which restores
//! them there instead of where they were deleted from. There is no copy. The rows show the
//! thumbnails and icons of the `$R` files, asked of the shared media cache (#372).
//!
//! The search box in the page's title row filters the list by name and by original location
//! (#559), through the interface every page's box goes through (`page_filter.rs`). Restore all and
//! Empty still act on the whole bin, as their confirmations say.
//!
//! The bin shows Details or Icons at any icon size (#1042), from a folder's view switcher at the
//! end of its command bar, a folder's keys (Ctrl+Shift+6, 1 to 4) and Ctrl+wheel; the choice is
//! kept with the folders' views. The Icons view lays its tiles out as a folder's grid and takes the
//! same keys, rectangle and menu as the rows. It has no column headers: the Sort button beside the
//! view switcher sorts it, as in a folder (`recycle_bin/sort.rs`).

use std::borrow::Cow;
use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use gpui::{
    AnimationExt, AnyElement, App, Bounds, ClickEvent, Context, DispatchPhase, Entity,
    EventEmitter, FocusHandle, Focusable, KeyBinding, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels, Point, ScrollEvent, ScrollStrategy,
    SharedString, Subscription, TouchPhase, UniformListScrollHandle, WeakEntity, Window, actions,
    anchored, canvas, deferred, div, point, prelude::*, px, svg, uniform_list,
};
use rust_i18n::t;

use arke_core::filetype::{FileKind, kind_for_extension};
use arke_core::filter::FieldMatch;
use arke_core::format::{format_count, format_size};
use arke_core::fs::{Fs, WatchEvent};
use arke_core::sort::{MAX_SORT_KEYS, NameKey, SortColumn};
use arke_core::{Entry, EntryKind};

use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::restore_undo::Restoring;
use crate::explorer::{
    ConfirmButton, ConfirmKeys, Cues, DragPreview, DraggedFiles, Explorer, IconSize, MenuConfirm,
    MenuDismiss, MenuDown, MenuEnd, MenuHome, MenuLeft, MenuRight, MenuUp, PINCH_PER_STEP,
    RecycledDrag, ToolbarKeys, ToolbarStop as _, ViewDetails, ViewIcons, ViewIconsExtraLarge,
    ViewIconsMedium, ViewIconsSmall, ViewMode, ZoomTarget, access_key_text, access_text,
    assign_access, beside_text, confirm_keys, entry_visual, grid_columns, icon_zoom,
    lines_per_notch, spawn_thread, take_steps, text_width, vertical_divider, view_segment,
    wheel_notches,
};
use crate::folder_views::{FolderView, FolderViewStore, Picked};
use crate::media::{ItemPicture, MediaKey};
use crate::op_center::OpCenter;
use crate::page_filter::{FilterItems, FilterPage, FilterTarget, ItemFilter, SearchBox};
use crate::scrollbar::ScrollbarDrag;
use crate::shell::WindowRef;
use crate::shell::{Access, ItemFailure, OpOutcome, OpProgress, RecycledItem, Shell, ShellError};
use crate::theme::{self, UiFont as _};

mod admin;
mod held;
mod sort;

pub(crate) use held::{BinHeld, bin_icon, follow_bin_held};

/// Permanent delete's name in the operation center and its toast (locale key)
const PURGE_VERB: &str = "op.delete_permanently";

actions!(
    recycle_bin,
    [
        RecycleClose,
        RecycleSelectAll,
        RecyclePurge,
        /// Ctrl+X: cut the selection, to paste it into a folder (restoring it there, #739).
        RecycleCut,
        RecycleReload,
        RecycleUp,
        RecycleDown,
        /// Left: the item before, in the Icons view (#1042).
        RecycleLeft,
        /// Right: the item after, in the Icons view.
        RecycleRight,
        /// Home: the first item, as in the file list (#795).
        RecycleFirst,
        /// End: the last item.
        RecycleLast,
        /// Page Up: a page of rows up.
        RecyclePageUp,
        /// Page Down: a page of rows down.
        RecyclePageDown,
        RecycleConfirm,
        RecycleMenu,
        /// Enter or Space on the error message's Close: closes it.
        RecycleToastPress,
        /// Escape on the error message's Close: back to the items; the message stays.
        RecycleToastLeave
    ]
);

const CONTEXT: &str = "RecycleBin";
/// The key context of the items: the page has it too, but not while the keyboard is in the command
/// bar, whose buttons take the same arrows, Enter and Esc (`recycle_bin/sort.rs`, #1042).
const ITEMS_CONTEXT: &str = "RecycleItems";
/// [`CONTEXT`] and [`ITEMS_CONTEXT`], as the page has them.
const PAGE_CONTEXTS: &str = "RecycleBin RecycleItems";
/// The key context of the error message while the keyboard is on its Close (#795).
const TOAST_CONTEXT: &str = "RecycleToast";
/// The narrowest the Name column is left when the other columns are shown (#1948).
fn name_min() -> gpui::Pixels {
    crate::theme::scaled_px(200.)
}

/// What a list row needs besides the Name column: the margins and padding, the icon and the
/// columns after Name with their gaps. `skip` is a column counted as empty (the one being sized),
/// and the original location column counts as wide as it is drawn, `None` when it isn't.
fn rows_fixed(from: Option<Pixels>, skip: Option<crate::prefs::Col>) -> gpui::Pixels {
    use crate::prefs::Col;
    let width = |col: Col, w: gpui::Pixels| if skip == Some(col) { px(0.) } else { w };
    let gap = theme::s_12();
    let mut fixed = theme::s_8() * 2.
        + theme::s_12() * 2.
        + theme::icon()
        + gap
        + gap * 2.
        + width(Col::Modified, crate::prefs::modified_width())
        + width(Col::Size, crate::prefs::size_width());
    if let Some(from) = from {
        fixed += gap + width(Col::Location, from);
    }
    fixed
}

/// How wide the original location column is drawn in a `list` this wide, `None` when Name needs
/// its room (#1948). A width dragged beyond what the list has is cut to what is left, so the
/// column and its divider stay where they can be dragged back (#2669); only a list too narrow
/// for the column at its default width does without it.
fn from_width(list: Pixels) -> Option<Pixels> {
    use crate::prefs::Col;
    let wanted = crate::prefs::width(Col::Location);
    let room = list - name_min() - rows_fixed(Some(px(0.)), None);
    (room >= wanted.min(Col::Location.default_width())).then(|| wanted.min(room))
}

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", RecycleClose, Some(ITEMS_CONTEXT)),
        KeyBinding::new("ctrl-a", RecycleSelectAll, Some(ITEMS_CONTEXT)),
        KeyBinding::new("delete", RecyclePurge, Some(ITEMS_CONTEXT)),
        // As in a folder (#844): Shift+Delete deletes permanently, which Delete already does
        // here, with the same confirmation.
        KeyBinding::new("shift-delete", RecyclePurge, Some(ITEMS_CONTEXT)),
        KeyBinding::new("ctrl-x", RecycleCut, Some(ITEMS_CONTEXT)),
        KeyBinding::new("f5", RecycleReload, Some(CONTEXT)),
        KeyBinding::new("up", RecycleUp, Some(ITEMS_CONTEXT)),
        KeyBinding::new("down", RecycleDown, Some(ITEMS_CONTEXT)),
        KeyBinding::new("left", RecycleLeft, Some(ITEMS_CONTEXT)),
        KeyBinding::new("right", RecycleRight, Some(ITEMS_CONTEXT)),
        KeyBinding::new("home", RecycleFirst, Some(ITEMS_CONTEXT)),
        KeyBinding::new("end", RecycleLast, Some(ITEMS_CONTEXT)),
        KeyBinding::new("pageup", RecyclePageUp, Some(ITEMS_CONTEXT)),
        KeyBinding::new("pagedown", RecyclePageDown, Some(ITEMS_CONTEXT)),
        KeyBinding::new("enter", RecycleConfirm, Some(ITEMS_CONTEXT)),
        // The item's menu from the keyboard, as in the file list (#795).
        KeyBinding::new("shift-f10", RecycleMenu, Some(ITEMS_CONTEXT)),
        KeyBinding::new("menu", RecycleMenu, Some(ITEMS_CONTEXT)),
        KeyBinding::new("shift-menu", RecycleMenu, Some(ITEMS_CONTEXT)),
        KeyBinding::new("enter", RecycleToastPress, Some(TOAST_CONTEXT)),
        KeyBinding::new("space", RecycleToastPress, Some(TOAST_CONTEXT)),
        KeyBinding::new("escape", RecycleToastLeave, Some(TOAST_CONTEXT)),
    ]);
    // A folder's view keys (#1042): Ctrl+Shift+6 Details, Ctrl+Shift+1/2/3/4 the icon sizes.
    // Loaded with the keyboard's mapping, as the file list's are: Shift+digit types a symbol.
    let views: Vec<KeyBinding> = [
        (
            "ctrl-shift-6",
            Box::new(ViewDetails) as Box<dyn gpui::Action>,
        ),
        ("ctrl-shift-1", Box::new(ViewIconsExtraLarge)),
        ("ctrl-shift-2", Box::new(ViewIcons)),
        ("ctrl-shift-3", Box::new(ViewIconsMedium)),
        ("ctrl-shift-4", Box::new(ViewIconsSmall)),
    ]
    .into_iter()
    .filter_map(|(keys, action)| {
        let context = gpui::KeyBindingContextPredicate::parse(CONTEXT)
            .ok()
            .map(Rc::new);
        KeyBinding::load(keys, action, context, false, None, cx).ok()
    })
    .collect();
    cx.bind_keys(views);
}

/// What the Recycle Bin's view is remembered under, among the folders' (`folder_views.rs`): the
/// name Windows gives the bin, which no folder has (#1042).
const VIEW_KEY: &str = "shell:RecycleBinFolder";

/// The view the Recycle Bin was last left in: Details, or Icons at a size.
fn remembered_look(cx: &mut App) -> (ViewMode, IconSize) {
    let store = FolderViewStore::global(cx);
    let found = store.update(cx, |views, _| views.resolve(Path::new(VIEW_KEY)));
    found.map_or_else(
        || (ViewMode::Details, IconSize::default()),
        |found| {
            // Only the views the bin has; another one (an edited file) is Details.
            let view = if found.view == ViewMode::Icons {
                ViewMode::Icons
            } else {
                ViewMode::Details
            };
            (view, found.icons)
        },
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RecycleEvent {
    /// Leave this page
    Close,
    /// Open this folder (an item's original location)
    OpenFolder(PathBuf),
    /// Restore or permanent delete finished (drive capacity changed)
    Changed,
    /// A question asked without the page (`RecycleBin::only_asks`) is over: what to say, if
    /// anything, or what went wrong.
    Asked(Result<Option<SharedString>, SharedString>),
}

/// A row of the context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuPick {
    Restore,
    /// Cut, to paste them into a folder (#739)
    Cut,
    /// Open the original location (one item selected)
    Origin,
    Purge,
}

/// Where a key moves the cursor in the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Up: a row up, or a row of tiles.
    Prev,
    /// Down.
    Next,
    /// Left, in the Icons view: the item before.
    Left,
    /// Right, in the Icons view: the item after.
    Right,
    PageUp,
    PageDown,
    First,
    Last,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Column {
    Name,
    From,
    Deleted,
    Size,
}

impl Column {
    /// Its name, in its header and in the Sort button's flyout.
    fn label(self) -> Cow<'static, str> {
        match self {
            Self::Name => t!("col.name"),
            Self::From => t!("recycle.col_from"),
            Self::Deleted => t!("recycle.col_deleted"),
            Self::Size => t!("col.size"),
        }
    }

    /// Short stable name, for test selectors.
    const fn key(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::From => "from",
            Self::Deleted => "deleted",
            Self::Size => "size",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Job {
    Restore,
    Purge,
}

/// Pending confirmation.
struct Ask {
    job: Job,
    items: Vec<RecycledItem>,
    /// The whole recycle bin (different wording)
    all: bool,
}

impl Ask {
    /// Dialog title, message and confirm button label.
    fn text(&self) -> (String, String, String) {
        let n = self.items.len();
        let count = format_count(n);
        let (title, body, ok) = match (self.job, self.all) {
            (Job::Purge, true) => (
                t!("recycle.confirm_empty_title"),
                tn!("recycle.confirm_empty", n),
                t!("recycle.empty_bin"),
            ),
            (Job::Purge, false) => (
                t!("recycle.confirm_purge_title"),
                if let [one] = self.items.as_slice() {
                    t!("recycle.confirm_purge_one", name = one.name)
                } else {
                    t!("recycle.confirm_purge_many", count = count)
                },
                t!("recycle.purge"),
            ),
            (Job::Restore, _) => (
                t!("recycle.confirm_restore_all_title"),
                tn!("recycle.confirm_restore_all", n),
                t!("recycle.restore_all"),
            ),
        };
        (title.into_owned(), body.into_owned(), ok.into_owned())
    }
}

/// The keys of the Recycle Bin's confirmation: the folder's confirmation's own (#844).
struct AskKeys {
    keys: ConfirmKeys,
    /// Whether the open confirmation has taken the keyboard yet.
    taken: bool,
}

impl MenuPick {
    /// The `access.*` name of the row's access key: Delete permanently has the key a folder's
    /// Delete has (#844).
    const fn access_name(self) -> &'static str {
        match self {
            Self::Restore => "restore",
            Self::Cut => "recycle_cut",
            Self::Origin => "open_from",
            Self::Purge => "purge",
        }
    }

    /// The drawn row's id and icon.
    const fn look(self) -> (&'static str, Icon) {
        match self {
            Self::Restore => ("recycle-menu-restore", Icon::Restore),
            Self::Cut => ("recycle-menu-cut", Icon::Cut),
            Self::Origin => ("recycle-menu-origin", Icon::Open),
            Self::Purge => ("recycle-menu-purge", Icon::Trash),
        }
    }
}

/// The error message's Close for the keyboard, and whether a restore or delete just failed, so
/// the message takes the keyboard from the items when next drawn, as File Explorer's error dialog
/// would (#795).
struct FailureKeys {
    close: FocusHandle,
    take: bool,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags of the page: listing state, a pending row press, the menu's keys"
)]
pub(crate) struct RecycleBin {
    shell: Arc<dyn Shell>,
    focus: FocusHandle,
    owner: Option<WindowRef>,
    items: Vec<RecycledItem>,
    /// A listing has finished (don't say "empty" before that)
    loaded: bool,
    /// `items` is a whole listing, not the first part of one still coming in or cut short.
    complete: bool,
    /// Records the last whole listing couldn't read: items in the bin that the page can't show.
    unreadable: usize,
    /// The listing running now, if any.
    listing: Option<Listing>,
    /// Why the bin couldn't be listed, shown in place of the list while it has no items.
    error: Option<SharedString>,
    selected: BTreeSet<usize>,
    /// Last clicked row: anchor for Shift ranges and arrow keys
    cursor: Option<usize>,
    sort: (Column, bool),
    /// The Sort button's flyout (`sort.rs` keeps it).
    sort_flyout: sort::SortFlyout,
    /// The keyboard in the command bar (F6, `sort.rs`).
    bar: ToolbarKeys,
    scroll: UniformListScrollHandle,
    scrollbar_drag: ScrollbarDrag,
    /// A selection rectangle being dragged from the list's empty space (#812), or from the blank
    /// space of a row (#1362).
    marquee: Option<Marquee>,
    /// Where the list was drawn last, for the rectangle.
    list_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// A row took the left press that is going to the list next: it starts no rectangle.
    row_pressed: bool,
    /// The release that is going to a row next ended a rectangle drawn from it: it is no click.
    after_marquee: bool,
    /// A column divider being dragged: the column, where the pointer pressed and the column's
    /// width then.
    col_drag: Option<(crate::prefs::Col, Pixels, Pixels)>,
    ask: Option<Ask>,
    /// Empty or Restore all asked for from outside the page (the sidebar's row menu, #679) before
    /// the whole bin was listed: asked once it is, as the page's own buttons do.
    queued_ask: Option<Job>,
    /// Not a page, only its question, over whatever the window shows (the sidebar's row menu,
    /// #1057): nothing else is drawn, and it goes once that is over ([`RecycleEvent::Asked`]).
    only_asks: bool,
    /// The tab the page is in: what a drag out of the page names as its source, so drops of the
    /// items are heard like any other file drag (#739).
    runner: Option<WeakEntity<Explorer>>,
    /// The confirmation's keys: it takes the keyboard when it opens, on its OK button, keeps Tab
    /// inside and gives the keyboard back to the list once it closes (#795).
    ask_keys: AskKeys,
    /// A cancelled confirmation fading out.
    ask_closing: Option<crate::motion::Leaving<Ask>>,
    /// The open context menu: where it was opened, and the window it is drawn in (`popup.rs`).
    menu: Option<(Point<Pixels>, crate::popup::Single)>,
    /// The menu's keys: its element in this window takes the keyboard while the menu is open,
    /// so the arrows, Enter and Esc work in it and a screen reader is in it (#795). The menu's
    /// own window never takes the focus (`popup.rs`).
    menu_focus: FocusHandle,
    /// Whether the open menu has taken the keyboard yet.
    menu_keys: bool,
    /// The menu row the arrow keys are on.
    menu_row: Option<usize>,
    /// Whether the menu's access keys are underlined, by the Windows rule (#844).
    menu_cues: Cues,
    /// Where the cursor's row was last drawn, for the menu opened from the keyboard.
    cursor_at: Rc<Cell<Option<Bounds<Pixels>>>>,
    notice: Option<SharedString>,
    /// Why the last restore or permanent delete failed (some items or all), or why a listing
    /// stopped partway, until closed
    failure: Option<SharedString>,
    /// The keyboard's way to the error message (#795).
    failure_keys: FailureKeys,
    /// Items a permanent delete was refused for lack of permission, asking to go on as
    /// administrator (#1218).
    admin: Option<admin::AdminAsk>,
    /// Listing request counter; what an older listing still sends is dropped
    serial: u32,
    /// The search box in the page's title row, and the filter it drives (#559).
    search: Entity<SearchBox>,
    filter: ItemFilter,
    /// The rows the filter shows: indexes into `items`, ascending. `None` shows every item.
    shown: Option<Arc<[usize]>>,
    /// Changes with `items` (a new listing or order), so the filter matches the new list.
    revision: u64,
    /// Redraws the progress toast as the operation center polls the job, and follows a restore or
    /// permanent delete starting and ending (also one started by an earlier page); the search box.
    /// Also: lists the bin again when a paste took items out of it.
    _subscriptions: [Subscription; 4],
    /// Redraws when the Modified and Size columns' widths, the dates or the size units change,
    /// and when a thumbnail has loaded.
    _redraw: Vec<Subscription>,
    /// The shared cache the rows' thumbnails and icons come from, when there is one.
    media: Option<Entity<crate::media::MediaStore>>,
    /// The window's display scale, as the last frame saw it (what icons are asked at).
    scale: f32,
    /// Details, or Icons at `icons` (#1042), as a folder's view switcher and keys choose; kept
    /// with the folders' views ([`VIEW_KEY`]).
    view: ViewMode,
    icons: IconSize,
    /// The Icons view's grid as last laid out: how many columns, the space left of the first one
    /// and the space between two (`grid_columns`, as a folder's).
    grid: (usize, Pixels, Pixels),
    /// The view or icon size changed: the cursor goes back into view once the grid is known.
    recenter: bool,
    /// Ctrl+wheel movement not yet worth a whole step (touchpads send small amounts).
    wheel: f32,
    /// How the page hears of changes to the bins that others made; `None` for a page that only
    /// asks.
    outside: Option<Outside>,
    /// What `outside` had heard when the latest listing began: a change heard since then may be
    /// one that listing missed.
    read_at: u64,
}

/// A watch on one bin folder: the folder, and what ends the watch when dropped.
type BinWatch = (PathBuf, Box<dyn Send>);

/// What follows the bins' folders for changes the page didn't make (File Explorer, another
/// program, another Arke window): a watch on each drive's bin folder, a count of the changes the
/// watches heard, and the way to wake the page (or what draws the bin's icon, `held.rs`).
#[derive(Clone)]
struct Outside {
    fs: Arc<dyn Fs>,
    /// The watches by the folder they are on. Armed by the listing thread (arming one is not for
    /// the UI thread), each time the bin is listed, so a drive that got its bin since is followed
    /// too.
    watches: Arc<Mutex<Vec<BinWatch>>>,
    /// Changes heard so far. A count rather than a flag: a listing is up to date when the count
    /// is what it was when it began.
    heard: Arc<AtomicU64>,
    /// Wakes the page, which looks at `heard`.
    wake: flume::Sender<()>,
}

impl Outside {
    /// Follows nothing until [`follow_bins`].
    fn new(fs: Arc<dyn Fs>, wake: flume::Sender<()>) -> Self {
        Self {
            fs,
            watches: Arc::default(),
            heard: Arc::default(),
            wake,
        }
    }
}

/// Whether a change in a watched folder is the bin's: an item (`$I` record, `$R` item) or a user's
/// folder (`S-1-5-...`) came, went or changed, or what was lost has to be listed again. What is
/// else in the folders (desktop.ini) or in a drive's root, where the bin folder is waited for,
/// doesn't count.
fn names_a_bin_change(event: &WatchEvent) -> bool {
    match event {
        WatchEvent::Changed(paths) => paths.iter().any(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with('$') || name.starts_with("S-"))
        }),
        WatchEvent::Rescan | WatchEvent::Partial => true,
    }
}

/// Puts a watch on each drive's bin folder that has none yet, and drops those no longer wanted
/// (a drive's root once its bin folder is there). Runs on the listing thread before it lists, so a
/// change during the listing is heard.
fn follow_bins(shell: &dyn Shell, outside: &Outside, stop: &AtomicBool) {
    let (fs, heard, wake) = (&outside.fs, &outside.heard, &outside.wake);
    let watches = &outside.watches;
    let dirs = shell.recycle_bin_watch_dirs();
    let mut held = watches.lock();
    held.retain(|(dir, _)| dirs.contains(dir));
    for dir in dirs {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if held.iter().any(|(at, _)| *at == dir) {
            continue;
        }
        let (heard, wake) = (Arc::clone(heard), wake.clone());
        let armed = fs.watch(
            &dir,
            Box::new(move |event| {
                if names_a_bin_change(&event) {
                    heard.fetch_add(1, Ordering::Relaxed);
                    let _ = wake.send(());
                }
            }),
        );
        match armed {
            Ok(watch) => held.push((dir, watch)),
            Err(why) => log::info!("recycle bin {} not watched: {why}", dir.display()),
        }
    }
}

/// A selection rectangle dragged over the list, like the file list's (`explorer/marquee.rs`): Ctrl
/// adds to the selection, dragging past an edge scrolls. Kept apart from it, which is built on the
/// file list's own state.
struct Marquee {
    /// Where it started, in the list's content (window position minus the scroll)
    start: Point<Pixels>,
    /// The pointer now, in window coordinates
    current: Point<Pixels>,
    /// The selection before the drag (kept with Ctrl)
    base: BTreeSet<usize>,
    /// Past the drag threshold: only then is it drawn and the selection changes
    dragging: bool,
    /// The item whose row's blank space it was started from: that row doesn't drag its item
    /// meanwhile. `None`: started from empty list space.
    row: Option<usize>,
}

/// Scroll per move of a rectangle dragged past an edge, as a fraction of the overshoot.
const EDGE_SCROLL: f32 = 0.5;

/// The restore or permanent delete running now, with its progress. Kept by the operation rather
/// than the page, so closing and reopening the page while the bin empties can't start emptying the
/// same items again.
#[derive(Default)]
struct Running(Option<(Job, Arc<OpProgress>)>);

impl gpui::Global for Running {}

/// The items cut on the page (#739), for as long as the clipboard is the one they were cut to
/// (`seq`). The clipboard holds only their names, as text, so another program has nothing to
/// paste wrongly (the `$R` files it could take have other names); a folder of Arke that pastes
/// while the clipboard is still this one moves them out of the bin into it
/// (`Explorer::paste_files`).
#[derive(Clone)]
pub(crate) struct BinCut {
    /// The clipboard's sequence number after they were cut.
    pub(crate) seq: u32,
    pub(crate) items: Arc<Vec<RecycledItem>>,
}

impl gpui::Global for BinCut {}

/// Something other than the page took items out of the bin (a paste into a folder): the page
/// lists the bin again.
struct BinChanged;

impl gpui::Global for BinChanged {}

/// Tells the page the bin changed without it ([`BinChanged`]).
pub(crate) fn bin_changed(cx: &mut App) {
    cx.set_global(BinChanged);
}

/// What kind of item an entry of the bin is, for its icon and drag card.
pub(crate) fn kind_of(item: &RecycledItem) -> FileKind {
    if item.is_dir {
        return FileKind::Folder;
    }
    let ext = item
        .name
        .rsplit_once('.')
        .map_or("", |(_, ext)| ext)
        .to_lowercase();
    kind_for_extension(&ext)
}

/// A listing of the bin running in the background.
struct Listing {
    serial: u32,
    /// Tells the listing thread to stop reading (a newer listing replaced it, or the page closed).
    stop: Arc<AtomicBool>,
    /// `None`: the items go into the list as they come, since it showed none. Otherwise they are
    /// gathered here and replace the list once all are in, so a reload never shows half a list.
    pending: Option<Vec<RecycledItem>>,
}

/// What the listing thread sends the page.
enum Listed {
    Items(Vec<RecycledItem>),
    /// The listing ended: whole, with the number of records it couldn't read, or with why not.
    Done(Result<usize, String>),
}

/// The batches a listing sends the page are at least this far apart (but the first), so a big
/// bin is sorted into the list a few times a second rather than for every few items read.
const BATCH_EVERY: Duration = Duration::from_millis(150);

/// Gathers what the listing thread reads into the batches it sends: the first at once, then at
/// most one per [`BATCH_EVERY`], and what is left at the end.
#[derive(Default)]
struct Batcher {
    held: Vec<RecycledItem>,
    /// When the last batch went.
    sent: Option<Instant>,
}

impl Batcher {
    /// Adds what was just read; returns the batch to send now, if one is due.
    fn add(&mut self, items: Vec<RecycledItem>, now: Instant) -> Option<Vec<RecycledItem>> {
        self.held.extend(items);
        let due = self
            .sent
            .is_none_or(|at| now.saturating_duration_since(at) >= BATCH_EVERY);
        if !due || self.held.is_empty() {
            return None;
        }
        self.sent = Some(now);
        Some(std::mem::take(&mut self.held))
    }

    /// What is left to send once the listing ended.
    fn rest(self) -> Option<Vec<RecycledItem>> {
        (!self.held.is_empty()).then_some(self.held)
    }
}

/// What the listing sent since the page last looked: the items, and its end if that came too. A
/// listing thread that went away without saying how it ended (it died) ended with an empty
/// error.
fn gather(
    first: Result<Listed, flume::RecvError>,
    rx: &flume::Receiver<Listed>,
) -> (Vec<RecycledItem>, Option<Result<usize, String>>) {
    let mut items = Vec::new();
    let mut next = first.ok();
    loop {
        match next {
            Some(Listed::Items(more)) if items.is_empty() => items = more,
            Some(Listed::Items(more)) => items.extend(more),
            Some(Listed::Done(result)) => return (items, Some(result)),
            None => return (items, Some(Err(String::new()))),
        }
        next = match rx.try_recv() {
            Ok(listed) => Some(listed),
            Err(flume::TryRecvError::Empty) => return (items, None),
            Err(flume::TryRecvError::Disconnected) => None,
        };
    }
}

impl EventEmitter<RecycleEvent> for RecycleBin {}

impl Drop for RecycleBin {
    /// A listing still running stops reading once the page is gone.
    fn drop(&mut self) {
        if let Some(listing) = &self.listing {
            listing.stop.store(true, Ordering::Relaxed);
        }
    }
}

impl Focusable for RecycleBin {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl RecycleBin {
    /// What follows the bins' folders through `fs`, and the task that wakes the page when they
    /// change. Ends with the page: its `Outside` holds the only sender the page has, and the
    /// watches (which hold the others) go with it.
    fn follow_outside(fs: Arc<dyn Fs>, cx: &mut Context<Self>) -> Outside {
        let (wake, changes) = flume::unbounded::<()>();
        cx.spawn(async move |this, cx| {
            while changes.recv_async().await.is_ok() {
                if this.update(cx, Self::outside_changed).is_err() {
                    break;
                }
            }
        })
        .detach();
        Outside::new(fs, wake)
    }

    /// The page, listing the bin now. With `fs`, it follows the bins' folders for what others
    /// put in or take out ([`Outside`]).
    pub(crate) fn new(
        shell: Arc<dyn Shell>,
        fs: Option<Arc<dyn Fs>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        let outside = fs.map(|fs| Self::follow_outside(fs, cx));
        window.focus(&focus, cx);
        let ops = cx.observe_global::<OpCenter>(|_: &mut Self, cx| {
            if Self::busy(cx).is_some() {
                cx.notify();
            }
        });
        let running = cx.observe_global::<Running>(|this: &mut Self, cx| {
            // Finished: show what is left.
            if Self::busy(cx).is_none() && !this.only_asks {
                this.reload(cx);
            }
            cx.notify();
        });
        let changed = cx.observe_global::<BinChanged>(|this: &mut Self, cx| {
            if !this.only_asks {
                // What it said last ("Restored 1 item") may be undone now.
                this.notice = None;
                // Not `refresh`: a listing still running began before the change and would
                // miss it (or never end), so it is replaced.
                this.reload(cx);
            }
        });
        let media = crate::media::MediaStore::existing(cx);
        let mut redraw = crate::redraw::follow(crate::redraw::Stores::PREFS, cx);
        if let Some(media) = &media {
            redraw.push(cx.observe(media, |_, _, cx| cx.notify()));
        }
        let page = cx.weak_entity();
        let search = cx.new(|cx| SearchBox::new(page, window, cx));
        let searched = cx.subscribe_in(&search, window, ItemFilter::on_box_event::<Self>);
        let (view, icons) = remembered_look(cx);
        let mut this = Self {
            shell,
            focus,
            owner: Explorer::owner_from(window),
            items: Vec::new(),
            loaded: false,
            complete: false,
            unreadable: 0,
            listing: None,
            error: None,
            selected: BTreeSet::new(),
            cursor: None,
            // Most recently deleted first: usually what you're looking for.
            sort: (Column::Deleted, false),
            sort_flyout: sort::SortFlyout::new(cx.focus_handle()),
            bar: ToolbarKeys::new(cx.focus_handle()),
            scroll: UniformListScrollHandle::new(),
            scrollbar_drag: ScrollbarDrag::default(),
            marquee: None,
            list_bounds: Rc::default(),
            row_pressed: false,
            after_marquee: false,
            col_drag: None,
            ask: None,
            queued_ask: None,
            only_asks: false,
            runner: None,
            ask_keys: AskKeys {
                keys: ConfirmKeys::new(cx),
                taken: false,
            },
            ask_closing: None,
            menu: None,
            menu_focus: cx.focus_handle(),
            menu_keys: false,
            menu_row: None,
            menu_cues: Cues::default(),
            cursor_at: Rc::default(),
            notice: None,
            failure: None,
            failure_keys: FailureKeys {
                close: cx.focus_handle(),
                take: false,
            },
            admin: None,
            serial: 0,
            search,
            filter: ItemFilter::default(),
            shown: None,
            revision: 0,
            _subscriptions: [ops, running, searched, changed],
            _redraw: redraw,
            media,
            scale: 1.,
            view,
            icons,
            grid: (1, px(0.), px(0.)),
            recenter: false,
            wheel: 0.,
            outside,
            read_at: 0,
        };
        this.reload(cx);
        this
    }

    /// Shows `view`, Icons at `size` when given or else at the size the bin had, and remembers
    /// it for the bin, as a folder's view is remembered (#1042).
    fn show_view(&mut self, view: ViewMode, size: Option<IconSize>, cx: &mut Context<Self>) {
        let icons = size.unwrap_or(self.icons);
        if self.view == view && self.icons == icons {
            return;
        }
        self.view = view;
        self.icons = icons;
        self.recenter = true;
        // The bin keeps its own order: only the view and the icon size are of use here.
        let look = FolderView {
            view,
            icons,
            column: SortColumn::Name,
            ascending: true,
            then: [None; MAX_SORT_KEYS - 1],
            picked: Picked::default(),
        };
        let store = FolderViewStore::global(cx);
        store.update(cx, |views, cx| views.record(Path::new(VIEW_KEY), look, cx));
        cx.notify();
    }

    /// Items side by side in a line of the list: the Icons view's columns, or one row.
    fn per_line(&self) -> usize {
        if self.view == ViewMode::Icons {
            self.grid.0.max(1)
        } else {
            1
        }
    }

    /// How tall a line of the list is: a row, or a row of tiles.
    fn line_h(&self) -> Pixels {
        if self.view == ViewMode::Icons {
            self.icons.tile().h
        } else {
            theme::h_row()
        }
    }

    /// Ctrl+wheel notches or a pinch over the list (positive: larger): the icon size's steps, from
    /// Details on to the largest icons, as in a folder. Returns whether the event was used.
    fn zoom_by(&mut self, notches: f32, cx: &mut Context<Self>) -> bool {
        let steps = take_steps(&mut self.wheel, notches);
        if steps == 0 {
            return true;
        }
        // The bin has no List view: the order skips it.
        match icon_zoom(self.view, self.icons, steps, false) {
            Some(ZoomTarget::Icons(size)) => self.show_view(ViewMode::Icons, Some(size), cx),
            Some(ZoomTarget::Details) => self.show_view(ViewMode::Details, None, cx),
            Some(ZoomTarget::List | ZoomTarget::Photos(_)) | None => {}
        }
        true
    }

    /// The restore or permanent delete running now, from this page or an earlier one.
    fn busy(cx: &App) -> Option<Job> {
        cx.try_global::<Running>()?.0.as_ref().map(|(job, _)| *job)
    }

    /// Progress of the permanent delete running now (drawn as a toast, with Cancel).
    fn progress(cx: &App) -> Option<Arc<OpProgress>> {
        match &cx.try_global::<Running>()?.0 {
            Some((Job::Purge, progress)) => Some(Arc::clone(progress)),
            _ => None,
        }
    }

    /// Lists the bin again unless a listing is running already (window activation: another
    /// program may have changed the bin). The running one is recent enough; starting over on every
    /// activation kept a big bin from ever being shown (#660).
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.listing.is_none() {
            self.reload(cx);
        }
    }

    /// The bins' folders changed without the page (File Explorer, another program, another Arke
    /// window put items in or took them out): lists the bin again, unless a listing is running,
    /// which looks again when it ends if it began before the change ([`Self::listed`]). A change
    /// the last listing began after (Arke's own delete lists the bin itself, and the watch
    /// hears it later) is not listed for again.
    fn outside_changed(&mut self, cx: &mut Context<Self>) {
        let heard = self
            .outside
            .as_ref()
            .is_some_and(|o| o.heard.load(Ordering::Relaxed) != self.read_at);
        if heard && self.listing.is_none() {
            self.reload(cx);
        }
    }

    /// Lists the bin in the background, in place of a listing still running (F5, after a restore
    /// or permanent delete). The items come a batch at a time: into the list at once while it
    /// shows none, otherwise gathered and swapped in whole. Selection is kept by item.
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        if let Some(old) = self.listing.take() {
            old.stop.store(true, Ordering::Relaxed);
        }
        self.serial = self.serial.wrapping_add(1);
        let serial = self.serial;
        let stop = Arc::new(AtomicBool::new(false));
        let into_view = self.items.is_empty();
        if into_view {
            self.complete = false;
        }
        self.listing = Some(Listing {
            serial,
            stop: Arc::clone(&stop),
            pending: (!into_view).then(Vec::new),
        });
        let shell = Arc::clone(&self.shell);
        // What is heard from here on, the listing may have missed (it reads the bins after this).
        self.read_at = self
            .outside
            .as_ref()
            .map_or(0, |o| o.heard.load(Ordering::Relaxed));
        let outside = self.outside.clone();
        let (tx, rx) = flume::unbounded();
        spawn_thread("recycle-list", move || {
            // Watching first, so nothing that changes during the listing is missed.
            if let Some(outside) = &outside {
                follow_bins(&*shell, outside, &stop);
            }
            let mut batcher = Batcher::default();
            let result = shell.recycle_bin(&mut |items| {
                if stop.load(Ordering::Relaxed) {
                    return false;
                }
                match batcher.add(items, Instant::now()) {
                    // A page that is gone stops the reading.
                    Some(batch) => tx.send(Listed::Items(batch)).is_ok(),
                    None => true,
                }
            });
            if let Some(rest) = batcher.rest() {
                let _ = tx.send(Listed::Items(rest));
            }
            let _ = tx.send(Listed::Done(result.map_err(|e| e.to_string())));
        });
        cx.spawn(async move |this, cx| {
            loop {
                let first = rx.recv_async().await;
                let (items, done) = gather(first, &rx);
                let more = this
                    .update(cx, |this, cx| this.listed(serial, items, done, cx))
                    .unwrap_or(false);
                if !more {
                    break;
                }
            }
        })
        .detach();
    }

    /// Takes what listing `serial` sent: `items`, and how it ended if it did. Returns whether
    /// more is to come.
    fn listed(
        &mut self,
        serial: u32,
        items: Vec<RecycledItem>,
        done: Option<Result<usize, String>>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(listing) = self.listing.as_mut().filter(|l| l.serial == serial) else {
            // Replaced by a newer listing: what this one sends is dropped.
            return false;
        };
        let into_view = match &mut listing.pending {
            Some(pending) => {
                pending.extend(items);
                None
            }
            None => Some(items),
        };
        if let Some(items) = into_view.filter(|items| !items.is_empty()) {
            // Items to show: an earlier listing's error no longer stands in for them.
            self.error = None;
            self.relist(|all| all.extend(items), cx);
        }
        let Some(result) = done else {
            cx.notify();
            return true;
        };
        let pending = self.listing.take().and_then(|listing| listing.pending);
        // A change heard since this listing began may be one it missed (an item put in as it read
        // that bin): list again once more, not at every change meanwhile.
        let missed = self
            .outside
            .as_ref()
            .is_some_and(|o| o.heard.load(Ordering::Relaxed) != self.read_at);
        self.loaded = true;
        match result {
            Ok(unreadable) => {
                self.error = None;
                self.unreadable = unreadable;
                if let Some(items) = pending {
                    self.relist(|all| *all = items, cx);
                }
                self.complete = true;
                // Empty or Restore all asked for from the sidebar while the bin was listing.
                if let Some(job) = self.queued_ask.take() {
                    self.ask_all(job, cx);
                }
            }
            Err(why) => {
                self.queued_ask = None;
                // No reply (the thread died) is an error without text.
                let why: SharedString = if why.is_empty() {
                    t!("ops.crashed").into_owned().into()
                } else {
                    why.into()
                };
                // What was listed stays, with the error in a toast; with nothing to show, the
                // error shows in its place.
                if self.only_asks {
                    cx.emit(RecycleEvent::Asked(Err(why)));
                } else if self.items.is_empty() {
                    self.error = Some(why);
                } else {
                    self.failure = Some(why);
                }
            }
        }
        cx.notify();
        if missed {
            self.reload(cx);
        }
        false
    }

    /// The page shows "Loading": the first listing hasn't ended, and has shown nothing yet. A
    /// listing after that (window activation) keeps "empty" or the error up until it has more to
    /// show, rather than flashing "Loading".
    fn shows_loading(&self) -> bool {
        self.items.is_empty() && self.error.is_none() && !self.loaded
    }

    /// Restore all and Empty are offered: nothing else runs, and the list is the whole bin (they
    /// act on all of it, as their confirmations say).
    fn whole_bin_offered(&self, cx: &App) -> bool {
        Self::busy(cx).is_none() && self.complete && !self.items.is_empty()
    }

    /// Changes the items with `change`, then sorts them by the current order, keeping selections
    /// that still exist. While filtered, the rows shown follow their items into the new list until
    /// the filter has matched it (at once for a short list), so a row never stands for another
    /// item. A batch added to a sorted list costs about one pass over it (the sort finds the
    /// sorted part as a run).
    fn relist(&mut self, change: impl FnOnce(&mut Vec<RecycledItem>), cx: &mut Context<Self>) {
        let chosen: BTreeSet<String> = self
            .selected
            .iter()
            .filter_map(|&ix| self.items.get(ix).map(|item| item.now.clone()))
            .collect();
        let cursor = self
            .cursor
            .and_then(|ix| self.items.get(ix).map(|item| item.now.clone()));
        let shown: Option<std::collections::HashSet<String>> = self.shown.as_ref().map(|rows| {
            rows.iter()
                .filter_map(|&ix| self.items.get(ix).map(|item| item.now.clone()))
                .collect()
        });
        change(&mut self.items);
        self.sort_items();
        self.revision = self.revision.wrapping_add(1);
        self.selected = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| chosen.contains(&item.now))
            .map(|(ix, _)| ix)
            .collect();
        self.cursor = cursor.and_then(|now| self.items.iter().position(|item| item.now == now));
        self.shown = shown.map(|shown| {
            self.items
                .iter()
                .enumerate()
                .filter(|(_, item)| shown.contains(&item.now))
                .map(|(ix, _)| ix)
                .collect()
        });
        if self.filter.is_active() {
            ItemFilter::refilter(self, cx);
        }
    }

    /// Rows in the list: every item, or the ones the filter shows.
    fn row_count(&self) -> usize {
        match &self.shown {
            Some(rows) => rows.len(),
            None => self.items.len(),
        }
    }

    /// The item shown at `row`.
    fn item_at(&self, row: usize) -> Option<usize> {
        match &self.shown {
            Some(rows) => rows.get(row).copied(),
            None => (row < self.items.len()).then_some(row),
        }
    }

    /// The row item `ix` is shown at (`None`: filtered out).
    fn row_of(&self, ix: usize) -> Option<usize> {
        match &self.shown {
            Some(rows) => rows.binary_search(&ix).ok(),
            None => (ix < self.items.len()).then_some(ix),
        }
    }

    /// The items shown, in order.
    fn shown_items(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.row_count()).filter_map(|row| self.item_at(row))
    }

    fn sort_items(&mut self) {
        let (column, ascending) = self.sort;
        if column == Column::Name {
            // The file list's order, with each name's key made once.
            let key = |i: &RecycledItem| (NameKey::new(&i.name), i.name.clone());
            if ascending {
                self.items.sort_by_cached_key(key);
            } else {
                self.items.sort_by_cached_key(|i| {
                    let (place, name) = key(i);
                    (Reverse(place), name)
                });
            }
            return;
        }
        self.items.sort_by(|a, b| {
            let order = match column {
                // Sorted above.
                Column::Name => std::cmp::Ordering::Equal,
                Column::From => a.from.cmp(&b.from),
                Column::Deleted => a.deleted.cmp(&b.deleted),
                Column::Size => a.size.cmp(&b.size),
            };
            let order = if ascending { order } else { order.reverse() };
            // Ties by name so the order is stable.
            order.then_with(|| a.name.cmp(&b.name))
        });
    }

    fn set_sort(&mut self, column: Column, cx: &mut Context<Self>) {
        let ascending = if self.sort.0 == column {
            !self.sort.1
        } else {
            // Name and location ascending; date and size newest/largest first.
            matches!(column, Column::Name | Column::From)
        };
        self.sort_as((column, ascending), cx);
    }

    /// Sorts by a column, ascending (`true`) or descending.
    fn sort_as(&mut self, sort: (Column, bool), cx: &mut Context<Self>) {
        self.sort = sort;
        // Keep the same items selected after re-sorting.
        self.relist(|_| {}, cx);
        cx.notify();
    }

    fn click_row(&mut self, ix: usize, event: &ClickEvent, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.after_marquee) && matches!(event, ClickEvent::Mouse(_)) {
            return;
        }
        let m = event.modifiers();
        if m.shift {
            // Over the rows shown: items filtered out between the two stay out.
            let to = self.row_of(ix).unwrap_or(0);
            let from = self.cursor.and_then(|c| self.row_of(c)).unwrap_or(to);
            let (lo, hi) = (from.min(to), from.max(to));
            if !m.control {
                self.selected.clear();
            }
            let range: Vec<usize> = (lo..=hi).filter_map(|row| self.item_at(row)).collect();
            self.selected.extend(range);
        } else if m.control {
            if !self.selected.remove(&ix) {
                self.selected.insert(ix);
            }
            self.cursor = Some(ix);
        } else {
            self.selected = BTreeSet::from([ix]);
            self.cursor = Some(ix);
        }
        self.notice = None;
        cx.notify();
    }

    fn open_menu(&mut self, ix: usize, position: Point<Pixels>, cx: &mut Context<Self>) {
        if Self::busy(cx).is_some() {
            return;
        }
        // Right-click on an unselected row selects only it (like the file list).
        if !self.selected.contains(&ix) {
            self.selected = BTreeSet::from([ix]);
            self.cursor = Some(ix);
        }
        self.menu = Some((position, crate::popup::Single::new()));
        self.menu_row = None;
        // Opened with the mouse: underlined once a key is pressed in it, or always when Windows
        // is set so.
        self.menu_cues = Cues::opened(false, crate::platform::sys::keyboard_cues_always());
        self.notice = None;
        cx.notify();
    }

    /// Shift+F10 or the menu key: the menu of the item the cursor is on (it alone, unless it is
    /// selected with others), next to its row, as a right-click on it opens it (#795).
    fn menu_from_keys(&mut self, cx: &mut Context<Self>) {
        if self.ask.is_some() {
            return;
        }
        let Some(ix) = self
            .cursor
            .or_else(|| self.selected.first().copied())
            .filter(|&ix| self.row_of(ix).is_some())
        else {
            return;
        };
        let at = self
            .cursor_at
            .get()
            .filter(|_| self.cursor == Some(ix))
            .map_or_else(
                || point(px(48.), px(96.)),
                |row| point(row.left() + px(24.), row.bottom()),
            );
        self.open_menu(ix, at, cx);
        // Opened from the keyboard: the access keys are underlined from the start.
        self.menu_cues = Cues::opened(true, self.menu_cues.shown());
    }

    /// The menu's rows, top to bottom (`menu_panel` draws them).
    fn menu_picks(&self) -> Vec<(MenuPick, SharedString)> {
        let mut picks = vec![(MenuPick::Restore, t!("recycle.restore").into_owned().into())];
        if self.selected.len() == 1 {
            picks.push((
                MenuPick::Origin,
                t!("recycle.open_from").into_owned().into(),
            ));
        }
        picks.push((MenuPick::Cut, t!("menu.cut").into_owned().into()));
        picks.push((MenuPick::Purge, t!("recycle.purge").into_owned().into()));
        picks
    }

    /// The menu's rows with their access keys, one key to a row, as in a folder's menu (#844).
    fn menu_rows(&self) -> Vec<(MenuPick, SharedString, Option<Access>)> {
        let picks = self.menu_picks();
        let named: Vec<(Option<&'static str>, &str)> = picks
            .iter()
            .map(|(pick, label)| (Some(pick.access_name()), &**label))
            .collect();
        let keys = assign_access(&named);
        picks
            .into_iter()
            .zip(keys)
            .map(|((pick, label), access)| (pick, label, access))
            .collect()
    }

    /// A letter or digit in the menu runs the row with that access key, as in a folder's menu
    /// (#844); Shift with it too (Shift+D deletes permanently, as D does here). Any key shows the
    /// underlines. Ctrl and Alt make it a shortcut of something else.
    fn menu_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let mods = event.keystroke.modifiers;
        if self.menu.is_none() || mods.control || mods.alt || mods.platform || mods.function {
            return;
        }
        self.menu_cues.pressed();
        cx.notify();
        let mut chars = event
            .keystroke
            .key_char
            .as_deref()
            .unwrap_or_default()
            .chars();
        let (Some(typed), None) = (chars.next(), chars.next()) else {
            return;
        };
        if !typed.is_alphanumeric() {
            return;
        }
        cx.stop_propagation();
        let hit = self
            .menu_rows()
            .into_iter()
            .find(|(_, _, access)| access.is_some_and(|a| a.matches(typed)));
        if let Some((pick, ..)) = hit {
            self.run_pick(pick, cx);
        }
    }

    fn run_pick(&mut self, pick: MenuPick, cx: &mut Context<Self>) {
        match pick {
            MenuPick::Restore => self.restore_chosen(cx),
            MenuPick::Cut => self.cut_chosen(cx),
            MenuPick::Origin => self.open_origin(cx),
            MenuPick::Purge => self.ask_purge_chosen(cx),
        }
    }

    /// The open menu takes the keyboard the first time it is drawn, and gives it back to the list
    /// once it closes (unless what it ran put it elsewhere).
    /// The open confirmation takes the keyboard the first time it is drawn; once it closes the
    /// list has it again, unless what ran put it somewhere else.
    fn sync_ask_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let keys = &mut self.ask_keys;
        if self.ask.is_some() {
            if !keys.taken {
                keys.taken = true;
                window.focus(&keys.keys.ok, cx);
            }
        } else if std::mem::take(&mut keys.taken)
            && (keys.keys.scope.contains_focused(window, cx) || window.focused(cx).is_none())
        {
            window.focus(&self.focus, cx);
        }
    }

    fn sync_menu_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.is_some() {
            if !self.menu_keys {
                self.menu_keys = true;
                window.focus(&self.menu_focus, cx);
            }
        } else if std::mem::take(&mut self.menu_keys) {
            self.menu_row = None;
            if self.menu_focus.is_focused(window) {
                window.focus(&self.focus, cx);
            }
        }
    }

    /// Up and Down in the menu: the row before or after, round the ends.
    fn menu_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let count = self.menu_picks().len();
        self.menu_row = Some(match (self.menu_row, forward) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(row), true) => (row + 1) % count,
            (Some(row), false) => (row + count - 1) % count,
        });
        cx.notify();
    }

    /// Enter in the menu: the highlighted row, as its click.
    fn menu_confirm(&mut self, cx: &mut Context<Self>) {
        let pick = self
            .menu_row
            .and_then(|row| self.menu_picks().get(row).map(|(pick, _)| *pick));
        if let Some(pick) = pick {
            self.run_pick(pick, cx);
        }
        cx.notify();
    }

    /// While the menu is open, what has its keys in this window: the rows as a screen reader is
    /// told them, the highlighted one read as focused.
    fn render_menu_keys(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.menu.as_ref()?;
        let active = crate::a11y::active();
        let told: Vec<AnyElement> = if active {
            self.menu_rows()
                .into_iter()
                .enumerate()
                .map(|(row, (_, label, access))| {
                    div()
                        .id(("recycle-menu-a11y", row))
                        .a11y_menu_item(label, true, false, self.menu_row == Some(row))
                        .when_some(access, |d, access| {
                            gpui::StatefulInteractiveElement::aria_access_key(
                                d,
                                access_key_text(access),
                            )
                        })
                        .into_any_element()
                })
                .collect()
        } else {
            Vec::new()
        };
        Some(
            div()
                .id("recycle-menu-keys")
                .role(gpui::Role::Menu)
                .when(active, |d| d.aria_label(t!("a11y.context_menu").into_owned()))
                .children(told)
                .absolute()
                .size_0()
                // The same keys as the file list's menu (`explorer/menu.rs`).
                .key_context("ContextMenu")
                .track_focus(&self.menu_focus)
                .on_action(cx.listener(|this, _: &MenuUp, _, cx| this.menu_step(false, cx)))
                .on_action(cx.listener(|this, _: &MenuDown, _, cx| this.menu_step(true, cx)))
                .on_action(cx.listener(|this, _: &MenuHome, _, cx| {
                    this.menu_row = Some(0);
                    cx.notify();
                }))
                .on_action(cx.listener(|this, _: &MenuEnd, _, cx| {
                    this.menu_row = Some(this.menu_picks().len() - 1);
                    cx.notify();
                }))
                // No submenus: Left and Right do nothing.
                .on_action(|_: &MenuLeft, _, _| {})
                .on_action(|_: &MenuRight, _, _| {})
                .on_action(cx.listener(|this, _: &MenuConfirm, _, cx| this.menu_confirm(cx)))
                .on_action(cx.listener(|this, _: &MenuDismiss, _, cx| {
                    this.menu = None;
                    cx.notify();
                }))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    this.menu_key(event, cx);
                }))
                .into_any_element(),
        )
    }

    fn chosen(&self) -> Vec<RecycledItem> {
        self.selected
            .iter()
            .filter_map(|&ix| self.items.get(ix).cloned())
            .collect()
    }

    /// How many lines the list shows at once: what Page Up and Page Down move by.
    fn page_rows(&self) -> usize {
        let height = self.scroll.0.borrow().base_handle.bounds().size.height;
        ((height / self.line_h()).floor() as usize).max(1)
    }

    /// Moves the cursor (and the selection, as in the file list) by `step`: Up and Down a line,
    /// Left and Right an item in the Icons view (Details rows have nothing beside them).
    fn move_cursor(&mut self, step: Step, cx: &mut Context<Self>) {
        let rows = self.row_count();
        let across = self.per_line();
        let sideways = matches!(step, Step::Left | Step::Right);
        if rows == 0 || self.ask.is_some() || (sideways && across == 1) {
            return;
        }
        let last = rows - 1;
        let page = self.page_rows() * across;
        let next = match (self.cursor.and_then(|ix| self.row_of(ix)), step) {
            (_, Step::Last) => last,
            // No cursor yet: the first item, as the file list starts.
            (_, Step::First) | (None, _) => 0,
            // On the last line Down stays; on the line before a short last one it goes to the
            // last item.
            (Some(row), Step::Next) if row / across == last / across => row,
            (Some(row), Step::Next) => (row + across).min(last),
            (Some(row), Step::Prev) => row.checked_sub(across).unwrap_or(row),
            (Some(row), Step::Right) => (row + 1).min(last),
            (Some(row), Step::Left) => row.saturating_sub(1),
            (Some(row), Step::PageDown) => (row + page).min(last),
            (Some(row), Step::PageUp) => row.saturating_sub(page),
        };
        let Some(ix) = self.item_at(next) else {
            return;
        };
        self.cursor = Some(ix);
        self.selected = BTreeSet::from([ix]);
        let line = next / across;
        self.scroll.scroll_to_item(line, ScrollStrategy::Top);
        cx.notify();
    }

    /// A left press on the list: a row took it (and handles it as a click), or it is empty space,
    /// which clears the selection (unless Ctrl) and starts a rectangle.
    fn list_pressed(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.row_pressed) || self.ask.is_some() || self.menu.is_some() {
            return;
        }
        if !event.modifiers.control {
            self.selected.clear();
            self.cursor = None;
        }
        self.start_marquee(event.position, self.selected.clone(), None);
        self.notice = None;
        cx.notify();
    }

    /// A rectangle may be drawn from a press at `position`, from the selection `base`.
    fn start_marquee(
        &mut self,
        position: Point<Pixels>,
        base: BTreeSet<usize>,
        row: Option<usize>,
    ) {
        let offset = self.scroll.0.borrow().base_handle.offset();
        self.marquee = Some(Marquee {
            start: position - offset,
            current: position,
            base,
            dragging: false,
            row,
        });
    }

    /// A left press on item `ix`'s row or tile. On the blank space of a row that isn't selected it
    /// may draw a rectangle, as in a folder (#917, #1362); let go there, it is a click.
    fn row_press(
        &mut self,
        ix: usize,
        event: &MouseDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.row_pressed = true;
        self.after_marquee = false;
        if self.selected.contains(&ix)
            || crate::press_guard::is_double_click(event.click_count)
            || self.ask.is_some()
            || self.menu.is_some()
            || !self.press_on_blank(ix, event.position, window)
        {
            return;
        }
        let base = if event.modifiers.control {
            self.selected.clone()
        } else {
            BTreeSet::new()
        };
        self.start_marquee(event.position, base, Some(ix));
        cx.notify();
    }

    /// Whether a press at `position` on item `ix`'s row is on its blank space, rather than on its
    /// icon or the text of one of its columns, by the rule of a folder's rows. A tile has none.
    fn press_on_blank(&self, ix: usize, position: Point<Pixels>, window: &Window) -> bool {
        let Some(item) = self
            .items
            .get(ix)
            .filter(|_| self.view == ViewMode::Details)
        else {
            return false;
        };
        let list = self.list_bounds.get();
        let x = position.x - list.left() - theme::s_8() - theme::s_12();
        if x < px(0.) {
            return true;
        }
        // The icon and the gap after it are the item's.
        let gap = theme::s_12();
        if x < theme::icon() + gap {
            return false;
        }
        let from = from_width(list.size.width);
        let name = list.size.width - rows_fixed(from, None);
        let columns = [
            Some((Column::Name, name, false)),
            from.map(|width| (Column::From, width, false)),
            Some((Column::Deleted, crate::prefs::modified_width(), false)),
            Some((Column::Size, crate::prefs::size_width(), true)),
        ];
        let cells = columns.into_iter().flatten();
        beside_text(x - theme::icon(), gap, cells, |column| {
            let (text, size) = match column {
                Column::Name => (item.name.clone(), theme::fs_14()),
                Column::From => (item.from.display().to_string(), theme::fs_12()),
                Column::Deleted => (
                    self.deleted_text(item, crate::prefs::full_dates()),
                    theme::fs_12(),
                ),
                Column::Size => (size_text(item), theme::fs_12()),
            };
            text_width(window, &text, size, gpui::FontWeight::NORMAL)
        })
    }

    fn marquee_moved(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        // An item's drag that started anyway (the press moved on before the row was drawn without
        // it) wins over a rectangle from that row.
        if self.marquee.as_ref().is_some_and(|m| m.row.is_some()) && cx.has_active_drag() {
            self.marquee = None;
            cx.notify();
            return;
        }
        let handle = self.scroll.0.borrow().base_handle.clone();
        let offset = handle.offset();
        let view = self.list_bounds.get();
        let Some(marquee) = self.marquee.as_mut() else {
            return;
        };
        marquee.current = position;
        let moved = (position - (marquee.start + offset)).map(|v| v.abs());
        let threshold = cx.drag_threshold();
        if !marquee.dragging && moved.x < threshold.width && moved.y < threshold.height {
            return;
        }
        marquee.dragging = true;
        // Dragged past the list's top or bottom: scroll that way.
        let over = if position.y > view.bottom() {
            position.y - view.bottom()
        } else if position.y < view.top() {
            position.y - view.top()
        } else {
            px(0.)
        };
        if over != px(0.) {
            let max = handle.max_offset().y;
            let y = (offset.y - over * EDGE_SCROLL).min(px(0.)).max(-max);
            handle.set_offset(point(offset.x, y));
        }
        self.apply_marquee();
        cx.notify();
    }

    /// The selection: what it was before the drag (with Ctrl) and the rows or tiles the rectangle
    /// reaches.
    fn apply_marquee(&mut self) {
        let Some(marquee) = &self.marquee else {
            return;
        };
        let offset = self.scroll.0.borrow().base_handle.offset();
        let origin = self.list_bounds.get().origin;
        // Window positions to the list's content: rows start under its top padding.
        let a = marquee.start - origin;
        let b = marquee.current - origin - offset;
        let (top, bottom) = (a.y.min(b.y) - theme::s_4(), a.y.max(b.y) - theme::s_4());
        let height = self.line_h();
        let across = self.per_line();
        let columns = self.columns_between(a.x.min(b.x), a.x.max(b.x));
        let mut selected = marquee.base.clone();
        let mut last = None;
        if bottom >= px(0.) {
            let lines = self.row_count().div_ceil(across);
            let first = (top / height).floor().max(0.) as usize;
            let end = ((bottom / height).floor() as usize).min(lines.saturating_sub(1));
            for line in first..=end {
                for column in columns.clone() {
                    if let Some(ix) = self.item_at(line * across + column) {
                        selected.insert(ix);
                        last = Some(ix);
                    }
                }
            }
        }
        self.selected = selected;
        if last.is_some() {
            self.cursor = last;
        }
    }

    /// The columns of tiles a rectangle from `left` to `right` (in the list) reaches into, in the
    /// Icons view; a row of Details is reached wherever it is.
    fn columns_between(&self, left: Pixels, right: Pixels) -> Range<usize> {
        if self.view != ViewMode::Icons {
            return 0..1;
        }
        let (cols, first, gap) = self.grid;
        let width = self.icons.tile().w;
        let at = |c: usize| first + (width + gap) * c as f32;
        let start = (0..cols).find(|&c| at(c) + width > left).unwrap_or(cols);
        let last = (0..cols).rev().find(|&c| at(c) < right);
        start..last.map_or(start, |c| (c + 1).max(start))
    }

    fn marquee_released(&mut self, cx: &mut Context<Self>) {
        if let Some(marquee) = self.marquee.take() {
            // This runs before the click of the row it was drawn from.
            self.after_marquee = marquee.dragging && marquee.row.is_some();
            cx.notify();
        }
    }

    /// Measures the list, listens for the rectangle's moves and release anywhere in the window,
    /// and draws it.
    fn render_marquee(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let bounds = Rc::clone(&self.list_bounds);
        let active = self.marquee.is_some();
        let this = cx.entity();
        let measured = this.clone();
        let capture = canvas(
            move |b, _, cx| {
                // The columns that fit depend on the width, so a new width draws the page again.
                if bounds.replace(b).size.width != b.size.width {
                    measured.update(cx, |_, cx| cx.notify());
                }
            },
            move |_, (), window, _| {
                if !active {
                    return;
                }
                let target = this.clone();
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        target.update(cx, |this, cx| {
                            if e.pressed_button == Some(MouseButton::Left) {
                                this.marquee_moved(e.position, cx);
                            } else {
                                this.marquee_released(cx);
                            }
                        });
                    }
                });
                let target = this;
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        target.update(cx, Self::marquee_released);
                    }
                });
            },
        )
        .absolute()
        .size_full()
        .into_any_element();
        let mut out = vec![capture];
        if let Some(marquee) = self.marquee.as_ref().filter(|m| m.dragging) {
            let origin = self.list_bounds.get().origin;
            let offset = self.scroll.0.borrow().base_handle.offset();
            let start = marquee.start + offset - origin;
            let end = marquee.current - origin;
            out.extend(crate::explorer::marquee_box(
                start,
                end,
                self.list_bounds.get().size,
            ));
        }
        out
    }

    /// Ctrl+A: every item shown.
    fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selected = self.shown_items().collect();
        cx.notify();
    }

    /// Esc unwinds one level at a time (dialog -> menu or Sort flyout -> selection -> filter ->
    /// leave the page).
    fn close(&mut self, cx: &mut Context<Self>) {
        if self.ask.is_some() {
            self.dismiss_ask(cx);
        } else if self.menu.take().is_some() || self.close_sort(cx) {
            cx.notify();
        } else if !self.selected.is_empty() {
            self.selected.clear();
            cx.notify();
        } else if self.filter.is_active() {
            self.search.update(cx, SearchBox::clear);
        } else {
            cx.emit(RecycleEvent::Close);
        }
    }

    fn restore_chosen(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        let items = self.chosen();
        self.run(Job::Restore, items, None, cx);
    }

    /// Moves `items` out of the bin into the folder `dest`, as File Explorer does when they are
    /// dragged to a folder or cut and pasted there (#739): each keeps its original name. Done as
    /// a restore is: in the background, counted in the status line, errors in the message.
    pub(crate) fn restore_to(
        &mut self,
        items: Vec<RecycledItem>,
        dest: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.menu = None;
        self.run(Job::Restore, items, Some(dest), cx);
    }

    /// What a drag that starts on item `ix` carries: the selection if the item is in it, else the
    /// item alone, as in the file list.
    pub(crate) fn drag_items(&self, ix: usize) -> Vec<RecycledItem> {
        if self.selected.contains(&ix) {
            self.chosen()
        } else {
            self.items.get(ix).cloned().into_iter().collect()
        }
    }

    /// Tells the page which tab it is in, whose list hears the drops of what is dragged out of it.
    pub(crate) fn set_runner(&mut self, runner: WeakEntity<Explorer>) {
        self.runner = Some(runner);
    }

    /// Ctrl+X, or Cut in the menu: the selection waits to be pasted into a folder, which restores
    /// it there (#739). The clipboard gets the names as text, so only Arke's folders paste them.
    fn cut_chosen(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        let items = self.chosen();
        if items.is_empty() || Self::busy(cx).is_some() || self.ask.is_some() {
            cx.notify();
            return;
        }
        let names = items
            .iter()
            .map(|item| item.name.as_str())
            .collect::<Vec<_>>()
            .join("\r\n");
        let items = Arc::new(items);
        let shell = Arc::clone(&self.shell);
        let (tx, rx) = flume::bounded(1);
        spawn_thread("recycle-cut", move || {
            let set = shell.set_clipboard_text(&names);
            let _ = tx.send(set.map(|()| shell.clipboard_seq()));
        });
        cx.spawn(async move |this, cx| {
            let Ok(set) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                match set {
                    Ok(seq) => cx.set_global(BinCut { seq, items }),
                    Err(error) => {
                        this.failure_keys.take = true;
                        this.failure = Some(t!("clip.failed", error = error).into_owned().into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Asks about the whole bin without showing the page ([`Self::only_asks`]); the keyboard is in
    /// `back`, what the window shows, until the question is up and after it.
    pub(crate) fn ask_only(
        shell: Arc<dyn Shell>,
        job: Job,
        back: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::new(shell, None, window, cx);
        window.focus(&back, cx);
        this.focus = back;
        this.only_asks = true;
        this.ask_whole(job, cx);
        this
    }

    /// Empty Recycle Bin or Restore all, asked for from outside the page (the sidebar's row
    /// menu, #679): asks as the page's own buttons do, once the whole bin is listed (those
    /// buttons wait for it too, since they act on all of it).
    pub(crate) fn ask_whole(&mut self, job: Job, cx: &mut Context<Self>) {
        if self.complete {
            self.ask_all(job, cx);
        } else {
            self.queued_ask = Some(job);
            cx.notify();
        }
    }

    /// Asks about all of the bin's items, if the page offers that now (as its buttons do).
    fn ask_all(&mut self, job: Job, cx: &mut Context<Self>) {
        if self.whole_bin_offered(cx) {
            self.ask(job, self.items.clone(), true, cx);
        } else if self.only_asks {
            let empty = self.items.is_empty();
            let empty = empty.then(|| t!("recycle.empty").into_owned().into());
            cx.emit(RecycleEvent::Asked(Ok(empty)));
        }
    }

    fn ask_purge_chosen(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        let items = self.chosen();
        self.ask(Job::Purge, items, false, cx);
    }

    fn ask(&mut self, job: Job, items: Vec<RecycledItem>, all: bool, cx: &mut Context<Self>) {
        // One question at a time: Delete again while it asks doesn't ask anew.
        if items.is_empty() || Self::busy(cx).is_some() || self.ask.is_some() {
            cx.notify();
            return;
        }
        self.ask_keys.keys.let_go();
        self.ask = Some(Ask { job, items, all });
        cx.notify();
    }

    /// The open confirmation's keys, for the folder's confirmation keys (`confirm_keys`).
    fn open_ask_keys(&mut self) -> Option<&mut ConfirmKeys> {
        self.ask.as_ref()?;
        Some(&mut self.ask_keys.keys)
    }

    /// A button of the confirmation pressed from the keyboard (Enter, Space, Y, N, Esc), as its
    /// click does.
    fn press_ask(&mut self, button: ConfirmButton, _: &mut Window, cx: &mut Context<Self>) {
        match button {
            ConfirmButton::Ok => {
                if let Some(ask) = self.ask.take() {
                    self.run(ask.job, ask.items, None, cx);
                }
                cx.notify();
            }
            ConfirmButton::Cancel => self.dismiss_ask(cx),
            // It has only those two.
            ConfirmButton::Between => {}
        }
    }

    /// Enter: the question asked, or else the item's menu (Restore, its original location,
    /// Delete permanently), so Enter on a deleted item does something a screen reader user can
    /// follow (#795). File Explorer shows the item's properties; Arke has no such page for a
    /// deleted item, and its menu holds everything that can be done with one.
    fn confirm(&mut self, cx: &mut Context<Self>) {
        if let Some(ask) = self.ask.take() {
            self.run(ask.job, ask.items, None, cx);
        } else if self.menu.is_none() {
            self.menu_from_keys(cx);
        }
    }

    fn open_origin(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        if let Some(item) = self.chosen().into_iter().next() {
            cx.emit(RecycleEvent::OpenFolder(item.from));
        }
        cx.notify();
    }

    /// Restore or permanently delete in the background, then reload and report the count in the
    /// command bar. A permanent delete is Arke's own (no Windows dialogs): it is listed in the
    /// operation center and shows a progress toast with Cancel; failures stay in an error toast.
    ///
    /// A restore with a folder (`to`) moves the items there instead of back where they were
    /// deleted from ([`Self::restore_to`]).
    fn run(
        &mut self,
        job: Job,
        items: Vec<RecycledItem>,
        to: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() || Self::busy(cx).is_some() {
            return;
        }
        self.notice = None;
        self.failure = None;
        self.admin = None;
        // A permanent delete refused for lack of permission asks to go on as administrator
        // (#1218); not when the page only asks for another one.
        let asked = (job == Job::Purge && !self.only_asks).then(|| items.clone());
        let shell = Arc::clone(&self.shell);
        let owner = self.owner;
        let count = items.len();
        // Where each item was deleted from, to tell which of them a failed purge still holds.
        let origins: Vec<PathBuf> = items.iter().map(|i| i.from.join(&i.name)).collect();
        let (center_job, progress) = if job == Job::Purge {
            let subject = items.first().map(|item| (item.name.clone(), count));
            let (id, progress) = OpCenter::begin(cx, PURGE_VERB, subject);
            (Some(id), progress)
        } else {
            (None, Arc::new(OpProgress::default()))
        };
        cx.set_global(Running(Some((job, Arc::clone(&progress)))));
        cx.notify();
        let (tx, rx) = flume::bounded(1);
        spawn_thread("recycle-op", move || {
            let restoring =
                (job == Job::Restore).then(|| Restoring::of(&items, to.as_deref(), &*shell));
            let result = match (job, &to) {
                (Job::Restore, Some(dest)) => shell.recycle_restore_to(&items, dest, owner),
                (Job::Restore, None) => shell.recycle_restore(&items, owner),
                (Job::Purge, _) => shell.recycle_purge(&items, &progress),
            };
            let _ = tx.send((result, restoring.map(Restoring::over)));
        });
        cx.spawn(async move |this, cx| {
            let (result, restored) = match rx.recv_async().await {
                Ok((result, restored)) => (Ok(result), restored),
                Err(gone) => (Err(gone), None),
            };
            // Cancelled after some items failed or with one half deleted: both are said.
            let stopped = matches!(result, Ok(Err(ShellError::Stopped { .. })));
            // Some items deleted and some not: both counts are said (#899).
            let tally = match &result {
                Ok(Err(ShellError::Items { failed })) if job == Job::Purge => {
                    Some(purge_tally(&origins, failed))
                }
                _ => None,
            };
            let refused = match (&result, &asked) {
                (Ok(Err(ShellError::Items { failed })), Some(asked)) => {
                    Some((admin::refused(asked, failed), admin::only_refused(failed)))
                }
                _ => None,
            };
            let result = match result {
                Ok(result) => result.map_err(|e| e.to_string()),
                // The thread died without an answer.
                Err(_) => Err(t!("ops.crashed").into_owned()),
            };
            // Recorded even if the page was closed meanwhile.
            cx.update(|cx| {
                cx.set_global(Running(None));
                if let Some(id) = center_job {
                    OpCenter::finish(cx, id, PURGE_VERB, &result);
                }
                if let Some(restored) = restored {
                    restored.record(cx);
                }
            });
            let _ = this.update(cx, |this, cx| {
                this.notice = job_notice(job, count, &result, stopped, tally);
                this.failure_keys.take = result.is_err();
                this.failure = result.err().map(|why| {
                    if stopped {
                        return why.into();
                    }
                    let op = match job {
                        Job::Restore => t!("recycle.restore"),
                        Job::Purge => t!(PURGE_VERB),
                    };
                    t!("ops.failed", op = op, error = why).into_owned().into()
                });
                if let Some((refused, only)) = refused {
                    this.ask_admin(refused, only);
                }
                this.selected.clear();
                this.cursor = None;
                if this.only_asks {
                    let said = match this.failure.take() {
                        Some(why) => Err(why),
                        None => Ok(this.notice.take()),
                    };
                    cx.emit(RecycleEvent::Asked(said));
                } else {
                    this.reload(cx);
                }
                cx.emit(RecycleEvent::Changed);
                cx.notify();
            });
        })
        .detach();
    }
}

/// What the page says once a restore or permanent delete of `count` items ended with `result`:
/// done, cancelled (`stopped`: after some items failed), or how many went when some failed
/// (`tally`, #899). `None` when the failure says it all, or a restore was cancelled in Windows'
/// own dialog.
fn job_notice(
    job: Job,
    count: usize,
    result: &Result<OpOutcome, String>,
    stopped: bool,
    tally: Option<(usize, usize)>,
) -> Option<SharedString> {
    let cancelled = || Some(t!("ops.cancelled", op = t!(PURGE_VERB)).into_owned().into());
    match result {
        Ok(OpOutcome::Done) => Some(
            match job {
                Job::Restore => tn!("recycle.restored", count),
                Job::Purge => tn!("recycle.purged", count),
            }
            .into_owned()
            .into(),
        ),
        Ok(OpOutcome::Cancelled) => match job {
            Job::Purge => cancelled(),
            // The user canceled in the Windows dialog; no need to say it again.
            Job::Restore => None,
        },
        Err(_) if stopped => cancelled(),
        Err(_) => tally
            .filter(|&(deleted, _)| deleted > 0)
            .map(|(deleted, failed)| {
                tn!("recycle.purged_partial", deleted, failed = failed)
                    .into_owned()
                    .into()
            }),
    }
}

/// How a permanent delete of `origins` (each item's original path) ended when some items failed:
/// the items that went, and the items with at least one failure at or inside their path. A folder
/// that failed on one file inside counts once.
fn purge_tally(origins: &[PathBuf], failed: &[ItemFailure]) -> (usize, usize) {
    let held = origins
        .iter()
        .filter(|origin| {
            failed
                .iter()
                .any(|f| arke_core::path::is_within(&f.path, origin))
        })
        .count();
    (origins.len() - held, held)
}

impl Render for RecycleBin {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::redraw::drawing(cx.entity_id());
        if self.only_asks {
            self.sync_ask_keys(window, cx);
            // As big as the window, which the question is centered in.
            return div()
                .absolute()
                .inset_0()
                .children(self.render_ask(cx))
                .into_any_element();
        }
        self.render_page(window, cx)
    }
}

impl RecycleBin {
    fn render_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.scale = window.scale_factor();
        // What the rows ask of the media cache this frame replaces what they asked before.
        if let Some(media) = &self.media {
            let (window_id, view) = (window.window_handle().window_id(), cx.entity_id());
            media.update(cx, |m, cx| m.drawing(window_id, view, cx));
        }
        self.sync_menu_keys(window, cx);
        self.sync_ask_keys(window, cx);
        self.sync_failure_keys(window, cx);
        // The original location column shows while the list leaves Name its minimum beside it,
        // however wide the window is: a sidebar or a dragged column takes room too (#1948).
        let from = from_width(self.list_width(window));
        if self.view == ViewMode::Icons {
            self.lay_out_grid(window);
        }
        if std::mem::take(&mut self.recenter)
            && let Some(row) = self.cursor.and_then(|ix| self.row_of(ix))
        {
            let line = row / self.per_line();
            self.scroll.scroll_to_item(line, ScrollStrategy::Center);
        }
        let body = self.render_body(from, cx);
        let page = div()
            .id("recycle-bin")
            .a11y_list(|| t!("recycle.title").into_owned(), self.row_count())
            .key_context(if self.keys_in_bar(window) {
                CONTEXT
            } else {
                PAGE_CONTEXTS
            })
            .track_focus(&self.focus);
        Self::key_actions(page, cx)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_bar(window, cx))
            .children(self.render_unreadable())
            // Tiles have no columns to head, as in a folder (#1042).
            .when(
                !self.items.is_empty() && self.view == ViewMode::Details,
                |d| d.child(self.render_header(from, cx)),
            )
            .child(body)
            .children(self.render_toasts(cx))
            .children(self.render_menu(window, cx))
            .children(self.render_menu_keys(cx))
            .children(self.render_ask(cx))
            .into_any_element()
    }

    /// The Icons view's grid across the list as it was laid out last (before the first layout,
    /// across the window), as a folder's grid is laid out.
    fn lay_out_grid(&mut self, window: &Window) {
        self.grid = grid_columns(self.list_width(window), self.icons.tile().w);
    }

    /// The list's width as it was laid out last (before the first layout, the window's).
    fn list_width(&self, window: &Window) -> Pixels {
        let laid = self.list_bounds.get().size.width;
        if laid > px(0.) {
            laid
        } else {
            window.viewport_size().width
        }
    }

    /// What shows under the header: the rows or tiles, or why there are none.
    fn render_body(&mut self, from: Option<Pixels>, cx: &mut Context<Self>) -> AnyElement {
        if let Some(error) = self.error.clone().filter(|_| self.items.is_empty()) {
            return message(Icon::Trash, error, None);
        }
        if self.shows_loading() {
            return message(Icon::Trash, t!("recycle.loading").into_owned().into(), None);
        }
        if self.items.is_empty() {
            // Not empty, when what it holds couldn't be read.
            if self.unreadable > 0 {
                let title = tn!("recycle.unreadable", self.unreadable);
                return message(Icon::Trash, title.into_owned().into(), None);
            }
            return message(
                Icon::Trash,
                t!("recycle.empty").into_owned().into(),
                Some(t!("recycle.empty_hint").into_owned().into()),
            );
        }
        if self.row_count() == 0 {
            return message(Icon::Search, t!("list.no_match").into_owned().into(), None);
        }
        let tiles = self.view == ViewMode::Icons;
        let lines = self.row_count().div_ceil(self.per_line());
        let list = uniform_list(
            "recycle-rows",
            lines,
            cx.processor(move |this, range: Range<usize>, _, cx| {
                if tiles {
                    this.render_tiles(range, cx)
                } else {
                    this.render_rows(range, from, cx)
                }
            }),
        )
        .track_scroll(&self.scroll)
        .pt(theme::s_4())
        .flex_1();
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .debug_selector(|| "recycle-list".to_owned())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.list_pressed(event, cx);
                }),
            )
            .child(list)
            .children(self.render_marquee(cx))
            .child(Self::zoom_capture(cx))
            .child(crate::scrollbar::scrollbar(
                self.scroll.0.borrow().base_handle.clone(),
                Rc::clone(&self.scrollbar_drag),
            ))
            .into_any_element()
    }

    /// Ctrl+wheel and a touchpad pinch over the list step the icon size, as over a folder's
    /// (#1042): taken before the list scrolls.
    fn zoom_capture(cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity();
        canvas(
            |bounds, _, _| bounds,
            move |_, bounds, window, _| {
                let pinched = this.clone();
                window.on_mouse_event(move |e: &PinchEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture || !bounds.contains(&e.position) {
                        return;
                    }
                    let used = pinched.update(cx, |this, cx| {
                        if e.phase == TouchPhase::Started {
                            // A gesture starts from nothing, whatever a wheel left over.
                            this.wheel = 0.;
                        }
                        this.zoom_by(e.delta / PINCH_PER_STEP, cx)
                    });
                    if used {
                        cx.stop_propagation();
                    }
                });
                window.on_mouse_event(move |e: &ScrollEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture
                        || !e.modifiers.control
                        || e.modifiers.alt
                        || e.modifiers.shift
                        || !bounds.contains(&e.position)
                    {
                        return;
                    }
                    let notches = wheel_notches(e.delta, lines_per_notch());
                    if this.update(cx, |this, cx| this.zoom_by(notches, cx)) {
                        cx.stop_propagation();
                    }
                });
            },
        )
        .absolute()
        .size_full()
        .into_any_element()
    }

    /// The page's keys: those of its list and a folder's view keys.
    fn key_actions(
        page: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        page.on_action(cx.listener(|this, _: &RecycleClose, _, cx| this.close(cx)))
            .on_action(cx.listener(|this, _: &RecycleSelectAll, _, cx| this.select_all(cx)))
            .on_action(cx.listener(|this, _: &RecyclePurge, _, cx| this.ask_purge_chosen(cx)))
            .on_action(cx.listener(|this, _: &RecycleCut, _, cx| this.cut_chosen(cx)))
            .on_action(cx.listener(|this, _: &RecycleReload, _, cx| this.reload(cx)))
            .on_action(cx.listener(|this, _: &RecycleUp, _, cx| {
                this.move_cursor(Step::Prev, cx);
            }))
            .on_action(cx.listener(|this, _: &RecycleDown, _, cx| {
                this.move_cursor(Step::Next, cx);
            }))
            .on_action(cx.listener(|this, _: &RecycleFirst, _, cx| {
                this.move_cursor(Step::First, cx);
            }))
            .on_action(cx.listener(|this, _: &RecycleLast, _, cx| {
                this.move_cursor(Step::Last, cx);
            }))
            .on_action(cx.listener(|this, _: &RecyclePageUp, _, cx| {
                this.move_cursor(Step::PageUp, cx);
            }))
            .on_action(cx.listener(|this, _: &RecyclePageDown, _, cx| {
                this.move_cursor(Step::PageDown, cx);
            }))
            .on_action(cx.listener(|this, _: &RecycleLeft, _, cx| {
                this.move_cursor(Step::Left, cx);
            }))
            .on_action(cx.listener(|this, _: &RecycleRight, _, cx| {
                this.move_cursor(Step::Right, cx);
            }))
            .on_action(cx.listener(|this, _: &RecycleConfirm, _, cx| this.confirm(cx)))
            .on_action(cx.listener(|this, _: &RecycleMenu, _, cx| this.menu_from_keys(cx)))
            .on_action(cx.listener(|this, _: &ViewDetails, _, cx| {
                this.show_view(ViewMode::Details, None, cx);
            }))
            .on_action(cx.listener(|this, _: &ViewIconsExtraLarge, _, cx| {
                this.show_view(ViewMode::Icons, Some(IconSize::EXTRA_LARGE), cx);
            }))
            .on_action(cx.listener(|this, _: &ViewIcons, _, cx| {
                this.show_view(ViewMode::Icons, Some(IconSize::LARGE), cx);
            }))
            .on_action(cx.listener(|this, _: &ViewIconsMedium, _, cx| {
                this.show_view(ViewMode::Icons, Some(IconSize::MEDIUM), cx);
            }))
            .on_action(cx.listener(|this, _: &ViewIconsSmall, _, cx| {
                this.show_view(ViewMode::Icons, Some(IconSize::SMALL), cx);
            }))
    }
}

impl RecycleBin {
    /// Command bar status: what's running or just finished, otherwise item count and size.
    fn status(&self, cx: &App) -> SharedString {
        // While filtered: the items shown.
        let total: u64 = self.shown_items().map(|ix| self.items[ix].size).sum();
        let chosen: u64 = self
            .selected
            .iter()
            .filter_map(|&ix| self.items.get(ix))
            .map(|item| item.size)
            .sum();
        match (Self::busy(cx), &self.notice) {
            (Some(Job::Restore), _) => t!("recycle.restoring").into_owned().into(),
            (Some(Job::Purge), _) => t!("recycle.purging").into_owned().into(),
            (None, Some(notice)) => notice.clone(),
            (None, None) if self.items.is_empty() => SharedString::default(),
            (None, None) if !self.selected.is_empty() => t!(
                "recycle.selected",
                count = format_count(self.selected.len()),
                size = format_size(chosen)
            )
            .into_owned()
            .into(),
            // The first items of a big bin show while the rest is read.
            (None, None) if self.listing.as_ref().is_some_and(|l| l.pending.is_none()) => {
                tn!("recycle.listing", self.items.len()).into_owned().into()
            }
            (None, None) => tn!(
                "recycle.summary",
                self.row_count(),
                size = format_size(total)
            )
            .into_owned()
            .into(),
        }
    }

    /// How many items' records couldn't be read, on a line of its own under the command bar,
    /// whose buttons leave no room for it beside the count. With no items at all it stands in
    /// place of the list ([`Self::render_body`]).
    fn render_unreadable(&self) -> Option<AnyElement> {
        if self.unreadable == 0 || self.items.is_empty() {
            return None;
        }
        let said: SharedString = tn!("recycle.unreadable", self.unreadable)
            .into_owned()
            .into();
        Some(
            div()
                .id("recycle-unreadable")
                .debug_selector(|| "recycle-unreadable".to_owned())
                .a11y_text({
                    let said = said.clone();
                    move || said.to_string()
                })
                .flex_none()
                .px(theme::s_20())
                .py(theme::s_8())
                .border_b_1()
                .border_color(theme::line())
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .child(said)
                .into_any_element(),
        )
    }

    /// Closes the error message; the keyboard on its Close goes back to the items.
    fn close_failure(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.failure = None;
        if self.failure_keys.close.is_focused(window) {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    /// Each frame: a failed restore or delete puts the keyboard on the message's Close when it
    /// was on the items, and a Close that is gone gives it back (#795).
    fn sync_failure_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let take = std::mem::take(&mut self.failure_keys.take);
        if self.failure.is_none() {
            if self.failure_keys.close.is_focused(window) {
                window.focus(&self.focus, cx);
            }
            return;
        }
        if take && self.focus.is_focused(window) {
            window.focus(&self.failure_keys.close, cx);
        }
    }

    /// Whether the page may have notices of its own up ([`Self::render_toasts`]).
    pub(crate) fn has_toasts(&self, cx: &App) -> bool {
        Self::progress(cx).is_some() || self.admin.is_some() || self.failure.is_some()
    }

    /// Bottom right, like the file list's: the running permanent delete (progress, Cancel) and
    /// what failed (Close).
    fn render_toasts(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mut toasts: Vec<AnyElement> = Vec::new();
        if let Some(progress) = &Self::progress(cx) {
            // Like the file list: a short delete is only in the operation center.
            crate::op_center::ToastDelays::track(cx, "purge", true);
            let view = cx.entity_id();
            if crate::op_center::ToastDelays::shown(cx, view, "purge") {
                toasts.push(Explorer::op_toast(progress, PURGE_VERB, cx));
            }
        } else {
            crate::op_center::ToastDelays::track(cx, "purge", false);
        }
        toasts.extend(self.admin_card(cx));
        if let Some(failure) = &self.failure {
            toasts.push(
                div()
                    .key_context(TOAST_CONTEXT)
                    .on_action(cx.listener(|this, _: &RecycleToastPress, window, cx| {
                        this.close_failure(window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &RecycleToastLeave, window, cx| {
                        window.focus(&this.focus, cx);
                        cx.notify();
                    }))
                    .child(crate::explorer::error_toast_keyed(
                        "recycle-error",
                        failure.to_string(),
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.close_failure(window, cx);
                        }),
                        &self.failure_keys.close,
                    ))
                    .into_any_element(),
            );
        }
        if toasts.is_empty() {
            return None;
        }
        Some(
            div()
                .absolute()
                .right(theme::s_16())
                .bottom(theme::s_16())
                .w(crate::explorer::toast_width())
                .flex()
                .flex_col()
                .gap(theme::s_8())
                .children(toasts)
                .into_any_element(),
        )
    }

    /// Command bar: status on the left, actions on the right.
    fn render_commands(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let status = self.status(cx);
        let idle = Self::busy(cx).is_none();
        let some = idle && !self.selected.is_empty();
        let any = self.whole_bin_offered(cx);
        div()
            .id("recycle-commands")
            .a11y(gpui::Role::Toolbar, t!("a11y.toolbar"))
            .flex_none()
            .h(theme::h_ctx())
            .px(theme::s_12())
            .flex()
            .items_center()
            .gap(theme::s_4())
            .border_b_1()
            .border_color(theme::line())
            .child(
                div()
                    .id("recycle-status")
                    // What is running, what just finished or failed, and the count: a screen
                    // reader user needs it as much as a sighted one.
                    .a11y_text({
                        let status = status.clone();
                        move || status.to_string()
                    })
                    .flex_1()
                    .min_w_0()
                    .px(theme::s_8())
                    .truncate()
                    .text_color(theme::text_muted())
                    .child(status),
            )
            .child(
                command(
                    "recycle-restore",
                    Icon::Restore,
                    t!("recycle.restore"),
                    some,
                    false,
                )
                .when(some, |d| {
                    d.toolbar_button(
                        "recycle-restore",
                        cx.listener(|this, _: &ClickEvent, _, cx| this.restore_chosen(cx)),
                    )
                }),
            )
            .child(
                command(
                    "recycle-purge",
                    Icon::Trash,
                    t!("recycle.purge"),
                    some,
                    true,
                )
                .when(some, |d| {
                    d.toolbar_button(
                        "recycle-purge",
                        cx.listener(|this, _: &ClickEvent, _, cx| this.ask_purge_chosen(cx)),
                    )
                }),
            )
            .child(vertical_divider())
            .child(
                command(
                    "recycle-restore-all",
                    Icon::Restore,
                    t!("recycle.restore_all"),
                    any,
                    false,
                )
                .when(any, |d| {
                    d.toolbar_button(
                        "recycle-restore-all",
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.ask(Job::Restore, this.items.clone(), true, cx);
                        }),
                    )
                }),
            )
            .child(
                command(
                    "recycle-empty",
                    Icon::Trash,
                    t!("recycle.empty_bin"),
                    any,
                    true,
                )
                .when(any, |d| {
                    d.toolbar_button(
                        "recycle-empty",
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.ask(Job::Purge, this.items.clone(), true, cx);
                        }),
                    )
                }),
            )
            .child(vertical_divider())
            .child(self.render_sort(window, cx))
            .child(self.render_views(cx))
    }

    /// The views the bin has (#1042), as a folder's view switcher draws them at the end of its
    /// bar: Details, and Icons at the size the bin last had. Columns opens folders, which the bin
    /// can't; List and the photo wall aren't offered here.
    fn render_views(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let details = self.view == ViewMode::Details;
        crate::components::Segmented::new()
            .into_div()
            .debug_selector(|| "recycle-views".to_owned())
            .flex_none()
            .items_center()
            .child(view_segment(
                "recycle-view-details",
                Icon::ViewList,
                details,
                crate::commands::with_key(t!("ctx.view_details"), "view_details", cx),
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.show_view(ViewMode::Details, None, cx);
                }),
            ))
            .child(view_segment(
                "recycle-view-icons",
                Icon::ViewGrid,
                !details,
                self.icons.tooltip(cx),
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.show_view(ViewMode::Icons, None, cx);
                }),
            ))
    }

    fn render_header(&self, from: Option<Pixels>, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(theme::h_header())
            .mx(theme::s_8())
            .px(theme::s_12())
            .gap(theme::s_12())
            .border_b_1()
            .border_color(theme::line())
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(div().w(theme::icon()).flex_none())
            .child(self.header_cell(Column::Name, None, cx))
            .when_some(from, |d, width| {
                d.child(self.header_cell(Column::From, Some(width), cx))
            })
            .child(self.header_cell(Column::Deleted, Some(crate::prefs::modified_width()), cx))
            .child(self.header_cell(Column::Size, Some(crate::prefs::size_width()), cx))
    }

    fn header_cell(
        &self,
        column: Column,
        width: Option<Pixels>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.sort.0 == column;
        let arrow = active.then(|| {
            svg()
                .path(Icon::ChevronRight.path())
                .size(theme::icon_sm())
                .flex_none()
                .text_color(theme::text_muted())
                .with_transformation(gpui::Transformation::rotate(gpui::radians(
                    if self.sort.1 {
                        -std::f32::consts::FRAC_PI_2
                    } else {
                        std::f32::consts::FRAC_PI_2
                    },
                )))
        });
        let label: SharedString = column.label().into();
        let cell = div()
            .id(SharedString::from(format!("recycle-header-{column:?}")))
            .debug_selector(move || format!("recycle-header-{column:?}"))
            .a11y_column_header(label.clone(), active.then_some(self.sort.1))
            .flex()
            .h_full()
            .items_center()
            .gap(theme::s_4())
            .cursor_pointer()
            .hover(|s| s.text_color(theme::text()))
            .when(active, |d| {
                d.text_color(theme::text_muted())
                    .font_weight(theme::FW_STRONG)
            })
            .child(label)
            .children(arrow)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.set_sort(column, cx);
            }));
        match width {
            Some(w) => {
                let cell = if column == Column::Size {
                    cell.w(w).flex_none().justify_end()
                } else {
                    cell.w(w).flex_none()
                };
                // The same widths the Details view and the search results keep.
                let resize = match column {
                    Column::From => crate::prefs::Col::Location,
                    Column::Deleted => crate::prefs::Col::Modified,
                    Column::Size => crate::prefs::Col::Size,
                    Column::Name => return cell.into_any_element(),
                };
                cell.relative()
                    .child(self.column_resize_handle(resize, cx))
                    .into_any_element()
            }
            // A narrow Name cuts its label; it never draws over the next header.
            None => cell.flex_1().min_w_0().overflow_hidden().into_any_element(),
        }
    }

    /// Divider in the gap before a column, on its left edge: the name takes what is left, so the
    /// columns sit against the right edge and dragging it left widens the column. Like the Details
    /// view's dividers; a double-click gives the column its default width back.
    fn column_resize_handle(
        &self,
        col: crate::prefs::Col,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        use crate::splitter::{DragEnd, Look, Splitter};
        // Columns are 12 px apart: the divider sits in the middle, 8 px wide for an easy grab.
        let hit = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(-10.))
            .w(theme::scaled_px(8.))
            .flex()
            .justify_center();
        let line = div()
            .w(px(1.))
            .h(theme::scaled_px(14.))
            .my_auto()
            .bg(theme::line());
        let dragging = self.col_drag.is_some_and(|d| d.0 == col);
        Splitter::new(
            ("recycle-col-resize", col as usize),
            gpui::CursorStyle::ResizeLeftRight,
        )
        .look(Look::Subtle)
        .dragging(dragging)
        .on_start(cx.listener(move |this, e: &MouseDownEvent, window, _| {
            // From the width on screen, which can be less than the one it was given.
            let drawn = (col == crate::prefs::Col::Location)
                .then(|| from_width(this.list_width(window)))
                .flatten();
            let start = drawn.unwrap_or_else(|| crate::prefs::width(col));
            this.col_drag = Some((col, e.position.x, start));
        }))
        .on_double_click(cx.listener(move |_, _: &MouseDownEvent, _, cx| {
            crate::prefs::set_width(col, None, cx);
            crate::prefs::save_widths(cx);
        }))
        // The column's right edge stays put, its left edge follows the pointer.
        .on_drag(cx.listener(move |this, e: &MouseMoveEvent, window, cx| {
            if let Some((c, from, start)) = this.col_drag
                && c == col
            {
                // Name keeps its minimum: the column grows only into the room the others leave.
                let list = this.list_width(window);
                // Whole pixels, as widths are kept: rounded up, a column would take more than that.
                let room = (list - name_min() - rows_fixed(from_width(list), Some(col))).floor();
                let wanted = start + from - e.position.x;
                let width = if wanted > start { wanted.min(room.max(start)) } else { wanted };
                crate::prefs::set_width(col, Some(width), cx);
                cx.notify();
            }
        }))
        .on_end(cx.listener(|this, _: &DragEnd, _, cx| {
            if this.col_drag.take().is_some() {
                crate::prefs::save_widths(cx);
                cx.notify();
            }
        }))
        .render(hit, line)
    }

    /// Cut items are drawn faded while the clipboard still holds them, like the file list's.
    fn cut_items(&self, cx: &App) -> Option<Arc<Vec<RecycledItem>>> {
        cx.try_global::<BinCut>()
            .filter(|cut| cut.seq == self.shell.clipboard_seq())
            .map(|cut| Arc::clone(&cut.items))
    }

    /// When `item` was deleted, as dates are shown: in full, or short.
    fn deleted_text(&self, item: &RecycledItem, full: bool) -> String {
        item.deleted.map_or_else(String::new, |time| {
            if full {
                self.shell.format_time(time)
            } else {
                self.shell.format_time_short(time)
            }
        })
    }

    /// A row's or a tile's presses and drag: a click selects, a right press opens the menu, and
    /// dragged to a folder the item is moved out of the bin there (#739), unless the press was on
    /// a row's blank space and draws a rectangle ([`Self::row_press`]).
    fn item_events(
        &self,
        el: gpui::Stateful<gpui::Div>,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let page = cx.weak_entity();
        let drawing = self.marquee.as_ref().is_some_and(|m| m.row == Some(ix));
        let drag = self
            .runner
            .clone()
            .filter(|_| !drawing)
            .map(|source| DraggedFiles::from_recycled(source, RecycledDrag { page, ix }));
        el.when_some(drag, |d, dragged| {
            d.on_drag(dragged, |dragged, grab, _, cx| {
                let preview = DragPreview::start(dragged, grab, cx);
                cx.new(|_| preview)
            })
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                this.row_press(ix, event, window, cx);
            }),
        )
        .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
            this.click_row(ix, event, cx);
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                this.open_menu(ix, event.position, cx);
            }),
        )
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        from: Option<Pixels>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let full_dates = crate::prefs::full_dates();
        let images = self.row_images(&range, theme::icon(), theme::icon(), cx);
        let cut_items = self.cut_items(cx);
        let cut: std::collections::HashSet<&str> =
            cut_items.as_deref().map_or_else(Default::default, |items| {
                items.iter().map(|item| item.now.as_str()).collect()
            });
        let first = range.start;
        range
            .filter_map(|row| {
                let ix = self.item_at(row)?;
                let item = self.items.get(ix)?;
                let selected = self.selected.contains(&ix);
                let faded = cut.contains(item.now.as_str());
                let image = images.get(row - first).cloned().flatten();
                let deleted = self.deleted_text(item, full_dates);
                let size = size_text(item);
                // The outer box fills the list width with side margins; the inner one is the row
                // (columns aligned with the header).
                let label = || item_a11y_label(item, &deleted, &size);
                let row = div()
                    .id(("recycle-row", ix))
                    .a11y_item(row, selected, self.cursor == Some(ix), label)
                    .relative()
                    .w_full()
                    .h(theme::h_row())
                    .px(theme::s_12())
                    .gap(theme::s_12())
                    .flex()
                    .items_center()
                    .rounded(theme::r_8())
                    .when(selected, |d| d.bg(theme::selection()))
                    .when(!selected, |d| d.hover(|s| s.bg(theme::wash())))
                    .when(faded, |d| d.opacity(0.5))
                    .children(self.cursor_probe(ix))
                    .child(entry_visual(
                        &row_entry(item),
                        image,
                        theme::icon(),
                        theme::icon(),
                        self.scale,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(item.name.clone())),
                    )
                    .when_some(from, |d, width| {
                        d.child(
                            // A long path loses its middle, as search results' Location does
                            // (#625): the drive stays, and so does the folder it was in (#1218).
                            crate::explorer::location_box(width)
                                .debug_selector(move || format!("recycle-from-{ix}"))
                                .child(SharedString::from(item.from.display().to_string())),
                        )
                    })
                    .child(
                        // The file list's date cell: one line, ending in "…" when the column is
                        // narrower than the date (#1304: it wrapped to two lines).
                        crate::explorer::date_cell(deleted.into(), crate::prefs::modified_width())
                            .debug_selector(move || format!("recycle-deleted-{ix}")),
                    )
                    .child(
                        crate::explorer::size_box(crate::prefs::size_width())
                            .debug_selector(move || format!("recycle-size-{ix}"))
                            .child(size),
                    );
                Some(
                    div()
                        .w_full()
                        .px(theme::s_8())
                        .child(self.item_events(row, ix, cx))
                        .into_any_element(),
                )
            })
            .collect()
    }

    /// The Icons view (#1042): each line of the list is a row of tiles, laid out as a folder's
    /// grid. Only the tiles on screen ask for their pictures.
    fn render_tiles(&mut self, lines: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let across = self.per_line();
        let rows = self.row_count();
        let start = (lines.start * across).min(rows);
        let end = (lines.end * across).min(rows);
        let tile = self.icons.tile();
        let images = self.row_images(&(start..end), tile.image, tile.icon, cx);
        let cut_items = self.cut_items(cx);
        let cut: std::collections::HashSet<&str> =
            cut_items.as_deref().map_or_else(Default::default, |items| {
                items.iter().map(|item| item.now.as_str()).collect()
            });
        let (_, left, gap) = self.grid;
        let mut out = Vec::with_capacity(lines.len());
        for line in lines {
            let mut tiles = Vec::with_capacity(across);
            for row in (line * across).min(rows)..((line + 1) * across).min(rows) {
                let Some(ix) = self.item_at(row) else {
                    continue;
                };
                let Some(item) = self.items.get(ix) else {
                    continue;
                };
                let image = images.get(row - start).cloned().flatten();
                let faded = cut.contains(item.now.as_str());
                tiles.push(self.render_tile(row, ix, item, image, faded, cx));
            }
            out.push(
                div()
                    .flex()
                    .pl(left)
                    .gap(gap)
                    .children(tiles)
                    .into_any_element(),
            );
        }
        out
    }

    /// One tile of the Icons view: item `ix`, at `row` of the list. Its picture or icon at the
    /// icon size and its name under it, as a folder's tile; where it was deleted from and when in
    /// its tooltip, which Details has in its columns.
    fn render_tile(
        &self,
        row: usize,
        ix: usize,
        item: &RecycledItem,
        image: Option<ItemPicture>,
        faded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tile = self.icons.tile();
        let selected = self.selected.contains(&ix);
        let deleted = self.deleted_text(item, crate::prefs::full_dates());
        let size = size_text(item);
        let tip = format!("{}\n{deleted}", item.from.display());
        let label = || item_a11y_label(item, &deleted, &size);
        let el = div()
            .id(("recycle-tile", ix))
            .debug_selector(move || format!("recycle-tile-{ix}"))
            .a11y_item(row, selected, self.cursor == Some(ix), label)
            .relative()
            .w(tile.w)
            .h(tile.h)
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .pt(theme::s_4())
            .px(theme::s_4())
            .gap(theme::s_4())
            .rounded(theme::r_8())
            .when(selected, |d| d.bg(theme::selection()))
            .when(!selected, |d| d.hover(|s| s.bg(theme::wash())))
            .when(faded, |d| d.opacity(0.5))
            .tooltip(crate::workspace::tooltip(tip))
            .children(self.cursor_probe(ix))
            .child(
                div()
                    .size(tile.image)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(entry_visual(
                        &row_entry(item),
                        image,
                        tile.image,
                        tile.icon,
                        self.scale,
                    )),
            )
            .child(
                // Two lines at most, as a folder's tile.
                div()
                    .w_full()
                    .text_center()
                    .line_clamp(2)
                    .text_ellipsis()
                    .text_size(theme::fs_12())
                    .child(SharedString::from(item.name.clone())),
            );
        self.item_events(el, ix, cx).into_any_element()
    }

    /// The thumbnails and icons of the items at `range` of the list (once loaded; `None` where one
    /// has only its kind icon), asked of the shared media cache like a file list's visible items:
    /// thumbnails and files' own icons `image` wide (a row's icon, or a tile's picture, #1042),
    /// other system icons `icon` wide. The `$R` file is what is read, in the background and only on a local disk, so
    /// nothing waits on it (#372); nothing is written into the bin.
    fn row_images(
        &self,
        range: &Range<usize>,
        image: Pixels,
        icon: Pixels,
        cx: &mut Context<Self>,
    ) -> Vec<Option<ItemPicture>> {
        let Some(media) = self.media.clone() else {
            return Vec::new();
        };
        let thumbnails = crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .show_thumbnails;
        let edge = f32::from(image);
        let icon_px = crate::media::icon_source_px(f32::from(icon), self.scale);
        let own_px = crate::media::icon_source_px(edge, self.scale);
        let thumb_px = thumbnails.then(|| arke_core::thumbs::source_size(edge, self.scale.max(1.)));
        let keys: Vec<Option<MediaKey>> = range
            .clone()
            .map(|row| {
                let item = self.items.get(self.item_at(row)?)?;
                let path = PathBuf::from(&item.now);
                // Only on a local disk: the first look at a drive is answered in the background,
                // and the page is drawn again then.
                let local = media.update(cx, |m, _| m.media_allowed(&path));
                let entry = row_entry(item);
                let key = if local {
                    MediaKey::at(path, &entry, thumb_px)
                } else {
                    MediaKey::type_icon(&entry)
                };
                key.map(|key| key.with_icon_sizes(icon_px, own_px))
            })
            .collect();
        let view = cx.entity_id();
        let wanted: Vec<MediaKey> = keys.iter().flatten().cloned().collect();
        media.update(cx, |m, cx| m.want(view, wanted, cx));
        let media = media.read(cx);
        keys.iter()
            .map(|key| key.as_ref().and_then(|key| media.picture(key)))
            .collect()
    }

    /// On the cursor's row: notes where it is drawn, for the menu the keyboard opens there.
    fn cursor_probe(&self, ix: usize) -> Option<AnyElement> {
        (self.cursor == Some(ix)).then(|| {
            let cell = Rc::clone(&self.cursor_at);
            canvas(move |bounds, _, _| cell.set(Some(bounds)), |_, (), _, _| {})
                .absolute()
                .size_full()
                .into_any_element()
        })
    }

    /// Context menu: restore, open original location (single selection), delete permanently. It
    /// is drawn in a window of its own (`popup.rs`); what stays here is the scrim that closes it.
    fn render_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (position, popup) = self.menu.as_mut()?;
        let at = crate::popup::to_screen(window, *position);
        popup.ensure(
            || crate::popup::Anchor::At(at.0, at.1),
            |this: &mut Self| this.menu.as_mut().map(|(_, popup)| popup),
            |this, _, _, cx| Some(this.menu_panel(cx)),
            |this, _, cx| {
                this.menu = None;
                cx.notify();
            },
            window,
            cx,
        );
        let viewport = window.viewport_size();
        let scrim = deferred(
            anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("recycle-menu-scrim")
                    .w(viewport.width)
                    .h(viewport.height)
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.menu = None;
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.menu = None;
                            cx.notify();
                        }),
                    ),
            ),
        )
        .with_priority(1);
        Some(scrim.into_any_element())
    }

    /// The context menu's rows, drawn in its own window.
    fn menu_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        use crate::components::MenuRow;
        let cues = self.menu_cues;
        let mut rows: Vec<AnyElement> = Vec::new();
        for (ix, (pick, label, access)) in self.menu_rows().into_iter().enumerate() {
            if pick == MenuPick::Purge {
                rows.push(
                    div()
                        .h(px(1.))
                        .mx(theme::s_12())
                        .my(theme::s_4())
                        .bg(theme::line())
                        .into_any_element(),
                );
            }
            let (id, icon) = pick.look();
            rows.push(
                MenuRow::new(id, label.clone())
                    .icon(icon)
                    .danger(pick == MenuPick::Purge)
                    // Its access key underlined, as a folder's menu draws it (#844).
                    .label_element(access_text(label, access, cues))
                    .highlighted(self.menu_row == Some(ix))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.run_pick(pick, cx);
                    }))
                    .into_any_element(),
            );
        }
        // A menu like the file list's: its surface, rows and motion.
        div()
            .id("recycle-menu")
            .role(gpui::Role::Menu)
            .occlude()
            .w(theme::menu_min_w())
            .py(theme::menu_inset())
            .flex()
            .flex_col()
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_menu())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .children(rows)
            .with_animation(
                "recycle-menu-appear",
                crate::motion::menu_enter(),
                crate::motion::fade_in,
            )
            .into_any_element()
    }

    /// Confirmation dialog over the page: Enter confirms, Esc or clicking outside cancels (and it
    /// fades out).
    fn render_ask(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::components::{Button, Dialog, DialogButtons};
        let (ask, leaving) = match (&self.ask, &self.ask_closing) {
            (Some(ask), _) => (ask, None),
            (None, Some(ghost)) => (&ghost.value, Some(ghost.id("recycle-ask-leave"))),
            (None, None) => return None,
        };
        let (title, body, ok) = ask.text();
        let danger = ask.job == Job::Purge;
        let keys = &self.ask_keys.keys;
        // Space held on a button: it shows pressed, as under the mouse.
        let pressed = if danger {
            theme::danger_pressed()
        } else {
            theme::accent_pressed()
        };
        let dialog = Dialog::new("recycle-ask", title)
            .alert(true)
            .focus_scope(&keys.scope)
            .message(body)
            .leaving(leaving);
        Some(
            deferred(
                // The folder's confirmation keys (#844): Left and Right go from button to button,
                // Y confirms and N cancels, Enter and Space press the button the keyboard is on.
                confirm_keys(dialog, Self::open_ask_keys, Self::press_ask, cx)
                    .on_dismiss(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.dismiss_ask(cx);
                    }))
                    .buttons(
                        DialogButtons::new(
                            Button::new("recycle-ask-cancel", t!("confirm.cancel").into_owned())
                                .track_focus(&keys.cancel)
                                .when(keys.pressed(ConfirmButton::Cancel), |b| {
                                    b.bg(theme::wash_strong())
                                })
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.dismiss_ask(cx);
                                })),
                            Button::new("recycle-ask-ok", ok)
                                .track_focus(&keys.ok)
                                .when(keys.pressed(ConfirmButton::Ok), |b| b.bg(pressed))
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| this.confirm(cx)),
                                ),
                        )
                        .danger(danger),
                    ),
            )
            .with_priority(3)
            .into_any_element(),
        )
    }

    /// Cancels the open confirmation: it fades out.
    fn dismiss_ask(&mut self, cx: &mut Context<Self>) {
        if let Some(ask) = self.ask.take() {
            crate::motion::Leaving::start(self, ask, |this| &mut this.ask_closing, cx);
            if self.only_asks {
                // Once it has faded out.
                cx.spawn(async move |this, cx| {
                    let faded = Duration::from_millis(400);
                    cx.background_executor().timer(faded).await;
                    let _ = this.update(cx, |_, cx| cx.emit(RecycleEvent::Asked(Ok(None))));
                })
                .detach();
            }
        }
        cx.notify();
    }
}

/// The search box on the Recycle Bin filters it, by name and by original location.
impl FilterPage for RecycleBin {
    fn filter_target(&self) -> Option<FilterTarget> {
        Some(FilterTarget::Items)
    }

    fn search_scope(&self) -> (Icon, SharedString) {
        (Icon::Trash, t!("recycle.title").into_owned().into())
    }

    fn search_placeholder(&self, cx: &App) -> SharedString {
        crate::commands::with_key(t!("recycle.search_placeholder"), "focus_filter", cx).into()
    }

    fn search_box(&self) -> Option<Entity<SearchBox>> {
        Some(self.search.clone())
    }
}

impl FilterItems for RecycleBin {
    /// The name fuzzily, as a folder's names; the original location by the words typed.
    const FIELDS: &'static [FieldMatch] = &[FieldMatch::Fuzzy, FieldMatch::Words];

    fn item_filter(&mut self) -> &mut ItemFilter {
        &mut self.filter
    }

    fn filter_revision(&self) -> u64 {
        self.revision
    }

    fn filter_rows(&self) -> Vec<Box<[String]>> {
        self.items
            .iter()
            .map(|item| vec![item.name.clone(), item.from.display().to_string()].into_boxed_slice())
            .collect()
    }

    /// Items filtered out leave the selection and the cursor, as in a folder, so Restore and
    /// Delete only ever act on rows that show.
    fn show_filtered(
        &mut self,
        shown: Option<Arc<[usize]>>,
        new_query: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(rows) = &shown {
            self.selected.retain(|ix| rows.binary_search(ix).is_ok());
            if self
                .cursor
                .is_some_and(|ix| rows.binary_search(&ix).is_err())
            {
                self.cursor = None;
            }
        }
        self.shown = shown;
        if new_query {
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        self.notice = None;
        cx.notify();
    }

    /// Enter: on to the list, like Down (there is nothing to open here).
    fn filter_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_to_list(true, window, cx);
    }

    fn filter_to_list(&mut self, select_first: bool, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if select_first
            && self.cursor.is_none()
            && let Some(first) = self.item_at(0)
        {
            self.cursor = Some(first);
            self.selected = BTreeSet::from([first]);
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }
}

/// Screen reader name of a row: name, original location, date deleted and size.
/// The listing entry the media cache is asked about for a bin item: named as it was (its type
/// decides the thumbnail), its time the deletion's, so a thumbnail never outlives the item.
fn row_entry(item: &RecycledItem) -> Entry {
    let kind = if item.is_dir {
        EntryKind::Dir
    } else {
        EntryKind::File
    };
    Entry::new(item.name.as_str(), kind, item.size, item.deleted, 0)
}

/// An item's size as its row tells it: none for a folder whose size isn't known.
fn size_text(item: &RecycledItem) -> String {
    if item.is_dir && item.size == 0 {
        String::new()
    } else {
        format_size(item.size)
    }
}

fn item_a11y_label(item: &RecycledItem, deleted: &str, size: &str) -> String {
    let from = item.from.display().to_string();
    crate::a11y::item_label(&item.name, &[from.as_str(), deleted, size])
}

/// Centered message (loading, empty, unreadable).
fn message(icon: Icon, title: SharedString, hint: Option<SharedString>) -> AnyElement {
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(theme::s_8())
        .child(
            svg()
                .path(icon.path())
                .size(theme::icon_empty())
                .text_color(theme::text_subtle()),
        )
        .child(
            div()
                .id("recycle-message")
                // Read in place of the list, which has no rows to read.
                .a11y_text({
                    let title = title.clone();
                    move || title.to_string()
                })
                .text_size(theme::fs_15())
                .text_color(theme::text_muted())
                .child(title),
        )
        .children(hint.map(|hint| {
            div()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(hint)
        }))
        .into_any_element()
}

/// Command bar button: icon plus label, dimmed when disabled. The same look as the actions in a
/// folder's context bar: quiet, and red only under the pointer when it deletes.
fn command(
    id: &'static str,
    icon: Icon,
    label: impl std::fmt::Display,
    enabled: bool,
    danger: bool,
) -> gpui::Stateful<gpui::Div> {
    use crate::components::{Button, ButtonVariant};
    Button::new(id, label.to_string())
        .icon(icon)
        .variant(if danger {
            ButtonVariant::QuietDanger
        } else {
            ButtonVariant::Quiet
        })
        .disabled(!enabled)
        .into_div()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str) -> RecycledItem {
        RecycledItem {
            now: format!(r"C:\$Recycle.Bin\S-1\$R{name}"),
            name: name.to_owned(),
            from: PathBuf::from(r"C:\o"),
            deleted: None,
            size: 1,
            is_dir: false,
        }
    }

    /// #899: a purge that left some items says how many went and how many stayed; a folder with
    /// two failed files inside counts once.
    #[test]
    fn a_partly_failed_purge_counts_items_that_went_and_items_that_stayed() {
        let origins: Vec<PathBuf> = ["a.txt", "dir", "b.txt", "c.txt"]
            .iter()
            .map(|n| PathBuf::from(r"C:\o").join(n))
            .collect();
        // Joined rather than spelled out, so the separator is the system's.
        let failure = |names: &[&str]| {
            ItemFailure::new(
                names
                    .iter()
                    .fold(PathBuf::from(r"C:\o"), |path, name| path.join(name)),
                arke_core::failure::FailReason::StillBusy,
                String::new(),
            )
        };
        let failed = [
            failure(&["b.txt"]),
            failure(&["dir", "x.txt"]),
            failure(&["dir", "y.txt"]),
        ];
        assert_eq!(purge_tally(&origins, &failed), (2, 2));
        assert_eq!(purge_tally(&origins, &[]), (4, 0));
    }

    /// #660: the first batch goes at once, so the page shows it; then a few a second, and what
    /// is left at the end.
    #[test]
    fn batches_go_at_once_then_a_few_times_a_second() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let sent = |batch: Option<Vec<RecycledItem>>| batch.map(|b| b.len());
        let every = BATCH_EVERY.as_millis() as u64;
        let mut batcher = Batcher::default();
        assert_eq!(
            sent(batcher.add(vec![item("a")], start)),
            Some(1),
            "at once"
        );
        assert_eq!(sent(batcher.add(vec![item("b")], at(10))), None);
        assert_eq!(sent(batcher.add(vec![item("c")], at(20))), None);
        assert_eq!(sent(batcher.add(vec![item("d")], at(every))), Some(3));
        assert_eq!(
            sent(batcher.add(Vec::new(), at(3 * every))),
            None,
            "nothing held"
        );
        assert_eq!(
            sent(batcher.add(vec![item("e")], at(3 * every + 1))),
            Some(1)
        );
        assert_eq!(sent(batcher.add(vec![item("f")], at(3 * every + 2))), None);
        assert_eq!(sent(batcher.rest()), Some(1), "the rest at the end");
        assert!(Batcher::default().rest().is_none());
    }

    /// #660: what the listing sent is taken together, and a listing thread that went away
    /// without saying how it ended ends the listing (with an error), never leaving it running.
    #[test]
    fn a_listing_ends_even_when_its_thread_dies() {
        let (tx, rx) = flume::unbounded();
        assert!(tx.send(Listed::Items(vec![item("a")])).is_ok());
        assert!(tx.send(Listed::Items(vec![item("b")])).is_ok());
        let (items, done) = gather(rx.recv(), &rx);
        assert_eq!(items, [item("a"), item("b")]);
        assert_eq!(done, None, "more to come");

        assert!(tx.send(Listed::Items(vec![item("c")])).is_ok());
        assert!(tx.send(Listed::Done(Ok(0))).is_ok());
        let (items, done) = gather(rx.recv(), &rx);
        assert_eq!(items, [item("c")]);
        assert_eq!(done, Some(Ok(0)));

        assert!(tx.send(Listed::Items(vec![item("d")])).is_ok());
        drop(tx);
        let (items, done) = gather(rx.recv(), &rx);
        assert_eq!(items, [item("d")]);
        assert_eq!(done, Some(Err(String::new())), "died after sending");
        let (items, done) = gather(rx.recv(), &rx);
        assert!(items.is_empty());
        assert_eq!(done, Some(Err(String::new())), "died before sending");
    }
}
