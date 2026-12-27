// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Contents of one tab: toolbar (back/forward/up/refresh, path bar, filter box), sidebar,
//! virtualized file list (or subfolder search results) and status bar. The tab strip lives in
//! `workspace.rs`.
//!
//! Everything here runs on the UI thread and must not do file system or Shell I/O.
//! Directory I/O goes through `DirService`, search through `SearchService`, and Shell calls run
//! on background threads. Results come back over flume channels and are handled in `handle_event`.

use rust_i18n::t;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use arke_core::{
    DirModel, DirService, Entry, Fs, Gen, History, IoEvent, ListTiming, NavKind, NavPage,
    SearchResults, SearchService, Selection, SortSpec, TypeAhead,
};
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyBinding, Pixels, ScrollStrategy,
    SharedString, Subscription, Task, UniformListScrollHandle, Window, actions, prelude::*, px,
};

mod menu;
#[cfg(test)]
pub(crate) use menu::forget_absent as forget_absent_pins;
#[cfg(test)]
pub(crate) use menu::{
    ContextMenu as ContextMenuForTest, EarlyMenu as EarlyMenuForTest, MenuEntry as MenuEntryForTest,
};
pub(crate) mod ahead;
mod asked_sizes;
mod backdrop;
mod bar_layout;
mod bin_ask;
mod bitrate;
pub(crate) mod checks;
mod cloud;
mod columns;
mod compare;
mod confirm;
mod conflict_dialog;
mod conflicts;
mod copying;
mod custom;
mod details;
mod dimensions;
mod dnd;
// The shared drop policy: every place that takes drops asks it (through `dnd.rs`).
pub(crate) mod drop_policy;
pub(crate) mod elevate;
pub(crate) mod enter;
mod events;
mod extract_undo;
mod facts;
mod favorite_ops;
mod filters;
mod flow;
mod fold;
mod folder_view;
mod frame;
mod fresh;
mod get_access;
pub(crate) mod groups;
mod held_up;
mod hover_info;
mod icons;
mod kept_search;
mod late_files;
mod layout;
mod length;
mod list_ime;
mod localized_names;
mod markdown_view;
mod marquee;
mod navigation;
pub(crate) use navigation::{PlacesTarget, reload_places_of};
mod op_view;
pub(crate) mod ops;
mod packed;
mod paste_data;
mod path_bar;
mod path_edit;
pub(crate) mod photos;
mod preview;
mod program_marks;
mod reads;
mod refresh_flash;
pub(crate) mod restore_undo;
#[cfg(test)]
pub(crate) use refresh_flash::TINT as REFRESH_TINT;
pub(crate) mod scope;
mod search;
mod search_rename;
pub(crate) mod search_select;
mod search_tokens;
mod selection;
mod selection_totals;
mod shelf_ops;
pub(crate) mod similar;
pub(crate) mod sizes;
mod sort_filter;
mod sort_flyout;
pub(crate) use sort_flyout::{
    ChoiceRow, FLYOUT_W, FlyoutChoice, Looks, SORT_BUTTON, Track, around_rows, column_track,
    columns_width, direction_track, flyout_step, panel_width, sort_control, sort_dialog,
    sort_heading, surface,
};
mod sortopts;
pub(crate) use sortopts::{GroupPick, SORT_COLUMNS, group_picks};
mod status_chip;
mod status_total;
pub(crate) mod tagging;
mod toolbar;
pub(crate) use toolbar::{FlyoutKeys, ToolbarKeys, ToolbarStop};
mod top_bar;
mod tree;
#[cfg(test)]
pub(crate) use sizes::{FolderSize, outdate as outdate_sizes};
mod version_marks;
mod view;
mod viewopts;

pub(crate) use dnd::{
    Added, DragPreview, DraggedFiles, DraggingOutside, DropPlace, Edges, FileDrag, Look,
    PendingDragOut, PendingDrop, RecycledDrag, RightDrag, ScrollAxis, ShelfDrag, TakesDrops,
    clear_drop_hover, decide_other, drop_over, edge_scroller, end_list_drag, favorite_leaves_at,
    forget_shortcuts, hovered_at, in_drop_folder, keys_changed_mid_drag, landing, landing_on,
    list_drag_ended, new_drop_folder, places_edge_scroller, report_nothing, stop_drag,
    told_highlight,
};
#[cfg(test)]
pub(crate) use dnd::{
    ListDragStart, decide_for_test, drop_for_test, drop_hover_for_test, landed_for_test,
};
pub(crate) use facts::fixed_by_path;
pub(crate) use icons::IconSize;
// The icon sizes' Ctrl+wheel and pinch steps, which the Recycle Bin's views take too (#1042).
pub(crate) use icons::{
    PINCH_PER_STEP, ZoomTarget, lines_per_notch, take_steps, wheel_notches, zoom as icon_zoom,
};
pub(crate) use layout::{SharedPreview, shared_preview};
#[cfg(any(windows, test))]
pub(crate) use menu::learn_warmed_menu;
pub(crate) use menu::{Pack, app_name, open_in_file_manager_label};
// The keys of a menu, which the window's own menus (`workspace/sidebar/menu.rs`) answer too.
pub(crate) use menu::{
    MenuConfirm, MenuDismiss, MenuDown, MenuEnd, MenuHome, MenuLeft, MenuRight, MenuUp,
};
// The access keys of those menus, drawn and told as the file list's menu does.
pub(crate) use menu::{Cues, access_key_text, access_text, assign_access};
// The menus of folders and files outside the file list, and the submenus of the window's own
// menus, which are the file list's menu's.
pub(crate) use menu::{MenuCommand, PlaceMenu, SideMenu, SideRow, glyph_for, submenu_chevron};
// The menus Settings › Context menu shows the order of (#1431).
pub(crate) use menu::{
    Inside, MenuKind, MenuOwner, Shown, ShownButton, ShownRow, action_label, action_name,
    action_room, icon_row_holds, menu_built_layout, menu_sample, most_buttons, pin_is_submenu,
    pin_look, widest as widest_menu,
};
#[cfg(test)]
pub(crate) use preview::VideoShown;
pub(crate) use preview::program_rows;
#[cfg(test)]
pub(crate) use preview::{PreviewBody, PreviewData};
#[cfg(test)]
pub(crate) use preview::{Saved, saved_since, take_built_rows_for_test};
pub(crate) use selection::{OnRelease, press_selection};
pub(crate) use top_bar::{
    AdminAlone, TitleLayout, page_search_row, tabs_in_title_bar, title_name_width,
    title_search_place,
};

// The confirmation's keys, which the Recycle Bin's confirmation uses too (#844).
pub(crate) use bar_layout::edit_layout_button;
pub(crate) use confirm::{ConfirmButton, ConfirmKeys, confirm_keys};
// What the Properties window asks before and after a rename, as the list does.
pub(crate) use confirm::{admin_item, extension_changed};
pub(crate) use conflicts::Answers;
#[cfg(test)]
pub(crate) use conflicts::Choice;
pub(crate) use details::text_width;
pub(crate) use marquee::{beside_text, marquee_box};
pub(crate) use ops::commit_problem;
pub(crate) use ops::{
    CopyFiles, CutFiles, DeleteFiles, NewFolder, PasteFiles, RedoFileOp, RedoStack, RenameFile,
    UndoFileOp, UndoHistory,
};
#[cfg(test)]
pub(crate) use ops::{changes_share_list, typing_problem};
pub(crate) use view::buttons::{
    caption_buttons, ghost_button, ghost_button_signal, vertical_divider, view_segment,
};
pub(crate) use view::cells::RENAME_MAX_LINES;
pub(crate) use view::cells::date_cell;
pub(crate) use view::cells::location_box;
pub(crate) use view::cells::shown_file_name;
pub(crate) use view::cells::size_box;
pub(crate) use view::cells::{
    arke_icon, entry_icon, entry_visual, file_icon, kind_icon, known_folder_icon, path_icon,
    system_icon, typed_icon,
};
#[cfg(test)]
pub(crate) use view::decor::drawn;
pub(crate) use view::list::grid_columns;
pub(crate) use view::toasts::{error_toast_keyed, toast_width};

use crate::bench::Bench;
use crate::media::MediaStore;
use crate::redraw::Stores;
use crate::settings::{Density, SettingsStore};
use crate::shell::WindowRef;
use crate::shell::{Place, Shell};
use crate::text_input::TextInput;

