// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! GPUI integration tests driving the whole Explorer view with FakeFs / FakeShell.
//!
//! The test thread is the UI thread (`mark_ui_thread` is called) and FakeFs panics when called
//! from it, so any UI-thread I/O fails the test.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime};

use arke_core::failure::FailReason;
use arke_core::fake::FakeFs;
use arke_core::path::NameError;
use arke_core::{Entry, EntryKind, NavKind, SortColumn, SortSpec};
use gpui::{App, Entity, TestAppContext, VisualTestContext};
use parking_lot::Mutex;
use rust_i18n::t;

use crate::explorer::MenuCommand;
use crate::explorer::{
    DeleteFiles, Explorer, ExplorerEvent, FocusFilter, FocusPathBar, FocusSearch, OpenInNewTab,
    Services, StartClock,
};
use crate::media::{MediaKey, MediaKind};
use crate::shell::WindowRef;
use crate::shell::{
    ClipboardFiles, CloudThumb, FileOp, KnownFolder, OpOutcome, Place, PlaceKind, Shell, ShellError,
};
use crate::workspace::{CloseTab, NewTab, Workspace};

mod a11y_tree;
mod archive_admin;
mod archive_in;
mod archive_out;
mod archive_password;
mod archives;
mod arrange;
mod blank_disc;
mod check_over_thumbnail;
mod click_parity;
mod column_labels;
mod column_view;
mod compress;
mod confirm_keys;
mod conflicts;
mod dialog_keys;
mod dividers;
mod drag_threshold;
mod drive_check;
mod drive_icons;
mod edit_layout;
mod elevate;
mod expanded_more_options;
mod external_programs;
mod extract_queue;
mod extract_undo;
mod favorite_groups;
mod favorites;
mod finish_first;
mod focus_back_by_size;
mod folder_merge;
mod folder_views;
mod follow_rename;
mod held_up;
mod hover_tip;
mod idle;
mod integration_api;
mod item_decoration;
#[cfg(windows)]
mod kept_files;
mod kept_search;
mod keyboard_reach;
mod known_folder_icons;
mod layout_entry;
mod lazy_submenus;
mod list_inset;
mod list_view;
#[cfg(windows)]
mod live_preview_save;
#[cfg(windows)]
mod live_recycle;
mod live_search;
mod made_undo;
mod menu_content;
mod menu_customize;
mod menu_groups;
mod menu_more;
mod menu_parts;
mod motion;
mod narrow_window;
mod notice_timeout;
mod op_pause;
mod open_ahead;
mod open_many;
mod ops_panel;
mod own_commands;
mod page_filter;
mod paste_data;
mod phone_writes;
mod photo_wall;
mod place_menus;
mod place_names;
mod popup_menus;
mod preview_info;
mod preview_media;
mod preview_resave;
mod preview_select;
mod preview_shelf;
mod preview_text;
mod program_marks;
mod properties_card;
mod properties_lost;
mod properties_window;
mod quick_look;
mod quick_look_video;
mod quiet_toasts;
mod quiet_update;
mod remembered_drives;
mod remote;
mod row_marquee;
mod scale;
mod screen;
mod search_columns;
mod search_rename;
mod search_select;
mod settings_reset;
mod settings_search;
mod shelf_panel;
mod shortcut_drop;
mod side_menus;
mod sidebar_keys;
mod sidebar_sections;
mod sidebar_tree;
mod sides;
mod similar_results;
mod small_behaviors;
mod sort_options;
mod status_chip;
mod stuck_drag;
mod system_look;
mod tab_drag;
mod tab_menu;
mod tab_strip;
mod tabs;
mod tags;
mod taken_name;
mod tests_columns;
mod tests_commands;
mod tests_home_favorites;
mod tests_home_keys;
mod tests_onboarding;
mod tests_quick_access;
mod text_input_menu;
mod title_bar_tabs;
mod toast_layout;
mod too_big_for_bin;
mod top_bar;
mod touch;
mod version_marks;
mod views;
#[cfg(windows)]
mod virtual_drop;
mod whats_new;
mod whats_new_steps;
mod windows;
mod workspace_foot;
mod workspaces_more;

// The tests that were in this file, by topic; the helpers above them stay here.
mod context_menu;
mod drag_drop;
mod file_ops;
mod folder_sizes;
mod listing;
mod network;
mod path_bar;
mod preview_pane;
mod recycle_bin;
mod redraw;
mod rename;
mod rename_then_open;
mod search;
mod settings_page;
mod sidebar_home;
mod source_checks;
mod startup;
mod tabs_and_panes;
mod thumbnails;

type OpHook = Box<dyn Fn(&FileOp) + Send + Sync>;

/// Where a test puts its [`OpHook`]: set with `*slot.lock() = Some(..)`, and called by several
/// operations at once (one held inside it doesn't keep another out).
#[derive(Default)]
struct HookSlot(parking_lot::RwLock<Option<OpHook>>);

impl HookSlot {
    fn lock(&self) -> parking_lot::RwLockWriteGuard<'_, Option<OpHook>> {
        self.0.write()
    }

    fn call(&self, op: &FileOp) {
        if let Some(hook) = self.0.read().as_ref() {
            hook(op);
        }
    }
}
/// A PDF page render request: path, page, box.
type PdfRenderCall = (PathBuf, u32, (u32, u32));

/// A data object for the fake clipboard to hand out (Windows' virtual files).
#[cfg(windows)]
struct FakeClipboardData(crate::platform::DropData);

// SAFETY: only ever holds the in-process fake source of
// `platform/src/windows/virtual_drop/tests.rs`, which keeps
// no thread state of its own and is reference-counted atomically, like any COM object.
#[cfg(windows)]
unsafe impl Send for FakeClipboardData {}
// SAFETY: as above.
#[cfg(windows)]
unsafe impl Sync for FakeClipboardData {}

/// What a folder visit reports when the shell selects items in it.
type SelectCallback = Box<dyn Fn(Vec<Arc<str>>) + Send>;

/// A video host with no decoding, for Quick Look's player: each video opens as a 64 × 36 clip of
/// a minute with sound (`broken*` and `nocodec*` fail to open; `nocodec*` still has a thumbnail,
/// `broken*` none; `noplayer*` can't be played here at all; `slow*` opens but its first frame never
/// comes), plays
/// and pauses when told, and seeks where it is told. It hands out no texture handles, so nothing
/// real is ever drawn or closed. Every command it gets is kept, with its session; a test can send
/// a session reports of its own ([`FakeVideoHost::report`]) and see whether Quick Look gave up on
/// it ([`FakeVideoHost::abandoned`]).
#[derive(Default)]
struct FakeVideoHost {
    commands: Arc<Mutex<Vec<(u64, crate::video_host::Command)>>>,
    sessions: std::sync::atomic::AtomicU64,
    /// Each session's report channel and its abandoned flag.
    open: Mutex<Vec<FakeVideoSession>>,
}

/// A session of [`FakeVideoHost`]: its id, where its reports go, and its abandoned flag.
type FakeVideoSession = (
    u64,
    flume::Sender<crate::video_host::Report>,
    Arc<std::sync::atomic::AtomicBool>,
);

impl FakeVideoHost {
    fn open(&self, path: &Path) -> Option<crate::video_host::VideoSession> {
        use crate::video_host::{Command, PlayState, Report, VideoSession};
        let name = path
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        if name.starts_with("noplayer") {
            return None;
        }
        let id = self.sessions.fetch_add(1, Ordering::Relaxed) + 1;
        let (commands, from_session) = flume::unbounded::<Command>();
        let (to_session, reports) = flume::unbounded();
        let log = Arc::clone(&self.commands);
        let injected = to_session.clone();
        std::thread::spawn(move || {
            let send = |report| {
                let _ = to_session.send(report);
            };
            if name.starts_with("broken") || name.starts_with("nocodec") {
                send(Report::Error {
                    session: id,
                    text: "no codec (test)".into(),
                });
            } else {
                // An audio file: the host answers with no picture size, and never sends frames.
                let audio = Path::new(&name).extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("mp3") || ext.eq_ignore_ascii_case("flac")
                });
                let (width, height) = if audio { (0, 0) } else { (64, 36) };
                send(Report::Opened {
                    session: id,
                    width,
                    height,
                    duration: Some(60.),
                    has_audio: true,
                    handles: Vec::new(),
                    adapter: 0,
                });
                if !audio && !name.starts_with("slow") {
                    send(Report::Frame {
                        session: id,
                        index: 0,
                        position: 0.,
                    });
                }
            }
            // Each command is answered before it is kept, so a test that sees it kept knows its
            // answer is on the way.
            for command in &from_session {
                match &command {
                    Command::Play => send(Report::State {
                        session: id,
                        state: PlayState::Playing,
                    }),
                    Command::Pause => send(Report::State {
                        session: id,
                        state: PlayState::Paused,
                    }),
                    Command::Seek { seconds } => send(Report::Frame {
                        session: id,
                        index: 1,
                        position: *seconds,
                    }),
                    Command::Close => send(Report::Closed { session: id }),
                    _ => {}
                }
                let closed = command == Command::Close;
                log.lock().push((id, command));
                if closed {
                    break;
                }
            }
        });
        let session = VideoSession::new(id, commands, reports, |_| {});
        self.open
            .lock()
            .push((id, injected, session.abandoned_flag()));
        Some(session)
    }

    /// Sends session `id` a report, as its host would.
    fn report(&self, id: u64, report: crate::video_host::Report) {
        if let Some((_, sender, _)) = self.open.lock().iter().find(|(s, _, _)| *s == id) {
            let _ = sender.send(report);
        }
    }

    /// Whether Quick Look gave up on session `id` (its host would be ended, not kept).
    fn abandoned(&self, id: u64) -> bool {
        self.open
            .lock()
            .iter()
            .any(|(s, _, flag)| *s == id && flag.load(Ordering::Relaxed))
    }

    /// The commands the host got so far, with their sessions.
    fn commands(&self) -> Vec<(u64, crate::video_host::Command)> {
        self.commands.lock().clone()
    }
}

/// A folder followed for what programs tell the shell of its items, and what hears them.
type MarkNotices = (PathBuf, Box<dyn Fn() + Send>);

/// Where the fake mounts shares, and the folder of each mounted `\\server\share` (lower case).
type SmbMounts = (PathBuf, Vec<(String, PathBuf)>);

