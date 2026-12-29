// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! List display preferences (Sort and view settings): short or full dates, visible columns, their
//! widths and their order, the width the preview pane was dragged to, and the column view's
//! column widths.
//!
//! App-wide like theme and accent: the values are stored here, and rows read them while drawing
//! (without `cx`), so tabs don't each keep a copy. Every change goes through a setter that takes
//! `cx` and bumps [`Revision`], which the views drawing columns or the preview follow
//! (`redraw::Stores::PREFS`): they redraw in every window, also while a column is dragged in
//! another.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use arke_core::SortColumn;
use gpui::{App, Global, Pixels, px};
use parking_lot::RwLock;

use crate::settings::Settings;
use crate::theme;

static FULL_DATES: AtomicBool = AtomicBool::new(false);
/// The columns switched on, a bit for each ([`Col::bit`]).
static SHOWN: AtomicU32 = AtomicU32::new(shown_at_first());
static SINGLE_CLICK: AtomicBool = AtomicBool::new(false);
static POINT_TO_SELECT: AtomicBool = AtomicBool::new(true);
static ARCHIVES_AS_FOLDERS: AtomicBool = AtomicBool::new(false);
/// Dragged column widths (px, 0 = default), in [`Col`] order
static WIDTHS: [AtomicU32; Col::ALL.len()] = [const { AtomicU32::new(0) }; Col::ALL.len()];
/// Dragged preview pane width (px, 0 = automatic).
static PREVIEW_W: AtomicU32 = AtomicU32::new(0);
/// The room the preview pane had when it was dragged to [`PREVIEW_W`] (0: not known).
static PREVIEW_ROOM: AtomicU32 = AtomicU32::new(0);
/// Dragged share of the preview pane's height for its content (thousandths, 0 = automatic).
static PREVIEW_SPLIT: AtomicU32 = AtomicU32::new(0);
/// The preview pane's details are folded away, so the preview takes their room (#180).
static PREVIEW_INFO_HIDDEN: AtomicBool = AtomicBool::new(false);
/// Dragged width of Quick Look's card (px, 0 = automatic, from the window).
static LOOK_W: AtomicU32 = AtomicU32::new(0);
/// Dragged height of Quick Look's card (px, 0 = automatic).
static LOOK_H: AtomicU32 = AtomicU32::new(0);
/// Column view widths (px, 0 = default), in [`ViewColumn`] order.
static VIEW_COLUMN_W: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
/// The columns after Name, left to right.
static ORDER: RwLock<[Col; Col::MOVABLE.len()]> = RwLock::new(Col::MOVABLE);

/// Changes whenever a preference here does. The views that draw from these follow it
/// (`redraw::Stores::PREFS`); the values stay in the statics above.
#[derive(Default)]
pub(crate) struct Revision(u64);

impl Global for Revision {}

/// Tells the views drawing from these preferences that one changed.
fn note_change(cx: &mut App) {
    let next = cx
        .try_global::<Revision>()
        .map_or(1, |r| r.0.wrapping_add(1));
    cx.set_global(Revision(next));
}

/// Columns in Details view. What is known of each is in its row of [`COLUMNS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Col {
    /// The name column, always first. Its width covers the checkbox, the tree indent and the icon
    /// too; until the user sizes it, it follows the pane (see `explorer_layout::columns`).
    Name,
    Modified,
    Created,
    Type,
    Size,
    /// The extension alone ("jpg"), for when Type names it in words.
    Extension,
    /// R/H/S/A letters.
    Attributes,
    /// Where a symlink or junction points.
    LinkTarget,
    /// A picture's width and height ("4000 × 3000"), read from its header in the background.
    Dimensions,
    /// A video's or audio file's length ("3:07"), read from the file in the background.
    Length,
    /// A video's or audio file's bitrate ("320 kbps"), read with the length.
    Bitrate,
    /// The folder a search hit is in. Only search results have it: it isn't toggled or moved,
    /// but it is sized like the others.
    Location,
    /// The size a file has inside the zip shown, and what compressing it saves. Only zips have
    /// them, as in File Explorer: after the others, and like Location sized but neither toggled
    /// nor moved.
    Packed,
    Ratio,
}

/// What a column shows that is read from the files themselves, in the background
/// (`explorer/reads.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileValue {
    /// A picture's or video's size in pixels.
    Size,
    /// A video's or audio file's media details.
    Media,
}

/// A column, but for how its cells are drawn (`explorer/details.rs`) and compared
/// (`arke_core::sort`).
struct Column {
    col: Col,
    /// Key in `settings.json` (`column_order`, `column_widths`) and in the folder views file.
    key: &'static str,
    /// Locale key of the header label.
    text: &'static str,
    /// Its width until the user sizes it.
    width: fn() -> Pixels,
    /// Its cells read as numbers, at the right edge.
    at_right: bool,
    /// The sort order its header picks.
    sort: Option<SortColumn>,
    /// The setting that shows it; `None` for those that aren't switched on or off, nor moved.
    switch: Option<Switch>,
    reads: Option<FileValue>,
}