actions!(
    explorer,
    [
        SelectPrev,
        SelectNext,
        SelectPageUp,
        SelectPageDown,
        SelectFirst,
        SelectLast,
        ExtendPrev,
        ExtendNext,
        /// Shift+Left and Shift+Right: one item back or on in the views with several to a row
        /// (#990).
        ExtendLeft,
        ExtendRight,
        ExtendPageUp,
        ExtendPageDown,
        ExtendFirst,
        ExtendLast,
        /// Ctrl+arrows, Ctrl+Home and Ctrl+End: move the cursor and leave the selection as it is,
        /// to pick items that aren't next to each other with Ctrl+Space (D#1160).
        CursorPrev,
        CursorNext,
        CursorLeft,
        CursorRight,
        CursorFirst,
        CursorLast,
        SelectAll,
        /// Selects what isn't selected and deselects what is (no key by default, #879).
        InvertSelection,
        ToggleCursor,
        /// Space: Quick Look (or the external preview program), a command like the others so its
        /// key can be changed or cleared.
        SpacePreview,
        Escape,
        OpenSelected,
        OpenInNewTab,
        /// The folder under the cursor opens in the other side of a split tab, splitting it first
        /// when it isn't (no key by default).
        OpenInSplit,
        /// Alt+Enter: the Properties window for the selection.
        ShowProperties,
        OpenLocation,
        GoUp,
        GoBack,
        GoForward,
        Refresh,
        FocusPathBar,
        FocusFilter,
        FocusSearch,
        /// Ctrl+K: the search box, searching the whole computer.
        FocusComputerSearch,
        ToggleSearchMode,
        ToggleHidden,
        /// Shows or hides file name extensions, as the view options' switch does (no key by
        /// default, #880).
        ToggleExtensions,
        /// Folds the preview pane's details away or brings them back, as the button over them
        /// does (no key by default, #180).
        TogglePreviewDetails,
        /// Collapses every group of the list, as a group header's menu does (no key by default,
        /// #489).
        CollapseAllGroups,
        /// Expands every group of the list (no key by default, #489).
        ExpandAllGroups,
        /// Ctrl+numpad plus: sizes every Details column to fit what it shows, as Explorer does.
        FitColumns,
        /// Ctrl+Shift+C: quoted paths of the selection, one per line, or the current folder if
        /// nothing is selected.
        CopyAsPath,
        MoveLeft,
        MoveRight,
        ViewDetails,
        /// Large icons (Ctrl+Shift+2).
        ViewIcons,
        /// Extra large icons (Ctrl+Shift+1).
        ViewIconsExtraLarge,
        /// Medium icons (Ctrl+Shift+3).
        ViewIconsMedium,
        /// Small icons (Ctrl+Shift+4).
        ViewIconsSmall,
        ViewColumns,
        /// The photo wall (Ctrl+Shift+9, #289).
        ViewPhotos,
        /// List (Ctrl+Shift+5, as in File Explorer, #364).
        ViewList,
        /// Details view: folders expand in the list (setting, also in the view options flyout).
        ToggleTree,
        CopyToPeer,
        MoveToPeer,
        FocusOtherPane,
        /// Ctrl+Shift+A: put the selection on the shelf.
        AddToShelf,
        /// Ctrl+= / Ctrl+- / Ctrl+0 in Quick Look: zoom the preview in, out, back to normal.
        LookZoomIn,
        LookZoomOut,
        LookZoomReset,
        /// Ctrl+Shift+Enter in Quick Look: choose the app to open the item with.
        LookOpenWith,
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    // The confirmation and conflict dialogs' Tab and Enter (the window binds them too).
    crate::components::dialog::bind_keys(cx);
    path_bar::bind_keys(cx);
    view::toasts::bind_keys(cx);
    view::list::bind_failed_keys(cx);
    crate::properties::bind_keys(cx);
    let list = Some("FileList");
    let root = Some("Explorer");
    let filter = Some("FilterBar");
    cx.bind_keys([
        KeyBinding::new("up", SelectPrev, list),
        KeyBinding::new("down", SelectNext, list),
        KeyBinding::new("pageup", SelectPageUp, list),
        KeyBinding::new("pagedown", SelectPageDown, list),
        KeyBinding::new("home", SelectFirst, list),
        KeyBinding::new("end", SelectLast, list),
        KeyBinding::new("shift-up", ExtendPrev, list),
        KeyBinding::new("shift-down", ExtendNext, list),
        KeyBinding::new("shift-left", ExtendLeft, list),
        KeyBinding::new("shift-right", ExtendRight, list),
        KeyBinding::new("shift-pageup", ExtendPageUp, list),
        KeyBinding::new("shift-pagedown", ExtendPageDown, list),
        KeyBinding::new("shift-home", ExtendFirst, list),
        KeyBinding::new("shift-end", ExtendLast, list),
        // Ctrl+PageUp and Ctrl+PageDown stay the tab switch.
        KeyBinding::new("ctrl-up", CursorPrev, list),
        KeyBinding::new("ctrl-down", CursorNext, list),
        KeyBinding::new("ctrl-left", CursorLeft, list),
        KeyBinding::new("ctrl-right", CursorRight, list),
        KeyBinding::new("ctrl-home", CursorFirst, list),
        KeyBinding::new("ctrl-end", CursorLast, list),
        KeyBinding::new("ctrl-a", SelectAll, list),
        KeyBinding::new("ctrl-space", ToggleCursor, list),
        // Where Ctrl+Space turns the Chinese input method on and off (#944).
        KeyBinding::new("ctrl-alt-space", ToggleCursor, list),
        KeyBinding::new("space", SpacePreview, list),
        KeyBinding::new("shift-space", SpacePreview, list),
        KeyBinding::new("escape", Escape, list),
        KeyBinding::new("enter", OpenSelected, list),
        KeyBinding::new("ctrl-enter", OpenInNewTab, list),
        KeyBinding::new("alt-enter", ShowProperties, list),
        // The right Alt, where it is AltGr (`commands.rs` `with_alt_gr`).
        KeyBinding::new("ctrl-alt-enter", ShowProperties, list),
        KeyBinding::new("shift-enter", OpenLocation, list),
        KeyBinding::new("backspace", GoUp, list),
        // Grid view: move one cell left or right (no-op in details view).
        // Details view with the folder tree on: expand/collapse.
        KeyBinding::new("left", MoveLeft, list),
        KeyBinding::new("right", MoveRight, list),
        // Dual pane: Alt+C copies and Alt+M moves to the other side (as in OneCommander). Tab and
        // Shift+Tab reach the other pane as the next and previous stop (`workspace.rs`), so
        // there is no separate key to switch (`FocusOtherPane` stays as a command).
        // Total Commander's F5/F6 are avoided on purpose: F5 is refresh on Windows, and a slip
        // would copy files.
        // Without a split these keys fall through to other handlers.
        KeyBinding::new("alt-c", CopyToPeer, list),
        KeyBinding::new("alt-m", MoveToPeer, list),
        // Only while Quick Look is open; otherwise they pass on.
        KeyBinding::new("ctrl-=", LookZoomIn, list),
        KeyBinding::new("ctrl--", LookZoomOut, list),
        KeyBinding::new("ctrl-0", LookZoomReset, list),
        // Explorer's Ctrl+numpad plus: the numpad key reports "+", and so does Ctrl+Shift+= (the
        // shift is taken up by producing the character).
        KeyBinding::new("ctrl-+", FitColumns, list),
        KeyBinding::new("ctrl-shift-enter", LookOpenWith, list),
        // Down in the filter box moves focus to the list.
        KeyBinding::new("down", SelectNext, filter),
        KeyBinding::new("alt-up", GoUp, root),
        KeyBinding::new("alt-left", GoBack, root),
        KeyBinding::new("alt-right", GoForward, root),
        // The Browser Back / Forward keys, and what gesture software sends for them (#472).
        KeyBinding::new("back", GoBack, root),
        KeyBinding::new("forward", GoForward, root),
        KeyBinding::new("f5", Refresh, root),
        KeyBinding::new("ctrl-r", Refresh, root),
        KeyBinding::new("ctrl-l", FocusPathBar, root),
        KeyBinding::new("alt-d", FocusPathBar, root),
        KeyBinding::new("ctrl-f", FocusFilter, root),
        KeyBinding::new("ctrl-shift-f", FocusSearch, root),
        KeyBinding::new("ctrl-k", FocusComputerSearch, root),
        KeyBinding::new("alt-s", ToggleSearchMode, root),
        KeyBinding::new("ctrl-h", ToggleHidden, root),
        KeyBinding::new("ctrl-shift-c", CopyAsPath, root),
        KeyBinding::new("ctrl-shift-a", AddToShelf, root),
    ]);
    // Same as Explorer: Ctrl+Shift+6 details, Ctrl+Shift+1/2/3/4 extra large, large, medium and
    // small icons, Ctrl+Shift+5 list. The photo wall takes Ctrl+Shift+9, which Explorer leaves
    // free (its 7 and 8 are views Arke doesn't have, and a press there shouldn't land on the
    // wall).
    // On Windows Shift+digit produces a symbol (Shift+2 = @). KeyBinding::new doesn't map that, so
    // KeyBinding::load is needed to apply the platform keyboard mapping or the keys never match.
    let platform_bindings: Vec<KeyBinding> = [
        (
            "ctrl-shift-6",
            Box::new(ViewDetails) as Box<dyn gpui::Action>,
        ),
        ("ctrl-shift-1", Box::new(ViewIconsExtraLarge)),
        ("ctrl-shift-2", Box::new(ViewIcons)),
        ("ctrl-shift-3", Box::new(ViewIconsMedium)),
        ("ctrl-shift-4", Box::new(ViewIconsSmall)),
        ("ctrl-shift-5", Box::new(ViewList)),
        ("ctrl-shift-9", Box::new(ViewPhotos)),
    ]
    .into_iter()
    .filter_map(|(keys, action)| {
        let context = gpui::KeyBindingContextPredicate::parse("Explorer")
            .ok()
            .map(std::rc::Rc::new);
        KeyBinding::load(keys, action, context, false, None, cx).ok()
    })
    .collect();
    cx.bind_keys(platform_bindings);
    scope::bind_keys(cx);
    ops::bind_keys(cx);
    confirm::bind_keys(cx);
    tagging::bind_keys(cx);
    conflict_dialog::bind_keys(cx);
    menu::bind_keys(cx);
}

/// Up to this many items, filter inline on the UI thread (microseconds) to avoid an extra frame of
/// flicker. Pages that filter their own items do the same (`page_filter.rs`).
pub(crate) const INLINE_FILTER_MAX: usize = 3_000;

/// Button on the error banner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ErrorAction {
    /// Try opening this location again.
    Retry(PathBuf),
    /// Log in to the share containing this location, then open it.
    Login(PathBuf),
    /// Run this file operation again: the items of a failed one that are worth retrying (a
    /// program had them open, say).
    RetryOp(Box<crate::shell::FileOp>),
    /// Open this archive with the app Windows has for it: Arke can't read how it is compressed
    /// (#341).
    OpenDefault(PathBuf),
    /// Windows' dialog that unlocks this BitLocker drive, then open it (#623).
    Unlock(PathBuf),
    /// A drive that can't be read (#1516): try it again, or Format it through Windows' dialog.
    BrokenDrive(PathBuf),
    /// "Get access permanently" to this folder, whose permissions refuse the user, as File
    /// Explorer's Continue does (#1085), then open it. `asking` while the system's permission
    /// prompt is up and the permissions change.
    GetAccess { path: PathBuf, asking: bool },
    /// Ask for the password of the archive this is in.
    ArchivePassword(PathBuf),
}

#[derive(Clone)]
pub(crate) struct Services {
    pub(crate) fs: Arc<dyn Fs>,
    pub(crate) shell: Arc<dyn Shell>,
    /// SFTP and WebDAV servers (sign-in, host keys); `fs` and `shell` already route remote
    /// paths there.
    pub(crate) remotes: Arc<arke_remote::Remotes>,
}