#[derive(Default)]
struct FakeShell {
    /// Drives other than `C:` that are local disks (plugged in), by root.
    local_disks: Mutex<Vec<PathBuf>>,
    /// What Windows' Quick Access has pinned (`None`: unreadable).
    quick_access: Mutex<Option<Vec<PathBuf>>>,
    opened: Mutex<Vec<PathBuf>>,
    /// The view order each `opened` file was opened in.
    opened_sorts: Mutex<Vec<Option<SortSpec>>>,
    /// The files of each `open_many` call (they are in `opened` too).
    opened_batches: Mutex<Vec<Vec<PathBuf>>>,
    ops: Mutex<Vec<FileOp>>,
    /// What `format_time_short` says of any time; unset, the same as `format_time`.
    short_date: Mutex<Option<String>>,
    clipboard: Mutex<Option<(ClipboardFiles, u32)>>,
    /// Remote items Arke put on the clipboard as virtual files, and the sequence number then.
    remote_clipboard: Mutex<Option<(Arc<crate::remote_shell::RemoteItems>, u32)>>,
    /// Virtual files on the clipboard (a Remote Desktop copy), read when there are no files.
    #[cfg(windows)]
    virtual_clipboard: Mutex<Option<FakeClipboardData>>,
    /// A picture or text on the clipboard, read when there are no files (#675).
    data_clipboard: Mutex<Option<crate::shell::ClipboardData>>,
    /// The local time `local_parts` tells (`None`: it can't be told).
    clock: Mutex<Option<[u16; 6]>>,
    seq: AtomicU32,
    /// Simulates an operation's effect on the file system (e.g. a new folder appears in FakeFs).
    on_op: HookSlot,
    /// Copies and moves count each item they were given as done, as Windows' engine does.
    counts_done: std::sync::atomic::AtomicBool,
    icons: Mutex<Vec<PathBuf>>,
    /// Extensions asked for their registered type icon. Only `dwg` has one (a CAD program's).
    type_icons: Mutex<Vec<String>>,
    /// The sizes those type icons were asked at, in the same order.
    type_icon_sizes: Mutex<Vec<u32>>,
    /// The system's own icons asked for (#500). A type with the extension `none` has none.
    system_icons: Mutex<Vec<crate::shell::SystemIcon>>,
    /// Extensions whose default app's icon was asked for (#280).
    app_icons: Mutex<Vec<String>>,
    /// The extensions whose default app has an icon; none unless a test says so, so other tests'
    /// pictures aren't joined by badges.
    app_icon_types: Mutex<Vec<String>>,
    /// Videos asked for a thumbnail; ones named `broken*` have none.
    video_thumbs: Mutex<Vec<PathBuf>>,
    /// Online-only cloud files asked for a thumbnail (#1317); ones named `uncached*` have none.
    pub(crate) cloud_thumbs: Mutex<Vec<PathBuf>>,
    /// Files on a phone whose picture was asked for.
    device_thumbs: Mutex<Vec<PathBuf>>,
    /// Files asked for their details; ones named `silent*` have none.
    detail_reads: Mutex<Vec<PathBuf>>,
    /// Lengths in milliseconds by file name, for the files a test gives one (every other file is
    /// 3:07).
    media_lengths: Mutex<std::collections::HashMap<String, u64>>,
    /// The same for bitrates in bits per second (every other file has 4,500 kbps).
    media_bitrates: Mutex<std::collections::HashMap<String, u32>>,
    /// Picture sizes by file name, for the files a test gives one (every other file is 1920 × 1080).
    media_sizes: Mutex<std::collections::HashMap<String, (u32, u32)>>,
    /// Videos played in Quick Look (`Shell::open_video`), by the fake host below.
    videos: FakeVideoHost,
    /// Icon files asked for an icon (file, index, size); only `.ico` files have one.
    resource_icons: Mutex<Vec<(PathBuf, i32, u32)>>,
    system_menus: Mutex<Vec<Vec<PathBuf>>>,
    shell_invoked: Mutex<Vec<(u64, u32)>>,
    /// What the share panel was opened for, and the title given to it.
    shared: Mutex<Vec<(Vec<PathBuf>, String)>>,
    /// The folders shared on the network, where there is sharing; the sharing window shares the
    /// folder it was opened for.
    network_shares: Mutex<Option<Vec<PathBuf>>>,
    shell_released: Mutex<Vec<u64>>,
    /// Folders whose background "Show more options" menu was read.
    background_menus: Mutex<Vec<Vec<PathBuf>>>,
    /// Each menu read gets a new session, starting at 7.
    shell_sessions: std::sync::atomic::AtomicU64,
    /// While set, reading the whole Windows menu waits for a message on it (a slow menu).
    menu_gate: Mutex<Option<flume::Receiver<()>>>,
    /// Whether each whole Windows menu read asked for Shift's extra commands.
    menu_extended: Mutex<Vec<bool>>,
    /// Packaged apps' commands: class id and the item types their manifest names.
    packaged_types: Mutex<Vec<(String, Vec<String>)>>,
    /// Class ids of programs that are not on this PC any more (every other class is registered).
    unregistered: Mutex<Vec<String>>,
    /// Items added at the end of the whole Windows menu.
    extra_menu: Mutex<Vec<crate::shell::ShellMenuEntry>>,
    /// Class ids blocked for File Explorer (`Shell Extensions\Blocked`, #731).
    blocked_extensions: Mutex<Vec<String>>,
    /// The file types under "New" (#735), and how many times they were read.
    new_types: Mutex<crate::shell::NewTypes>,
    new_types_read: std::sync::atomic::AtomicUsize,
    /// New files given what their type starts with (path, fill).
    filled: Mutex<Vec<(PathBuf, crate::shell::NewFill)>>,
    /// While set, reading one source's menu waits for a message on it (a slow source).
    part_gate: Mutex<Option<flume::Receiver<()>>>,
    /// Submenus the whole menu says are still filling ([`crate::shell::ShellMenu::filling`]).
    pub(crate) filling_menu: Mutex<Vec<(u32, String)>>,
    /// Context menu extensions and their menus, read on their own (sessions from 100).
    extensions: Mutex<Vec<(crate::shell::MenuHandler, Vec<crate::shell::ShellMenuEntry>)>>,
    /// Names of the extensions read on their own.
    extensions_read: Mutex<Vec<String>>,
    /// Names of extensions whose menu comes back only partly read (#278).
    partial_extensions: Mutex<Vec<String>>,
    /// Whether the whole Windows menu comes back only partly read.
    partial_menu: std::sync::atomic::AtomicBool,
    /// Submenus added to the end of the whole Windows menu empty, filled only when opened
    /// (lazy index is the position here): label and what filling it gives.
    lazy_submenus: Mutex<Vec<(String, Vec<crate::shell::ShellMenuEntry>)>>,
    /// Lazy submenus filled (session, index).
    submenus_filled: Mutex<Vec<(u64, u32)>>,
    /// While set, filling a lazy submenu waits for a message on it.
    fill_gate: Mutex<Option<flume::Receiver<()>>>,
    clipboard_text: Mutex<Option<String>>,
    revealed: Mutex<Vec<(PathBuf, bool)>>,
    /// Undos that ran.
    undone: Mutex<Vec<crate::shell::Undo>>,
    /// Restoring an item from the fake recycle bin into a folder puts a real, empty file there.
    restores_files: std::sync::atomic::AtomicBool,
    /// Fake recycle bin, plus names that were permanently deleted.
    recycled: Mutex<Vec<crate::shell::RecycledItem>>,
    /// The fake bin is listed this many items at a time (0: all at once).
    recycle_chunk: std::sync::atomic::AtomicUsize,
    /// While set, listing the bin waits for a message on it before each batch after the first (a
    /// slow bin: big folders, a busy disk).
    recycle_gate: Mutex<Option<flume::Receiver<()>>>,
    /// Listing the bin fails with this after the items (an unreadable bin).
    recycle_error: Mutex<Option<String>>,
    /// Bin listings started.
    recycle_listings: std::sync::atomic::AtomicUsize,
    /// The records each listing says it couldn't read.
    recycle_unreadable: std::sync::atomic::AtomicUsize,
    /// The folders the page watches for the bin ([`Shell::recycle_bin_watch_dirs`]); asked at each
    /// listing, so a test can add a drive's after the page opened.
    recycle_watch: Mutex<Vec<PathBuf>>,
    purged: Mutex<Vec<String>>,
    /// While set, permanently deleting each Recycle Bin item waits for a message on it.
    purge_gate: Mutex<Option<flume::Receiver<()>>>,
    /// Files handed to Windows drag and drop (dragged into other apps).
    dragged_out: Mutex<Vec<Vec<PathBuf>>>,
    /// Recycle Bin items whose shell IDs were read for a drag out (their `now` places), and how
    /// many items each drag handed to Windows.
    recycle_ids_read: Mutex<Vec<Vec<String>>>,
    dragged_recycled: Mutex<Vec<usize>>,
    /// Programs started with files dropped on them (program, files).
    programs_run: Mutex<Vec<(PathBuf, Vec<PathBuf>)>>,
    /// Drag-and-drop handlers of every folder and their menus (sessions from 200).
    drop_handlers: Mutex<Vec<(crate::shell::MenuHandler, Vec<crate::shell::ShellMenuEntry>)>>,
    /// Drag-and-drop handlers' menus read (dropped paths, folder).
    drop_menus_read: Mutex<Vec<(Vec<PathBuf>, PathBuf)>>,
    /// What each of those drags offered the program it ended in.
    dragged_out_offers: Mutex<Vec<crate::shell::DragOffers>>,
    /// Network connect requests sent by Arke's dialog.
    net_connects: Mutex<Vec<crate::shell::NetConnect>>,
    /// The shares `add_network_location` was asked for (#1291).
    network_locations: Mutex<Vec<PathBuf>>,
    /// Network drives that were disconnected.
    net_disconnects: Mutex<Vec<PathBuf>>,
    /// Item the drag-out image was built for, and the item count.
    dragged_images: Mutex<Vec<Option<(PathBuf, usize)>>>,
    /// Commands run from the path bar (command line, folder).
    ran: Mutex<Vec<(String, PathBuf)>>,
    /// Folders a terminal was opened in.
    terminals: Mutex<Vec<PathBuf>>,
    /// A terminal and File Explorer can't be started.
    refuse_programs: std::sync::atomic::AtomicBool,
    /// When dragging out to another app, simulate dragging back into Arke.
    drag_returns: std::sync::atomic::AtomicBool,
    /// Another program's window is on top of Arke at the cursor.
    covered: std::sync::atomic::AtomicBool,
    /// Esc was pressed since it was last asked about (`Shell::escape_pressed`).
    escape: std::sync::atomic::AtomicBool,
    /// For each drag out, whether it was handed over after a lost press (`Shell::drag_out`).
    dragged_out_after_lost_press: Mutex<Vec<bool>>,
    /// Extra places (e.g. Downloads pointing at a temp folder).
    extra_places: Mutex<Vec<Place>>,
    /// The drives there are (`drives_now`; not known by default), and how often that was read.
    drives: Mutex<Option<Vec<(PathBuf, u32)>>>,
    drives_read: std::sync::atomic::AtomicUsize,
    /// Drag images built (request, whether a cached thumbnail existed).
    drag_image_requests: Mutex<Vec<(crate::shell::DragImageRequest, bool)>>,
    /// Current disk (free, total).
    disk_free: Mutex<Vec<(PathBuf, (u64, u64))>>,
    /// Shortcut targets (path, whether it's a folder).
    shortcuts: Mutex<Vec<(PathBuf, PathBuf, bool)>>,
    /// While set, reading a shortcut waits for a message on it, or for its sender to go.
    shortcut_gate: Mutex<Option<flume::Receiver<()>>>,
    /// The shortcuts read so far, each as its read started.
    shortcuts_read: Mutex<Vec<PathBuf>>,
    /// The shortcuts that didn't record whether their target is a folder.
    shortcuts_unrecorded: Mutex<Vec<PathBuf>>,
    /// Cloud file "keep on device" / "free up space" calls.
    cloud_pins: Mutex<Vec<(Vec<PathBuf>, crate::shell::CloudPin)>>,
    /// Create-shortcut requests (sources, destination).
    shortcuts_made: Mutex<Vec<(Vec<PathBuf>, PathBuf)>>,
    /// Windows' recent files list, newest first, and the limit Arke asked for.
    recent: Mutex<Vec<crate::home::RecentFile>>,
    recent_limit: Mutex<Option<usize>>,
    /// How many times the recent files were read.
    recent_reads: std::sync::atomic::AtomicUsize,
    /// Where the recent items are kept, to watch (`None`: not files, read at every activation).
    recent_items: Mutex<Option<(PathBuf, PathBuf)>>,
    /// The files taken off the recent list (`remove_recent_file`).
    recent_removed: Mutex<Vec<PathBuf>>,
    /// Windows' "Show recently used files" is off.
    recent_off: std::sync::atomic::AtomicBool,
    /// What the next file dialogs return (`None` is Cancel), and the requests they got.
    picks: Mutex<Vec<Option<PathBuf>>>,
    pick_requests: Mutex<Vec<crate::shell::PickRequest>>,
    /// PDF pages rendered.
    pdf_renders: Mutex<Vec<PdfRenderCall>>,
    /// The system's code every PDF page fails with (`None`: they render), as when Windows has no
    /// PDF component or the file can't be opened.
    pdf_fails_with: Mutex<Option<i32>>,
    /// What `cloud_scan` reports, and the folders and items it was asked about.
    cloud: Mutex<crate::shell::CloudScan>,
    cloud_scans: Mutex<Vec<(PathBuf, Vec<Arc<str>>)>>,
    /// The programs that mark files, each with what the names of the files it marks start with;
    /// `None`: it doesn't answer.
    mark_programs: Mutex<Vec<(crate::shell::MarkSource, Option<&'static str>)>>,
    /// How long one that doesn't answer is to be left alone.
    mark_silence: Mutex<Duration>,
    /// While set, each answer waits for a message from the test, or for its end to be dropped.
    mark_gate: Mutex<Option<flume::Receiver<()>>>,
    /// What each program was asked about.
    mark_questions: Mutex<Vec<(usize, Vec<Arc<str>>)>>,
    /// The folder followed for the programs' notices, and what hears them.
    mark_notices: Mutex<Option<MarkNotices>>,
    /// Items `cloud_verify` finds to be placeholders although they listed as plain ones.
    cloud_placeholders: Mutex<Vec<Arc<str>>>,
    /// What panes told the shell they show (`None`: left), and the last visit's callbacks.
    folder_visits: Mutex<Vec<(u64, Option<PathBuf>)>>,
    /// Panes whose announced folder was shown again (F5).
    folder_revisits: Mutex<Vec<u64>>,
    /// Times the system's default sound was played (`beep`).
    beeps: std::sync::atomic::AtomicUsize,
    visit_changed: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// The items each read of provider states asked about (`cloud_item_states`), the ones that
    /// read as uploading, and the folders that read as holding something online-only.
    pub(crate) provider_reads: Mutex<Vec<Vec<Arc<str>>>>,
    pub(crate) uploading: Mutex<Vec<Arc<str>>>,
    pub(crate) holding_online_only: Mutex<Vec<Arc<str>>>,
    visit_select: Mutex<Option<SelectCallback>>,
    /// Network probe handed to the directory service (servers and their shares).
    net_probe: Mutex<Option<Arc<dyn arke_core::net::NetProbe>>>,
    /// Items deletes fail on: why, and the programs holding them.
    fail_delete: Mutex<Vec<(PathBuf, FailReason, Vec<crate::shell::Holder>)>>,
    /// Items too big for the Recycle Bin are only found out while the others are recycled, and
    /// kept back, instead of asked about first.
    weighs_late: std::sync::atomic::AtomicBool,
    /// Items a copy or move refuses for lack of permission, as into a folder only administrators
    /// may change: the operation stops with them, nothing done.
    deny_settled: Mutex<Vec<PathBuf>>,
    /// Drives (or folders) without a Recycle Bin: nothing under them has one.
    no_bin: Mutex<Vec<PathBuf>>,
    /// Programs started (program, command line after it), for the external copy and preview
    /// programs.
    program_runs: Mutex<Vec<(PathBuf, String)>>,
    /// The folder each of the user's own commands was started in.
    command_dirs: Mutex<Vec<PathBuf>>,
    /// Starting a program fails, as when its exe is gone (it is still recorded).
    program_fails: std::sync::atomic::AtomicBool,
    /// Lines written to named pipes (pipe, line), for the external preview program.
    pipe_writes: Mutex<Vec<(String, String)>>,
    /// No pipe exists, as when its program isn't running (writes are still recorded).
    pipe_missing: std::sync::atomic::AtomicBool,
    /// Files Windows' "Choose another app" dialog was opened for.
    chose_app: Mutex<Vec<PathBuf>>,
    /// The apps every file's type offers in the "Open with" submenu (#821), as (id, name), and
    /// how many times they were read.
    type_apps: Mutex<Vec<(String, String)>>,
    type_apps_read: std::sync::atomic::AtomicUsize,
    /// Files opened with one of those apps: the file and the app's id.
    opened_with: Mutex<Vec<(PathBuf, String)>>,
    /// The view order each of those was opened from (#2172), as `opened_sorts` for `open`.
    opened_with_sorts: Mutex<Vec<Option<SortSpec>>>,
    /// Files the "choose the default app" dialog (Properties "Change...") was opened for.
    set_default_app_calls: Mutex<Vec<PathBuf>>,
    /// Attribute changes asked for (paths, bits set, bits cleared); they fail while
    /// `fail_attributes` is set.
    attribute_calls: Mutex<Vec<(Vec<PathBuf>, u32, u32)>>,
    fail_attributes: std::sync::atomic::AtomicBool,
    /// The program every file opens with; Windows' "Choose another app" dialog makes it Paint.
    app_name: Mutex<Option<String>>,
    /// Files with the internet mark, and the ones it was removed from.
    blocked: Mutex<Vec<PathBuf>>,
    unblocked: Mutex<Vec<PathBuf>>,
    /// Windows' own Properties window was asked for these items.
    native_properties: Mutex<Vec<Vec<PathBuf>>>,
    /// Drives holding a blank disc.
    blank_discs: Mutex<Vec<PathBuf>>,
    /// Disc drives whose default command runs a program, as an `autorun.inf` makes it
    /// (`run_disc_default`, #2316).
    autorun_discs: Mutex<Vec<PathBuf>>,
    /// The disc drives whose program was run, in order.
    discs_run: Mutex<Vec<PathBuf>>,
    /// Other disc drives, holding a disc that is opened as a folder.
    optical_drives: Mutex<Vec<PathBuf>>,
    /// BitLocker drives that are locked; asking to unlock one (`unlock_drive`) lists it as asked
    /// and unlocks it.
    pub(crate) locked_drives: Mutex<Vec<PathBuf>>,
    /// Mapped drives that are remembered but not connected (#1972).
    unconnected_drives: Mutex<Vec<PathBuf>>,
    /// What drives are, but for the plain ones (#2421).
    drive_looks: Mutex<Vec<(PathBuf, crate::drive_looks::DriveLook)>>,
    /// The icons drives were given in Windows (#1882).
    drive_icons: Mutex<Vec<(PathBuf, PathBuf)>>,
    /// The drives `unlock_drive` was asked for.
    pub(crate) unlocks_asked: Mutex<Vec<PathBuf>>,
    /// Drives that can't be read, and why (#1516).
    pub(crate) broken_drives: Mutex<Vec<(PathBuf, crate::shell::DriveFault)>>,
    /// Folders whose permissions refuse the user (#1085), and how each stands; any other is
    /// `NotDenied`.
    pub(crate) folder_access: Mutex<Vec<(PathBuf, crate::shell::FolderAccess)>>,
    /// What `grant_folder_access` answers (the system's prompt), and the folders it was asked
    /// for. Granted, the folder is no longer refused.
    pub(crate) access_answer: Mutex<Option<crate::shell::AccessGrant>>,
    pub(crate) access_asked: Mutex<Vec<PathBuf>>,
    /// Drives that can be ejected (USB sticks); ejecting one fails as a drive in use does.
    ejectable: Mutex<Vec<PathBuf>>,
    /// Drives Arke asked to eject itself, in order.
    ejects: Mutex<Vec<PathBuf>>,
    /// Drives handed to Windows' own eject (`eject_with_windows`), in order.
    windows_ejects: Mutex<Vec<PathBuf>>,
    /// The shell has no eject of its own to offer, as on Linux (`ejects_with_windows`).
    no_windows_eject: std::sync::atomic::AtomicBool,
    /// The shell has no chooser for a type's default app, as on Linux (`sets_default_app`).
    pub(crate) no_default_app_change: std::sync::atomic::AtomicBool,
    /// The shell can't connect to SMB shares (`connects_smb`).
    pub(crate) no_smb: std::sync::atomic::AtomicBool,
    /// Shares are folders the system mounts, as on Linux (`mounts_smb`): `Some` holds the folder
    /// each mounted `\\server\share` is shown in; `net_connect` mounts one in `<root>\server\share`.
    pub(crate) smb_mounts: Mutex<Option<SmbMounts>>,
    /// Drives handed to File Explorer (`hand_drive_to_explorer`).
    pub(crate) handed_drives: Mutex<Vec<PathBuf>>,
    /// Texts the fake shell knows as places that aren't file-system folders (`is_namespace_path`).
    pub(crate) namespace_paths: Mutex<Vec<String>>,
    /// What was handed to File Explorer as typed (`open_namespace_in_explorer`).
    pub(crate) namespace_opened: Mutex<Vec<String>>,
    /// Extensions (lowercase, no dot) Windows opens with Arke itself (`opens_with_arke`, #913).
    pub(crate) arke_types: Mutex<Vec<String>>,
    /// Extensions of archives File Explorer shows as folders (`opens_as_folder`); any other opens
    /// in a program of its own.
    pub(crate) folder_types: Mutex<Vec<&'static str>>,
    /// Operations run as administrator ("Continue as administrator", #586).
    elevated: Mutex<Vec<crate::shell::SettledOp>>,
    /// Copies and moves run as settled with the user (`Shell::file_op_settled`).
    settled: Mutex<Vec<crate::shell::SettledOp>>,
    /// Items a copy or move leaves out because the destination can't keep some of their
    /// properties (an exFAT drive, #613), unless it runs without them
    /// (`SettledOp::drop_properties`).
    lose_properties: Mutex<Vec<PathBuf>>,
    /// Copies and moves that reached `file_op_tracked` without being settled first: those are
    /// what Windows could have asked about. Arke itself never sends one.
    unsettled: Mutex<Vec<FileOp>>,
    /// Asking for administrator permission can help (`Shell::can_elevate`).
    elevation: std::sync::atomic::AtomicBool,
    /// Folders the user may make no files in, and whether folders either (`Shell::refuses_new`).
    locked_folders: Mutex<Vec<(PathBuf, bool)>>,
    /// Does what an operation run as administrator does, where a test needs it.
    on_elevated: HookSlot,
    /// While set, a file operation waits for a message on it before it does anything.
    op_gate: Mutex<Option<flume::Receiver<()>>>,
    /// When set, putting files on the clipboard waits for a message on it.
    clipboard_gate: Mutex<Option<flume::Receiver<()>>>,
    /// While set, an operation run as administrator reports its first item done and waits for a
    /// message on it, or for its cancel.
    elevate_gate: Mutex<Option<flume::Receiver<()>>>,
    /// The system's permission prompt is answered no: nothing runs as administrator.
    refuse_elevation: std::sync::atomic::AtomicBool,
    /// The disk operations work on, where a test needs it (`tests/taken_name.rs`): a rename onto
    /// a name something else has there is refused, and a settled move and its undo are done.
    disk: Mutex<Option<Arc<FakeFs>>>,
    /// The tags kept with items, and the numbers the file system knows items by.
    on_items: Mutex<tags::OnItems>,
}

impl FakeShell {
    /// A rename refused like a delete is (`fail_delete` names the item), or because something else
    /// has the name on `disk`: nothing changes.
    fn refused_rename(&self, op: &FileOp) -> Option<ShellError> {
        let FileOp::Rename { path, new_name } = op else {
            return None;
        };
        let failing = self.fail_delete.lock().clone();
        let (reason, holders) = failing
            .into_iter()
            .find(|(f, _, _)| f == path)
            .map(|(_, reason, holders)| (reason, holders))
            .or_else(|| {
                let taken = self.finds_taken(path, new_name);
                taken.then(|| (FailReason::NameTaken, Vec::new()))
            })?;
        self.ops.lock().push(op.clone());
        let failed = vec![crate::shell::ItemFailure {
            path: path.clone(),
            reason,
            detail: String::new(),
            holders,
            code: None,
        }];
        Some(ShellError::Items { failed })
    }