/// The setting that shows a column.
struct Switch {
    by_default: bool,
    get: fn(&Settings) -> bool,
    slot: fn(&mut Settings) -> &mut bool,
}

macro_rules! switch {
    ($field:ident, $by_default:expr) => {
        Some(Switch {
            by_default: $by_default,
            get: |settings| settings.$field,
            slot: |settings| &mut settings.$field,
        })
    };
}

/// The columns, by `Col as usize`.
static COLUMNS: [Column; Col::COUNT] = [
    Column {
        col: Col::Name,
        key: "name",
        text: "col.name",
        width: theme::col_name_max,
        at_right: false,
        sort: Some(SortColumn::Name),
        switch: None,
        reads: None,
    },
    Column {
        col: Col::Modified,
        key: "modified",
        text: "col.modified",
        width: date_width,
        at_right: false,
        sort: Some(SortColumn::Modified),
        switch: switch!(show_modified, true),
        reads: None,
    },
    Column {
        col: Col::Created,
        key: "created",
        text: "col.created",
        width: date_width,
        at_right: false,
        sort: Some(SortColumn::Created),
        switch: switch!(show_created, false),
        reads: None,
    },
    Column {
        col: Col::Type,
        key: "type",
        text: "col.type",
        width: theme::col_type,
        at_right: false,
        sort: Some(SortColumn::Type),
        switch: switch!(show_type, true),
        reads: None,
    },
    Column {
        col: Col::Size,
        key: "size",
        text: "col.size",
        width: theme::col_size,
        at_right: true,
        sort: Some(SortColumn::Size),
        switch: switch!(show_size, true),
        reads: None,
    },
    Column {
        col: Col::Extension,
        key: "extension",
        text: "col.extension",
        width: theme::col_extension,
        at_right: false,
        sort: Some(SortColumn::Extension),
        switch: switch!(show_extension, false),
        reads: None,
    },
    Column {
        col: Col::Attributes,
        key: "attributes",
        // On Unix it shows the permissions (`arke_core::Entry::attributes_shown`).
        text: if cfg!(unix) {
            "col.permissions"
        } else {
            "col.attributes"
        },
        width: attributes_width,
        at_right: false,
        sort: Some(SortColumn::Attributes),
        switch: switch!(show_attributes, false),
        reads: None,
    },
    Column {
        col: Col::LinkTarget,
        key: "link_target",
        text: "col.link_target",
        width: theme::col_link_target,
        at_right: false,
        // Its values are read in the background, so there's nothing to sort the listing by yet.
        sort: None,
        switch: switch!(show_link_target, false),
        reads: None,
    },
    Column {
        col: Col::Dimensions,
        key: "dimensions",
        text: "col.dimensions",
        width: theme::col_dimensions,
        at_right: false,
        sort: Some(SortColumn::Dimensions),
        switch: switch!(show_dimensions, false),
        reads: Some(FileValue::Size),
    },
    Column {
        col: Col::Length,
        key: "length",
        // The preview's "Length" row names it already.
        text: "preview.duration",
        width: theme::col_length,
        at_right: false,
        sort: Some(SortColumn::Length),
        switch: switch!(show_length, false),
        reads: Some(FileValue::Media),
    },
    Column {
        col: Col::Bitrate,
        key: "bitrate",
        text: "preview.bitrate",
        width: theme::col_bitrate,
        at_right: true,
        sort: Some(SortColumn::Bitrate),
        switch: switch!(show_bitrate, false),
        reads: Some(FileValue::Media),
    },
    Column {
        col: Col::Location,
        key: "location",
        text: "col.location",
        width: theme::col_location,
        at_right: false,
        sort: None,
        switch: None,
        reads: None,
    },
    Column {
        col: Col::Packed,
        key: "packed",
        text: "col.packed",
        width: theme::col_packed,
        at_right: true,
        sort: None,
        switch: None,
        reads: None,
    },
    Column {
        col: Col::Ratio,
        key: "ratio",
        text: "col.ratio",
        width: theme::col_ratio,
        at_right: true,
        sort: None,
        switch: None,
        reads: None,
    },
];

/// Width of the date columns.
fn date_width() -> Pixels {
    if full_dates() {
        // Full date-times are longer.
        // Scaled like every other column: at 150 % a fixed width was too narrow (#1304).
        theme::width_for_text(180.)
    } else {
        theme::col_modified()
    }
}