pub(crate) enum AppEvent {
    Io(IoEvent),
    Search(SearchResults),
    Places(Vec<Place>),
    /// Refreshed disk capacity: (root, (free, total)).
    DiskSpace(Vec<(PathBuf, (u64, u64))>),
    /// The drive that failed to open is a locked BitLocker drive (#623).
    DriveLocked(PathBuf),
    /// The drive that failed to open is not locked: the folder the pane stayed on is listed again.
    DriveNotLocked,
    /// The drive that failed to open can't be read, and why (#1516).
    DriveBroken {
        root: PathBuf,
        fault: crate::shell::DriveFault,
    },
    /// The locked drive can be listed now: it is opened, if it is still what failed.
    DriveUnlocked(PathBuf),
    /// How the folder that failed to list stands: refused by its permissions, and whether
    /// "Get access permanently" can help (#1085).
    FolderAccess {
        path: PathBuf,
        access: crate::shell::FolderAccess,
    },
    /// "Get access permanently" for this folder ended.
    AccessAsked {
        path: PathBuf,
        result: Result<crate::shell::AccessGrant, crate::shell::ShellError>,
    },
    /// The folder shown (`gone`) no longer exists: `to` is the nearest folder above it that does,
    /// which the pane goes to if it still shows `gone`.
    FolderGone {
        gone: PathBuf,
        to: PathBuf,
    },
    OpenFailed {
        path: PathBuf,
        error: crate::shell::ShellError,
    },
    ClipboardSet {
        result: Result<u32, crate::shell::ShellError>,
        cut: bool,
        count: usize,
        parent: PathBuf,
        names: std::collections::HashSet<Arc<str>>,
    },
    /// A paste moved some of the items cut and not others: these are still cut. The clipboard has
    /// them alone, as `seq` instead of `from`.
    CutLeft {
        from: u32,
        seq: u32,
        left: Vec<PathBuf>,
    },
    OpFinished {
        verb: &'static str,
        result: Result<crate::shell::OpOutcome, crate::shell::ShellError>,
        /// Boxed: the follow-up is large and events stay small.
        follow: Box<ops::OpFollowUp>,
    },
    /// A copy or move found names taken in its destination and waits for the user to say what to
    /// do about them (`conflicts.rs`, `conflict_dialog.rs`).
    ConflictAsk(Box<conflicts::Ask>),
    /// Some items of a delete don't fit the Recycle Bin, and it waits for the user to say what to
    /// do before anything moves (`bin_ask.rs`, `confirm.rs`).
    BinAsk(Box<bin_ask::Ask>),
    /// A command of Windows' own menu ended: it may have pinned a folder to Quick Access (#1735).
    ShellCommandDone,
    /// Status bar message (Ok) or error (Err), already as display text.
    Notice(Result<String, String>),
    /// Items made by something other than a file operation (its name's locale key), recorded for
    /// Ctrl+Z.
    Made {
        verb: &'static str,
        items: Vec<PathBuf>,
    },
    /// Open this folder in Arke (e.g. a shortcut to a folder).
    OpenFolder(PathBuf),
    /// Archives opened in a new tab or the other pane that Arke goes into, as folders
    /// (`explorer/enter.rs`).
    EnterArchives {
        folders: Vec<PathBuf>,
        how: enter::EnterIn,
    },
    /// What the archive says of the folder named `folder` of the one shown, `dir`, and of its items
    /// (`explorer/facts.rs`).
    ArchiveFacts {
        dir: PathBuf,
        folder: Arc<str>,
        generation: Gen,
        facts: Arc<arke_core::archive_fs::FolderFacts>,
    },
    /// The location being opened as `generation` is the archive `path`: `folder` is where it is
    /// gone into, `None` when a program opens it.
    ArchiveOpens {
        generation: Gen,
        path: PathBuf,
        folder: Option<PathBuf>,
    },
    /// Where the folder shortcut just opened leads; `token` is the pane's `retry_token` when it was
    /// looked up. `from` is the folder shortcut itself.
    ShortcutTarget {
        from: PathBuf,
        target: PathBuf,
        token: u64,
    },
    /// Go to the item's folder and select it ("Open file location" on a shortcut).
    RevealPath(PathBuf),
    /// Progress of the extraction or compression with this progress center id.
    ExtractProgress {
        job: u64,
        progress: arke_core::archive::ExtractProgress,
    },
    /// One subfolder's size finished (None if unreadable).
    FolderSize {
        dir: PathBuf,
        name: Arc<str>,
        bytes: Option<u64>,
    },
    /// The size of a selected folder the status row was asked to work out (#991; `None` if
    /// unreadable).
    AskedFolderSize {
        dir: PathBuf,
        name: Arc<str>,
        bytes: Option<u64>,
    },
    CompressDone {
        job: u64,
        result: Result<arke_core::archive::CompressSummary, arke_core::archive::ArchiveError>,
        name: String,
        dest: PathBuf,
        placed: menu::Placed,
    },
    ExtractDone {
        job: u64,
        result: Result<arke_core::archive::ExtractSummary, arke_core::archive::ArchiveError>,
        folder: Option<String>,
        placed: menu::Placed,
        undo: extract_undo::ExtractUndo,
    },
    /// The extraction or compression with this id made all of it, and asks the system for the
    /// permission to move it to its folder.
    ArchiveJobPlacing(u64),
    /// The queued extraction or compression with this id was cancelled before it started.
    ArchiveJobDropped(u64),
    /// The password of an archive that is open as a folder was given where one was missing.
    ArchiveUnlocked,
    /// The previewed file is in an archive, and this is its copy on the disk.
    PreviewUnpacked {
        generation: u64,
        copy: PathBuf,
    },
    Preview {
        generation: u64,
        data: preview::PreviewData,
    },
    /// A page rendered for the preview pane's page list
    PanePdfPage(preview::RenderedPage),
    /// More of a previewed text file: its index, or lines read as they come into view.
    PreviewText {
        generation: u64,
        update: preview::TextUpdate,
    },
    /// Creation time of the previewed item, read when its entry came without one (search hits).
    PreviewCreated {
        generation: u64,
        created: std::time::SystemTime,
    },
    /// A previewed video's or audio file's details (frame size, length, bitrate).
    PreviewMedia {
        generation: u64,
        details: arke_core::media_info::MediaDetails,
    },
    /// A previewed program's or library's version.
    PreviewProgram {
        generation: u64,
        program: crate::shell::ProgramVersion,
    },
    /// The pictures a previewed Markdown file shows from its folder (#554), by source as written.
    PreviewImages {
        generation: u64,
        images: Vec<(String, preview::MdImage)>,
    },
    /// The total size of the previewed folder, worked out or looked up in the background
    /// (`explorer/preview/folder_total.rs`).
    PreviewFolderTotal {
        generation: u64,
        total: sizes::Total,
    },
    /// The total size of the folder the status row asked about, with everything below it (`None`:
    /// it couldn't be read); `request` tells it from an earlier ask's.
    StatusFolderTotal {
        request: u64,
        bytes: Option<u64>,
    },
    /// High-resolution image for Quick Look's actual-size mode.
    ZoomImage {
        generation: u64,
        image: Option<Arc<gpui::RenderImage>>,
    },
    /// An SVG drawn again at the size Quick Look shows it ([`preview::SvgSharp`]), with the parsed
    /// file when this is the first draw.
    ZoomSvg {
        generation: u64,
        parsed: Option<Arc<gpui::ParsedSvg>>,
        sharp: Option<preview::SvgSharp>,
    },
    /// A listing, change or failure for one of the column view's levels above the current folder
    /// (`column` tells which, and it apart from an earlier one's).
    ParentIo {
        column: u64,
        event: IoEvent,
    },
    /// Link target column: where these links in the folder listed as `generation` point (`None`
    /// when unreadable).
    LinkTargets {
        generation: Gen,
        found: Vec<(Arc<str>, Option<PathBuf>)>,
    },
    /// Path bar: folders for a breadcrumb dropdown or autocomplete.
    PathFolders {
        request: u64,
        dir: PathBuf,
        /// Every folder, hidden ones included; consumers apply the hidden rules.
        folders: Vec<Entry>,
    },
    /// Listing or change for a folder expanded in the Details view tree (`explorer/tree.rs`).
    Tree {
        node: u64,
        rel: Arc<str>,
        event: IoEvent,
    },
    /// Cloud sync states of a folder's items (`explorer/cloud.rs`).
    CloudScan {
        dir: PathBuf,
        version: u64,
        scan: crate::shell::CloudScan,
    },
    /// The shell hints that the items of this folder changed (`explorer/cloud.rs`).
    CloudFolderHint(PathBuf),
    /// A command changed whether these items are kept on the device ("Always keep on this device",
    /// "Free up space"): the ones in the folder shown are read again, as the sync client may change
    /// their attributes without any notice reaching the watcher (`explorer/cloud.rs`).
    CloudPinned(Vec<PathBuf>),
    /// What the sync client says of the items `checked` of `dir` (the flag: a folder) beyond their
    /// attributes: still uploading, or holding something online-only (#619, `explorer/cloud.rs`).
    CloudItems {
        dir: PathBuf,
        checked: Vec<(Arc<str>, bool)>,
        found: Vec<(Arc<str>, arke_core::entry::CloudSync)>,
    },
    /// Listing the folder shown as `generation` (at `version`) again finished; `changed`: items
    /// came or went.
    CloudRechecked {
        dir: PathBuf,
        generation: Gen,
        version: u64,
        changed: bool,
        /// What the folder holds now, for the log.
        counts: cloud::CloudCounts,
    },
    /// A "Show in folder" caller selected these items of `dir` through the shell's window list
    /// (`platform/src/windows/folder_visit.rs`).
    ShellSelected {
        dir: PathBuf,
        names: Vec<Arc<str>>,
    },
    /// The Windows context menu ("Show more options" and pinned commands).
    ShellMenu(menu::ShellMenuEvent),
    /// Pictures' shapes and days the photo wall's reader `job` found (`explorer/photos/meta.rs`).
    PhotoHeaders {
        job: u64,
        batch: Vec<photos::Found>,
    },
    /// The sizes, lengths and bitrates the Dimensions, Length and Bitrate columns' reader found
    /// for the folder it was started for (`token`, `explorer/reads.rs`).
    MediaReads {
        token: u64,
        found: Vec<reads::Found>,
    },
}

/// A text box of this pane the keyboard is in (F6, `workspace/sidebar_keys.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TypingIn {
    PathBar,
    Search,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ViewMode {
    /// Details: one row per item.
    #[default]
    Details,
    /// Large icons: grid with thumbnails for images.
    Icons,
    /// Columns: parent | current folder | preview.
    Columns,
    /// The photo wall (#289): pictures at their own shapes in a masonry, with a timeline.
    Photos,
    /// List (#364): small icons and names running down a column and on into the next, the list
    /// scrolling sideways, as File Explorer's List.
    List,
}