    /// Whether something else than `path` has the name `new_name` on `disk`; `false` without one.
    /// Waits for `op_gate` first.
    fn finds_taken(&self, path: &Path, new_name: &str) -> bool {
        let disk = self.disk.lock().clone();
        let Some(fs) = disk else {
            return false;
        };
        let gate = self.op_gate.lock().clone();
        if let Some(gate) = gate {
            let _ = gate.recv();
        }
        taken_name::has_another(&fs, path, new_name)
    }

    /// A recycle of items that don't all fit the Recycle Bin (`fail_delete` says which), as the
    /// platform layer runs it: it asks before anything moves, where there is someone to ask, and
    /// goes on with what fits unless the answer is no. `None` when there is nothing to ask.
    fn recycle_asking(
        &self,
        op: &FileOp,
        owner: Option<WindowRef>,
        progress: &Arc<crate::shell::OpProgress>,
    ) -> Option<(Result<OpOutcome, ShellError>, Option<crate::shell::Undo>)> {
        let FileOp::Delete {
            paths,
            recycle: true,
        } = op
        else {
            return None;
        };
        if self.weighs_late.load(Ordering::Relaxed) {
            return None;
        }
        let too_big: Vec<PathBuf> = self
            .fail_delete
            .lock()
            .iter()
            .filter(|(_, reason, _)| *reason == FailReason::TooBigForBin)
            .map(|(path, ..)| path.clone())
            .collect();
        let (over, fits): (Vec<PathBuf>, Vec<PathBuf>) =
            paths.iter().cloned().partition(|p| too_big.contains(p));
        if over.is_empty() {
            return None;
        }
        let ask = progress.ask_bin.lock().clone()?;
        let question = crate::shell::BinQuestion {
            total: paths.len(),
            over,
        };
        if ask(question) == crate::shell::BinAnswer::Cancel {
            return Some((Ok(OpOutcome::Cancelled), None));
        }
        if fits.is_empty() {
            return Some((Ok(OpOutcome::Done), None));
        }
        let rest = FileOp::Delete {
            paths: fits,
            recycle: true,
        };
        Some(self.tracked(&rest, owner, progress))
    }

    fn ops(&self) -> Vec<FileOp> {
        self.ops.lock().clone()
    }

    /// A tracked operation, settled or not.
    fn tracked(
        &self,
        op: &FileOp,
        owner: Option<WindowRef>,
        progress: &Arc<crate::shell::OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<crate::shell::Undo>) {
        let out = self.file_op_undoable(op, owner);
        if self.counts_done.load(Ordering::Relaxed)
            && let FileOp::Copy { sources, .. } | FileOp::Move { sources, .. } = op
        {
            progress
                .done
                .fetch_add(sources.len() as u64, Ordering::Relaxed);
        }
        out
    }

    fn clipboard(&self) -> Option<ClipboardFiles> {
        self.clipboard.lock().as_ref().map(|(c, _)| c.clone())
    }
}

impl Shell for FakeShell {
    fn quick_access_pinned(&self) -> Option<Vec<PathBuf>> {
        self.quick_access.lock().clone()
    }