fn attributes_width() -> Pixels {
    if cfg!(unix) {
        // `rwxr-xr-x` is longer than Windows' few letters.
        theme::col_permissions()
    } else {
        theme::col_attributes()
    }
}

/// How many columns have a sort order, a switch, and something read from the files.
const fn counts() -> (usize, usize, usize) {
    let (mut sorted, mut switched, mut read) = (0, 0, 0);
    let mut at = 0;
    while at < Col::COUNT {
        let row = &COLUMNS[at];
        if row.sort.is_some() {
            sorted += 1;
        }
        if row.switch.is_some() {
            switched += 1;
        }
        if row.reads.is_some() {
            read += 1;
        }
        at += 1;
    }
    (sorted, switched, read)
}

/// What a list can be sorted by, in the order the sort flyout, the menus and Settings offer it:
/// `SortColumn`'s own.
pub(crate) const SORT_COLUMNS: [SortColumn; counts().0] = {
    let mut out = [SortColumn::Name; counts().0];
    let mut at = 0;
    while at < Col::COUNT {
        if let Some(sort) = COLUMNS[at].sort {
            out[sort as usize] = sort;
        }
        at += 1;
    }
    out
};

/// The column of each of [`SORT_COLUMNS`].
const SORTED: [Col; SORT_COLUMNS.len()] = {
    let mut out = [Col::Name; SORT_COLUMNS.len()];
    let mut at = 0;
    while at < Col::COUNT {
        if let Some(sort) = COLUMNS[at].sort {
            out[sort as usize] = COLUMNS[at].col;
        }
        at += 1;
    }
    out
};

/// [`SHOWN`] before the settings are applied.
const fn shown_at_first() -> u32 {
    let mut shown = Col::Name.bit();
    let mut at = 0;
    while at < Col::COUNT {
        let col = COLUMNS[at].col;
        if col.shown_by_default() {
            shown |= col.bit();
        }
        at += 1;
    }
    shown
}

impl Col {
    pub(crate) const COUNT: usize = Self::Ratio as usize + 1;

    /// The columns only a zip has, after the others.
    pub(crate) const OF_ZIP: [Self; 2] = [Self::Packed, Self::Ratio];

    pub(crate) const ALL: [Self; Self::COUNT] = {
        let mut out = [Self::Name; Self::COUNT];
        let mut at = 0;
        while at < Self::COUNT {
            out[at] = COLUMNS[at].col;
            at += 1;
        }
        out
    };

    /// The columns after Name in their default order. Size comes last, where it has always been;
    /// the newer ones sit between Type and Size.
    pub(crate) const MOVABLE: [Self; counts().1] = {
        let mut out = [Self::Size; counts().1];
        let (mut at, mut next) = (0, 0);
        while at < Self::COUNT {
            let col = COLUMNS[at].col;
            if col.movable() && !matches!(col, Self::Size) {
                out[next] = col;
                next += 1;
            }
            at += 1;
        }
        out
    };

    /// The columns that show something read from the files, and what.
    pub(crate) const READ: [(Self, FileValue); counts().2] = {
        let mut out = [(Self::Name, FileValue::Size); counts().2];
        let (mut at, mut next) = (0, 0);
        while at < Self::COUNT {
            if let Some(reads) = COLUMNS[at].reads {
                out[next] = (COLUMNS[at].col, reads);
                next += 1;
            }
            at += 1;
        }
        out
    };

    const fn row(self) -> &'static Column {
        &COLUMNS[self as usize]
    }

    const fn bit(self) -> u32 {
        1 << self as u32
    }

    fn slot(self) -> &'static AtomicU32 {
        &WIDTHS[self as usize]
    }

    /// Key in `settings.json` (`column_order`).
    pub(crate) const fn key(self) -> &'static str {
        self.row().key
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.key() == key)
    }

    /// Header label.
    pub(crate) fn label(self) -> std::borrow::Cow<'static, str> {
        t!(self.row().text)
    }

    /// Whether its cells read as numbers, at the right edge.
    pub(crate) const fn at_right(self) -> bool {
        self.row().at_right
    }

    /// Whether it can be moved, and switched on and off: not Name, nor what only search results
    /// or a zip have.
    pub(crate) const fn movable(self) -> bool {
        self.row().switch.is_some()
    }

    /// The sort order this column's header picks, if any. Dimensions, Length and Bitrate sort
    /// once every file has been read (`explorer/reads.rs`).
    pub(crate) const fn sort_column(self) -> Option<SortColumn> {
        self.row().sort
    }

    /// The column a list sorted by `sort` goes by.
    pub(crate) const fn of_sort(sort: SortColumn) -> Self {
        SORTED[sort as usize]
    }

    /// Whether the column is switched on (Settings or the header menu). Name always is.
    pub(crate) fn shown(self) -> bool {
        SHOWN.load(Ordering::Relaxed) & self.bit() != 0
    }

    /// The default of its setting.
    pub(crate) const fn shown_by_default(self) -> bool {
        matches!(
            self.row().switch,
            Some(Switch {
                by_default: true,
                ..
            })
        )
    }

    /// Whether `settings` switch the column on (what [`Self::shown`] reads once applied).
    pub(crate) fn enabled_in(self, settings: &Settings) -> bool {
        match &self.row().switch {
            Some(switch) => (switch.get)(settings),
            None => self == Self::Name,
        }
    }

    /// The setting behind [`Self::shown`]; `None` for those that aren't switched.
    pub(crate) fn setting(self, settings: &mut Settings) -> Option<&mut bool> {
        let switch = self.row().switch.as_ref()?;
        Some((switch.slot)(settings))
    }

    pub(crate) fn default_width(self) -> Pixels {
        (self.row().width)()
    }

    /// Allowed width range
    pub(crate) fn clamp(self, width: Pixels) -> Pixels {
        let (min, max) = match self {
            Self::Name => (160., 1600.),
            Self::Location => (56., 800.),
            _ => (56., 480.),
        };
        width.clamp(px(min), px(max))
    }
}