/// Events handled by the tab strip (`Workspace`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExplorerEvent {
    OpenInNewTab {
        path: PathBuf,
        activate: bool,
    },
    /// Open `path` in the other side of this tab's split, splitting the tab first when it isn't.
    OpenInSplit {
        path: PathBuf,
    },
    /// Folders dropped on the split button (#2405): one opens beside this pane, the first of two
    /// in this pane and the second beside it.
    OpenBeside {
        folders: Vec<PathBuf>,
    },
    /// A pinned tab was asked to go to another folder: it stays, and `path` opens in a new tab
    /// with `select` selected there.
    LockedNav {
        path: PathBuf,
        select: Vec<Arc<str>>,
    },
    /// "Open file location in new tab" on search results (#487, #695): each folder opens in a
    /// tab of its own, with the hits of the selection that are in it selected. The first
    /// comes to the front.
    OpenLocations {
        folders: Vec<(PathBuf, Vec<Arc<str>>)>,
    },
    /// "New folder in…" / "New file in…" on a subfolder of a pinned tab: `dir` opens in a new
    /// tab (or the one already on it), and the item is made there.
    LockedNewItem {
        dir: PathBuf,
        kind: ops::NewItem,
    },
    /// Split or unsplit the current tab.
    ToggleSplit,
    /// This pane was clicked (becomes the active side in dual pane).
    Activated,
    /// Dual pane: switch to the other side.
    FocusOtherPane,
    /// Tab (`true`) or Shift+Tab was pressed where the pane has its own meaning for the key and
    /// has nothing to do with it: the window moves to the next or previous stop.
    StepStop(bool),
    /// A copy or move from this pane finished in `dir`, which this pane isn't showing: the other
    /// side selects `names` if it shows `dir` (Alt+C/Alt+M, drags between the panes).
    Arrived {
        dir: PathBuf,
        names: Vec<Arc<str>>,
    },
    /// A copy or move from this pane asks about the names taken where it goes, or a delete about
    /// items that don't fit the Recycle Bin. The question is drawn over this pane and the job waits
    /// for it, so the workspace brings the pane's tab forward if another one is shown (#642).
    ConflictAsked,
    /// Needs a login for this network location (Workspace opens the dialog).
    NetLogin(PathBuf),
    /// Extracting an archive needs its password (Workspace asks, then calls `extract_archive`).
    ArchivePassword(crate::archive_password::PasswordAsk),
    /// Moved to another folder (recorded in Recent).
    /// Arrived at a folder; `stepped` when the history recorded a step back to where it was.
    /// `kind` is how it got there (a history menu jump moves the timeline only once it lands).
    Navigated {
        path: PathBuf,
        stepped: bool,
        kind: NavKind,
    },
    /// Back, forward or a history jump went to a page: the workspace shows it over the tab.
    /// `kind` is how it got there (a history menu jump moves the timeline only once it lands).
    PageShown {
        page: NavPage,
        kind: NavKind,
    },
    /// Back, forward or a history jump went to the folder the page covers: the workspace closes
    /// the page.
    PageHidden {
        kind: NavKind,
    },
    /// A folder opened from this page couldn't be listed: the workspace shows the page again, as
    /// nothing was opened.
    PageBack(NavPage),
    /// Refresh was asked (the button, F5, the menu) while the pane is on `page`: the workspace
    /// refreshes what the tab shows, the page, as well as the folder under it.
    RefreshPage(NavPage),
    /// Home picked from the path bar's drive menu: the workspace shows the Home page.
    OpenHome,
    /// Up from a drive's root (#878): the workspace shows Home in this tab with the keyboard on
    /// this drive's card.
    UpToHome(PathBuf),
    /// A folder typed or picked in the path bar on the Home page (#479): the workspace opens it
    /// as a folder picked on Home.
    PathFromHome(PathBuf),
    /// An operation changed this remote folder (servers send no change notifications; panes
    /// showing it relist).
    RemoteChanged(PathBuf),
    /// The watcher of the folder `dir` shown here reported entries that left it (`gone`) and
    /// entries that arrived or changed (`new`: folders only): the sidebar's tree follows (#914).
    FoldersChanged {
        dir: PathBuf,
        gone: Vec<Arc<str>>,
        new: Vec<Arc<str>>,
    },
    /// An operation here took these paths away (deleted, or moved elsewhere): the sidebar's tree
    /// drops them (#914).
    PathsGone(Vec<PathBuf>),
    /// The watcher of the folder shown lost changes and the list reads it again: the sidebar's
    /// tree reads it again too (#914).
    FolderRescanned(PathBuf),
    /// Right-click on the empty part of the top bar (window drag area): window menu, owned by
    /// Workspace.
    WindowMenu(gpui::Point<gpui::Pixels>),
    /// "Import Arke settings" on a `.json` (the settings page is owned by Workspace).
    ImportSettings(PathBuf),
    /// Dual pane: turn synchronized browsing on or off for this tab.
    ToggleSync,
    /// Dual pane: compare the two folders, or stop comparing.
    ToggleCompare,
    /// Dual pane: select what the comparison marked, in both panes.
    SelectDifferences,
    /// F2 with nothing to rename in the list while a drive or network place is open: the
    /// workspace renames that place if it can be renamed.
    RenamePlace(PathBuf),
    /// Right-click on a folder of the path bar: the workspace shows the folder's menu, the same
    /// one as in the sidebar (a drive's has its rows and Properties too) (#257).
    FolderMenu {
        path: PathBuf,
        position: gpui::Point<Pixels>,
    },
    /// Right-click (or Shift+F10) on the pane bar: the workspace shows the menu that arranges it
    /// (`workspace/arrange.rs`), for `item` (`None`: the bar itself) among `shown`, the items of
    /// its segment drawn now; `by_key`: opened from the keyboard.
    LayoutMenu {
        item: Option<crate::layout::Item>,
        shown: Vec<crate::layout::Item>,
        position: gpui::Point<Pixels>,
        by_key: bool,
    },
    /// Right-click on Back or Forward in the pane bar (the navigation group moved there, #707):
    /// the workspace lists this pane's history.
    HistoryMenu {
        back: bool,
        position: gpui::Point<Pixels>,
    },
    /// This row of a menu of a place, or of a submenu of one of the window's own menus, was picked
    /// (`menu/side.rs`).
    SideMenu(MenuCommand),
}

/// Where this `Explorer` sits in its tab. Set by `Workspace` before every render.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about where the pane sits in its tab"
)]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PaneInfo {
    /// Two panes are drawn, this one and another.
    pub(crate) split: bool,
    /// The window has two folders beside each other: [`Self::split`], or one waiting behind this
    /// pane because the window is too narrow for both.
    pub(crate) beside: bool,
    /// This is the active side.
    pub(crate) active: bool,
    /// Current folder of the other pane (copy/move destination).
    pub(crate) peer: Option<PathBuf>,
    /// Share of the list area width.
    pub(crate) share: f32,
    /// Split tab: room at the tab's right end taken by the shared preview (both panes get it).
    pub(crate) reserve: Pixels,
    /// Split tab: this pane's box runs on under the shared preview (the rightmost pane).
    pub(crate) trailing: bool,
    /// Split tab: this is the active side and the tab's shared preview shows its item.
    pub(crate) preview_host: Option<SharedPreview>,
    /// Dual pane: synchronized browsing is on for this tab.
    pub(crate) synced: bool,
    /// Dual pane: synchronized browsing can be turned on (a pinned tab has none).
    pub(crate) syncable: bool,
    /// Dual pane: the folders are being compared.
    pub(crate) comparing: bool,
    /// Dual pane: the sync and compare toggles go in this pane's context bar. They act on the
    /// pair, so a split tab draws them once (the rightmost pane), not once per side.
    pub(crate) pair_toggles: bool,
}

impl Default for PaneInfo {
    fn default() -> Self {
        Self {
            split: false,
            beside: false,
            active: true,
            peer: None,
            share: 1.,
            reserve: px(0.),
            trailing: false,
            preview_host: None,
            synced: false,
            syncable: false,
            comparing: false,
            pair_toggles: false,
        }
    }
}

impl EventEmitter<ExplorerEvent> for Explorer {}

/// A location that failed on first open with nothing to go back to. The list shows an error page
/// and the path bar keeps the path.
pub(crate) struct FailedNav {
    pub(crate) path: PathBuf,
    /// Reason text from the system, e.g. folder not found.
    pub(crate) reason: String,
}

/// What [`Explorer::page_closed`] did to the history.
pub(crate) enum PageClosed {
    /// Nothing: no page, or a folder is opening.
    Nothing,
    /// It stepped back to the folder under the page.
    Undone,
    /// It recorded a step to the folder under the page.
    Stepped,
}

/// What a pane does once the folder it opens is listed, when that is a server with only printers
/// to show, which are File Explorer's (#2758).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Printers {
    /// Asked for in Arke (typed, picked, opened in a tab): File Explorer opens on the server.
    HandOver,
    /// Nobody asked here just now (a restored tab, Back, a refresh), or whoever did hands the
    /// server over itself (a folder from another program): the pane says there are no folders.
    Stay,
}

struct PendingNav {
    generation: Gen,
    path: PathBuf,
    kind: NavKind,
    /// Names to select once listed (e.g. "Open file location", or the items another program
    /// asked to show selected).
    select: Vec<Arc<str>>,
    /// Per-folder view state to save or put back when this finishes.
    folder_view: folder_view::PendingView,
    /// Arriving starts the history over (the drive the folder was on is gone).
    fresh: bool,
}

#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct Metrics {
    pub(crate) first_frame: Option<Duration>,
    pub(crate) first_listing: Option<Duration>,
    listing_ready: bool,
    /// What this pane's first frame and listing are logged as, if anything.
    pub(crate) clock: StartClock,
    /// First frame, timed by `clock`.
    pub(crate) clock_first_frame: Option<Duration>,
    /// The listing the first frame waited for. A listing of another one (the window started on
    /// Home, and a folder was opened minutes later) isn't the start's (#343).
    timed_listing: Option<Gen>,
    /// When the pane was made, once its window was there.
    made: Option<Instant>,
    /// When its first full listing was taken in, to be drawn in the next frame.
    listed: Option<Instant>,
    /// Frames drawn so far, up to the one with that listing.
    pub(crate) frames: u32,
}

/// How a pane's first frame and first full listing are logged. A window hands its timing to the
/// pane it shows in its first frame (`Workspace::render`); every other pane is untimed, since it
/// may first be drawn hours later (a restored tab, a folder under Home).
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StartClock {
    #[default]
    Untimed,
    /// The window the process started with: a cold start, from process start.
    Cold(Instant),
    /// A window the resident process opened when asked: from when the request arrived.
    Request(Instant),
}

impl StartClock {
    /// A new window's: a cold start if it is the window the process started with.
    pub(crate) fn for_window(started_at: Instant) -> Self {
        if claim_cold_start(started_at) {
            Self::Cold(started_at)
        } else {
            Self::Untimed
        }
    }
}