    fn drives_now(&self) -> Option<Vec<(PathBuf, u32)>> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "drives_now called on the UI thread"
        );
        self.drives_read.fetch_add(1, Ordering::SeqCst);
        self.drives.lock().clone()
    }

    fn load_places(&self) -> Vec<Place> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "load_places called on the UI thread"
        );
        let mut places = vec![Place {
            label: "Desktop".into(),
            path: PathBuf::from(r"C:\home\Desktop"),
            kind: PlaceKind::Folder(KnownFolder::Desktop),
        }];
        places.extend(self.extra_places.lock().iter().cloned());
        places
    }

    fn open(&self, path: &Path, sort: Option<SortSpec>) -> Result<(), ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "open called on the UI thread"
        );
        self.opened_sorts.lock().push(sort);
        self.opened.lock().push(path.to_path_buf());
        Ok(())
    }

    fn open_many(&self, paths: &[PathBuf], sort: Option<SortSpec>) -> Vec<(PathBuf, ShellError)> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "open_many called on the UI thread"
        );
        self.opened_sorts.lock().extend(paths.iter().map(|_| sort));
        self.opened.lock().extend(paths.iter().cloned());
        self.opened_batches.lock().push(paths.to_vec());
        Vec::new()
    }

    fn opens_with_arke(&self, path: &Path) -> bool {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "opens_with_arke called on the UI thread"
        );
        let Some(ext) = path.extension() else {
            return false;
        };
        let ext = ext.to_string_lossy().to_lowercase();
        self.arke_types.lock().contains(&ext)
    }

    fn opens_as_folder(&self, path: &Path) -> bool {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "opens_as_folder called on the UI thread"
        );
        let ext = path.extension().map(|ext| ext.to_string_lossy());
        ext.is_some_and(|ext| self.folder_types.lock().iter().any(|t| *t == ext))
    }

    fn expand_env(&self, input: &str) -> String {
        input
            .replace("%HOME%", r"C:\home")
            .replace("%SystemRoot%", r"C:\Windows")
    }

    fn format_time(&self, _: SystemTime) -> String {
        "2026-01-01 00:00".into()
    }

    fn format_time_short(&self, time: SystemTime) -> String {
        let short = self.short_date.lock().clone();
        short.unwrap_or_else(|| self.format_time(time))
    }

    fn file_op_tracked(
        &self,
        op: &FileOp,
        owner: Option<WindowRef>,
        progress: &Arc<crate::shell::OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<crate::shell::Undo>) {
        if matches!(op, FileOp::Copy { .. } | FileOp::Move { .. }) {
            self.unsettled.lock().push(op.clone());
        }
        if let Some(asked) = self.recycle_asking(op, owner, progress) {
            return asked;
        }
        self.tracked(op, owner, progress)
    }

    fn file_op_settled(
        &self,
        op: &crate::shell::SettledOp,
        owner: Option<WindowRef>,
        progress: &Arc<crate::shell::OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<crate::shell::Undo>) {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "file_op_settled called on the UI thread"
        );
        self.settled.lock().push(op.clone());
        let gate = self.op_gate.lock().clone();
        if let Some(gate) = gate {
            let _ = gate.recv();
        }
        let denied: Vec<_> = {
            let denying = self.deny_settled.lock();
            // An item handed over, or something inside it.
            denying
                .iter()
                .filter(|path| {
                    let mut items = op.items.iter();
                    items.any(|item| arke_core::path::is_within(path, &item.source))
                })
                .map(|path| {
                    crate::shell::ItemFailure::new(
                        path.clone(),
                        FailReason::AccessDenied,
                        String::new(),
                    )
                })
                .collect()
        };
        if !denied.is_empty() {
            return (Err(ShellError::Items { failed: denied }), None);
        }
        let disk = self.disk.lock().clone().filter(|_| op.is_move());
        if let Some(fs) = disk {
            return (Ok(OpOutcome::Done), taken_name::run_settled(&fs, op));
        }
        let losing = self.lose_properties.lock().clone();
        let (lost, kept): (Vec<_>, Vec<_>) = op
            .items
            .iter()
            .partition(|item| !op.drop_properties && losing.contains(&item.source));
        if lost.is_empty() {
            return self.tracked(&op.op, owner, progress);
        }
        // As the copy engine does: the rest goes, and those items are not made at all.
        let (result, undo) = match &op.op {
            FileOp::Copy { dest, .. } | FileOp::Move { dest, .. } if !kept.is_empty() => {
                let sources = kept.iter().map(|item| item.source.clone()).collect();
                let dest = dest.clone();
                let rest = if op.is_move() {
                    FileOp::Move { sources, dest }
                } else {
                    FileOp::Copy { sources, dest }
                };
                self.tracked(&rest, owner, progress)
            }
            _ => (Ok(OpOutcome::Done), None),
        };
        let failed = lost
            .into_iter()
            .map(|item| {
                crate::shell::ItemFailure::new(
                    item.source.clone(),
                    FailReason::PropertiesLost,
                    String::new(),
                )
            })
            .collect();
        let result = match result {
            Ok(OpOutcome::Done) => Err(ShellError::Items { failed }),
            other => other,
        };
        (result, undo)
    }

    fn can_elevate(&self, _: &[PathBuf]) -> bool {
        self.elevation.load(Ordering::Relaxed)
    }

    fn refuses_new(&self, folder: &Path, files: bool, folders: bool) -> Option<std::io::Error> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "refuses_new called on the UI thread"
        );
        self.locked_folders
            .lock()
            .iter()
            .any(|(locked, folders_too)| locked == folder && (files || (folders && *folders_too)))
            .then(|| std::io::Error::from(std::io::ErrorKind::PermissionDenied))
    }

    fn file_op_elevated(
        &self,
        op: &crate::shell::SettledOp,
        _owner: Option<WindowRef>,
        progress: &Arc<crate::shell::OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "file_op_elevated called on the UI thread"
        );
        let items = match &op.op {
            FileOp::Copy { sources, .. } | FileOp::Move { sources, .. } => sources.len(),
            FileOp::Delete { paths, .. } => paths.len(),
            _ => 1,
        } as u64;
        if self.refuse_elevation.load(Ordering::Relaxed) {
            progress.refused.store(true, Ordering::Relaxed);
            return Ok(OpOutcome::Cancelled);
        }
        progress.approved.store(true, Ordering::Relaxed);
        let gate = self.elevate_gate.lock().clone();
        if gate.is_some() {
            // What the copy engine's progress sink reports: its own units, and items as they
            // finish.
            progress.set_work(arke_platform::types::Work {
                done: 1,
                total: 4,
                in_bytes: false,
            });
            progress.done.store(1, Ordering::Relaxed);
        }
        self.elevated.lock().push(op.clone());
        self.on_elevated.call(&op.op);
        if let Some(gate) = gate {
            // The next item waits on the cancel, as the sink's does.
            loop {
                if progress.cancel.load(Ordering::Relaxed) {
                    return Ok(OpOutcome::Cancelled);
                }
                if gate.recv_timeout(Duration::from_millis(5)).is_ok() {
                    break;
                }
            }
        }
        progress.done.store(items, Ordering::Relaxed);
        Ok(OpOutcome::Done)
    }

    fn file_op(&self, op: &FileOp, _owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "file_op called on the UI thread"
        );
        self.ops.lock().push(op.clone());
        self.on_op.call(op);
        Ok(OpOutcome::Done)
    }

    fn file_op_undoable(
        &self,
        op: &FileOp,
        owner: Option<WindowRef>,
    ) -> (Result<OpOutcome, ShellError>, Option<crate::shell::Undo>) {
        use crate::shell::{PutBack, Undo};
        let put_back = |paths: &[PathBuf], now: &dyn Fn(&Path) -> String| {
            Undo::PutBack(
                paths
                    .iter()
                    .map(|p| PutBack {
                        now: now(p),
                        parent: p.parent().unwrap().to_path_buf(),
                        name: p.file_name().unwrap().to_string_lossy().into_owned(),
                    })
                    .collect(),
            )
        };
        if let Some(refused) = self.refused_rename(op) {
            return (Err(refused), None);
        }
        // Deletes that fail on some items: the rest go, and only they can be undone. Too big for
        // the Recycle Bin only stops recycling them; deleting them permanently works.
        if let FileOp::Delete { paths, recycle } = op {
            let mut failing = self.fail_delete.lock().clone();
            if !*recycle {
                failing.retain(|(_, reason, _)| *reason != FailReason::TooBigForBin);
            }
            let (bad, good): (Vec<PathBuf>, Vec<PathBuf>) = paths
                .iter()
                .cloned()
                .partition(|p| failing.iter().any(|(f, _, _)| f == p));
            if !bad.is_empty() {
                let done = FileOp::Delete {
                    paths: good.clone(),
                    recycle: *recycle,
                };
                // The operation as asked; only the items that went change the file system.
                self.ops.lock().push(op.clone());
                if !good.is_empty() {
                    self.on_op.call(&done);
                }
                let undo = (*recycle && !good.is_empty()).then(|| {
                    put_back(&good, &|p| {
                        format!(
                            r"C:\$Recycle.Bin\{}",
                            p.file_name().unwrap().to_string_lossy()
                        )
                    })
                });
                let failed = bad
                    .into_iter()
                    .map(|path| {
                        let (_, reason, holders) =
                            failing.iter().find(|(f, _, _)| *f == path).unwrap().clone();
                        crate::shell::ItemFailure {
                            path,
                            reason,
                            detail: String::new(),
                            holders,
                            code: None,
                        }
                    })
                    .collect();
                return (Err(ShellError::Items { failed }), undo);
            }
        }
        let undo = match op {
            FileOp::Delete {
                paths,
                recycle: true,
            } => Some(put_back(paths, &|p| {
                format!(
                    r"C:\$Recycle.Bin\{}",
                    p.file_name().unwrap().to_string_lossy()
                )
            })),
            FileOp::Delete { recycle: false, .. } => None,
            FileOp::Move { sources, dest } => Some(put_back(sources, &|p| {
                dest.join(p.file_name().unwrap())
                    .to_string_lossy()
                    .into_owned()
            })),
            FileOp::Rename { path, new_name } => Some(put_back(std::slice::from_ref(path), &|p| {
                p.with_file_name(new_name).to_string_lossy().into_owned()
            })),
            FileOp::RenameMany { items } => {
                let paths: Vec<PathBuf> = items.iter().map(|(p, _)| p.clone()).collect();
                Some(put_back(&paths, &|p| {
                    let name = &items.iter().find(|(q, _)| q == p).unwrap().1;
                    p.with_file_name(name).to_string_lossy().into_owned()
                }))
            }
            FileOp::Copy { sources, dest } => Some(Undo::Remove(
                sources
                    .iter()
                    .map(|p| dest.join(p.file_name().unwrap()))
                    .collect(),
            )),
            FileOp::NewFolder { parent, name } | FileOp::NewFile { parent, name } => {
                Some(Undo::Remove(vec![parent.join(name)]))
            }
        };
        (self.file_op(op, owner), undo)
    }

    fn net_connect(&self, request: &crate::shell::NetConnect) -> Result<Option<u32>, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "net_connect called on the UI thread"
        );
        self.net_connects.lock().push(request.clone());
        // Fake server: rejects the password "wrong".
        let result = match &request.credentials {
            Some((_, password)) if password == "wrong" => {
                Err(crate::shell::NetError::BadLogin.into())
            }
            // Connects, but Windows refuses to keep the credentials (error 5).
            Some((_, password)) if password == "unsaved" && request.remember => Ok(Some(5)),
            _ => Ok(None),
        };
        if result.is_ok()
            && let Some((root, mounted)) = self.smb_mounts.lock().as_mut()
            && let Some((server, share, _)) =
                request.share.to_str().and_then(arke_core::net::smb_parts)
        {
            let unc = format!(r"\\{server}\{share}").to_lowercase();
            mounted.push((unc, root.join(server).join(share)));
        }
        result
    }

    fn mounts_smb(&self) -> bool {
        self.smb_mounts.lock().is_some()
    }

    fn smb_folder(&self, address: &str) -> Option<PathBuf> {
        let (server, share, below) = arke_core::net::smb_parts(address)?;
        let unc = format!(r"\\{server}\{share}").to_lowercase();
        let mut folder = self
            .smb_mounts
            .lock()
            .as_ref()?
            .1
            .iter()
            .find(|(u, _)| *u == unc)?
            .1
            .clone();
        folder.extend(below);
        Some(folder)
    }

    fn has_recycle_bin(&self, path: &Path) -> bool {
        // By drive, like Windows: Delete asks once per drive, not per item.
        !self.no_bin.lock().iter().any(|root| path.starts_with(root))
    }

    fn net_disconnect(&self, drive: &Path) -> Result<(), ShellError> {
        self.net_disconnects.lock().push(drive.to_path_buf());
        Ok(())
    }

    fn add_network_location(&self, share: &Path) -> Result<(), ShellError> {
        assert!(!arke_core::fs::is_ui_thread());
        self.network_locations.lock().push(share.to_path_buf());
        Ok(())
    }

    fn drag_out(
        &self,
        paths: &[PathBuf],
        offers: crate::shell::DragOffers,
        image: Option<&crate::shell::DragImage>,
        after_lost_press: bool,
    ) -> Result<crate::shell::DragOutEnd, ShellError> {
        self.dragged_out.lock().push(paths.to_vec());
        self.dragged_out_offers.lock().push(offers);
        self.dragged_out_after_lost_press
            .lock()
            .push(after_lost_press);
        // Fake image: width holds the item count, pixels hold the path.
        self.dragged_images.lock().push(image.map(|i| {
            (
                PathBuf::from(String::from_utf8_lossy(&i.bgra).into_owned()),
                i.width as usize,
            )
        }));
        Ok(if self.drag_returns.load(Ordering::Relaxed) {
            crate::shell::DragOutEnd::Returned
        } else {
            crate::shell::DragOutEnd::Finished
        })
    }

    fn escape_pressed(&self) -> bool {
        self.escape.swap(false, Ordering::Relaxed)
    }

    fn covered_at_cursor(&self, _owner: Option<WindowRef>) -> bool {
        self.covered.load(Ordering::Relaxed)
    }

    fn drag_image(
        &self,
        base: Option<arke_core::thumbs::Thumbnail>,
        request: &crate::shell::DragImageRequest,
    ) -> Option<crate::shell::DragImage> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "drag_image called on the UI thread"
        );
        self.drag_image_requests
            .lock()
            .push((request.clone(), base.is_some()));
        Some(crate::shell::DragImage {
            width: request.count as u32,
            height: 1,
            bgra: request.path.to_string_lossy().as_bytes().to_vec(),
        })
    }

    fn undo(
        &self,
        undo: &crate::shell::Undo,
        _owner: Option<WindowRef>,
    ) -> Result<OpOutcome, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "undo called on the UI thread"
        );
        self.undone.lock().push(undo.clone());
        let disk = self.disk.lock().clone();
        if let Some(fs) = disk {
            taken_name::put_back(&fs, undo);
        }
        Ok(OpOutcome::Done)
    }

    fn recycle_bin_watch_dirs(&self) -> Vec<PathBuf> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "bin folders asked on the UI thread"
        );
        self.recycle_watch.lock().clone()
    }

    fn recycle_bin_holds_any(&self) -> bool {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "recycle bin read on the UI thread"
        );
        !self.recycled.lock().is_empty()
    }

    fn recycle_bin(
        &self,
        found: &mut dyn FnMut(Vec<crate::shell::RecycledItem>) -> bool,
    ) -> Result<usize, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "recycle bin read on the UI thread"
        );
        let unreadable = self.recycle_unreadable.load(Ordering::Relaxed);
        self.recycle_listings.fetch_add(1, Ordering::Relaxed);
        let items = self.recycled.lock().clone();
        let chunk = match self.recycle_chunk.load(Ordering::Relaxed) {
            0 => items.len().max(1),
            n => n,
        };
        let gate = self.recycle_gate.lock().clone();
        for (ix, batch) in items.chunks(chunk).enumerate() {
            if ix > 0
                && let Some(gate) = &gate
                && gate.recv_timeout(Duration::from_secs(20)).is_err()
            {
                break;
            }
            if !found(batch.to_vec()) {
                return Ok(unreadable);
            }
        }
        let error = self.recycle_error.lock().clone();
        match error {
            Some(why) => Err(ShellError::Io(std::io::Error::other(why))),
            None => Ok(unreadable),
        }
    }

    fn recycle_restore(
        &self,
        items: &[crate::shell::RecycledItem],
        _owner: Option<WindowRef>,
    ) -> Result<OpOutcome, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "recycle_restore called on the UI thread"
        );
        self.recycled.lock().retain(|kept| !items.contains(kept));
        self.undone.lock().push(crate::shell::Undo::PutBack(
            items
                .iter()
                .map(|item| crate::shell::PutBack {
                    now: item.now.clone(),
                    parent: item.from.clone(),
                    name: item.name.clone(),
                })
                .collect(),
        ));
        Ok(OpOutcome::Done)
    }

    fn recycle_restore_to(
        &self,
        items: &[crate::shell::RecycledItem],
        dest: &Path,
        _owner: Option<WindowRef>,
    ) -> Result<OpOutcome, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "recycle_restore_to called on the UI thread"
        );
        if self.restores_files.load(Ordering::Relaxed) {
            for item in items {
                std::fs::write(dest.join(&item.name), "").unwrap();
            }
        }
        self.recycled.lock().retain(|kept| !items.contains(kept));
        self.undone.lock().push(crate::shell::Undo::PutBack(
            items
                .iter()
                .map(|item| crate::shell::PutBack {
                    now: item.now.clone(),
                    parent: dest.to_path_buf(),
                    name: item.name.clone(),
                })
                .collect(),
        ));
        Ok(OpOutcome::Done)
    }

    fn recycle_drag_ids(
        &self,
        items: &[crate::shell::RecycledItem],
    ) -> Result<crate::shell::RecycleIds, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "recycle_drag_ids called on the UI thread"
        );
        self.recycle_ids_read
            .lock()
            .push(items.iter().map(|item| item.now.clone()).collect());
        Ok(crate::shell::RecycleIds {
            folder: vec![0],
            children: vec![vec![0]; items.len()],
        })
    }

    fn drag_out_recycled(
        &self,
        ids: &crate::shell::RecycleIds,
        _image: Option<&crate::shell::DragImage>,
        _after_lost_press: bool,
    ) -> Result<crate::shell::DragOutEnd, ShellError> {
        self.dragged_recycled.lock().push(ids.children.len());
        Ok(crate::shell::DragOutEnd::Finished)
    }

    fn recycle_purge(
        &self,
        items: &[crate::shell::RecycledItem],
        progress: &crate::shell::OpProgress,
    ) -> Result<OpOutcome, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "recycle_purge called on the UI thread"
        );
        progress.set_work_total(items.len() as u64, false);
        let failing = self.fail_delete.lock().clone();
        let gate = self.purge_gate.lock().clone();
        let mut failed = Vec::new();
        for item in items {
            if let Some(gate) = &gate {
                let _ = gate.recv_timeout(Duration::from_secs(20));
            }
            if progress.cancel.load(Ordering::Relaxed) {
                return Ok(OpOutcome::Cancelled);
            }
            let shown = item.from.join(&item.name);
            if let Some((_, reason, holders)) = failing.iter().find(|(p, _, _)| *p == shown) {
                failed.push(crate::shell::ItemFailure {
                    path: shown,
                    reason: *reason,
                    detail: String::new(),
                    holders: holders.clone(),
                    code: None,
                });
            } else {
                self.recycled.lock().retain(|kept| kept != item);
                self.purged.lock().push(item.name.clone());
                progress.done.fetch_add(1, Ordering::Relaxed);
            }
            progress.add_work_done(1);
        }
        if failed.is_empty() {
            Ok(OpOutcome::Done)
        } else {
            Err(ShellError::Items { failed })
        }
    }

    fn set_clipboard_files(&self, files: &ClipboardFiles) -> Result<u32, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "clipboard opened on the UI thread"
        );
        let gate = self.clipboard_gate.lock().clone();
        if let Some(gate) = gate {
            let _ = gate.recv();
        }
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        *self.clipboard.lock() = Some((files.clone(), seq));
        *self.remote_clipboard.lock() = None;
        Ok(seq)
    }

    fn set_clipboard_remote(
        &self,
        items: &Arc<crate::remote_shell::RemoteItems>,
    ) -> Result<u32, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "clipboard opened on the UI thread"
        );
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        // Virtual files only: no paths on the clipboard.
        *self.clipboard.lock() = None;
        *self.remote_clipboard.lock() = Some((Arc::clone(items), seq));
        Ok(seq)
    }

    fn clipboard_is_remote(&self, seq: u32) -> bool {
        self.remote_clipboard
            .lock()
            .as_ref()
            .is_some_and(|(_, s)| *s == seq)
    }

    fn clipboard_files(&self) -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "clipboard opened on the UI thread"
        );
        Ok(self.clipboard.lock().clone())
    }

    fn clipboard_virtual_files(&self) -> Result<Option<crate::platform::VirtualDrop>, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "clipboard opened on the UI thread"
        );
        #[cfg(windows)]
        {
            let data = self.virtual_clipboard.lock().as_ref().map(|d| d.0.clone());
            data.map(|d| crate::platform::VirtualDrop::take(&d))
                .transpose()
                .map_err(ShellError::from)
        }
        #[cfg(not(windows))]
        Ok(None)
    }

    fn clear_clipboard_if(&self, seq: u32) {
        let mut clip = self.clipboard.lock();
        let mut remote = self.remote_clipboard.lock();
        let files = clip.as_ref().is_some_and(|(_, s)| *s == seq);
        let items = remote.as_ref().is_some_and(|(_, s)| *s == seq);
        if files || items {
            *clip = None;
            *remote = None;
            drop((clip, remote));
            // Bumped outside the lock, like `set_clipboard_files`.
            self.seq.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn clipboard_seq(&self) -> u32 {
        self.seq.load(Ordering::SeqCst)
    }

    fn clipboard_has_files(&self) -> bool {
        #[cfg(windows)]
        if self.virtual_clipboard.lock().is_some() {
            return true;
        }
        self.clipboard.lock().is_some() || self.remote_clipboard.lock().is_some()
    }

    fn clipboard_has_paths(&self) -> bool {
        self.clipboard.lock().is_some()
    }

    fn clipboard_has_data(&self) -> bool {
        self.data_clipboard.lock().is_some()
    }

    fn clipboard_data(&self) -> Result<Option<crate::shell::ClipboardData>, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "clipboard opened on the UI thread"
        );
        Ok(self.data_clipboard.lock().clone())
    }

    fn local_parts(&self, _time: SystemTime) -> Option<[u16; 6]> {
        *self.clock.lock()
    }

    fn is_local_disk(&self, path: &Path) -> bool {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "is_local_disk called on the UI thread"
        );
        path.starts_with(r"C:\") || self.local_disks.lock().iter().any(|d| path.starts_with(d))
    }

    fn is_fixed_disk(&self, path: &Path) -> bool {
        self.is_local_disk(path)
    }

    fn shell_menu(
        &self,
        paths: &[PathBuf],
        background: bool,
        extended: bool,
    ) -> Result<crate::shell::ShellMenu, ShellError> {
        use crate::shell::ShellMenuEntry as E;
        self.menu_extended.lock().push(extended);
        assert!(
            !arke_core::fs::is_ui_thread(),
            "shell menu read on the UI thread"
        );
        let gate = self.menu_gate.lock().clone();
        if let Some(gate) = gate {
            let _ = gate.recv_timeout(Duration::from_secs(20));
        }
        if background {
            self.background_menus.lock().push(paths.to_vec());
        } else {
            self.system_menus.lock().push(paths.to_vec());
        }
        let verb_item = |id, label: &str, verb: Option<&str>| E::Item {
            access: None,
            id,
            verb: verb.map(Into::into),
            label: label.into(),
            enabled: true,
            checked: false,
            default: false,
            icon: None,
        };
        let item = |id, label: &str| verb_item(id, label, None);
        // "Open" and "Copy" duplicate Arke's own items (matched by verb), so they're dropped
        // along with the extra separator.
        let mut entries = vec![
            verb_item(4, "Open", Some("open")),
            E::Separator,
            item(1, "Compress with 7-Zip"),
            E::Separator,
            E::Submenu {
                access: None,
                label: "Send to".into(),
                enabled: true,
                icon: None,
                children: vec![item(2, "Desktop"), item(3, "Mail recipient")],
                lazy: None,
            },
            E::Separator,
            verb_item(5, "Copy", Some("Copy")),
        ];
        entries.extend(self.extra_menu.lock().iter().cloned());
        entries.extend(
            self.lazy_submenus
                .lock()
                .iter()
                .enumerate()
                .map(|(ix, (label, _))| E::Submenu {
                    access: None,
                    label: label.clone(),
                    enabled: true,
                    icon: None,
                    children: Vec::new(),
                    lazy: u32::try_from(ix).ok(),
                }),
        );
        Ok(crate::shell::ShellMenu {
            session: 7 + self
                .shell_sessions
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            entries,
            partial: self.partial_menu.load(std::sync::atomic::Ordering::Relaxed),
            filling: self.filling_menu.lock().clone(),
        })
    }

    fn fill_shell_submenu(
        &self,
        session: u64,
        index: u32,
    ) -> Result<Vec<crate::shell::ShellMenuEntry>, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "submenu filled on the UI thread"
        );
        let gate = self.fill_gate.lock().clone();
        if let Some(gate) = gate {
            let _ = gate.recv_timeout(Duration::from_secs(20));
        }
        self.submenus_filled.lock().push((session, index));
        self.lazy_submenus
            .lock()
            .get(index as usize)
            .map(|(_, children)| children.clone())
            .ok_or(ShellError::MenuExpired)
    }

    fn invoke_shell_menu(
        &self,
        session: u64,
        id: u32,
        _client_point: (i32, i32),
        _owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "shell menu command run on the UI thread"
        );
        self.shell_invoked.lock().push((session, id));
        Ok(())
    }

    fn share(
        &self,
        files: Vec<PathBuf>,
        title: &str,
        _owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        self.shared.lock().push((files, title.to_owned()));
        Ok(())
    }

    fn network_shared(&self, folder: &Path) -> Option<bool> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "sharing asked on the UI thread"
        );
        let shares = self.network_shares.lock();
        shares
            .as_ref()
            .map(|shared| shared.iter().any(|s| s == folder))
    }

    fn share_on_network(&self, folder: &Path, _: Option<WindowRef>) -> Result<(), ShellError> {
        self.network_shares
            .lock()
            .as_mut()
            .ok_or(ShellError::Unsupported)?
            .push(folder.to_path_buf());
        Ok(())
    }

    fn release_shell_menu(&self, session: u64) {
        self.shell_released.lock().push(session);
    }

    fn shell_menu_kind(&self, _paths: &[PathBuf], background: bool) -> Option<String> {
        assert!(!arke_core::fs::is_ui_thread());
        Some(
            if background {
                r"Directory\Background"
            } else {
                ".txt"
            }
            .into(),
        )
    }

    fn packaged_item_types(&self, clsid: &str) -> Vec<String> {
        assert!(!arke_core::fs::is_ui_thread());
        self.packaged_types
            .lock()
            .iter()
            .filter(|(c, _)| c.eq_ignore_ascii_case(clsid))
            .flat_map(|(_, t)| t.clone())
            .collect()
    }

    fn com_class_registered(&self, clsid: &str) -> bool {
        assert!(!arke_core::fs::is_ui_thread());
        !self
            .unregistered
            .lock()
            .iter()
            .any(|c| c.eq_ignore_ascii_case(clsid))
    }

    fn packaged_commands(&self, kind: &str) -> Vec<String> {
        assert!(!arke_core::fs::is_ui_thread());
        self.packaged_types
            .lock()
            .iter()
            .filter(|(_, types)| crate::shell::kind_matches(types, kind))
            .map(|(clsid, _)| clsid.clone())
            .collect()
    }

    fn packaged_commands_of_type(&self, kind: &str) -> Vec<String> {
        assert!(!arke_core::fs::is_ui_thread());
        self.packaged_types
            .lock()
            .iter()
            .filter(|(_, types)| types.iter().any(|t| t.eq_ignore_ascii_case(kind)))
            .map(|(clsid, _)| clsid.clone())
            .collect()
    }

    fn blocked_shell_extensions(&self) -> Arc<[String]> {
        assert!(!arke_core::fs::is_ui_thread());
        self.blocked_extensions.lock().clone().into()
    }

    fn new_file_types(&self) -> crate::shell::NewTypes {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "New's file types read on the UI thread"
        );
        self.new_types_read
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.new_types.lock().clone()
    }

    fn fill_new_file(&self, path: &Path, fill: &crate::shell::NewFill) -> Result<(), ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "a new file filled on the UI thread"
        );
        self.filled.lock().push((path.to_path_buf(), fill.clone()));
        Ok(())
    }

    fn shell_menu_handlers(
        &self,
        _paths: &[PathBuf],
        _background: bool,
    ) -> Result<Vec<crate::shell::MenuHandler>, ShellError> {
        assert!(!arke_core::fs::is_ui_thread());
        Ok(self
            .extensions
            .lock()
            .iter()
            .map(|(h, _)| h.clone())
            .collect())
    }

    fn shell_menu_handler(
        &self,
        _paths: &[PathBuf],
        _background: bool,
        _extended: bool,
        handler: &crate::shell::MenuHandler,
        _group: u64,
    ) -> Result<(crate::shell::ShellMenu, Duration), ShellError> {
        assert!(!arke_core::fs::is_ui_thread());
        // A source this shell doesn't have (Send To, asked for on every menu) answers at once,
        // so a gated test's messages go to the sources it set up.
        if !self.extensions.lock().iter().any(|(h, _)| h == handler) {
            return Err(ShellError::Unsupported);
        }
        let gate = self.part_gate.lock().clone();
        if let Some(gate) = gate {
            let _ = gate.recv_timeout(Duration::from_secs(20));
        }
        let extensions = self.extensions.lock();
        let at = extensions
            .iter()
            .position(|(h, _)| h == handler)
            .ok_or(ShellError::Unsupported)?;
        self.extensions_read.lock().push(handler.name.clone());
        Ok((
            crate::shell::ShellMenu {
                session: 100 + at as u64,
                entries: extensions[at].1.clone(),
                partial: self.partial_extensions.lock().contains(&handler.name),
                filling: Vec::new(),
            },
            Duration::from_millis(5),
        ))
    }

    fn open_terminal(&self, dir: &Path) -> Result<(), ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "open_terminal called on the UI thread"
        );
        if self.refuse_programs.load(Ordering::Relaxed) {
            return Err(ShellError::Unsupported);
        }
        self.terminals.lock().push(dir.to_path_buf());
        Ok(())
    }

    fn run_in(&self, command_line: &str, dir: &Path) -> Result<(), ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "run_in called on the UI thread"
        );
        self.ran
            .lock()
            .push((command_line.to_string(), dir.to_path_buf()));
        Ok(())
    }

    fn set_clipboard_text(&self, text: &str) -> Result<(), ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "clipboard opened on the UI thread"
        );
        *self.clipboard_text.lock() = Some(text.to_owned());
        // Another clipboard now, as the real one's sequence number says.
        self.seq.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn disk_spaces(&self, roots: &[PathBuf]) -> Vec<(PathBuf, (u64, u64))> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "disk space queried on the UI thread"
        );
        self.disk_free
            .lock()
            .iter()
            .filter(|(root, _)| roots.contains(root))
            .cloned()
            .collect()
    }

    fn shortcut_target(&self, path: &Path) -> Option<(PathBuf, bool)> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "shortcut target read on the UI thread"
        );
        self.shortcuts_read.lock().push(path.to_path_buf());
        let gate = self.shortcut_gate.lock().clone();
        if let Some(gate) = gate {
            let _ = gate.recv();
        }
        self.shortcuts
            .lock()
            .iter()
            .find(|(link, _, _)| link == path)
            .map(|(_, target, dir)| (target.clone(), *dir))
    }

    fn shortcut_record(&self, path: &Path) -> Option<(PathBuf, Option<bool>)> {
        let (target, folder) = self.shortcut_target(path)?;
        let recorded = !self.shortcuts_unrecorded.lock().iter().any(|p| p == path);
        Some((target, recorded.then_some(folder)))
    }

    fn shell_drop_handlers(
        &self,
        _folder: &Path,
    ) -> Result<Vec<crate::shell::MenuHandler>, ShellError> {
        assert!(!arke_core::fs::is_ui_thread());
        Ok(self
            .drop_handlers
            .lock()
            .iter()
            .map(|(h, _)| h.clone())
            .collect())
    }

    fn shell_drop_handler(
        &self,
        paths: &[PathBuf],
        folder: &Path,
        handler: &crate::shell::MenuHandler,
        _group: u64,
    ) -> Result<(crate::shell::ShellMenu, Duration), ShellError> {
        assert!(!arke_core::fs::is_ui_thread());
        let handlers = self.drop_handlers.lock();
        let at = handlers
            .iter()
            .position(|(h, _)| h == handler)
            .ok_or(ShellError::Unsupported)?;
        self.drop_menus_read
            .lock()
            .push((paths.to_vec(), folder.to_path_buf()));
        Ok((
            crate::shell::ShellMenu {
                session: 200 + at as u64,
                entries: handlers[at].1.clone(),
                partial: false,
                filling: Vec::new(),
            },
            Duration::from_millis(5),
        ))
    }

    fn run_with_files(&self, program: &Path, files: &[PathBuf]) -> Result<(), ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "a program started on the UI thread"
        );
        self.programs_run
            .lock()
            .push((program.to_path_buf(), files.to_vec()));
        Ok(())
    }

    fn add_to_start(&self, sources: &[PathBuf]) -> Result<Vec<PathBuf>, ShellError> {
        self.create_shortcuts(sources, Path::new(r"C:\Start"))
    }
    fn create_shortcuts(
        &self,
        sources: &[PathBuf],
        dest: &Path,
    ) -> Result<Vec<PathBuf>, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "shortcuts created on the UI thread"
        );
        self.shortcuts_made
            .lock()
            .push((sources.to_vec(), dest.to_path_buf()));
        let made = sources.iter().filter_map(|source| {
            let name = source.file_name()?.to_string_lossy();
            Some(dest.join(format!("{name} - Shortcut.lnk")))
        });
        Ok(made.collect())
    }

    fn set_cloud_pin(
        &self,
        paths: &[PathBuf],
        pin: crate::shell::CloudPin,
    ) -> Result<(), ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "cloud pin changed on the UI thread"
        );
        self.cloud_pins.lock().push((paths.to_vec(), pin));
        Ok(())
    }

    fn reveal_in_explorer(&self, path: &Path, select: bool) -> Result<(), ShellError> {
        assert!(!arke_core::fs::is_ui_thread());
        if self.refuse_programs.load(Ordering::Relaxed) {
            return Err(ShellError::Unsupported);
        }
        self.revealed.lock().push((path.to_path_buf(), select));
        Ok(())
    }

    fn hand_drive_to_explorer(&self, root: &Path) {
        self.handed_drives.lock().push(root.to_path_buf());
    }

    fn is_namespace_path(&self, text: &str) -> bool {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "is_namespace_path called on the UI thread"
        );
        self.namespace_paths.lock().iter().any(|p| p == text)
    }

    fn open_namespace_in_explorer(&self, target: &str) -> Result<(), ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "open_namespace_in_explorer called on the UI thread"
        );
        self.namespace_opened.lock().push(target.to_owned());
        Ok(())
    }

    fn is_optical(&self, root: &Path) -> bool {
        [&self.blank_discs, &self.autorun_discs, &self.optical_drives]
            .iter()
            .any(|drives| drives.lock().iter().any(|d| d == root))
    }

    fn run_disc_default(&self, root: &Path) -> Result<bool, ShellError> {
        assert!(!arke_core::fs::is_ui_thread());
        let names_program = self.autorun_discs.lock().iter().any(|d| d == root);
        if names_program {
            self.discs_run.lock().push(root.to_path_buf());
        }
        Ok(names_program)
    }

    fn drive_look(&self, root: &Path) -> crate::drive_looks::DriveLook {
        assert!(!arke_core::fs::is_ui_thread());
        self.drive_looks
            .lock()
            .iter()
            .find(|(d, _)| d == root)
            .map_or_default(|(_, look)| *look)
    }

    fn system_icon(
        &self,
        of: &crate::shell::SystemIcon,
        px: u32,
    ) -> Option<arke_core::thumbs::Thumbnail> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "system icon read on the UI thread"
        );
        self.system_icons.lock().push(of.clone());
        let none = crate::shell::SystemIcon::Type("none".into());
        (*of != none).then(|| arke_core::thumbs::Thumbnail {
            width: px,
            height: px,
            rgba: vec![255; (px * px * 4) as usize],
        })
    }

    fn drive_icon(&self, root: &Path, _read_drive: bool) -> Option<(PathBuf, i32)> {
        assert!(!arke_core::fs::is_ui_thread());
        self.drive_icons
            .lock()
            .iter()
            .find(|(d, _)| d == root)
            .map(|(_, file)| (file.clone(), 0))
    }

    /// Every font but "Plain", which has one weight, comes in three.
    fn font_weights(&self, family: &str, _locale: &str) -> Vec<(u16, String)> {
        assert!(!arke_core::fs::is_ui_thread());
        let all = [(300, "Light"), (400, "Regular"), (600, "Semibold")];
        let of = if family == "Plain" { &all[1..2] } else { &all };
        of.iter().map(|(w, name)| (*w, (*name).into())).collect()
    }

    fn is_drive_locked(&self, root: &Path) -> bool {
        assert!(!arke_core::fs::is_ui_thread());
        self.locked_drives.lock().iter().any(|d| d == root)
    }

    fn is_drive_unconnected(&self, root: &Path) -> bool {
        assert!(!arke_core::fs::is_ui_thread());
        self.unconnected_drives.lock().iter().any(|d| d == root)
    }

    fn drive_fault(&self, root: &Path) -> Option<crate::shell::DriveFault> {
        assert!(!arke_core::fs::is_ui_thread());
        self.broken_drives
            .lock()
            .iter()
            .find(|(d, _)| d == root)
            .map(|(_, fault)| fault.clone())
    }

    fn unlock_drive(&self, root: &Path) -> Result<bool, ShellError> {
        assert!(!arke_core::fs::is_ui_thread());
        self.unlocks_asked.lock().push(root.to_path_buf());
        self.locked_drives.lock().retain(|d| d != root);
        Ok(true)
    }

    fn folder_access(&self, path: &Path) -> crate::shell::FolderAccess {
        assert!(!arke_core::fs::is_ui_thread());
        self.folder_access
            .lock()
            .iter()
            .find(|(p, _)| p == path)
            .map_or_default(|(_, access)| *access)
    }

    fn grant_folder_access(&self, path: &Path) -> Result<crate::shell::AccessGrant, ShellError> {
        assert!(!arke_core::fs::is_ui_thread());
        self.access_asked.lock().push(path.to_path_buf());
        let answer = (*self.access_answer.lock()).unwrap_or(crate::shell::AccessGrant::Granted);
        if answer == crate::shell::AccessGrant::Granted {
            self.folder_access.lock().retain(|(p, _)| p != path);
        }
        Ok(answer)
    }

    fn is_ejectable(&self, root: &Path) -> bool {
        self.ejectable.lock().iter().any(|d| d == root)
    }

    fn eject_drive(&self, root: &Path) -> Result<(), ShellError> {
        self.ejects.lock().push(root.to_path_buf());
        Err(crate::shell::EjectError::BusyBy {
            name: "Notepad".into(),
        }
        .into())
    }

    fn eject_with_windows(&self, root: &Path) -> Result<(), ShellError> {
        self.windows_ejects.lock().push(root.to_path_buf());
        Ok(())
    }

    fn ejects_with_windows(&self) -> bool {
        !self
            .no_windows_eject
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    fn connects_smb(&self) -> bool {
        !self.no_smb.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn sets_default_app(&self) -> bool {
        !self
            .no_default_app_change
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    fn disc_media(&self, root: &Path) -> crate::shell::DiscMedia {
        assert!(!arke_core::fs::is_ui_thread());
        if self.blank_discs.lock().iter().any(|d| d == root) {
            crate::shell::DiscMedia::Blank
        } else {
            crate::shell::DiscMedia::NotOptical
        }
    }

    fn decode_ansi(&self, bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    fn run_program(&self, program: &Path, args: &std::ffi::OsStr) -> Result<(), ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "run_program called on the UI thread"
        );
        self.program_runs
            .lock()
            .push((program.to_path_buf(), args.to_string_lossy().into_owned()));
        if self.program_fails.load(Ordering::Relaxed) {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound).into());
        }
        Ok(())
    }

    fn run_command(
        &self,
        program: &Path,
        args: &std::ffi::OsStr,
        dir: &Path,
    ) -> Result<(), ShellError> {
        self.command_dirs.lock().push(dir.to_path_buf());
        self.run_program(program, args)
    }

    fn write_pipe(&self, pipe: &str, line: &str) -> Result<(), ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "write_pipe called on the UI thread"
        );
        self.pipe_writes
            .lock()
            .push((pipe.to_owned(), line.to_owned()));
        if self.pipe_missing.load(Ordering::Relaxed) {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound).into());
        }
        Ok(())
    }

    fn set_default_app(&self, path: &Path, _owner: Option<WindowRef>) -> Result<(), ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "set_default_app called on the UI thread"
        );
        self.set_default_app_calls.lock().push(path.to_path_buf());
        *self.app_name.lock() = Some("Paint".into());
        Ok(())
    }

    fn choose_app(&self, path: &Path, _owner: Option<WindowRef>) -> Result<(), ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "choose_app called on the UI thread"
        );
        self.chose_app.lock().push(path.to_path_buf());
        *self.app_name.lock() = Some("Paint".into());
        Ok(())
    }

    fn type_apps(&self, _: &Path, _: u32) -> Vec<crate::shell::TypeApp> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "type_apps called on the UI thread"
        );
        self.type_apps_read
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.type_apps
            .lock()
            .iter()
            .map(|(id, name)| crate::shell::TypeApp {
                id: id.clone(),
                name: name.clone(),
                icon: None,
            })
            .collect()
    }

    fn open_with_type_app(
        &self,
        path: &Path,
        id: &str,
        sort: Option<SortSpec>,
    ) -> Result<bool, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "open_with_type_app called on the UI thread"
        );
        let offered = self.type_apps.lock().iter().any(|(known, _)| known == id);
        if offered {
            self.opened_with_sorts.lock().push(sort);
            self.opened_with
                .lock()
                .push((path.to_path_buf(), id.to_owned()));
        }
        Ok(offered)
    }

    fn program_version(&self, path: &Path) -> Option<crate::shell::ProgramVersion> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "a version read on the UI thread"
        );
        path.ends_with("tool.exe")
            .then(|| crate::shell::ProgramVersion {
                version: "7.2.0.1".into(),
                description: "A tool".into(),
                company: "Toolmakers".into(),
            })
    }

    fn kept_tags(&self, path: &Path) -> Vec<crate::shell::Mark> {
        assert!(!arke_core::fs::is_ui_thread(), "tags read on the UI thread");
        let (kept, gate) = self.on_items.lock().ask(path);
        if let Some(gate) = gate {
            // An error: the gate is open for good.
            let _ = gate.recv();
        }
        kept
    }

    fn keep_tags(&self, path: &Path, now: &[crate::shell::Mark], ours: &dyn Fn(&str) -> bool) {
        assert!(!arke_core::fs::is_ui_thread(), "tags kept on the UI thread");
        self.on_items.lock().keep(path, now, ours);
    }

    fn file_id(&self, path: &Path) -> Option<crate::shell::FileId> {
        self.on_items.lock().number(path)
    }

    fn locate(&self, id: crate::shell::FileId, _last: &Path) -> crate::shell::Whereabouts {
        self.on_items.lock().locate(id)
    }

    fn mark_sources(&self) -> Vec<crate::shell::MarkSource> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "mark programs read on the UI thread"
        );
        let programs = self.mark_programs.lock();
        programs.iter().map(|(source, _)| source.clone()).collect()
    }

    fn marks_from(
        &self,
        source: usize,
        _: &Path,
        items: &[(Arc<str>, u32)],
        px: u32,
    ) -> crate::shell::MarksAnswer {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "marks asked on the UI thread"
        );
        let names = items.iter().map(|(name, _)| Arc::clone(name)).collect();
        self.mark_questions.lock().push((source, names));
        let gate = self.mark_gate.lock().clone();
        if let Some(gate) = gate {
            let _ = gate.recv_timeout(Duration::from_secs(20));
        }
        let marked = self
            .mark_programs
            .lock()
            .get(source)
            .and_then(|(_, marked)| *marked);
        let Some(marked) = marked else {
            return crate::shell::MarksAnswer::Silent(*self.mark_silence.lock());
        };
        let picture = crate::media::to_render_image(arke_core::thumbs::Thumbnail {
            width: px,
            height: px,
            rgba: vec![255; (px * px * 4) as usize],
        });
        let mark =
            |(name, _): &(Arc<str>, u32)| picture.clone().filter(|_| name.starts_with(marked));
        crate::shell::MarksAnswer::Marks(items.iter().map(mark).collect())
    }

    fn follow_marks(&self, dir: &Path, heard: Box<dyn Fn() + Send>) -> Option<Box<dyn Send>> {
        *self.mark_notices.lock() = Some((dir.to_path_buf(), heard));
        Some(Box::new(()))
    }

    fn file_details(&self, _: &Path) -> crate::shell::FileDetails {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "file details read on the UI thread"
        );
        crate::shell::FileDetails {
            accessed: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            size_on_disk: Some(8192),
        }
    }

    fn set_attributes(&self, paths: &[PathBuf], set: u32, clear: u32) -> Result<(), ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "attributes set on the UI thread"
        );
        self.attribute_calls
            .lock()
            .push((paths.to_vec(), set, clear));
        if self.fail_attributes.load(Ordering::Relaxed) {
            return Err(ShellError::Host("access denied".into()));
        }
        Ok(())
    }

    fn is_blocked(&self, path: &Path) -> bool {
        self.blocked.lock().iter().any(|p| p == path)
    }

    fn unblock(&self, path: &Path) -> Result<(), ShellError> {
        self.unblocked.lock().push(path.to_path_buf());
        self.blocked.lock().retain(|p| p != path);
        Ok(())
    }

    fn default_app(&self, _: &Path) -> Option<String> {
        Some(
            self.app_name
                .lock()
                .clone()
                .unwrap_or_else(|| "Notepad".into()),
        )
    }

    fn volume_info(&self, _: &Path) -> Option<crate::shell::VolumeInfo> {
        Some(crate::shell::VolumeInfo {
            label: "Data".into(),
            file_system: "NTFS".into(),
            cluster: 4096,
        })
    }

    fn show_properties(&self, paths: &[PathBuf], _: Option<WindowRef>) -> Result<(), ShellError> {
        self.native_properties.lock().push(paths.to_vec());
        Ok(())
    }

    /// Every fake PDF has 5 pages; the page is a gray image fitting the box.
    fn render_pdf(
        &self,
        path: &Path,
        page: u32,
        max: (u32, u32),
    ) -> Result<crate::shell::PdfRender, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "render_pdf called on the UI thread"
        );
        self.pdf_renders
            .lock()
            .push((path.to_path_buf(), page, max));
        let fails_with = *self.pdf_fails_with.lock();
        if let Some(code) = fails_with {
            return Err(ShellError::Os(crate::shell::OsError::new(
                code,
                "the system's text (test)",
            )));
        }
        let (width, height) = (max.0.clamp(1, 40), max.1.clamp(1, 40));
        Ok(crate::shell::PdfRender {
            pages: 5,
            image: arke_core::thumbs::Thumbnail {
                width,
                height,
                rgba: vec![200; (width * height * 4) as usize],
            },
        })
    }

    fn net_probe(&self) -> Option<Arc<dyn arke_core::net::NetProbe>> {
        self.net_probe.lock().clone()
    }

    /// Items `cloud_placeholders` names are placeholders whatever their attributes say.
    fn cloud_verify(&self, _: &Path, plain: Vec<Arc<str>>) -> (Vec<Arc<str>>, Vec<Arc<str>>) {
        let placeholders = self.cloud_placeholders.lock();
        let not_synced = plain
            .into_iter()
            .filter(|name| !placeholders.contains(name))
            .collect();
        (not_synced, Vec::new())
    }

    fn cloud_scan(&self, dir: &Path, items: &[Arc<str>]) -> crate::shell::CloudScan {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "cloud_scan called on the UI thread"
        );
        self.cloud_scans
            .lock()
            .push((dir.to_path_buf(), items.to_vec()));
        self.cloud.lock().clone()
    }

    fn cloud_item_states(
        &self,
        _: &Path,
        items: &[(Arc<str>, bool)],
    ) -> Vec<(Arc<str>, arke_core::entry::CloudSync)> {
        use arke_core::entry::CloudSync;
        let names: Vec<Arc<str>> = items.iter().map(|(n, _)| Arc::clone(n)).collect();
        self.provider_reads.lock().push(names.clone());
        let uploading = self.uploading.lock().clone();
        let online = self.holding_online_only.lock().clone();
        let state = |name: &Arc<str>| {
            if uploading.contains(name) {
                Some(CloudSync::Syncing)
            } else {
                online.contains(name).then_some(CloudSync::OnlineOnly)
            }
        };
        names
            .into_iter()
            .filter_map(|name| state(&name).map(|state| (name, state)))
            .collect()
    }

    fn folder_visit(&self, slot: u64, visit: Option<crate::shell::FolderVisit>) {
        self.folder_visits
            .lock()
            .push((slot, visit.as_ref().map(|v| v.dir.clone())));
        if let Some(visit) = visit {
            *self.visit_changed.lock() = Some(visit.changed);
            *self.visit_select.lock() = Some(visit.select);
        }
    }

    fn folder_revisit(&self, slot: u64) {
        self.folder_revisits.lock().push(slot);
    }

    fn beep(&self) {
        self.beeps.fetch_add(1, Ordering::Relaxed);
    }

    fn recent_files_enabled(&self) -> bool {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "recent files setting read on the UI thread"
        );
        !self.recent_off.load(Ordering::Relaxed)
    }

    /// Returns the whole fake list, ignoring `limit`, so the page's own cap is tested too.
    fn recent_files(&self, limit: usize) -> Vec<crate::home::RecentFile> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "recent files read on the UI thread"
        );
        *self.recent_limit.lock() = Some(limit);
        self.recent_reads.fetch_add(1, Ordering::Relaxed);
        self.recent.lock().clone()
    }

    fn recent_items_paths(&self) -> Option<(PathBuf, PathBuf)> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "recent items asked for on the UI thread"
        );
        self.recent_items.lock().clone()
    }

    fn remove_recent_file(&self, path: &Path) -> Result<(), ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "recent file removed on the UI thread"
        );
        self.recent.lock().retain(|r| r.path != path);
        self.recent_removed.lock().push(path.to_path_buf());
        Ok(())
    }

    fn pick_file(
        &self,
        request: &crate::shell::PickRequest,
        _owner: Option<WindowRef>,
    ) -> Result<Option<PathBuf>, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "file dialog shown on the UI thread"
        );
        self.pick_requests.lock().push(request.clone());
        let mut picks = self.picks.lock();
        Ok(if picks.is_empty() {
            None
        } else {
            picks.remove(0)
        })
    }

    fn file_icon(&self, path: &Path, size: u32) -> Option<arke_core::thumbs::Thumbnail> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "file_icon called on the UI thread"
        );
        self.icons.lock().push(path.to_path_buf());
        Some(arke_core::thumbs::Thumbnail {
            width: size,
            height: size,
            rgba: vec![255; (size * size * 4) as usize],
        })
    }

    fn type_icon(&self, ext: &str, px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "type_icon called on the UI thread"
        );
        self.type_icons.lock().push(ext.to_owned());
        self.type_icon_sizes.lock().push(px);
        (ext == "dwg").then(|| arke_core::thumbs::Thumbnail {
            width: 48,
            height: 48,
            rgba: vec![255; 48 * 48 * 4],
        })
    }

    fn app_icon(&self, ext: &str, px: u32) -> Option<arke_core::thumbs::Thumbnail> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "app_icon called on the UI thread"
        );
        self.app_icons.lock().push(ext.to_owned());
        let has = self.app_icon_types.lock().iter().any(|t| t == ext);
        has.then(|| arke_core::thumbs::Thumbnail {
            width: px,
            height: px,
            rgba: vec![255; (px * px * 4) as usize],
        })
    }

    fn device_thumbnail(&self, path: &Path) -> Result<Option<Vec<u8>>, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "device_thumbnail called on the UI thread"
        );
        self.device_thumbs.lock().push(path.to_path_buf());
        let none = path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("none"));
        Ok((!none).then(|| png_bytes(160, 120)))
    }

    fn video_thumbnail(
        &self,
        path: &Path,
        max_side: u32,
    ) -> Result<Option<arke_core::thumbs::Thumbnail>, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "video_thumbnail called on the UI thread"
        );
        self.video_thumbs.lock().push(path.to_path_buf());
        let name = path
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        if name.starts_with("unavailable") {
            return Err(ShellError::Host("can't start".into()));
        }
        Ok(
            (!name.starts_with("broken")).then(|| arke_core::thumbs::Thumbnail {
                width: max_side,
                height: max_side * 9 / 16,
                rgba: vec![128; (max_side * (max_side * 9 / 16) * 4) as usize],
            }),
        )
    }

    fn cloud_thumbnail(&self, path: &Path, max_side: u32) -> Result<CloudThumb, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "cloud_thumbnail called on the UI thread"
        );
        self.cloud_thumbs.lock().push(path.to_path_buf());
        let times = self
            .cloud_thumbs
            .lock()
            .iter()
            .filter(|p| *p == path)
            .count();
        let name = path
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        // `later*`: on its way the first two times it is asked for.
        if name.starts_with("later") && times < 3 {
            return Ok(CloudThumb {
                pending: true,
                ..CloudThumb::default()
            });
        }
        let picture = (!name.starts_with("uncached")).then(|| arke_core::thumbs::Thumbnail {
            width: max_side,
            height: max_side,
            rgba: vec![90; (max_side * max_side * 4) as usize],
        });
        Ok(CloudThumb::from(picture))
    }

    fn media_details(
        &self,
        path: &Path,
    ) -> Result<Option<arke_core::media_info::MediaDetails>, ShellError> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "media_details called on the UI thread"
        );
        self.detail_reads.lock().push(path.to_path_buf());
        let name = path
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        let millis = self.media_lengths.lock().get(&name).copied();
        let bitrate = self.media_bitrates.lock().get(&name).copied();
        let (width, height) = self
            .media_sizes
            .lock()
            .get(&name)
            .copied()
            .unwrap_or((1920, 1080));
        Ok((!name.starts_with("silent")).then(|| {
            arke_core::media_info::MediaDetails::from_raw(
                width,
                height,
                // 100-nanosecond units: 187 s unless the test said otherwise.
                millis.map_or(1_870_000_000, |ms| ms * 10_000),
                bitrate.unwrap_or(4_500_000),
                29_970,
            )
        }))
    }

    fn open_video(&self, path: &Path, _max: (u32, u32)) -> Option<crate::video_host::VideoSession> {
        self.videos.open(path)
    }

    fn icon_resource(
        &self,
        path: &Path,
        index: i32,
        px: u32,
    ) -> Option<arke_core::thumbs::Thumbnail> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "icon_resource called on the UI thread"
        );
        self.resource_icons
            .lock()
            .push((path.to_path_buf(), index, px));
        path.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("ico"))
            .then(|| arke_core::thumbs::Thumbnail {
                width: px,
                height: px,
                rgba: vec![255; (px * px * 4) as usize],
            })
    }
}