/// The Details columns one folder has of its own (#732, #1020): which are shown, in what order
/// and how wide. With "Remember view for each folder" on, changing the columns in a folder gives
/// it these, started from the app-wide ones; a folder without them shows the app-wide ones, which
/// stay the defaults Settings changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FolderColumns {
    /// Switched on, by `Col as usize` (Name always is).
    shown: [bool; Col::ALL.len()],
    /// The columns after Name, left to right.
    order: [Col; Col::MOVABLE.len()],
    /// Widths the user gave, by `Col as usize`, in px (0: the column's default).
    widths: [u16; Col::ALL.len()],
}

impl FolderColumns {
    /// The app-wide columns as they are now: where a folder's own start.
    pub(crate) fn current() -> Self {
        Self {
            shown: Col::ALL.map(Col::shown),
            order: order(),
            widths: Col::ALL.map(|col| stored_width(col).unwrap_or(0)),
        }
    }

    /// Whether `col` is switched on. Name always is; Location only exists in search results, and
    /// a zip's columns only in one.
    pub(crate) const fn shown(&self, col: Col) -> bool {
        if col.movable() {
            self.shown[col as usize]
        } else {
            matches!(col, Col::Name)
        }
    }

    /// Switches `col` on or off (those that aren't toggled stay as they are).
    pub(crate) const fn set_shown(&mut self, col: Col, on: bool) {
        if col.movable() {
            self.shown[col as usize] = on;
        }
    }

    /// The columns after Name, left to right (shown or not).
    pub(crate) const fn order(&self) -> [Col; Col::MOVABLE.len()] {
        self.order
    }

    pub(crate) const fn set_order(&mut self, order: [Col; Col::MOVABLE.len()]) {
        self.order = order;
    }

    /// The width the user gave `col` here (`None`: its default).
    pub(crate) fn user_width(&self, col: Col) -> Option<Pixels> {
        match self.widths[col as usize] {
            0 => None,
            w => Some(px(f32::from(w))),
        }
    }

    /// `col`'s width here: the one the user gave it, or its default.
    pub(crate) fn width(&self, col: Col) -> Pixels {
        self.user_width(col).unwrap_or_else(|| col.default_width())
    }

    /// Sizes `col` (`None`: back to its default), within its range.
    pub(crate) fn set_width(&mut self, col: Col, width: Option<Pixels>) {
        self.widths[col as usize] = width.map_or(0, |w| {
            f32::from(col.clamp(w))
                .round()
                .clamp(1., f32::from(u16::MAX)) as u16
        });
    }

    /// For the folder views file: the keys of the columns shown, the order's keys, and the
    /// widths given by key.
    pub(crate) fn to_keys(self) -> (Vec<String>, Vec<String>, Vec<(String, u16)>) {
        let shown = Col::MOVABLE
            .into_iter()
            .filter(|col| self.shown(*col))
            .map(|col| col.key().to_owned())
            .collect();
        let widths = Col::ALL
            .into_iter()
            .filter(|col| self.widths[*col as usize] != 0)
            .map(|col| (col.key().to_owned(), self.widths[col as usize]))
            .collect();
        (shown, order_keys(&self.order), widths)
    }