/// When the process started (set by `main`, except for a launch in the background, which opens
/// no window). The window created with exactly this time is the first one; any other window (one
/// a resident Arke opens hours later) would log hours as a "cold start".
static PROCESS_START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

pub(crate) fn mark_process_start(at: Instant) {
    let _ = PROCESS_START.set(at);
}

/// Whether a window created with `started_at` logs the cold-start timings; true at most once.
pub(crate) fn claim_cold_start(started_at: Instant) -> bool {
    static CLAIMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    PROCESS_START.get() == Some(&started_at)
        && !CLAIMED.swap(true, std::sync::atomic::Ordering::Relaxed)
}

/// A sort running in the background: (folder, content version, sort, folder size version, system
/// type name version, picture size version, media details version) it was started with.
type SortJob = (
    Gen,
    u64,
    SortSpec,
    Option<u64>,
    Option<u32>,
    Option<u64>,
    Option<u64>,
);

/// What the list's current order was made with, and the background sort making the next one
/// ([`Explorer::ensure_sorted`]).
#[derive(Default)]
struct Resort {
    /// The sort running in the background.
    inflight: Option<SortJob>,
    task: Option<Task<()>>,
    /// Version of the system type names the current order was sorted with (`None`: the sort
    /// doesn't use the Type column). Names arrive after the first sort.
    type_names: Option<u32>,
    /// Folder size version the current order was sorted with (dir, content version, size
    /// version). `None` if sizes weren't used.
    sizes: Option<(Gen, u64, u64)>,
    /// Picture size version the current order was sorted with (dir, content version, size
    /// version). `None` if the Dimensions column wasn't used.
    pixels: Option<(Gen, u64, u64)>,
    /// The same for what the Length and Bitrate columns read from the media files.
    media: Option<(Gen, u64, u64)>,
}

/// What the pane row decided on this frame that others act on (#474).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RowFold {
    /// The pane row's layout on this frame (`None` before the first).
    row: Option<fold::RowLayout>,
    /// The context menu being made was opened from "⋯": it gets what the row folded into it.
    menu_from_more: bool,
}

impl RowFold {
    /// The pane row folded Sort into "⋯".
    #[cfg(test)]
    pub(crate) fn sort_in_more(&self) -> bool {
        self.row.is_some_and(|row| row.sort_folded())
    }

    /// The pane row folded synchronized browsing and compare into "⋯".
    #[cfg(test)]
    pub(crate) fn toggles_in_more(&self) -> bool {
        self.row.is_some_and(|row| row.toggles_folded())
    }
}