fn file(name: &str, size: u64) -> Entry {
    Entry::new(name, EntryKind::File, size, None, 0)
}

fn dir(name: &str) -> Entry {
    Entry::new(name, EntryKind::Dir, 0, None, 0)
}

fn setup<'a>(
    cx: &'a mut TestAppContext,
    fs: Arc<FakeFs>,
    shell: Arc<FakeShell>,
    start: &str,
) -> (Entity<Explorer>, &'a mut VisualTestContext) {
    arke_core::fs::mark_ui_thread();
    // The locale is process-wide. Tests run in English, the default, so expected text built
    // with t!() before this call still matches.
    rust_i18n::set_locale("en");
    // Background results wake the foreground task through channels, so the scheduler may park.
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::text_input::bind_keys(cx);
        crate::explorer::bind_keys(cx);
        crate::workspace::bind_keys(cx);
        crate::palette::bind_keys(cx);
    });
    let services = Services {
        fs,
        shell,
        remotes: crate::remote_shell::test_remotes(),
    };
    let start = PathBuf::from(start);
    let (host, cx) = cx.add_window_view(move |window, cx| {
        use gpui::AppContext as _;
        let view = cx.new(|cx| Explorer::new(services, start, None, Instant::now(), window, cx));
        // As in the window's own (`Workspace::new`): losing the keyboard fails the test.
        let focus_lost =
            cx.on_focus_lost(window, |_, window, _| crate::workspace::focus_lost(window));
        PaneHost {
            view,
            title: crate::explorer::TitleLayout::default(),
            _focus_lost: focus_lost,
        }
    });
    let view = host.read_with(cx, |host, _| host.view.clone());
    (view, cx)
}