    /// Back from [`Self::to_keys`]'s form. Unknown keys are ignored; a column the list doesn't
    /// name is hidden, and the order takes the columns it lacks as [`parse_order`] does.
    pub(crate) fn from_keys(shown: &[String], order: &[String], widths: &[(String, u16)]) -> Self {
        let mut out = Self {
            shown: [false; Col::ALL.len()],
            order: parse_order(order),
            widths: [0; Col::ALL.len()],
        };
        for col in shown.iter().filter_map(|k| Col::from_key(k)) {
            out.set_shown(col, true);
        }
        for (key, width) in widths {
            if let Some(col) = Col::from_key(key) {
                out.set_width(col, (*width != 0).then(|| px(f32::from(*width))));
            }
        }
        out
    }
}

/// Column width (dragged value or default; Name's real default depends on the pane, see
/// [`user_width`]).
pub(crate) fn width(col: Col) -> Pixels {
    user_width(col).unwrap_or_else(|| col.default_width())
}

/// The width the user gave `col` (`None`: its default). Name has no fixed default, so layout
/// reads it from here.
pub(crate) fn user_width(col: Col) -> Option<Pixels> {
    match col.slot().load(Ordering::Relaxed) {
        0 => None,
        w => Some(px(w as f32)),
    }
}

/// Set a width while dragging (`None` resets); the lists in every window redraw on change. Saving
/// is up to the caller (on release).
pub(crate) fn set_width(col: Col, width: Option<Pixels>, cx: &mut App) {
    let value = width.map_or(0, |w| f32::from(col.clamp(w)).round() as u32);
    if col.slot().swap(value, Ordering::Relaxed) != value {
        note_change(cx);
    }
}

/// Current width for saving (`None` if never dragged).
pub(crate) fn stored_width(col: Col) -> Option<u16> {
    u16::try_from(col.slot().load(Ordering::Relaxed))
        .ok()
        .filter(|&w| w != 0)
}

/// Saves every column's width to settings, which all windows share (after one was dragged, in the
/// Details view, the search results or the Recycle Bin).
pub(crate) fn save_widths(cx: &mut App) {
    crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
        store.update(
            |st| {
                for col in Col::ALL {
                    st.column_widths.set(col, stored_width(col));
                }
            },
            cx,
        );
    });
}

/// Width the preview pane was dragged to (`None`: automatic, follows the window).
pub(crate) fn preview_width() -> Option<Pixels> {
    match PREVIEW_W.load(Ordering::Relaxed) {
        0 => None,
        w => Some(px(w as f32)),
    }
}

/// Set the preview pane width while dragging (`None` goes back to automatic); every window redraws
/// it on change. The caller clamps it and saves it on release.
pub(crate) fn set_preview_width(width: Option<Pixels>, cx: &mut App) {
    let value = width.map_or(0, |w| f32::from(w).round().max(1.) as u32);
    if PREVIEW_W.swap(value, Ordering::Relaxed) != value {
        note_change(cx);
    }
}

/// The room (the pane's width) the preview was dragged in, with its width kept as a share of it
/// (`None`: automatic, or saved without it).
pub(crate) fn preview_room() -> Option<Pixels> {
    match PREVIEW_ROOM.load(Ordering::Relaxed) {
        0 => None,
        w => Some(px(w as f32)),
    }
}

/// Sets the room the preview width was dragged in, together with [`set_preview_width`].
pub(crate) fn set_preview_room(room: Option<Pixels>, cx: &mut App) {
    let value = room.map_or(0, |w| f32::from(w).round().max(1.) as u32);
    if PREVIEW_ROOM.swap(value, Ordering::Relaxed) != value {
        note_change(cx);
    }
}

/// Current room of the dragged preview width for saving (`None` if not known).
pub(crate) fn stored_preview_room() -> Option<u16> {
    u16::try_from(PREVIEW_ROOM.load(Ordering::Relaxed))
        .ok()
        .filter(|&w| w != 0)
}

/// Smallest and largest share (thousandths) of the preview pane's height the content may take
/// when dragged: the name and details below keep room, and the content stays big enough to drag
/// back.
pub(crate) const PREVIEW_SPLIT_RANGE: (u32, u32) = (150, 800);

/// Share of the preview pane's height the preview content takes (`None`: automatic).
pub(crate) fn preview_split() -> Option<f32> {
    match PREVIEW_SPLIT.load(Ordering::Relaxed) {
        0 => None,
        v => Some(v as f32 / 1000.),
    }
}

/// Sets the share (0 to 1) while dragging, kept within [`PREVIEW_SPLIT_RANGE`] (`None` goes back
/// to automatic); every window redraws it on change. Saved on release by the caller.
pub(crate) fn set_preview_split(share: Option<f32>, cx: &mut App) {
    let value = share.map_or(0, |s| {
        ((s * 1000.).round().max(0.) as u32).clamp(PREVIEW_SPLIT_RANGE.0, PREVIEW_SPLIT_RANGE.1)
    });
    if PREVIEW_SPLIT.swap(value, Ordering::Relaxed) != value {
        note_change(cx);
    }
}