pub(crate) struct Explorer {
    pub(crate) services: Services,
    events_tx: flume::Sender<AppEvent>,
    dir_service: DirService,
    /// The search below this folder or across the PC (`search.rs` keeps it).
    pub(crate) search: search::Search,
    pub(crate) model: Option<DirModel>,
    pending: Option<PendingNav>,
    /// For the folder opened last, until it is listed ([`Self::hand_over_printers`]).
    pub(crate) printers: Printers,
    pub(crate) history: History,
    /// The page the workspace shows over this pane (Home, the Recycle Bin), which is where the
    /// pane is as far as the history goes: the folder under it stays loaded. Set when a page
    /// opens or history steps to one, cleared once a folder is opened.
    page: Option<NavPage>,
    /// Back and forward button states set by the workspace when they follow the timeline
    /// across tabs (`workspace/nav.rs`); `None`: this pane's own history.
    pub(crate) global_nav: Option<(bool, bool)>,
    /// The pane is in a pinned tab, which keeps its folder: going anywhere else opens a new tab
    /// instead ([`ExplorerEvent::LockedNav`]), and its own back and forward are off. Set by the
    /// workspace.
    pub(crate) locked: bool,
    pub(crate) sort: SortSpec,
    /// Per-folder view memory as this tab sees it (`explorer/folder_view.rs`).
    folder_view: folder_view::State,
    /// The display settings this pane follows (`on_settings_changed` keeps them).
    pub(crate) display: DisplayPrefs,
    /// Folders' localized names in this listing (#370).
    pub(crate) localized: localized_names::LocalizedNames,
    /// The Details view's divider drag and link targets (`details.rs` keeps them).
    details: details::DetailsView,
    /// Sizes, lengths and bitrates of the Dimensions, Length and Bitrate columns and of a sort by
    /// them
    /// (`reads.rs` keeps them).
    reads: reads::Reads,
    /// What an archive says of the items shown (packed sizes, what needs the password).
    facts: facts::Facts,
    /// The column view's levels above the folder and divider drag (`columns.rs` keeps them).
    column_view: columns::ColumnView,
    /// A drop whose menu is still open (Alt, or a right drag).
    pub(crate) pending_drop: Option<PendingDrop>,
    /// Right button down on an item, not yet a drag (see `explorer/dnd.rs`).
    pub(crate) right_press: Option<dnd::RightPress>,
    /// The list's sections: which are collapsed, and their layouts (`groups.rs` keeps them).
    sections: groups::Sections,
    /// What the list's order was made with and the sort running now (`ensure_sorted`).
    resort: Resort,
    hidden_count: usize,
    pub(crate) selection: Selection,
    /// Cursor index in the displayed list (cache of `selection.cursor()`).
    pub(crate) cursor: Option<usize>,
    /// Scroll to the cursor once it resolves (a folder opened with an item to select, an operation
    /// that names its result), and how.
    scroll_to_cursor: Option<ScrollStrategy>,
    /// The item a navigation selected (the folder we came from) while folder sizes may still
    /// re-sort the list under it: each re-sort scrolls it back into view (#161).
    arrival_focus: Option<Arc<str>>,
    scroll: UniformListScrollHandle,
    list_focus: FocusHandle,
    /// The path bar: its text box, folder menus and autocomplete (`path_bar.rs` keeps it).
    path_bar: path_bar::PathBar,
    /// Marquee selection in progress.
    marquee: Option<marquee::Marquee>,
    list_bounds: marquee::ListBounds,
    /// What the pane row measured of itself on the last frame (`view.rs` keeps it).
    row_slots: view::RowSlots,
    /// Where the pane row's folded Sort went (#474).
    pub(crate) row_fold: RowFold,
    /// The title row's search box width and the press-to-drag on the path bar.
    top_row: top_bar::TopRow,
    /// The pane row's buttons from the keyboard (F6).
    toolbar: toolbar::ToolbarKeys,
    /// The keyboard in the row's flyouts, Sort and View options.
    flyout: toolbar::FlyoutKeys,
    filter_input: Entity<TextInput>,
    /// What the search box holds: its tokens, then its text (without an uncommitted IME
    /// composition).
    pub(crate) query: String,
    /// Whether plain text in the search box searches inside file contents by default
    /// (when content search is available for the current scope/location).
    pub(crate) content_search: bool,
    /// The conditions shown as tokens in the search box (Type, Size, Date terms,
    /// `search_tokens.rs`); the box's text input holds the rest of the query.
    filter_terms: Vec<String>,
    /// The query's result over this folder and the filter computing it (`filters.rs` keeps
    /// it).
    filter: filters::ListFilter,
    /// The search panel under the box: its filter menu, keyboard position and whether it is
    /// open (`scope.rs` keeps it).
    panel: scope::SearchPanel,
    /// What is selected in the search results (#413), with the list's own [`Selection`].
    pub(crate) search_pick: search_select::SearchPick,
    /// "Similar results" in the search results (`similar.rs` keeps it).
    similar: similar::Similar,
    /// The "this PC" query against the index (`scope.rs` keeps it).
    pc_query: scope::PcQuery,
    typeahead: TypeAhead,
    /// An input method composing in the list, for the type-ahead (`list_ime.rs` keeps it).
    list_ime: list_ime::ListIme,
    pub(crate) view_mode: ViewMode,
    /// The Icons view's icon size and its zoom (`icons.rs` keeps them); the photo wall's picture
    /// size too.
    pub(crate) icons: icons::IconZoom,
    /// The photo wall: its layout, the pictures' headers and its timeline (`photos.rs`).
    photos: photos::PhotoWall,
    /// The List view: its geometry as last laid out and its column width (`flow.rs`).
    list_flow: flow::FlowState,
    /// The view options flyout (`viewopts.rs` keeps it).
    pub(crate) view_options: viewopts::ViewOptions,
    /// The sort flyout (`sortopts.rs` keeps it).
    pub(crate) sort_options: sortopts::SortOptions,
    /// Details view tree: expanded folders and their listings (`explorer/tree.rs`).
    tree: tree::Tree,
    pub(crate) media: Entity<MediaStore>,
    /// Parent window (HWND) for file operation dialogs.
    owner: Option<WindowRef>,
    pub(crate) renaming: Option<ops::Renaming>,
    /// A rename sent and not finished yet, and whether the item was opened meanwhile
    /// (`ops.rs`).
    rename_in_flight: Option<ops::RenameInFlight>,
    /// The context menu: open, made on a right press and waiting for the release, or fading
    /// out (`menu.rs` keeps it).
    pub(crate) context_menu: menu::Menus,
    /// This tab's archive jobs and its place in the archive queue (`menu/archive.rs` keeps them).
    pub(crate) archives: menu::Archives,
    /// What file operations wait to see in the listing (`ops.rs` keeps it).
    awaited: ops::Awaited,
    /// The only selected item, taken out of the list by a change (an editor's save that deletes the
    /// file first) and when: if it comes back under the name soon, it is selected again (#434).
    vanished_selection: Option<(Arc<str>, Instant)>,
    /// File operations running in this tab and their progress (`ops.rs` keeps them).
    pub(crate) running: ops::Running,
    /// The progress center's dropdown in the top bar (`op_view.rs` keeps it).
    pub(crate) ops_list: op_view::OpsList,
    /// The notice toast ("Copied 3 items"), what it offers and its timer (`view/toasts.rs`
    /// draws it).
    pub(crate) notice: view::toasts::Notice,
    /// The item the mouse rests on, and the tip on it.
    hover_info: hover_info::HoverInfo,
    /// The sidebar's places, shared: the sidebar, the rail and Home take them on every frame,
    /// before drawing needs `cx` to itself, and a copy of the list would be made each time.
    pub(crate) places: Arc<[Place]>,
    /// Where the known folders (Desktop, Downloads...) are, made from `places` whenever they
    /// are set ([`Self::set_places`]): the one map their names and icons come from (#1820).
    pub(crate) known: Arc<crate::known_places::KnownMap>,
    pub(crate) pane: PaneInfo,
    /// Dual pane folder compare: how this pane's items differ from the other side's, by name.
    /// Dropped on navigation.
    pub(crate) compare: Option<Arc<std::collections::HashMap<Arc<str>, arke_core::compare::Mark>>>,
    /// What the last presses and clicks on items left for the next one: a selection to narrow
    /// on release, a slow second click's rename, point to select's timer.
    press: Press,
    /// The preview pane was just turned on: it slides in (only then, not on every redraw).
    pub(crate) preview_cue: crate::motion::Cue,
    /// The user just picked another layout: the list brightens in.
    pub(crate) view_cue: crate::motion::Cue,
    /// Space-bar Quick Look, open or fading out (`preview.rs` keeps it).
    pub(crate) quick_look: preview::QuickLook,
    /// The external preview program's preview, as Arke believes it to be (`preview.rs` keeps it).
    pub(crate) external_look: preview::ExternalLook,
    /// Tests: how many times the pane rendered (a playing video's frames must not add to it).
    #[cfg(test)]
    pub(crate) renders: u64,
    /// The confirmation dialog, open or fading out (`confirm.rs` keeps it).
    pub(crate) confirm_dialog: confirm::ConfirmDialog,
    /// Items a recycle left because they are too big for the Recycle Bin (or, off Windows, have
    /// no trash where they are), waiting to be asked about with why (the dialog needs a Window;
    /// asked during render, once no other dialog is open).
    pub(crate) too_big_ask: Option<(Vec<PathBuf>, ops::OpFollowUp, confirm::NoBinWhy)>,
    /// A remote file whose server sent it on to another server not allowed for its location yet
    /// (the file, and that server), waiting to ask whether to get it from there (#381, #1404;
    /// asked like `too_big_ask`).
    pub(crate) redirect_ask: Option<(PathBuf, String)>,
    /// A rename or new item refused for lack of permission, waiting to ask in its dialog whether
    /// to run it as administrator (#586).
    pub(crate) admin_ask: Option<crate::shell::FileOp>,
    /// A rename from the box onto a name something else has, waiting to ask what to do instead
    /// (#2150; asked like `too_big_ask`).
    pub(crate) taken_name: Option<Box<ops::TakenName>>,
    /// Items copies and moves kept back because the destination can't keep some of their
    /// properties, waiting to be asked about, one operation at a time (asked like `too_big_ask`).
    pub(crate) properties_ask: Vec<ops::PropertiesAsk>,
    /// Subfolder sizes, computed in the background.
    folder_sizes: sizes::FolderSizes,
    /// The folder's own size in the status row, once the item count was clicked (#775).
    status_total: status_total::StatusTotal,
    /// Sizes of selected folders the status row was asked to work out (#991).
    asked_sizes: asked_sizes::AskedSizes,
    /// The selection's totals, kept until the list or the selection changes
    /// (`selection_totals.rs`).
    sel_totals: selection_totals::TotalsCache,
    /// The preview pane and Quick Look: the item they show, its reads, scrolling, zoom and video
    /// (an entity of its own, `preview/pane.rs`, which redraws on its own when a read lands).
    pub(crate) preview: Entity<preview::PreviewPane>,
    /// The preview pane's edge, which this pane drags (`preview.rs` keeps it).
    preview_edge: preview::PaneEdge,
    /// Cloud sync states of the current folder (`explorer/cloud.rs`).
    pub(crate) cloud: cloud::CloudStates,
    /// What Git or Subversion says of what is shown (`explorer/version_marks.rs`).
    pub(crate) version_marks: version_marks::VersionMarks,
    /// What other programs mark the items shown with (`explorer/program_marks.rs`).
    program_marks: program_marks::ProgramMarks,
    /// Which tags are lit, and the list of them in the corner (`explorer/tagging.rs`).
    pub(crate) tagging: tagging::Tagging,
    /// The window, pane, preview and column sizes the last render worked out (`view.rs` keeps
    /// them).
    pub(crate) measured: view::Measured,
    /// A refresh the user asked for, and the list's fade (or the button's tint) once it lands
    /// (#612).
    refresh_flash: refresh_flash::RefreshFlash,
    pub(crate) show_loading: bool,
    /// What holds up the folder being opened, when its place says (`held_up.rs`).
    held_up: held_up::HeldUpWatch,
    pub(crate) error: Option<String>,
    /// Failed on first open: the list shows an error page instead of a toast.
    pub(crate) failed: Option<FailedNav>,
    /// The optical drive being opened (or open) holds a blank disc: the list shows a note instead
    /// of waiting to list nothing (#470).
    pub(crate) blank_disc: Option<PathBuf>,
    /// Scrollbar drag state.
    pub(crate) scrollbar_drag: crate::scrollbar::ScrollbarDrag,
    /// The same for the sideways scrollbar under Details columns wider than the pane.
    pub(crate) hscrollbar_drag: crate::scrollbar::ScrollbarDrag,
    /// Where the progress ring is drawn now (eases toward the real progress), and its next frame.
    pub(crate) ring: std::rc::Rc<op_view::RingState>,
    /// Error banner button (server unreachable: retry; login needed: log in).
    pub(crate) error_action: Option<ErrorAction>,
    /// The full list of failed items behind an operation's error toast, with the toast's text it
    /// belongs to (it only shows while that text does, #575).
    pub(crate) error_failures: Option<(String, crate::shell::FailureList)>,
    /// The error toast's buttons for the keyboard (`view/toasts.rs`, #795).
    error_keys: view::toasts::ErrorKeys,
    /// The buttons of the page shown when a folder can't be opened, for the keyboard
    /// (`view/list.rs`, #795): Retry or Sign in (or Get access), Up, Edit path, and Retry beside
    /// Get access (#1085).
    failed_keys: [FocusHandle; 4],
    /// Showing the last cached contents of a network folder (fresh listing pending, or the server
    /// is unreachable).
    pub(crate) showing_cached: bool,
    /// Changes on every navigation; auto-retry only reopens if the user hasn't gone elsewhere.
    retry_token: u64,
    /// Folders this pane reached through a folder shortcut. They are listed as they are, even when
    /// they look like a folder shortcut themselves: a share whose root holds a `desktop.ini` and
    /// `target.lnk` pointing back at it was opened over and over (#1007).
    shortcut_targets: Vec<PathBuf>,
    /// The folder shortcuts this pane went through and where they led (shortcut, target), so a
    /// folder asked for by the shortcut again finds the tab showing its target.
    shortcut_origins: Vec<(PathBuf, PathBuf)>,
    last_timing: Option<ListTiming>,
    started_at: Instant,
    pub(crate) metrics: Metrics,
    bench: Option<Bench>,
    loading_task: Option<Task<()>>,
    /// Watcher changes too many for the UI thread in a large folder, merged in the background
    delta_merge: Option<DeltaMerge>,
    _event_loop: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// The display settings a pane follows, as of the last settings change: what the list shows
/// and how ([`Explorer::on_settings_changed`] copies them and acts on the ones that change).
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent settings (extensions, checkboxes, groups, thumbnails, ...), not a state machine"
)]
pub(crate) struct DisplayPrefs {
    /// Show extensions (settings).
    pub(crate) show_extensions: bool,
    /// Checkboxes next to items (settings).
    pub(crate) show_checkboxes: bool,
    /// The status row at the paper's bottom, with the item count (settings, #528).
    pub(crate) status_chip: bool,
    /// The default grouping (settings): that of folders that never picked their own
    /// ([`Explorer::group_choice`]).
    pub(crate) group: groups::Grouping,
    /// Show thumbnails in the grid (settings).
    pub(crate) show_thumbnails: bool,
    /// Read images and exe icons on network locations too (settings, off by default).
    pub(crate) network_thumbnails: bool,
    /// Mark what Git, Subversion and other programs say of an item (settings).
    pub(crate) status_marks: bool,
    /// Names given to mapped drives and network places (settings), shown for their roots.
    pub(crate) place_names: crate::place_names::Names,
    /// Language currently used for input placeholders.
    language: crate::settings::Language,
    show_hidden: bool,
    /// Hidden-rules version the list was built with.
    hidden_rules: u32,
    /// List density (settings, shared by all tabs).
    pub(crate) density: Density,
    /// Preview pane on the right is open (settings).
    pub(crate) preview_pane: bool,
    /// The tab strip is in the title bar (settings): the search is in the path box
    /// (`top_bar.rs`).
    pub(crate) search_in_path: bool,
    /// The pane bar as arranged (`layout.rs`), worked out when the settings change.
    pub(crate) bar: crate::layout::Bar,
}

impl DisplayPrefs {
    fn new(settings: &crate::settings::Settings) -> Self {
        Self {
            show_extensions: settings.show_extensions,
            show_checkboxes: settings.show_checkboxes,
            status_chip: settings.status_chip,
            group: settings.default_grouping(),
            show_thumbnails: settings.show_thumbnails,
            network_thumbnails: settings.network_thumbnails,
            status_marks: settings.status_marks,
            place_names: settings.place_names.clone(),
            language: crate::settings::Language::System,
            show_hidden: settings.show_hidden,
            hidden_rules: arke_core::entry::hidden_rules_version(),
            density: settings.density,
            preview_pane: settings.preview_pane,
            search_in_path: top_bar::tabs_in_title_bar_of(settings),
            bar: crate::layout::Bar::of(settings),
        }
    }

    /// Takes over what `settings` say of what only has to be drawn again. Changes that need more
    /// than that are made where they are found (`on_settings_changed`).
    fn follow(&mut self, settings: &crate::settings::Settings) {
        self.density = settings.density;
        self.preview_pane = settings.preview_pane;
        self.search_in_path = top_bar::tabs_in_title_bar_of(settings);
        self.show_extensions = settings.show_extensions;
        self.show_checkboxes = settings.show_checkboxes;
        self.status_chip = settings.status_chip;
        self.show_thumbnails = settings.show_thumbnails;
        self.network_thumbnails = settings.network_thumbnails;
        self.status_marks = settings.status_marks;
        if self.place_names != settings.place_names {
            self.place_names = settings.place_names.clone();
        }
    }
}