/// One pane under the title row with its search box, as the window draws it.
struct PaneHost {
    view: Entity<Explorer>,
    title: crate::explorer::TitleLayout,
    _focus_lost: gpui::Subscription,
}

impl gpui::Render for PaneHost {
    fn render(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::{ParentElement as _, Styled as _};
        let title = self.title.clone();
        let row = self
            .view
            .update(cx, |e, cx| e.render_title_row(&title, window, cx));
        gpui::div()
            .size_full()
            .flex()
            .flex_col()
            .child(row)
            .child(gpui::div().flex_1().min_h_0().child(self.view.clone()))
    }
}

fn wait_until(
    cx: &mut VisualTestContext,
    view: &Entity<Explorer>,
    what: &str,
    pred: impl Fn(&Explorer) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if view.update(cx, |v, _| pred(v)) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Like [`wait_until`] for a predicate that reads more than the pane: its preview is an entity of
/// its own, read through `cx`.
fn wait_until_app(
    cx: &mut VisualTestContext,
    view: &Entity<Explorer>,
    what: &str,
    pred: impl Fn(&Explorer, &App) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if view.update(cx, |v, cx| pred(v, cx)) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Like [`wait_until`] for work that streams its results on a timer (content search): the test
/// clock only moves when asked, so a slow reader thread would leave the stream waiting forever.
fn wait_until_ticking(
    cx: &mut VisualTestContext,
    view: &Entity<Explorer>,
    what: &str,
    pred: impl Fn(&Explorer) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if view.update(cx, |v, _| pred(v)) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        cx.executor().advance_clock(Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn loaded(path: &str) -> impl Fn(&Explorer) -> bool + '_ {
    move |v| {
        v.current_path() == Some(Path::new(path)) && v.model.as_ref().is_some_and(|m| m.complete)
    }
}

fn names(v: &Explorer) -> Vec<String> {
    v.model
        .as_ref()
        .map_or_default(|m| m.entries.iter().map(|e| e.name.to_string()).collect())
}

fn selected_name(v: &Explorer) -> Option<String> {
    let view = v.view()?;
    v.cursor
        .and_then(|ix| view.get(ix))
        .map(|e| e.name.to_string())
}

/// Stands in for a placeholder value so a translated message can be cut to its fixed prefix.
const MARK: &str = "\u{1}";

/// The part of `message` before `MARK`.
fn before_mark(message: &str) -> String {
    message.split(MARK).next().unwrap_or(message).to_owned()
}

fn selected_names(v: &Explorer) -> Vec<String> {
    v.view().map_or_default(|view| {
        view.iter()
            .filter(|e| v.selection.contains(&e.name))
            .map(|e| e.name.to_string())
            .collect()
    })
}

fn view_names(v: &Explorer) -> Vec<String> {
    v.view()
        .map_or_default(|view| view.iter().map(|e| e.name.to_string()).collect())
}

/// Progress center jobs: title and whether finished.
fn finished_jobs(cx: &mut VisualTestContext) -> Vec<(String, bool)> {
    cx.update(|_, cx| {
        crate::op_center::OpCenter::jobs(cx)
            .iter()
            .map(|j| {
                let done = matches!(j.state, crate::op_center::JobState::Done { .. });
                (j.title(), done)
            })
            .collect()
    })
}

fn final_hits(v: &Explorer) -> Vec<String> {
    v.search
        .results
        .as_ref()
        .filter(|r| !r.searching)
        .map_or_default(|r| r.hits.iter().map(|h| h.rel.to_string()).collect())
}

fn setup_workspace<'a>(
    cx: &'a mut TestAppContext,
    fs: Arc<FakeFs>,
    start: &str,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    setup_workspace_with(cx, fs, Arc::new(FakeShell::default()), start)
}

fn setup_workspace_with<'a>(
    cx: &'a mut TestAppContext,
    fs: Arc<FakeFs>,
    shell: Arc<FakeShell>,
    start: &str,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let services = Services {
        fs,
        shell,
        remotes: crate::remote_shell::test_remotes(),
    };
    setup_workspace_services(cx, services, PathBuf::from(start))
}

fn setup_workspace_services(
    cx: &mut TestAppContext,
    services: Services,
    start: PathBuf,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    arke_core::fs::mark_ui_thread();
    // The locale is process-wide. Tests run in English, the default, so expected text built
    // with t!() before this call still matches.
    rust_i18n::set_locale("en");
    crate::text_input::set_edit_labels(crate::cli::edit_label);
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::commands::init(&crate::settings::SettingsStore::global(cx), cx);
    });
    cx.add_window_view(move |window, cx| {
        Workspace::new(
            services,
            start,
            false,
            None,
            None,
            Instant::now(),
            window,
            cx,
        )
    })
}