/// Whether the preview pane's details are folded away (#180).
pub(crate) fn preview_info_hidden() -> bool {
    PREVIEW_INFO_HIDDEN.load(Ordering::Relaxed)
}

/// Folds the preview pane's details away or brings them back; every window redraws it. Saved by
/// the caller.
pub(crate) fn set_preview_info_hidden(hidden: bool, cx: &mut App) {
    if PREVIEW_INFO_HIDDEN.swap(hidden, Ordering::Relaxed) != hidden {
        note_change(cx);
    }
}

/// Current share for saving (`None` if automatic).
pub(crate) fn stored_preview_split() -> Option<u16> {
    u16::try_from(PREVIEW_SPLIT.load(Ordering::Relaxed))
        .ok()
        .filter(|&v| v != 0)
}

/// Current preview pane width for saving (`None` if automatic).
pub(crate) fn stored_preview_width() -> Option<u16> {
    u16::try_from(PREVIEW_W.load(Ordering::Relaxed))
        .ok()
        .filter(|&w| w != 0)
}

/// The size the user dragged Quick Look's card to: width and height, each `None` while automatic
/// (it follows the window).
pub(crate) fn look_size() -> (Option<Pixels>, Option<Pixels>) {
    let read = |slot: &AtomicU32| match slot.load(Ordering::Relaxed) {
        0 => None,
        v => Some(px(v as f32)),
    };
    (read(&LOOK_W), read(&LOOK_H))
}

/// Sets the card's size while dragging (`None`: automatic again); every window redraws it on
/// change. The caller clamps it and saves it on release.
pub(crate) fn set_look_size(size: (Option<Pixels>, Option<Pixels>), cx: &mut App) {
    let value = |v: Option<Pixels>| v.map_or(0, |v| f32::from(v).round().max(1.) as u32);
    let (w, h) = (value(size.0), value(size.1));
    let changed = LOOK_W.swap(w, Ordering::Relaxed) != w;
    let changed = LOOK_H.swap(h, Ordering::Relaxed) != h || changed;
    if changed {
        note_change(cx);
    }
}

/// Current card size for saving (`None`: automatic).
pub(crate) fn stored_look_size() -> (Option<u16>, Option<u16>) {
    let read = |slot: &AtomicU32| {
        u16::try_from(slot.load(Ordering::Relaxed))
            .ok()
            .filter(|&v| v != 0)
    };
    (read(&LOOK_W), read(&LOOK_H))
}

/// The column view's resizable columns (the third one, the preview, takes what they leave).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewColumn {
    Parent,
    Current,
}

/// Width the user gave a column view column (`None`: its default).
pub(crate) fn view_column_width(col: ViewColumn) -> Option<Pixels> {
    match VIEW_COLUMN_W[col as usize].load(Ordering::Relaxed) {
        0 => None,
        w => Some(px(w as f32)),
    }
}

/// Set a column view width while dragging or fitting (the caller clamps it); every window redraws
/// it on change. Saving is up to the caller.
pub(crate) fn set_view_column_width(col: ViewColumn, width: Option<Pixels>, cx: &mut App) {
    let value = width.map_or(0, |w| f32::from(w).round().max(1.) as u32);
    if VIEW_COLUMN_W[col as usize].swap(value, Ordering::Relaxed) != value {
        note_change(cx);
    }
}

/// Current column view widths for saving.
pub(crate) fn stored_view_column_widths() -> crate::settings::ColumnViewWidths {
    let get = |col: ViewColumn| {
        u16::try_from(VIEW_COLUMN_W[col as usize].load(Ordering::Relaxed))
            .ok()
            .filter(|&w| w != 0)
    };
    crate::settings::ColumnViewWidths {
        parent: get(ViewColumn::Parent),
        current: get(ViewColumn::Current),
        other: serde_json::Map::new(),
    }
}

/// The columns after Name, left to right (shown or not).
pub(crate) fn order() -> [Col; Col::MOVABLE.len()] {
    *ORDER.read()
}

/// Reads `column_order` from settings: known keys in their saved order, then any column the list
/// doesn't mention at its default place (right after the default neighbor that precedes it).
pub(crate) fn parse_order(keys: &[String]) -> [Col; Col::MOVABLE.len()] {
    let mut order: Vec<Col> = Vec::with_capacity(Col::MOVABLE.len());
    for col in keys.iter().filter_map(|k| Col::from_key(k)) {
        if col.movable() && !order.contains(&col) {
            order.push(col);
        }
    }
    for (ix, col) in Col::MOVABLE.into_iter().enumerate() {
        if order.contains(&col) {
            continue;
        }
        let after = Col::MOVABLE[..ix]
            .iter()
            .rev()
            .find_map(|prev| order.iter().position(|c| c == prev));
        order.insert(after.map_or(0, |at| at + 1), col);
    }
    let mut out = Col::MOVABLE;
    out.copy_from_slice(&order);
    out
}

