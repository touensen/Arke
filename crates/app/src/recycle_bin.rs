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
use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyBinding,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, ScrollStrategy, SharedString,
    Subscription, UniformListScrollHandle, WeakEntity, Window, actions, deferred, div, prelude::*,
    px, svg,
};

use arke_core::filetype::{FileKind, kind_for_extension};
use arke_core::filter::FieldMatch;
use arke_core::format::{format_count, format_size};
use arke_core::fs::{Fs, WatchEvent};
use arke_core::sort::{MAX_SORT_KEYS, SortColumn};
use arke_core::{Entry, Selection};

use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::explorer::ops::{DeleteFiles, DeletePermanently};
use crate::explorer::restore_undo::Restoring;
use crate::explorer::{
    ColumnList as _, ConfirmButton, ConfirmKeys, Explorer, HoverInfo, HoverList as _, HoverPick,
    IconSize, InvertSelection, Landing, Lines, ListBounds, ListTyping, Marquee, MarqueeList as _,
    OnRelease, Resizing, SelectAll, Step, ToggleCursor, ToolbarKeys, ToolbarStop as _,
    TypedList as _, ViewDetails, ViewIcons, ViewIconsExtraLarge, ViewIconsMedium, ViewIconsSmall,
    ViewMode, ZoomList as _, bind_steps, confirm_keys, drawn_height, grid_columns, item_list,
    on_steps, scrolled, shown_name, spawn_thread, typed_text, vertical_divider, view_segment,
};
use crate::folder_views::{FolderView, FolderViewStore, Picked};
use crate::op_center::OpCenter;
use crate::page_filter::{FilterItems, FilterPage, FilterTarget, ItemFilter, SearchBox};
use crate::redraw::Stores;
use crate::scrollbar::ScrollbarDrag;
use crate::shell::WindowRef;
use crate::shell::{ItemFailure, OpOutcome, OpProgress, RecycledItem, Shell, ShellError};
use crate::theme;

mod admin;
mod columns;
mod held;
mod menu;
mod order;
mod rows;
mod select;
mod sort;

pub(crate) use held::{BinHeld, bin_icon, follow_bin_held};
use order::{Change, Reordering};
use rows::{Display, row_entry};
use select::BinItem;

/// Permanent delete's name in the operation center and its toast (locale key)
const PURGE_VERB: &str = "op.delete_permanently";