fn tab_paths(ws: &Workspace, cx: &App) -> Vec<Option<PathBuf>> {
    ws.tab_views()
        .map(|t| t.read(cx).display_path().map(Path::to_path_buf))
        .collect()
}

/// The folders of every pane of every tab, as the session saves them.
fn all_pane_paths(ws: &Workspace, cx: &App) -> Vec<Vec<PathBuf>> {
    ws.session_snapshot(cx)
        .tabs
        .into_iter()
        .map(|t| t.panes)
        .collect()
}

/// Whether each tab is pinned, in order, as the session saves them.
fn pinned_tabs(ws: &Workspace, cx: &App) -> Vec<bool> {
    ws.session_snapshot(cx)
        .tabs
        .iter()
        .map(|t| t.pinned)
        .collect()
}

/// The window's tabs as a screen reader reads them, in order: each one's name (a split tab's
/// titles joined, `a | b`) and whether it is the tab shown.
fn tabs_read(cx: &mut VisualTestContext) -> Vec<(String, bool)> {
    screen::connect(cx);
    let screen = screen::Screen::read(cx);
    let tabs = t!("sidebar.tabs");
    let Some(list) = screen
        .with_role("TabList")
        .find(|l| l.label().starts_with(&*tabs))
    else {
        return Vec::new();
    };
    list.descendants()
        .into_iter()
        .filter(|n| n.role() == "Tab")
        .map(|n| (n.label().to_owned(), n.selected() == Some(true)))
        .collect()
}

/// The names of the window's tabs, in order, as a screen reader reads them. A tab showing a page
/// is named after the page (Home, Settings...).
fn tab_names(cx: &mut VisualTestContext) -> Vec<String> {
    tabs_read(cx).into_iter().map(|(name, _)| name).collect()
}

/// The page the shown tab shows (Home, Settings, the Recycle Bin, What's new), read from the
/// tab's name; `None` while it shows a folder.
fn shown_page(cx: &mut VisualTestContext) -> Option<String> {
    let pages = [
        t!("home.title"),
        t!("settings.title"),
        t!("recycle.title"),
        t!("whats_new.title"),
    ];
    tabs_read(cx)
        .into_iter()
        .find(|(_, shown)| *shown)
        .map(|(name, _)| name)
        .filter(|name| pages.iter().any(|p| p == name))
}

/// Presses the control with `role` named `name`, as a screen reader's "click" does. For a name
/// that controls of other roles share (a folder's tab, its tree row and its Home card).
fn press_as(cx: &mut VisualTestContext, role: &str, name: &str) {
    screen::connect(cx);
    let id = screen::Screen::read(cx)
        .with_role(role)
        .find(|n| n.label() == name)
        .unwrap_or_else(|| panic!("no {role} named {name:?} is shown"))
        .id();
    cx.simulate_a11y_action(id, gpui::AccessibleAction::Click);
    cx.run_until_parked();
}