/// `order` with `moved` placed where `target` is: before it when moving left, after it when moving
/// right (what dragging a header onto another does). `target` Name means the first place.
pub(crate) fn reordered(
    order: [Col; Col::MOVABLE.len()],
    moved: Col,
    target: Col,
) -> [Col; Col::MOVABLE.len()] {
    let to = if target == Col::Name {
        0
    } else {
        match order.iter().position(|c| *c == target) {
            Some(to) => to,
            None => return order,
        }
    };
    placed(order, moved, to)
}

/// `order` with `moved` at place `to` (from 0, the last place past the end), the others keeping
/// theirs: what every move of a column comes to, the header's drag ([`reordered`]) and the
/// labels' in Settings, by mouse or by key (#2229).
pub(crate) fn placed(
    order: [Col; Col::MOVABLE.len()],
    moved: Col,
    to: usize,
) -> [Col; Col::MOVABLE.len()] {
    let Some(from) = order.iter().position(|c| *c == moved) else {
        return order;
    };
    let mut list = order.to_vec();
    let col = list.remove(from);
    list.insert(to.min(list.len()), col);
    let mut out = order;
    out.copy_from_slice(&list);
    out
}

/// Settings value for `order`.
pub(crate) fn order_keys(order: &[Col]) -> Vec<String> {
    order.iter().map(|c| c.key().to_owned()).collect()
}

/// Apply settings; the views drawing from them redraw on change.
pub(crate) fn apply(settings: &Settings, cx: &mut App) {
    let full_dates = settings.full_dates;
    let mut changed = FULL_DATES.swap(full_dates, Ordering::Relaxed) != full_dates;
    let shown = Col::ALL
        .into_iter()
        .filter(|col| col.enabled_in(settings))
        .fold(0, |shown, col| shown | col.bit());
    changed |= SHOWN.swap(shown, Ordering::Relaxed) != shown;
    SINGLE_CLICK.store(settings.single_click, Ordering::Relaxed);
    POINT_TO_SELECT.store(settings.point_to_select, Ordering::Relaxed);
    ARCHIVES_AS_FOLDERS.store(settings.archives_as_folders, Ordering::Relaxed);
    crate::platform::sys::set_fast_recycle(settings.fast_recycle);
    crate::platform::sys::set_fast_copy(settings.fast_copy);
    for col in Col::ALL {
        let value = settings.column_widths.get(col).map_or(0, u32::from);
        changed |= col.slot().swap(value, Ordering::Relaxed) != value;
    }
    let preview = settings.preview_width.map_or(0, u32::from);
    changed |= PREVIEW_W.swap(preview, Ordering::Relaxed) != preview;
    let room = settings.preview_room.map_or(0, u32::from);
    changed |= PREVIEW_ROOM.swap(room, Ordering::Relaxed) != room;
    // Clamped like a drag: a hand-edited value can't hide the name and details or the content.
    let split = settings.preview_split.map_or(0, |v| {
        u32::from(v).clamp(PREVIEW_SPLIT_RANGE.0, PREVIEW_SPLIT_RANGE.1)
    });
    changed |= PREVIEW_SPLIT.swap(split, Ordering::Relaxed) != split;
    let info_hidden = settings.preview_info_hidden;
    changed |= PREVIEW_INFO_HIDDEN.swap(info_hidden, Ordering::Relaxed) != info_hidden;
    for (slot, value) in [
        (&LOOK_W, settings.look_width),
        (&LOOK_H, settings.look_height),
    ] {
        let value = value.map_or(0, u32::from);
        changed |= slot.swap(value, Ordering::Relaxed) != value;
    }
    let view_columns = &settings.column_view_widths;
    for (col, width) in [
        (ViewColumn::Parent, view_columns.parent),
        (ViewColumn::Current, view_columns.current),
    ] {
        let value = width.map_or(0, u32::from);
        changed |= VIEW_COLUMN_W[col as usize].swap(value, Ordering::Relaxed) != value;
    }
    let order = parse_order(&settings.column_order);
    if *ORDER.read() != order {
        *ORDER.write() = order;
        changed = true;
    }
    // Size units are set in core, where the formatting lives.
    changed |= arke_core::format::set_decimal_sizes(settings.decimal_sizes);
    changed |= arke_core::format::set_kb_column(settings.kb_sizes);
    if changed {
        // Dates and size units show in more views than the ones following these preferences
        // (Home's drives, Properties): every window repaints in full, as for a new theme
        // (`Workspace::sync_look`).
        theme::touch();
        note_change(cx);
    }
}