/// What presses and clicks on items leave for the handlers that run after them, and for the
/// next press or click of a quick run (`on_row_mouse_down`, `on_row_click`).
#[derive(Default)]
struct Press {
    /// The left press landed on an item, so the list's own handler doesn't start a marquee.
    row: bool,
    /// When the last left press landed on the list's empty space, if it did.
    empty_at: Option<Instant>,
    /// The last press landed on this item's name (set by the name, read by the item's handler,
    /// which runs after it).
    name: Option<usize>,
    /// A marquee drawn from a row's blank space (#917) just ended: the release over that row is
    /// no click on its item. Cleared by the next press on an item.
    after_marquee: bool,
    /// A press on a selected item keeps the selection (it may be dragged): what its release does
    /// to it, on which item, if no drag happened.
    on_release: Option<(usize, selection::OnRelease)>,
    /// What the last single-click-mode click opened: the item and the folder it was in. A later
    /// click of the same quick run that lands on the same item in the same folder must not open
    /// it again (a file would launch twice; a folder that did not navigate is not worth a retry).
    /// A folder that did navigate never matches: the folder differs.
    last_open: Option<(PathBuf, Option<PathBuf>)>,
    /// An Alt+click just opened Properties (single-click mode); its double-click must not open a
    /// second window (#493).
    alt_props_opened: bool,
    /// A press on the name of the only selected item (#89): released without a second click, it
    /// renames once the double-click time has passed, like Explorer.
    rename: Option<Arc<str>>,
    rename_wait: Option<Task<()>>,
    /// Single-click mode, point to select: the item the pointer rests on (row, name) and the
    /// timer that selects it when the system hover time has passed (#46).
    hover_pick: Option<(usize, Arc<str>, Task<()>)>,
}

impl Press {
    /// A left press reached the list (`double`: the system counts it as a double click's second):
    /// whether it is a double click on empty space, with both presses there. The first one may
    /// have been on something that went away with it: Retry, which reads the folder again
    /// (#1675), a notice's Close, or a folder opened with one click.
    fn twice_on_empty(&mut self, double: bool) -> bool {
        /// Longer than any double click: only tells the press just before from an older one.
        const JUST_NOW: Duration = Duration::from_secs(1);
        let before = self.empty_at.take();
        if self.row {
            return false;
        }
        self.empty_at = Some(Instant::now());
        double && before.is_some_and(|at| at.elapsed() < JUST_NOW)
    }
}

/// Path for messages: only the last two components (`…\Projects\Reports`), since a full path crowds
/// out the reason.
pub(crate) fn short_path(path: &Path) -> String {
    if let Some(phone) = crate::remote_shell::phone_name(path) {
        return phone;
    }
    let path = arke_core::path::shown(path);
    let parts: Vec<_> = path.components().collect();
    if parts.len() <= 3 {
        return path.display().to_string();
    }
    let tail: PathBuf = parts[parts.len() - 2..].iter().collect();
    format!("…{}{}", std::path::MAIN_SEPARATOR, tail.display())
}

/// Watcher changes being merged in the background ([`Explorer::merge_in_background`]).
struct DeltaMerge {
    generation: Gen,
    /// Changes that arrived since, applied after the merge.
    backlog: Vec<arke_core::Delta>,
    _task: Task<()>,
}

/// A button on the notice toast that isn't a file operation's Undo: the notice text it belongs
/// to, its label and what it does.
pub(crate) struct NoticeAction {
    pub(crate) text: String,
    pub(crate) label: SharedString,
    pub(crate) run: std::rc::Rc<dyn Fn(&mut App)>,
}

pub(crate) use crate::platform::spawn_thread;

/// Process-wide on-disk PNG/MP4 metadata cache (lazy-loaded on the first content search;
/// disabled in unit tests so tests never touch the user's cache directory).
pub(super) fn media_meta_cache() -> Option<Arc<arke_core::media_meta_cache::MediaMetaCache>> {
    if cfg!(test) {
        return None;
    }
    static CACHE: std::sync::OnceLock<Option<Arc<arke_core::media_meta_cache::MediaMetaCache>>> =
        std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| {
            crate::paths::media_meta_cache_file()
                .map(arke_core::media_meta_cache::MediaMetaCache::new)
        })
        .as_ref()
        .map(Arc::clone)
}

/// Most folders the back and forward buttons' menu lists.
pub(crate) const HISTORY_MENU_MAX: usize = 15;

/// Whether "Open in new tab" in a menu (the file list's, the sidebar's, Home's) brings the new
/// tab to the front: no, it opens behind the one in front, as File Explorer's does from its file
/// list and its navigation pane, and as Ctrl+click and middle click do here (#2092). Ctrl+middle
/// click is the way to open one in front.
pub(crate) const MENU_NEW_TAB_IN_FRONT: bool = false;