/// Opens the Settings card `title` that expands, as a screen reader does with its header.
fn expand_card(cx: &mut VisualTestContext, title: &str) {
    screen::connect(cx);
    let id = screen::Screen::read(cx)
        .with_role("Button")
        .find(|n| n.label() == title)
        .unwrap_or_else(|| panic!("no card named {title:?} is shown"))
        .id();
    cx.simulate_a11y_action(id, gpui::AccessibleAction::Expand);
    cx.run_until_parked();
}

/// Shows the Settings category `title`, pressed in the category list.
fn settings_category(cx: &mut VisualTestContext, title: &str) {
    press_as(cx, "Tab", title);
}

/// Clicks the element drawn as `selector` with `modifiers` held.
fn click_drawn_with(
    cx: &mut VisualTestContext,
    selector: &'static str,
    modifiers: gpui::Modifiers,
) {
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} should be drawn"));
    cx.simulate_click(bounds.center(), modifiers);
    cx.run_until_parked();
}

/// A middle click on the element drawn as `selector` (opens a page in a tab behind).
fn middle_click_drawn(cx: &mut VisualTestContext, selector: &'static str) {
    use gpui::{Modifiers, MouseButton};
    cx.run_until_parked();
    let at = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} should be drawn"))
        .center();
    cx.simulate_mouse_down(at, MouseButton::Middle, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Middle, Modifiers::none());
    cx.run_until_parked();
}

/// Opens Home from the sidebar's Home row; `new_tab`: with Ctrl held, in a new tab.
fn open_home(cx: &mut VisualTestContext, new_tab: bool) {
    // Ctrl alone opens it behind (#591): Ctrl+Shift opens it in front.
    let modifiers = if new_tab {
        gpui::Modifiers::control_shift()
    } else {
        gpui::Modifiers::none()
    };
    cx.run_until_parked();
    // The sidebar collapsed to its column of icons has Home as a button there.
    if cx.debug_bounds("open-home").is_none() {
        assert!(
            !new_tab,
            "a new tab from the column of icons isn't needed yet"
        );
        press_as(cx, "Button", &t!("home.title"));
        return;
    }
    click_drawn_with(cx, "open-home", modifiers);
}

/// Opens the Recycle Bin from its row in the sidebar (its button in the collapsed one).
fn open_recycle(cx: &mut VisualTestContext) {
    let title = t!("recycle.title");
    screen::connect(cx);
    let in_tree = screen::Screen::read(cx)
        .with_role("TreeItem")
        .any(|n| n.label() == title);
    press_as(cx, if in_tree { "TreeItem" } else { "Button" }, &title);
}

/// Closes Settings from the sidebar's Settings row, which closes it while it is shown.
fn close_settings(cx: &mut VisualTestContext) {
    click_drawn(cx, "open-settings");
}

/// A fake bin with `names` (deleted from `C:\o`, newest first in the list), and the open
/// Recycle Bin page once they are listed, read by a screen reader.
fn open_recycle_page<'a>(
    cx: &'a mut TestAppContext,
    shell: &Arc<FakeShell>,
    names: &[&str],
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\o", vec![file("a.txt", 1)]);
    *shell.recycled.lock() = names
        .iter()
        .enumerate()
        .map(|(ix, name)| crate::shell::RecycledItem {
            now: format!(r"C:\$Recycle.Bin\S-1\$R{name}"),
            name: (*name).to_owned(),
            from: PathBuf::from(r"C:\o"),
            deleted: Some(std::time::UNIX_EPOCH + Duration::from_secs(1000 - ix as u64)),
            size: 1,
            is_dir: false,
        })
        .collect();
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(shell), r"C:\o");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\o"));
    recycle_bin::read_bin(cx);
    open_recycle(cx);
    assert!(
        ws.update(cx, |ws, _| ws.recycle_for_test()).is_some(),
        "page should be open"
    );
    wait_screen(cx, "items not listed", |cx| {
        recycle_bin::bin_rows(cx) == names
    });
    (ws, cx)
}

/// Waits until `done` holds for what the window shows.
fn wait_screen(
    cx: &mut VisualTestContext,
    what: &str,
    done: impl Fn(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn click_drawn(cx: &mut VisualTestContext, selector: &'static str) {
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} should be drawn"));
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

/// The permanent-delete job in the operation center: (state, items done, items finished of how
/// many).
fn purge_job(cx: &mut VisualTestContext) -> Option<(crate::op_center::JobState, u64, u64, u64)> {
    cx.update(|_, cx| {
        crate::op_center::OpCenter::jobs(cx)
            .iter()
            .rfind(|job| job.verb == "op.delete_permanently")
            .map(|job| {
                (
                    job.state.clone(),
                    job.done_items(),
                    job.progress.work().done,
                    job.progress.work().total,
                )
            })
    })
}

/// Waits for the background drag image.
fn wait_for_drag_image(cx: &mut VisualTestContext) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        let ready = cx.update(|_, cx| {
            cx.try_global::<crate::explorer::PendingDragOut>()
                .is_some_and(|p| p.image.is_some())
        });
        if ready {
            return;
        }
        assert!(Instant::now() < deadline, "drag image was not built");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_watcher(fs: &FakeFs, dir: &Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while fs.watcher_count(dir) == 0 {
        assert!(Instant::now() < deadline, "watcher did not start");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_shell(what: &str, pred: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !pred() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Like [`wait_shell`] for shell calls the UI starts: keeps the UI going while it waits, since a
/// busy machine may not have reached the call yet.
fn wait_shell_in(cx: &mut VisualTestContext, what: &str, pred: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if pred() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A folder listed a moment ago (a tree folder expanded to create in it) is watched from a
/// thread of its own: give it a moment to start, as Windows' watcher would have, so the change
/// isn't lost. Folders nobody watches just wait a little.
fn settle_watcher(fs: &FakeFs, dir: &Path) {
    let deadline = Instant::now() + Duration::from_millis(500);
    while fs.watcher_count(dir) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Simulates IFileOperation's effect on the file system and sends watcher events.
fn apply_to_fake_fs(fs: &Arc<FakeFs>, shell: &FakeShell) {
    let fs = Arc::clone(fs);
    *shell.on_op.lock() = Some(Box::new(move |op| match op {
        FileOp::Delete { paths, .. } => {
            for p in paths {
                let (dir, name) = (
                    p.parent().unwrap(),
                    p.file_name().unwrap().to_str().unwrap(),
                );
                fs.remove(dir, name);
                fs.emit_changed(dir, &[name]);
            }
        }
        FileOp::NewFolder { parent, name } => {
            settle_watcher(&fs, parent);
            fs.add_entry(
                parent,
                Entry::new(name.as_str(), EntryKind::Dir, 0, None, 0),
            );
            fs.emit_changed(parent, &[name.as_str()]);
        }
        FileOp::NewFile { parent, name } => {
            settle_watcher(&fs, parent);
            fs.add_file(parent, name, 0);
            fs.emit_changed(parent, &[name.as_str()]);
        }
        FileOp::Rename { path, new_name } => {
            let dir = path.parent().unwrap();
            let old = path.file_name().unwrap().to_str().unwrap();
            fs.remove(dir, old);
            fs.add_file(dir, new_name, 1);
            fs.emit_changed(dir, &[old, new_name]);
        }
        FileOp::RenameMany { items } => {
            for (path, new_name) in items {
                let dir = path.parent().unwrap();
                let old = path.file_name().unwrap().to_str().unwrap();
                fs.remove(dir, old);
                fs.add_file(dir, new_name, 1);
                fs.emit_changed(dir, &[old, new_name]);
            }
        }
        FileOp::Copy { .. } | FileOp::Move { .. } => {}
    }));
}

fn png_bytes(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(w, h, image::Rgba([200, 30, 30, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn loaded_media(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Vec<(PathBuf, MediaKind)> {
    view.update(cx, |v, cx| v.media.read(cx).loaded())
}

fn right_click(view: &Entity<Explorer>, cx: &mut VisualTestContext, row: Option<usize>) {
    let event = gpui::MouseDownEvent {
        button: gpui::MouseButton::Right,
        position: gpui::point(gpui::px(300.), gpui::px(200.)),
        modifiers: gpui::Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    };
    cx.update(|window, cx| {
        view.update(cx, |v, cx| match row {
            // Item menus open on release, so the press can still become a right-button drag.
            Some(ix) => {
                v.on_row_right_down(ix, &event, window, cx);
                v.right_press_released(event.position, window, cx);
            }
            None => v.on_list_right_down(&event, window, cx),
        });
    });
    cx.run_until_parked();
}

#[expect(
    clippy::redundant_closure_for_method_calls,
    reason = "ContextMenu lives in a private explorer submodule, so `labels` can't be named by path"
)]
fn menu_labels(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Option<Vec<String>> {
    view.update(cx, |v, _| v.context_menu.open.as_ref().map(|m| m.labels()))
}

fn run_command(view: &Entity<Explorer>, cx: &mut VisualTestContext, command: MenuCommand) {
    cx.update(|window, cx| {
        view.update(cx, |v, cx| v.run_menu_command(command, window, cx));
    });
    cx.run_until_parked();
}

/// Every `.rs` file under `dir`, subfolders included, with its path relative to `dir`
/// (`/`-separated, so `tests.rs` is only the one at the top), sorted.
fn rust_sources(dir: &std::path::Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("rs"))
            {
                let name = path
                    .strip_prefix(dir)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                found.push((name, path));
            }
        }
    }
    found.sort();
    found
}

/// Reads `locales/*.yml` (_version 2): under each `key:`, one line per language.
fn read_locale_keys(
    dir: &std::path::Path,
    defined: &mut std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        let mut current: Option<String> = None;
        for line in text.lines() {
            if line.starts_with('#') || line.starts_with("_version") || line.trim().is_empty() {
                continue;
            }
            if !line.starts_with(' ') {
                current = line.strip_suffix(':').map(str::to_owned);
                if let Some(key) = &current {
                    defined.entry(key.clone()).or_default();
                }
            } else if let (Some(key), Some((lang, _))) = (&current, line.trim().split_once(':')) {
                defined.get_mut(key).unwrap().insert(lang.to_owned());
            }
        }
    }
}

/// Reads the Settings page's own state (it is a view of its own); `None` while it is closed.
fn read_settings<R>(
    ws: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    f: impl FnOnce(&crate::workspace::SettingsPanel, &App) -> R,
) -> Option<R> {
    let panel = ws.read_with(cx, |ws, _| ws.settings_panel_for_test())?;
    Some(panel.read_with(cx, f))
}

fn settings(cx: &mut VisualTestContext) -> crate::settings::Settings {
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .clone()
    })
}

/// Changes the Network list (the session's, `session_state.rs`) with `f`, and tells what draws
/// it, as opening a share does.
fn change_shares(cx: &mut VisualTestContext, f: impl FnOnce(&mut Vec<PathBuf>)) {
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.state.change(|st| f(&mut st.net_places));
            cx.notify();
        });
    });
    cx.run_until_parked();
}

/// The recent folders, the last session and the window places as kept now (`session_state.rs`).
fn session_state(cx: &mut VisualTestContext) -> crate::session_state::SessionState {
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .read(cx)
            .state
            .get()
            .clone()
    })
}

/// Copies or moves everything on the shelf that still exists into the folder `v` shows.
fn whole_shelf_to_here(v: &mut Explorer, is_move: bool, cx: &mut gpui::Context<Explorer>) {
    let present = crate::shelf::ShelfStore::global(cx)
        .read(cx)
        .shelf()
        .present();
    v.shelf_to_here(&present, is_move, cx);
}

/// Test probe: every `\\` path is on the network and the server offers these shares.
struct SharesProbe(Vec<arke_core::net::Share>);

impl arke_core::net::NetProbe for SharesProbe {
    fn unc(&self, path: &Path) -> Option<PathBuf> {
        path.to_string_lossy()
            .starts_with(r"\\")
            .then(|| path.to_path_buf())
    }
    fn reach(&self, _server: &str) -> arke_core::net::Reach {
        arke_core::net::Reach::Up
    }
    fn shares(&self, _server: &str) -> std::io::Result<Vec<arke_core::net::Share>> {
        assert!(
            !arke_core::fs::is_ui_thread(),
            "shares listed on the UI thread"
        );
        Ok(self.0.clone())
    }
}

/// A window started at `started_at` that restores `session`; `received`: opened on a request that
/// arrived then.
fn cold_window(
    cx: &mut TestAppContext,
    fs: Arc<FakeFs>,
    session: crate::settings::Session,
    started_at: Instant,
    received: Option<Instant>,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    arke_core::fs::mark_ui_thread();
    rust_i18n::set_locale("en");
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::text_input::bind_keys(cx);
        crate::explorer::bind_keys(cx);
        crate::workspace::bind_keys(cx);
    });
    // Set once per process: a test that set it earlier keeps its time.
    crate::explorer::mark_process_start(started_at);
    let services = Services {
        fs,
        shell: Arc::new(FakeShell::default()),
        remotes: crate::remote_shell::test_remotes(),
    };
    let start = session.tabs[0].panes[0].clone();
    cx.add_window_view(move |window, cx| {
        let mut workspace = Workspace::new(
            services,
            start,
            false,
            Some(session),
            None,
            started_at,
            window,
            cx,
        );
        if let Some(received) = received {
            workspace.time_from_request(received);
        }
        workspace
    })
}

fn saved_tab(path: &str, home: bool) -> crate::settings::SessionTab {
    crate::settings::SessionTab {
        panes: vec![PathBuf::from(path)],
        active_pane: 0,
        ratio: 0.5,
        pinned: false,
        name: None,
        synced: false,
        home,
        page: None,
        expanded: Vec::new(),
        searches: Vec::new(),
        other: serde_json::Map::new(),
    }
}

/// Folder `C:\r` with `report.docx` and `a.txt`, in a window wide enough for the Details columns.
fn click_rename_setup(
    cx: &mut TestAppContext,
    shell: Arc<FakeShell>,
) -> (Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        Path::new(r"C:\r"),
        vec![file("report.docx", 1), file("a.txt", 1)],
    );
    let (view, cx) = setup(cx, fs, shell, r"C:\r");
    wait_until(cx, &view, "load", loaded(r"C:\r"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(700.)));
    cx.run_until_parked();
    (view, cx)
}

/// Center of an item's drawn name (`name:<name>`).
fn name_at(cx: &mut VisualTestContext, selector: &'static str) -> gpui::Point<gpui::Pixels> {
    cx.debug_bounds(selector).expect("name drawn").center()
}

fn renaming(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> Option<String> {
    view.update(cx, |v, _| v.renaming.as_ref().map(|r| r.name.to_string()))
}

/// Lets the system double-click time pass, after which a pending click-to-rename starts.
fn past_double_click_time(cx: &mut VisualTestContext) {
    cx.executor()
        .advance_clock(crate::platform::sys::double_click_time() + Duration::from_millis(50));
    cx.run_until_parked();
}