/// Show full date-times for Modified (instead of short forms like "Today 07:49").
/// The name of the short (`full` false) or full date format, with the time now written that way
/// as the file list writes it on this PC (D#620: a fixed example didn't match the regional
/// format).
pub(crate) fn dates_label(full: bool) -> std::borrow::Cow<'static, str> {
    use crate::shell::Shell as _;
    let (shell, now) = (crate::platform::SystemShell, std::time::SystemTime::now());
    if full {
        t!("settings.dates_full", example = shell.format_time(now))
    } else {
        t!(
            "settings.dates_short",
            example = shell.format_time_short(now)
        )
    }
}

pub(crate) fn full_dates() -> bool {
    FULL_DATES.load(Ordering::Relaxed)
}

/// Open on single click (on release; select with Ctrl/Shift click, marquee or keyboard).
pub(crate) fn single_click() -> bool {
    SINGLE_CLICK.load(Ordering::Relaxed)
}

/// Single-click mode selects the item the pointer rests on (#46).
pub(crate) fn point_to_select() -> bool {
    single_click() && POINT_TO_SELECT.load(Ordering::Relaxed)
}

/// Archives open as folders whatever program is set for their type (#2069).
pub(crate) fn archives_as_folders() -> bool {
    ARCHIVES_AS_FOLDERS.load(Ordering::Relaxed)
}

/// Modified column width: dragged value or default (full date-times are longer).
pub(crate) fn modified_width() -> Pixels {
    width(Col::Modified)
}

pub(crate) fn size_width() -> Pixels {
    width(Col::Size)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(cols: &[&str]) -> Vec<String> {
        cols.iter().map(|&k| k.to_owned()).collect()
    }

    /// The table has each column once, in the order of the enum, which its rows are looked up by;
    /// what is made from it agrees with core's list of the sorts whose values are read from files.
    #[test]
    fn the_table_has_every_column_in_order() {
        for (at, row) in COLUMNS.iter().enumerate() {
            assert_eq!(row.col as usize, at, "{:?}", row.col);
            assert_eq!(Col::from_key(row.key), Some(row.col), "its key is its own");
            assert_ne!(row.col.label(), row.text, "the locale files have it");
            if let Some(sort) = row.sort {
                assert_eq!(Col::of_sort(sort), row.col);
                assert_eq!(SORT_COLUMNS[sort as usize], sort);
                assert_eq!(sort.is_read(), row.reads.is_some(), "{sort:?}");
            }
        }
    }

    /// Saved orders load as saved; unknown keys, Name and repeats are dropped, and columns the file
    /// doesn't know yet appear at their default place.
    #[test]
    fn column_order_loads_leniently() {
        assert_eq!(parse_order(&[]), Col::MOVABLE);
        let order = parse_order(&keys(&[
            "size", "type", "name", "hologram", "type", "modified",
        ]));
        assert_eq!(
            order,
            [
                Col::Size,
                Col::Type,
                Col::Extension,
                Col::Attributes,
                Col::LinkTarget,
                Col::Dimensions,
                Col::Length,
                Col::Bitrate,
                Col::Modified,
                Col::Created,
            ]
        );
        let all = order_keys(&order);
        assert_eq!(parse_order(&all), order, "round trip");
    }

    /// Dragging right lands after the target, dragging left before it, onto Name goes first.
    #[test]
    fn reordering_moves_one_column() {
        let start = Col::MOVABLE;
        let right = reordered(start, Col::Modified, Col::Type);
        assert_eq!(&right[..3], &[Col::Created, Col::Type, Col::Modified]);
        let left = reordered(start, Col::Size, Col::Created);
        assert_eq!(&left[..3], &[Col::Modified, Col::Size, Col::Created]);
        let first = reordered(start, Col::LinkTarget, Col::Name);
        assert_eq!(first[0], Col::LinkTarget);
        assert_eq!(reordered(start, Col::Type, Col::Type), start);
    }

    /// A column put at a place takes it, the others keep their order; past the end is the last
    /// place (#2229).
    #[test]
    fn a_column_is_placed() {
        let start = Col::MOVABLE;
        let first = placed(start, Col::Size, 0);
        assert_eq!(&first[..3], &[Col::Size, Col::Modified, Col::Created]);
        let second = placed(start, Col::Modified, 1);
        assert_eq!(&second[..3], &[Col::Created, Col::Modified, Col::Type]);
        let last = placed(start, Col::Modified, start.len() + 4);
        assert_eq!(last[start.len() - 1], Col::Modified);
        assert_eq!(placed(start, Col::Type, 2), start, "where it is");
    }
}