actions!(
    recycle_bin,
    [
        RecycleClose,
        /// Ctrl+X: cut the selection, to paste it into a folder (restoring it there, #739).
        RecycleCut,
        RecycleReload,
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

pub(crate) fn bind_keys(cx: &mut App) {
    // The arrows and the like, as in a folder. Select all and the two Deletes are commands
    // (`commands.rs`), with the keys a folder has for them.
    bind_steps(ITEMS_CONTEXT, cx);
    cx.bind_keys([
        KeyBinding::new("escape", RecycleClose, Some(ITEMS_CONTEXT)),
        KeyBinding::new("ctrl-x", RecycleCut, Some(ITEMS_CONTEXT)),
        KeyBinding::new("f5", RecycleReload, Some(CONTEXT)),
        KeyBinding::new("enter", RecycleConfirm, Some(ITEMS_CONTEXT)),
        // The item's menu from the keyboard, as in the file list (#795).
        KeyBinding::new("shift-f10", RecycleMenu, Some(ITEMS_CONTEXT)),
        KeyBinding::new("menu", RecycleMenu, Some(ITEMS_CONTEXT)),
        KeyBinding::new("shift-menu", RecycleMenu, Some(ITEMS_CONTEXT)),
        KeyBinding::new("enter", RecycleToastPress, Some(TOAST_CONTEXT)),
        KeyBinding::new("space", RecycleToastPress, Some(TOAST_CONTEXT)),
        KeyBinding::new("escape", RecycleToastLeave, Some(TOAST_CONTEXT)),
    ]);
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

/// The error message's Close for the keyboard, and whether a restore or delete just failed, so
/// the message takes the keyboard from the items when next drawn, as File Explorer's error dialog
/// would (#795).
struct FailureKeys {
    close: FocusHandle,
    take: bool,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags of the page: listing state, pending presses of a row"
)]
pub(crate) struct RecycleBin {
    shell: Arc<dyn Shell>,
    focus: FocusHandle,
    owner: Option<WindowRef>,
    /// Shared with the sort that runs, which makes the next list from it (`order.rs`).
    items: Arc<Vec<BinItem>>,
    /// What isn't in `items` yet.
    reordering: Reordering,
    /// The rows as the selection tells them apart, once asked for ([`Self::keys`]).
    keys: Option<Arc<Vec<Entry>>>,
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
    /// What is selected, as in a folder (`select.rs`). Only items shown ever are.
    selection: Selection,
    /// How large that is, with the selection and the list it was worked out for.
    chosen_size: Cell<Option<((u64, u64), u64)>>,
    /// How large the items shown are, once asked for ([`Self::shown_size`]).
    shown_size: Cell<Option<u64>>,
    /// The row the cursor is on.
    cursor: Option<usize>,
    /// What letting go of the press on this item does to the selection, unless it was dragged.
    on_release: Option<(Arc<str>, OnRelease)>,
    sort: (Column, bool),
    /// The Sort button's flyout (`sort.rs` keeps it).
    sort_flyout: sort::SortFlyout,
    /// The keyboard in the command bar (F6, `sort.rs`).
    bar: ToolbarKeys,
    scroll: UniformListScrollHandle,
    scrollbar_drag: ScrollbarDrag,
    /// A selection rectangle being dragged from the list's empty space (#812), or from the blank
    /// space of a row (#1362).
    marquee: Option<Marquee<Arc<str>>>,
    /// Where the list was drawn last, for the rectangle.
    list_bounds: ListBounds,
    /// How many lines the list was laid out with last.
    laid_lines: usize,
    /// A row took the left press that is going to the list next: it starts no rectangle.
    row_pressed: bool,
    /// The release that is going to a row next ended a rectangle drawn from it: it is no click.
    after_marquee: bool,
    /// The column divider being dragged.
    resizing: Resizing,
    ask: Option<Ask>,
    /// Empty or Restore all asked for from outside the page (the sidebar's row menu, #679) before
    /// the whole bin was listed: asked once it is, as the page's own buttons do.
    queued_ask: Option<Job>,
    /// Not a page, only its question, over whatever the window shows (the sidebar's row menu,
    /// #1057): nothing else is drawn, and it goes once that is over ([`RecycleEvent::Asked`]).
    only_asks: bool,
    /// The tab the page is in: its list draws the items' menu (`menu.rs`), and is what a drag out
    /// of the page names as its source, so drops of the items are heard like any other file drag
    /// (#739).
    runner: Option<WeakEntity<Explorer>>,
    /// The confirmation's keys: it takes the keyboard when it opens, on its OK button, keeps Tab
    /// inside and gives the keyboard back to the list once it closes (#795).
    ask_keys: AskKeys,
    /// A cancelled confirmation fading out.
    ask_closing: Option<crate::motion::Leaving<Ask>>,
    /// The right button is down on an item: the menu opens on its release (`menu.rs`).
    right_pressed: bool,
    /// The name being typed in the list, and where the cursor's row was last drawn.
    typing: ListTyping,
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
    /// Also: lists the bin again when a paste took items out of it, and gives up what an input
    /// method composes when the list loses the keyboard.
    _subscriptions: [Subscription; 6],
    /// Redraws when the Modified and Size columns' widths, the dates or the size units change, or
    /// a setting ([`Display`]), and when a thumbnail has loaded.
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
    /// How the settings say items are shown, as of the last frame.
    display: Display,
    /// The tip on the item the pointer rests on.
    hover_info: HoverInfo,
    /// The item pointing at would select (single-click mode).
    hover_pick: HoverPick,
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
    /// Where they are in the bin, for a row to look itself up.
    places: Arc<HashSet<String>>,
}

impl BinCut {
    pub(crate) fn new(seq: u32, items: Arc<Vec<RecycledItem>>) -> Self {
        let places = items.iter().map(|item| item.now.clone()).collect();
        Self {
            seq,
            items,
            places: Arc::new(places),
        }
    }

    /// Whether the item at `now` is one of them.
    fn has(&self, now: &str) -> bool {
        self.places.contains(now)
    }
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
    pending: Option<Vec<BinItem>>,
}

/// What the listing thread sends the page.
enum Listed {
    Items(Vec<BinItem>),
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
    held: Vec<BinItem>,
    /// When the last batch went.
    sent: Option<Instant>,
}

impl Batcher {
    /// Adds what was just read; returns the batch to send now, if one is due.
    fn add(&mut self, items: Vec<RecycledItem>, now: Instant) -> Option<Vec<BinItem>> {
        self.held.extend(items.into_iter().map(BinItem::from));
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
    fn rest(self) -> Option<Vec<BinItem>> {
        (!self.held.is_empty()).then_some(self.held)
    }
}

/// What the listing sent since the page last looked: the items, and its end if that came too. A
/// listing thread that went away without saying how it ended (it died) ended with an empty
/// error.
fn gather(
    first: Result<Listed, flume::RecvError>,
    rx: &flume::Receiver<Listed>,
) -> (Vec<BinItem>, Option<Result<usize, String>>) {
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
        let left = cx.on_blur(&focus, window, Self::keyboard_left);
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
        let changed = cx.observe_global::<BinChanged>(Self::changed_elsewhere);
        let gone = cx.on_release(Self::take_menu_along);
        let media = crate::media::MediaStore::existing(cx);
        let mut redraw = crate::redraw::follow(Stores::PREFS | Stores::SETTINGS, cx);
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
            items: Arc::default(),
            reordering: Reordering::default(),
            keys: None,
            loaded: false,
            complete: false,
            unreadable: 0,
            listing: None,
            error: None,
            selection: Selection::default(),
            chosen_size: Cell::new(None),
            shown_size: Cell::new(None),
            cursor: None,
            on_release: None,
            // Most recently deleted first: usually what you're looking for.
            sort: (Column::Deleted, false),
            sort_flyout: sort::SortFlyout::new(cx.focus_handle()),
            bar: ToolbarKeys::new(cx.focus_handle()),
            scroll: UniformListScrollHandle::new(),
            scrollbar_drag: ScrollbarDrag::default(),
            marquee: None,
            list_bounds: ListBounds::default(),
            laid_lines: 0,
            row_pressed: false,
            after_marquee: false,
            resizing: Resizing::default(),
            ask: None,
            queued_ask: None,
            only_asks: false,
            runner: None,
            ask_keys: AskKeys {
                keys: ConfirmKeys::new(cx),
                taken: false,
            },
            ask_closing: None,
            right_pressed: false,
            typing: ListTyping::default(),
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
            _subscriptions: [ops, running, searched, changed, left, gone],
            _redraw: redraw,
            media,
            scale: 1.,
            view,
            icons,
            grid: (1, px(0.), px(0.)),
            recenter: false,
            wheel: 0.,
            display: Display::now(cx),
            hover_info: HoverInfo::default(),
            hover_pick: HoverPick::default(),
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

    /// How tall a line of the list (a row, or a row of tiles) is really drawn.
    fn line_h(&self) -> Pixels {
        drawn_height(&self.scroll, self.laid_lines, self.laid_line_h())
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

    /// Arke itself took items out of the bin without the page ([`BinChanged`]).
    fn changed_elsewhere(&mut self, cx: &mut Context<Self>) {
        if !self.only_asks {
            // What it said last ("Restored 1 item") may be undone now.
            self.notice = None;
            // Not `refresh`: a listing still running began before the change and would miss it (or
            // never end), so it is replaced.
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
        let into_view = self.items.is_empty() && !self.reordering.brings();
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
        items: Vec<BinItem>,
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
            self.relist(Change::more(items), cx);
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
        match result {
            Ok(unreadable) => {
                self.error = None;
                self.unreadable = unreadable;
                self.relist(Change::whole(pending), cx);
            }
            Err(why) => {
                self.loaded = true;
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
                } else if self.items.is_empty() && !self.reordering.brings() {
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
        self.items.is_empty() && self.error.is_none() && (!self.loaded || self.reordering.brings())
    }

    /// Restore all and Empty are offered: nothing else runs, and the list is the whole bin (they
    /// act on all of it, as their confirmations say).
    fn whole_bin_offered(&self, cx: &App) -> bool {
        Self::busy(cx).is_none() && self.complete && !self.items.is_empty()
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

    /// The items shown, in order.
    fn shown_items(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.row_count()).filter_map(|row| self.item_at(row))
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
        self.relist(Change::sorts(), cx);
        cx.notify();
    }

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

    /// How many lines the list shows at once: what Page Up and Page Down move by.
    fn page_rows(&self) -> usize {
        let height = self.scroll.0.borrow().base_handle.bounds().size.height;
        ((height / self.line_h()).floor() as usize).max(1)
    }

    /// A key that goes through the list. Left and Right do in the Icons view; Details rows have
    /// nothing beside them.
    fn key_step(&mut self, step: Step, landing: Landing, _: &mut Window, cx: &mut Context<Self>) {
        let lines = Lines {
            len: self.row_count(),
            across: self.per_line(),
            page: self.page_rows(),
        };
        let sideways = matches!(step, Step::Left | Step::Right);
        if lines.len == 0 || self.ask.is_some() || (sideways && self.view == ViewMode::Details) {
            return;
        }
        let row = lines.target(self.cursor, step);
        self.land(row, landing);
        self.scroll_to_row(row);
        cx.notify();
    }

    /// Scrolls until the item at `row` is in view.
    fn scroll_to_row(&self, row: usize) {
        let line = row / self.per_line();
        self.scroll.scroll_to_item(line, ScrollStrategy::Nearest);
    }

    /// A key that no action took: a letter goes to the item named so.
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Not a key on its way up from the search box or the command bar.
        if !self.focus.is_focused(window) || self.ask.is_some() {
            return;
        }
        if let Some(text) = typed_text(event) {
            self.key_typed(text, event.is_held, cx);
        }
    }

    /// A left press on the list: a row took it (`select.rs`), or it is empty space, which clears
    /// the selection (unless Ctrl) and starts a rectangle.
    fn list_pressed(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.row_pressed) || self.ask.is_some() {
            return;
        }
        let keep = event.modifiers.control;
        if !keep {
            self.unselect();
        }
        self.start_marquee(event.position, self.marquee_base(keep), keep, None);
        self.notice = None;
        cx.notify();
    }

    /// Esc unwinds one level at a time (dialog -> Sort flyout -> selection -> filter -> leave the
    /// page). An open menu has the key itself.
    fn close(&mut self, cx: &mut Context<Self>) {
        if self.ask.is_some() {
            self.dismiss_ask(cx);
        } else if self.close_sort(cx) {
            cx.notify();
        } else if !self.selection.is_empty() {
            self.selection.clear();
            cx.notify();
        } else if self.filter.is_active() {
            self.search.update(cx, SearchBox::clear);
        } else {
            cx.emit(RecycleEvent::Close);
        }
    }

    fn restore_chosen(&mut self, cx: &mut Context<Self>) {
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
        self.run(Job::Restore, items, Some(dest), cx);
    }

    /// Tells the page which tab it is in, whose list hears the drops of what is dragged out of it.
    pub(crate) fn set_runner(&mut self, runner: WeakEntity<Explorer>) {
        self.runner = Some(runner);
    }

    /// Ctrl+X, or Cut in the menu: the selection waits to be pasted into a folder, which restores
    /// it there (#739). The clipboard gets the names as text, so only Arke's folders paste them.
    fn cut_chosen(&mut self, cx: &mut Context<Self>) {
        let items = self.chosen();
        if items.is_empty() || Self::busy(cx).is_some() || self.ask.is_some() {
            cx.notify();
            return;
        }
        let shell = Arc::clone(&self.shell);
        let written = crate::ask::on_thread("recycle-cut", move || {
            let names: Vec<&str> = items.iter().map(|item| item.name.as_str()).collect();
            let set = shell.set_clipboard_text(&names.join("\r\n"));
            set.map(|()| BinCut::new(shell.clipboard_seq(), Arc::new(items)))
        });
        cx.spawn(async move |this, cx| {
            let Some(set) = written.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                match set {
                    Ok(cut) => cx.set_global(cut),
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
            let all = self.items.iter().map(BinItem::whole).collect();
            self.ask(job, all, true, cx);
        } else if self.only_asks {
            let empty = self.items.is_empty();
            let empty = empty.then(|| t!("recycle.empty").into_owned().into());
            cx.emit(RecycleEvent::Asked(Ok(empty)));
        }
    }

    fn ask_purge_chosen(&mut self, cx: &mut Context<Self>) {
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
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ask) = self.ask.take() {
            self.run(ask.job, ask.items, None, cx);
        } else {
            self.menu_from_keys(window, cx);
        }
    }

    fn open_origin(&mut self, cx: &mut Context<Self>) {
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
        let done = crate::ask::on_thread("recycle-op", move || {
            let restoring =
                (job == Job::Restore).then(|| Restoring::of(&items, to.as_deref(), &*shell));
            let result = match (job, &to) {
                (Job::Restore, Some(dest)) => shell.recycle_restore_to(&items, dest, owner),
                (Job::Restore, None) => shell.recycle_restore(&items, owner),
                (Job::Purge, _) => shell.recycle_purge(&items, &progress),
            };
            (result, restoring.map(Restoring::over))
        });
        cx.spawn(async move |this, cx| {
            let (result, restored) = match done.await {
                Some((result, restored)) => (Ok(result), restored),
                None => (Err(()), None),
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
                Err(()) => Err(t!("ops.crashed").into_owned()),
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
                this.unselect();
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
        self.display = Display::now(cx);
        // What the rows ask of the media cache this frame replaces what they asked before.
        if let Some(media) = &self.media {
            let (window_id, view) = (window.window_handle().window_id(), cx.entity_id());
            media.update(cx, |m, cx| m.drawing(window_id, view, cx));
        }
        self.sync_ask_keys(window, cx);
        self.sync_failure_keys(window, cx);
        // The original location column shows while the list leaves Name its minimum beside it,
        // however wide the window is: a sidebar or a dragged column takes room too (#1948).
        let from = self.origin_width(self.list_width(window));
        if self.view == ViewMode::Icons {
            self.lay_out_grid(window);
        }
        if std::mem::take(&mut self.recenter)
            && let Some(row) = self.cursor
        {
            let line = row / self.per_line();
            self.scroll.scroll_to_item(line, ScrollStrategy::Center);
        }
        let focused = self.focus.is_focused(window);
        let body = self.render_body(from, focused, cx);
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
            .children(self.render_ask(cx))
            .into_any_element()
    }

    /// The Icons view's grid across the list as it was laid out last (before the first layout,
    /// across the window), as a folder's grid is laid out.
    fn lay_out_grid(&mut self, window: &Window) {
        self.grid = grid_columns(self.list_width(window), self.tile().w);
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

    /// What shows under the header: the rows or tiles, or why there are none. `focused`: the
    /// list has the keyboard.
    fn render_body(
        &mut self,
        from: Option<Pixels>,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
        self.laid_lines = lines;
        // The menu has the keyboard while it is open, but acts on what is selected here.
        let focused_look = focused || self.menu_open(cx);
        let list = item_list(
            "recycle-rows",
            lines,
            &self.scroll,
            cx.processor(move |this, range: Range<usize>, _, cx| {
                if tiles {
                    this.render_tiles(range, focused_look, cx)
                } else {
                    this.render_rows(range, from, focused_look, cx)
                }
            }),
        )
        .pt(theme::s_4());
        scrolled(list, &self.scroll, &self.scrollbar_drag)
            .debug_selector(|| "recycle-list".to_owned())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.list_pressed(event, cx);
                }),
            )
            // Forgets a right press whose release went elsewhere, before a row takes this one.
            .capture_any_mouse_down(cx.listener(|this, _: &MouseDownEvent, _, _| {
                this.right_pressed = false;
            }))
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|this, event: &MouseUpEvent, window, cx| {
                    this.right_released(event.position, window, cx);
                }),
            )
            .children(self.render_marquee(cx))
            .children(self.render_typing(focused, cx))
            .child(Self::render_zoom_capture(cx))
            .child(self.render_hover_tip(cx))
            .into_any_element()
    }

    /// The page's keys: those of its list and a folder's view keys.
    fn key_actions(
        page: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        page.on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(|this, _: &RecycleClose, _, cx| this.close(cx)))
            .map(|page| on_steps(page, cx, Self::key_step))
            .on_action(cx.listener(Self::fit_columns))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.select_all(cx)))
            .on_action(cx.listener(|this, _: &InvertSelection, _, cx| this.invert_selection(cx)))
            .on_action(cx.listener(|this, _: &ToggleCursor, _, cx| this.toggle_cursor(cx)))
            // Deleting is for good here either way, with the same confirmation.
            .on_action(cx.listener(|this, _: &DeleteFiles, _, cx| this.ask_purge_chosen(cx)))
            .on_action(cx.listener(|this, _: &DeletePermanently, _, cx| this.ask_purge_chosen(cx)))
            .on_action(cx.listener(|this, _: &RecycleCut, _, cx| this.cut_chosen(cx)))
            .on_action(cx.listener(|this, _: &RecycleReload, _, cx| this.reload(cx)))
            .on_action(cx.listener(|this, _: &RecycleConfirm, window, cx| {
                this.confirm(window, cx);
            }))
            .on_action(cx.listener(|this, _: &RecycleMenu, window, cx| {
                this.menu_from_keys(window, cx);
            }))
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
        match (Self::busy(cx), &self.notice) {
            (Some(Job::Restore), _) => t!("recycle.restoring").into_owned().into(),
            (Some(Job::Purge), _) => t!("recycle.purging").into_owned().into(),
            (None, Some(notice)) => notice.clone(),
            (None, None) if self.items.is_empty() => SharedString::default(),
            (None, None) if !self.selection.is_empty() => t!(
                "recycle.selected",
                count = format_count(self.selection.len()),
                size = format_size(self.chosen_size())
            )
            .into_owned()
            .into(),
            // The first items of a big bin show while the rest is read.
            (None, None)
                if self.reordering.brings()
                    || self.listing.as_ref().is_some_and(|l| l.pending.is_none()) =>
            {
                tn!("recycle.listing", self.items.len()).into_owned().into()
            }
            // While filtered: the items shown.
            (None, None) => tn!(
                "recycle.summary",
                self.row_count(),
                size = format_size(self.shown_size())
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
        let some = idle && !self.selection.is_empty();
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
                            this.ask_all(Job::Restore, cx);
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
                            this.ask_all(Job::Purge, cx);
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

    /// `item`'s name as shown: without its extension while those are hidden, as in a folder.
    fn name_of(&self, item: &BinItem) -> SharedString {
        shown_name(&row_entry(item), self.display.extensions)
    }

    /// When `item` was deleted, as dates are shown: in full, or short.
    fn deleted_text(&self, item: &BinItem, full: bool) -> String {
        item.deleted.map_or_else(String::new, |time| {
            if full {
                self.shell.format_time(time)
            } else {
                self.shell.format_time_short(time)
            }
        })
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
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.confirm(window, cx);
                                })),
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
            .map(|item| [item.name.to_string(), item.from.display().to_string()].into())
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
        self.shown = shown;
        self.rows_changed(None);
        if new_query {
            self.typing.reset();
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
        if select_first && self.cursor.is_none() && self.row_count() > 0 {
            self.select_row(0);
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }
}

/// An item's size as its row tells it: none for a folder whose size isn't known.
fn size_text(item: &BinItem) -> String {
    if item.is_dir && item.size == 0 {
        String::new()
    } else {
        format_size(item.size)
    }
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
        let sent = |batch: Option<Vec<BinItem>>| batch.map(|b| b.len());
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
        let held = |name: &str| BinItem::from(item(name));
        assert!(tx.send(Listed::Items(vec![held("a")])).is_ok());
        assert!(tx.send(Listed::Items(vec![held("b")])).is_ok());
        let (items, done) = gather(rx.recv(), &rx);
        assert_eq!(items, [held("a"), held("b")]);
        assert_eq!(done, None, "more to come");

        assert!(tx.send(Listed::Items(vec![held("c")])).is_ok());
        assert!(tx.send(Listed::Done(Ok(0))).is_ok());
        let (items, done) = gather(rx.recv(), &rx);
        assert_eq!(items, [held("c")]);
        assert_eq!(done, Some(Ok(0)));

        assert!(tx.send(Listed::Items(vec![held("d")])).is_ok());
        drop(tx);
        let (items, done) = gather(rx.recv(), &rx);
        assert_eq!(items, [held("d")]);
        assert_eq!(done, Some(Err(String::new())), "died after sending");
        let (items, done) = gather(rx.recv(), &rx);
        assert!(items.is_empty());
        assert_eq!(done, Some(Err(String::new())), "died before sending");
    }
}