impl Explorer {
    #[expect(
        clippy::too_many_lines,
        reason = "Many fields, each needing an initial value; splitting this up would read worse"
    )]
    pub(crate) fn new(
        services: Services,
        start_path: PathBuf,
        bench: Option<Bench>,
        started_at: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (events_tx, dir_service, search, event_loop) =
            Self::start_services(&services, &start_path, cx);

        let path_input = cx.new(|cx| TextInput::new(t!("path.placeholder").to_string(), cx));
        let input_focus = path_input.read(cx).focus_handle(cx);
        let filter_input = cx.new(|cx| TextInput::new(t!("filter.placeholder").to_string(), cx));
        // Thumbnail and system icon cache is shared app-wide; repaint when new images load.
        let media = MediaStore::global(&services, cx);
        let settings = SettingsStore::global(cx);
        let folder_views = crate::folder_views::FolderViewStore::global(cx);
        let preview =
            cx.new(|cx| preview::PreviewPane::new(services.clone(), events_tx.clone(), cx));
        let mut subscriptions = vec![
            cx.subscribe_in(&preview, window, Self::on_preview_event),
            cx.observe(&media, |_, _, cx| cx.notify()),
            cx.observe(&settings, Self::on_settings_changed),
            cx.observe(&folder_views, Self::on_folder_views_changed),
            cx.subscribe_in(&path_input, window, Self::on_path_event),
            cx.on_blur(&input_focus, window, |this, _window, cx| {
                if this.path_bar.editing {
                    this.path_bar.editing = false;
                    this.clear_suggestions();
                    cx.notify();
                }
            }),
            cx.subscribe_in(&filter_input, window, Self::on_filter_event),
            // Quick Look is a transient overlay: switching to another window closes it, so it's
            // never found still open (and taking over clicks) on return.
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.reread_version_marks(cx);
                    this.ask_marks_again(cx);
                    this.look_for_tagged(cx);
                } else {
                    this.close_quick_look(cx);
                }
            }),
            cx.observe_window_visibility(window, |this, visibility, _, cx| {
                this.set_window_hidden(!visibility.is_visible(), cx);
            }),
        ];
        // The rest of the shared state the list draws from: the progress center (start, finish,
        // the periodic poll: the top bar's ring and overlay), Undo and Redo, the items cut to the
        // clipboard (drawn faded), the column widths, which a drag in any window changes, and
        // folder sizes another tab found out of date, and what the drives in the path box's list
        // and the columns are.
        subscriptions.extend(crate::redraw::follow(
            Stores::OPS
                | Stores::UNDO
                | Stores::CUT
                | Stores::PREFS
                | Stores::SIZES
                | Stores::DRIVES
                | Stores::TAGS,
            cx,
        ));

        let list_focus = cx.focus_handle();
        window.focus(&list_focus, cx);
        // A composition in the list ends with its keyboard (a click elsewhere).
        subscriptions.push(cx.on_blur(&list_focus, window, |this, _window, cx| {
            if this.list_ime.clear() {
                cx.notify();
            }
        }));
        let grid_bench = bench
            .as_ref()
            .is_some_and(|b| b.mode() == crate::bench::BenchMode::ScrollGrid);
        let defaults = {
            let s = &settings.read(cx).settings;
            (s.default_sort(), s.default_view, s.default_icon_size)
        };

        let mut this = Self {
            services,
            events_tx,
            dir_service,
            search: search::Search::new(search),
            model: None,
            pending: None,
            printers: Printers::Stay,
            history: History::default(),
            page: None,
            global_nav: None,
            locked: false,
            sort: defaults.0,
            // A benchmark measures a fixed view, never one saved by the user
            folder_view: folder_view::State::new(
                settings.read(cx).settings.remember_folder_views && bench.is_none(),
                folder_views.read(cx),
                defaults,
            ),
            display: DisplayPrefs::new(&settings.read(cx).settings),
            localized: localized_names::LocalizedNames::default(),
            details: details::DetailsView::new(),
            reads: reads::Reads::default(),
            facts: facts::Facts::default(),
            column_view: columns::ColumnView::new(),
            pending_drop: None,
            right_press: None,
            sections: groups::Sections::new(),
            resort: Resort::default(),
            hidden_count: 0,
            selection: Selection::default(),
            cursor: None,
            scroll_to_cursor: None,
            arrival_focus: None,
            scroll: UniformListScrollHandle::new(),
            list_focus,
            path_bar: path_bar::PathBar::new(path_input),
            marquee: None,
            list_bounds: marquee::ListBounds::default(),
            row_slots: view::RowSlots::new(),
            row_fold: RowFold::default(),
            top_row: top_bar::TopRow::default(),
            toolbar: toolbar::ToolbarKeys::new(cx.focus_handle()),
            flyout: toolbar::FlyoutKeys::new(cx.focus_handle()),
            filter_input,
            query: String::new(),
            content_search: true,
            filter_terms: Vec::new(),
            filter: filters::ListFilter::default(),
            panel: scope::SearchPanel::new(cx.focus_handle()),
            search_pick: search_select::SearchPick::default(),
            similar: similar::Similar::new(),
            pc_query: scope::PcQuery::default(),
            typeahead: TypeAhead::default(),
            list_ime: list_ime::ListIme::default(),
            // The grid scroll benchmark starts in large icons.
            view_mode: if grid_bench {
                ViewMode::Icons
            } else {
                defaults.1
            },
            icons: icons::IconZoom::at(defaults.2),
            photos: photos::PhotoWall::default(),
            list_flow: flow::FlowState::default(),
            view_options: viewopts::ViewOptions::new(),
            sort_options: sortopts::SortOptions::new(),
            tree: tree::Tree::new(settings.read(cx).settings.details_tree),
            media,
            owner: Self::owner_from(window),
            renaming: None,
            rename_in_flight: None,
            context_menu: menu::Menus::default(),
            archives: menu::Archives::new(),
            awaited: ops::Awaited::new(),
            vanished_selection: None,
            running: ops::Running::default(),
            ops_list: op_view::OpsList::default(),
            notice: view::toasts::Notice::new(),
            hover_info: hover_info::HoverInfo::default(),
            places: Arc::default(),
            known: Arc::default(),
            pane: PaneInfo::default(),
            compare: None,
            press: Press::default(),
            preview_cue: crate::motion::Cue::default(),
            view_cue: crate::motion::Cue::default(),
            quick_look: preview::QuickLook::default(),
            external_look: preview::ExternalLook::default(),
            #[cfg(test)]
            renders: 0,
            confirm_dialog: confirm::ConfirmDialog::new(),
            too_big_ask: None,
            redirect_ask: None,
            admin_ask: None,
            taken_name: None,
            properties_ask: Vec::new(),
            folder_sizes: sizes::FolderSizes::default(),
            status_total: status_total::StatusTotal::default(),
            asked_sizes: asked_sizes::AskedSizes::default(),
            sel_totals: selection_totals::TotalsCache::default(),
            preview,
            preview_edge: preview::PaneEdge::default(),
            cloud: cloud::CloudStates::default(),
            version_marks: version_marks::VersionMarks::default(),
            program_marks: program_marks::ProgramMarks::default(),
            tagging: tagging::Tagging::default(),
            measured: view::Measured::new(),
            refresh_flash: refresh_flash::RefreshFlash::default(),
            show_loading: false,
            held_up: held_up::HeldUpWatch::default(),
            error: None,
            failed: None,
            blank_disc: None,
            scrollbar_drag: crate::scrollbar::ScrollbarDrag::default(),
            hscrollbar_drag: crate::scrollbar::ScrollbarDrag::default(),
            ring: std::rc::Rc::default(),
            error_action: None,
            error_failures: None,
            error_keys: view::toasts::ErrorKeys::new(cx),
            failed_keys: std::array::from_fn(|_| cx.focus_handle()),
            showing_cached: false,
            retry_token: 0,
            shortcut_targets: Vec::new(),
            shortcut_origins: Vec::new(),
            last_timing: None,
            started_at,
            metrics: Metrics {
                made: Some(Instant::now()),
                ..Metrics::default()
            },
            bench,
            loading_task: None,
            delta_merge: None,
            _event_loop: event_loop,
            _subscriptions: subscriptions,
        };
        this.navigate(start_path, NavKind::New, cx);
        // Whoever opens the pane because the folder was asked for says so.
        this.printers = Printers::Stay;
        this
    }

    /// Starts background services and the foreground task that receives their results. The pane
    /// opens on `start_path`, which may be being listed already (`ahead.rs`).
    fn start_services(
        services: &Services,
        start_path: &Path,
        cx: &mut Context<Self>,
    ) -> (flume::Sender<AppEvent>, DirService, SearchService, Task<()>) {
        let (events_tx, events_rx) = flume::unbounded::<AppEvent>();
        let io_tx = events_tx.clone();
        let fs = Arc::clone(&services.fs);
        let sink: arke_core::service::Sink = Arc::new(move |event| {
            let _ = io_tx.send(AppEvent::Io(event));
        });
        let mut dir_service = match ahead::take(start_path, cx) {
            Some(ahead) => ahead.hand_over(fs, sink),
            None => DirService::new(fs, sink),
        };
        if let Some(probe) = services.shell.net_probe() {
            dir_service = dir_service.with_probe(probe);
        }
        let search_tx = events_tx.clone();
        // Below a drive or network location in "this PC" search, its index stands in for walking
        // all of it (#563).
        let search = SearchService::with_index(
            Arc::clone(&services.fs),
            Arc::new(move |results| {
                let _ = search_tx.send(AppEvent::Search(results));
            }),
            Some(Arc::new(crate::global_search::indexed_tree)),
        )
        .with_media_meta_cache(media_meta_cache());
        // Background results are handled in order on this foreground task; awaiting doesn't block
        // the UI thread.
        let event_loop = cx.spawn(async move |this, cx| {
            // First what came before there was a pane, unless its first frame has it already.
            let _ = this.update(cx, Self::take_ahead);
            while let Ok(event) = events_rx.recv_async().await {
                if this
                    .update(cx, |this, cx| this.handle_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        {
            let shell = Arc::clone(&services.shell);
            let tx = events_tx.clone();
            spawn_thread("places", move || {
                let _ = tx.send(AppEvent::Places(shell.load_places()));
            });
        }

        (events_tx, dir_service, search, event_loop)
    }

    fn on_settings_changed(&mut self, settings: Entity<SettingsStore>, cx: &mut Context<Self>) {
        // Every pane of every window runs this at each change: what it needs is read from the
        // shared settings, which are not copied (only the names map, when it changed).
        let (bar, group, language, remember_views, defaults, show_hidden, hidden_rules) = {
            let settings = &settings.read(cx).settings;
            // Saved SFTP locations may sign in with a key file (settings load after startup).
            for place in &settings.remote_places {
                if let Some(url) = arke_core::remote::RemoteUrl::from_path(&place.url) {
                    self.services
                        .remotes
                        .set_key_file(&url, place.key_file.clone());
                }
            }
            if settings.preview_pane && !self.display.preview_pane {
                self.preview_cue.fire();
            }
            self.display.follow(settings);
            self.tree_setting(settings.details_tree);
            (
                crate::layout::Bar::of(settings),
                settings.default_grouping(),
                settings.language,
                settings.remember_folder_views,
                (
                    settings.default_sort(),
                    settings.default_view,
                    settings.default_icon_size,
                ),
                settings.show_hidden,
                (settings.hide_dotfiles, settings.show_protected),
            )
        };
        if !crate::tags::on(cx) {
            self.stop_filling_tags();
        }
        if self.display.bar != bar {
            self.display.bar = bar;
            cx.notify();
        }
        if self.display.group != group {
            self.display.group = group;
            self.ensure_sorted(cx);
        }
        if language != self.display.language {
            self.display.language = language;
            // Use the language from settings rather than the global locale; main's observer may not
            // have run yet.
            self.refresh_placeholders(&language.locale(), cx);
        }
        // New default sort/view: with per-folder memory on, folders without a remembered view
        // show the defaults and remembered ones keep theirs. With it off, tabs still on the old
        // defaults follow and tabs changed by hand keep theirs.
        // Folder placement follows the setting unless the folder (or the tab) picked its own.
        let policy = self.folder_view_settings(remember_views);
        if let Some((old_sort, old_view, old_icons)) = self.folder_view.new_defaults(defaults) {
            use folder_view::DefaultsPolicy;
            let follow_sort = match policy {
                DefaultsPolicy::Follow | DefaultsPolicy::KeepView => true,
                DefaultsPolicy::FollowUnchanged => self.sort.same_order(&old_sort),
                DefaultsPolicy::Keep | DefaultsPolicy::KeepSort => false,
            };
            let follow_view = match policy {
                DefaultsPolicy::Follow | DefaultsPolicy::KeepSort => true,
                // Icons or pictures picked at another size by hand are the tab's own.
                DefaultsPolicy::FollowUnchanged => {
                    self.view_mode == old_view
                        && (!matches!(old_view, ViewMode::Icons | ViewMode::Photos)
                            || self.icons.size == old_icons)
                }
                DefaultsPolicy::Keep | DefaultsPolicy::KeepView => false,
            };
            // In icons for its pictures (#916), the folder has no size of its own (#1287).
            if policy == DefaultsPolicy::KeepView {
                self.set_icon_size(defaults.2);
            }
            let mut sort = if follow_sort { defaults.0 } else { self.sort };
            if self.folder_view.folders_follow_setting() {
                sort.mixed = defaults.0.mixed;
                sort.always_first = defaults.0.always_first;
            } else {
                sort.mixed = self.sort.mixed;
                sort.always_first = self.sort.always_first;
            }
            if sort != self.sort {
                self.apply_sort(sort, cx);
            }
            if follow_view {
                self.set_icon_size(defaults.2);
                if defaults.1 != self.view_mode {
                    self.set_view_mode(defaults.1, cx);
                }
            }
        }
        // Hidden rules (dotfiles, protected system files) live in core; set them and check whether
        // they changed.
        arke_core::entry::set_hidden_rules(hidden_rules.0, hidden_rules.1);
        let rules = arke_core::entry::hidden_rules_version();
        // Showing hidden items applies to all tabs (global, like Explorer).
        if show_hidden != self.display.show_hidden || rules != self.display.hidden_rules {
            self.display.hidden_rules = rules;
            self.display.show_hidden = show_hidden;
            self.reload(cx);
            self.levels_relist();
            if self.search.mode {
                self.update_search(cx);
            }
        }
        cx.notify();
    }

    /// Whether `dir` is on a local disk, whatever the setting for network locations says: for
    /// what reads folders, not only files (the pictures on a folder's icon, #324).
    pub(super) fn media_is_local(&self, dir: &Path, cx: &mut Context<Self>) -> bool {
        !arke_core::site::off_disk(dir) && self.media.update(cx, |m, _| m.media_allowed(dir))
    }

    /// Whether items in `dir` may be read for thumbnails and exe icons: yes on local disks, on
    /// network
    /// locations only if the setting is on. Folder sizes ignore this and are never computed on
    /// network locations.
    pub(super) fn media_ok(&self, dir: &Path, cx: &mut Context<Self>) -> bool {
        // Thumbnails and file icons would download every file from the server, or unpack every one
        // in an archive.
        if arke_core::site::off_disk(dir) {
            return false;
        }
        let network = self.display.network_thumbnails;
        self.media.update(cx, |m, _| {
            m.media_allowed(dir) || (network && m.known_remote(dir))
        })
    }

    /// Whether `dir` is left unread: a server or an archive (never read, whatever the setting: it
    /// would download or unpack every picture), or a network location while "Thumbnails on network
    /// locations" is off. Its pictures will never get a thumbnail, so a view that leaves a blank
    /// tile for a picture still to load shows the type's icon and the name instead. Not for a
    /// drive that isn't probed yet (a local disk is one for a moment: its pictures are loading).
    pub(super) fn network_unread(&self, dir: &Path, cx: &mut Context<Self>) -> bool {
        arke_core::site::off_disk(dir)
            || (!self.display.network_thumbnails
                && self.media.update(cx, |m, _| m.known_remote(dir)))
    }
}

#[derive(Clone, Copy)]
enum Step {
    Prev,
    Next,
    Left,
    Right,
    PageUp,
    PageDown,
    First,
    Last,
}

impl Focusable for Explorer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.list_focus.clone()
    }
}

impl Drop for Explorer {
    fn drop(&mut self) {
        self.dir_service.cancel();
        self.give_up_if_held_up();
        self.search.service.stop();
    }
}

/// Whether two paths are the same folder ([`arke_core::path::same`]): local ones ignoring case
/// and separators, remote URLs exactly (a server may tell `Docs` from `docs`).
pub(crate) fn same_folder(a: &Path, b: &Path) -> bool {
    arke_core::path::same(a, b)
}
