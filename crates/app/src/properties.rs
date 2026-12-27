// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke's own Properties window (Alt+Enter, "Properties" in the menus).
//!
//! One scrolling page in a window of its own (several can be open), built like the main window:
//! the same material and title bar, cards like the settings page. From the top: what the item is
//! (a picture or icon, the name, a line or two about it), quick actions, then cards for the
//! general facts, the times, attributes and security, and, for folders, drives and several items,
//! where the space goes. Everything applies the moment it is changed, nothing is written that the
//! user did not change, and a failure shows under the thing that failed. The pages only Windows
//! has (security, sharing, previous versions, ...) are one button away.
//!
//! Nothing here reads file contents unasked: sizes, times and attributes come from listings and
//! `GetCompressedFileSize`, so a cloud file that is not on this device is never downloaded. The
//! only reads are the picture of an image or video (never of a cloud file) and a checksum the
//! user asks for.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use arke_core::Entry;
use arke_core::dirsize::{Category, Space};
use arke_core::exif::PhotoInfo;
use arke_core::path::shown_name as leaf;
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, KeyBinding, RenderImage, Subscription, Window,
    actions, prelude::*,
};
use rust_i18n::t;

use crate::explorer::{Services, spawn_thread};
use crate::settings::SettingsStore;
use crate::shell::{FileDetails, FileOp, Place};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

mod archived;
mod cards;
mod commands;
mod count;
mod facts;
mod hash;
mod read;
mod rename;
mod view;
mod window;

use count::{Fast, coalesce, count_space, service_profiles, table_reader};
use read::read_items;

pub(crate) use read::on_disk_of;
pub(crate) use window::open;
#[cfg(test)]
pub(crate) use window::{Saved, place_window, start_bounds};

actions!(
    properties,
    [
        CloseProperties,
        /// Tab: the window's next control.
        NextControl,
        /// Shift+Tab: the window's previous control.
        PrevControl
    ]
);

const CONTEXT: &str = "Properties";

/// One of the window's sizes (`window.rs`, `view.rs`) at the interface scale and the text size: it
/// is nearly all text.
fn sc(base: f32) -> f32 {
    f32::from(theme::width_for_text(base))
}
/// Estimated heights, to size the window to its content.
const EST_TITLE: f32 = 44.;
const EST_FOOTER: f32 = 56.;
const EST_NAME: f32 = 40.;
const EST_LINE: f32 = 20.;
const HERO_H: f32 = 96.;
const EST_ACTIONS: f32 = 44.;
const EST_HEADING: f32 = 34.;
const EST_GAP: f32 = 14.;

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("escape", CloseProperties, Some(CONTEXT)),
        KeyBinding::new("ctrl-w", CloseProperties, Some(CONTEXT)),
        KeyBinding::new("tab", NextControl, Some(CONTEXT)),
        KeyBinding::new("shift-tab", PrevControl, Some(CONTEXT)),
    ]);
}

/// The item a window shows.
#[derive(Clone, Debug)]
struct Row {
    path: PathBuf,
    entry: Entry,
}

/// A drive's capacity and file system.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Drive {
    label: String,
    file_system: String,
    free: u64,
    total: u64,
}

/// What a photo says about itself.
struct PhotoMeta {
    width: u32,
    height: u32,
    info: Option<PhotoInfo>,
}

/// What the first read of the items brings.
#[derive(Default)]
struct Loaded {
    rows: Vec<Row>,
    unreadable: usize,
    details: FileDetails,
    target: Option<PathBuf>,
    /// Where a symbolic link or junction points.
    link_target: Option<PathBuf>,
    app: Option<String>,
    drive: Option<Drive>,
    cluster: u64,
    icon: Option<Arc<RenderImage>>,
    /// The picture is of the content (a photo, a frame of a video), not an icon.
    picture: bool,
    photo: Option<PhotoMeta>,
    /// Video/audio dimensions, duration, and bitrate from the system property store.
    media: Option<arke_core::media_info::MediaDetails>,
    /// What a program or library says of itself (#848).
    program: Option<crate::shell::ProgramVersion>,
    /// The file came from the internet (`Zone.Identifier`).
    blocked: bool,
    /// A folder here that can be shared on the network: whether it is (#2141).
    shared: Option<bool>,
    places: Vec<Place>,
    /// They are in an archive, which says this of them.
    archived: Option<archived::Archived>,
}

/// Where counting a folder stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Counting {
    Running,
    Done,
    Stopped,
}

/// A check box that can also say "some".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tri {
    Off,
    Mixed,
    On,
}

/// A checksum, asked for with a click.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HashState {
    Idle,
    /// Percent read so far.
    Running(u8),
    Done(String),
    Failed(String),
}

/// What background work reports back.
enum Msg {
    Loaded(Box<Loaded>),
    Space(Space, Counting),
    Attribute {
        /// The attributes the items had before, to put back when it failed.
        before: Vec<u32>,
        result: Result<(), String>,
    },
    Renamed {
        op: FileOp,
        end: crate::explorer::ops::RenameEnd,
        as_admin: bool,
    },
    App(Result<Option<String>, String>),
    Native(Result<(), String>),
    /// The sharing window closed: whether the folder is shared now, or why it failed.
    Shared(Result<Option<bool>, String>),
    Hash(HashState),
    Unblocked(Result<(), String>),
    /// Reading this drive's file table took this long (ms): remembered for the next count.
    TableTime(String, crate::settings::TableTime),
    /// An action from the quick row that failed.
    Action(Result<(), String>),
}

pub(crate) struct Properties {
    services: Services,
    /// The search index, which answers a folder's space at once when it follows its drive live
    /// (`IndexService::usage_below`); otherwise the folder is walked.
    index: Option<Arc<arke_core::index_service::IndexSet>>,
    /// How long reading each drive's file table took before (`Settings::mft_list`).
    table_times: std::collections::BTreeMap<String, crate::settings::TableTime>,
    focus: FocusHandle,
    /// The items asked about, with whether each is a folder.
    targets: Vec<(PathBuf, bool)>,
    loaded: Option<Loaded>,
    name_input: Entity<TextInput>,
    /// The name as it is on disk (what the box goes back to on Esc).
    name: String,
    /// A rename under way, and what is asked about it.
    rename: rename::Rename,
    space: Option<Space>,
    counting: Counting,
    cancel: Arc<AtomicBool>,
    hash: HashState,
    hash_cancel: Arc<AtomicBool>,
    /// The checksum row's control (Calculate, Cancel, Copy): one handle, so the keyboard stays
    /// on the row as they replace each other (#795).
    hash_focus: FocusHandle,
    /// Attribute changes on a folder reach what is inside too.
    recursive: bool,
    tx: flume::Sender<Msg>,
    name_error: Option<String>,
    attr_error: Option<String>,
    app_error: Option<String>,
    share_error: Option<String>,
    native_error: Option<String>,
    action_error: Option<String>,
    unblock_error: Option<String>,
    /// The height the window last sized itself to, when and whether the user took over.
    fit_height: f32,
    fit_at: Instant,
    user_sized: bool,
    /// Height of what is drawn, as worked out while drawing.
    estimate: Cell<f32>,
    /// How many columns the cards were last laid out in.
    columns: Cell<u8>,
    /// The title last given to the window (`render`).
    shown_title: String,
    _subscriptions: Vec<Subscription>,
}

impl Drop for Properties {
    fn drop(&mut self) {
        // A folder still being counted, or a checksum under way, stops with the window.
        self.cancel.store(true, Ordering::Relaxed);
        self.hash_cancel.store(true, Ordering::Relaxed);
    }
}

/// `C:\` for `C:\a\b`; `None` for paths without a drive (servers, relative paths).
fn root_of(path: &Path) -> Option<PathBuf> {
    use std::path::Component;
    let mut root = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Prefix(_) | Component::RootDir => root.push(part),
            _ => break,
        }
    }
    (root.parent().is_none() && root.as_os_str().len() >= 2).then_some(root)
}

fn is_drive_root(path: &Path) -> bool {
    path.parent().is_none() && root_of(path).is_some_and(|r| r == path)
}

fn count_usize(n: u64) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

impl Properties {
    pub(crate) fn new(
        services: Services,
        targets: Vec<(PathBuf, bool)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Light or dark, the accent and the material, as the main window has them.
        crate::workspace::apply_theme(window, cx);
        let (tx, rx) = flume::unbounded::<Msg>();
        let name = match targets.as_slice() {
            [(path, _)] => leaf(path),
            _ => String::new(),
        };
        let name_input = cx.new(|cx| {
            // A Tab stop like the window's other controls (#795).
            let mut input = TextInput::new("", cx).key_stop();
            input.set_text(name.clone(), cx);
            input
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let input_focus = name_input.read(cx).focus_handle(cx);
        let user_sized = SettingsStore::global(cx)
            .read(cx)
            .state
            .get()
            .properties_window
            .as_ref()
            .is_some_and(|p| p.height.is_some());
        let mut subscriptions = vec![
            cx.subscribe_in(
                &name_input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Confirm => this.commit_name(window, cx),
                    InputEvent::Cancel => this.revert_name(cx),
                    InputEvent::Changed => {
                        if this.name_error.take().is_some() {
                            cx.notify();
                        }
                    }
                },
            ),
            // Clicking elsewhere applies the name, like pressing Enter.
            cx.on_blur(&input_focus, window, |this, window, cx| {
                this.commit_name(window, cx);
            }),
            cx.observe_window_appearance(window, |_, window, cx| {
                crate::workspace::apply_theme(window, cx);
                window.refresh();
            }),
            cx.observe_window_bounds(window, |this, window, cx| this.bounds_changed(window, cx)),
            // A control that goes away with the keyboard on it (Unblock once done, Stop once the
            // count ends) leaves nothing focused, and then Tab has nowhere to start: the window
            // takes the keyboard back (#795).
            cx.on_focus_lost(window, |this, window, cx| {
                crate::workspace::focus_lost(window);
                window.focus(&this.focus, cx);
            }),
        ];
        // Whether the folder is a favorite (its action's label), and the size units.
        subscriptions.extend(crate::redraw::follow(crate::redraw::Stores::SETTINGS, cx));
        let this = Self {
            services,
            index: crate::global_search::GlobalSearch::local_service(cx),
            table_times: crate::settings::SettingsStore::global(cx)
                .read(cx)
                .settings
                .mft_list
                .clone(),
            focus,
            targets,
            loaded: None,
            name_input,
            name,
            rename: rename::Rename::default(),
            space: None,
            counting: Counting::Running,
            cancel: Arc::new(AtomicBool::new(false)),
            hash: HashState::Idle,
            hash_cancel: Arc::new(AtomicBool::new(false)),
            hash_focus: cx.focus_handle(),
            recursive: false,
            tx,
            name_error: None,
            attr_error: None,
            app_error: None,
            share_error: None,
            native_error: None,
            action_error: None,
            unblock_error: None,
            fit_height: 0.,
            fit_at: Instant::now(),
            user_sized,
            estimate: Cell::new(0.),
            columns: Cell::new(0),
            shown_title: String::new(),
            _subscriptions: subscriptions,
        };
        cx.spawn(async move |this, cx| {
            while let Ok(first) = rx.recv_async().await {
                // Whatever piled up while the window was busy (or the machine was) is handled
                // as one: a count's snapshot makes the ones before it worthless.
                let mut batch = vec![first];
                batch.extend(rx.try_iter());
                for msg in coalesce(batch) {
                    if this.update(cx, |this, cx| this.handle(msg, cx)).is_err() {
                        return;
                    }
                }
            }
        })
        .detach();
        this.start_loading();
        this
    }

    // ───────────────────────────── Reading ─────────────────────────────

    fn start_loading(&self) {
        let services = self.services.clone();
        let index = self.index.clone();
        let table_times = self.table_times.clone();
        let targets = self.targets.clone();
        let tx = self.tx.clone();
        let cancel = Arc::clone(&self.cancel);
        if targets
            .iter()
            .any(|(path, _)| arke_core::archive_path::in_archive(path))
        {
            spawn_thread("properties-load", move || {
                let (loaded, space) = archived::read_archived(&services, &targets);
                // First, so the sizes are there when the window has something to show.
                let _ = tx.send(Msg::Space(space, Counting::Done));
                let _ = tx.send(Msg::Loaded(Box::new(loaded)));
            });
            return;
        }
        // The count needs the rows, the details and the cluster size, nothing else: it starts the
        // moment `read_items` has them, on its own thread, not after the picture, the program and
        // the places (shell calls that can take seconds on a slow drive or a busy virus scanner).
        let (ready_tx, ready_rx) = flume::bounded::<(Vec<Row>, FileDetails, u64)>(1);
        let (count_services, count_tx) = (services.clone(), tx.clone());
        spawn_thread("properties-count", move || {
            let Ok((rows, details, cluster)) = ready_rx.recv() else {
                return;
            };
            let table = table_reader();
            let profiles = service_profiles();
            // Shared by the folders of this window: what one teaches is used for the next.
            let table_times = parking_lot::Mutex::new(table_times);
            let fast = Fast {
                index: index.as_deref(),
                table: table.as_deref(),
                table_times: &table_times,
                profiles: profiles.as_ref(),
                seeks: crate::platform::sys::drive_seeks,
            };
            count_space(
                &count_services,
                &fast,
                &rows,
                details,
                cluster,
                &cancel,
                &count_tx,
            );
        });
        spawn_thread("properties-load", move || {
            let loaded = read_items(&services, &targets, &mut |rows, details, cluster| {
                let _ = ready_tx.send((rows.to_vec(), details, cluster));
            });
            let _ = tx.send(Msg::Loaded(Box::new(loaded)));
        });
    }

    fn handle(&mut self, msg: Msg, cx: &mut Context<Self>) {
        match msg {
            Msg::Loaded(loaded) => {
                self.loaded = Some(*loaded);
            }
            Msg::TableTime(volume, time) => {
                use crate::settings::TableTime;
                TableTime::learn(&mut self.table_times, volume.clone(), time.clone());
                crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
                    store.update(|s| TableTime::learn(&mut s.mft_list, volume, time), cx);
                });
            }
            Msg::Space(space, counting) => {
                // Stopped by the user: what comes in late is dropped.
                if self.counting == Counting::Stopped {
                    return;
                }
                self.space = Some(space);
                self.counting = counting;
            }
            Msg::Attribute { before, result } => match result {
                Ok(()) => self.attr_error = None,
                Err(error) => {
                    // Put the check box back: what is shown is what is on disk.
                    if let Some(loaded) = self.loaded.as_mut() {
                        for (row, old) in loaded.rows.iter_mut().zip(before) {
                            row.entry.attributes = old;
                        }
                    }
                    self.attr_error = Some(t!("props.attr_failed", error = error).into_owned());
                }
            },
            Msg::Renamed { op, end, as_admin } => self.rename_ended(op, end, as_admin, cx),
            Msg::App(result) => match result {
                Ok(app) => {
                    self.app_error = None;
                    if let Some(loaded) = self.loaded.as_mut() {
                        loaded.app = app;
                    }
                }
                Err(error) => self.app_error = Some(error),
            },
            Msg::Native(result) => self.native_error = result.err(),
            Msg::Shared(result) => match result {
                Ok(shared) => {
                    self.share_error = None;
                    if let Some(loaded) = self.loaded.as_mut() {
                        loaded.shared = shared;
                    }
                }
                Err(error) => self.share_error = Some(error),
            },
            Msg::Hash(state) => {
                // Cancelled meanwhile: what arrives late is dropped.
                if matches!(self.hash, HashState::Running(_)) {
                    self.hash = state;
                }
            }
            Msg::Unblocked(result) => match result {
                Ok(()) => {
                    self.unblock_error = None;
                    if let Some(loaded) = self.loaded.as_mut() {
                        loaded.blocked = false;
                    }
                }
                Err(error) => self.unblock_error = Some(error),
            },
            Msg::Action(result) => self.action_error = result.err(),
        }
        cx.notify();
    }

    /// The single item now lives at `to`.
    fn renamed(&mut self, to: PathBuf, new_name: &str) {
        new_name.clone_into(&mut self.name);
        if let Some(target) = self.targets.first_mut() {
            target.0.clone_from(&to);
        }
        if let Some(row) = self.loaded.as_mut().and_then(|l| l.rows.first_mut()) {
            row.path = to;
            row.entry.name = Arc::from(new_name);
            row.entry.sort_key = Arc::from(new_name.to_lowercase());
        }
    }

    #[cfg(test)]
    pub(crate) const fn is_counting_for_test(&self) -> bool {
        matches!(self.counting, Counting::Running)
    }

    #[cfg(test)]
    pub(crate) const fn is_stopped_for_test(&self) -> bool {
        matches!(self.counting, Counting::Stopped)
    }

    #[cfg(test)]
    pub(crate) const fn is_loaded_for_test(&self) -> bool {
        self.loaded.is_some()
    }

    #[cfg(test)]
    pub(crate) fn name_input_for_test(&self) -> Entity<TextInput> {
        self.name_input.clone()
    }

    #[cfg(test)]
    pub(crate) fn cancel_for_test(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    #[cfg(test)]
    pub(crate) const fn columns_for_test(&self) -> u8 {
        self.columns.get()
    }

    #[cfg(test)]
    pub(crate) const fn height_for_test(&self) -> (f32, bool) {
        (self.fit_height, self.user_sized)
    }
}

/// What the "where the space goes" card draws.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SpaceView {
    pub(crate) total: u64,
    pub(crate) categories: Vec<(Category, u64)>,
    /// Name and size of the biggest folders inside, biggest first.
    pub(crate) largest: Vec<(String, u64)>,
}

/// One line of the General or Time card.
struct InfoRow {
    id: &'static str,
    label: String,
    value: String,
    /// Clicking the value shows this in Arke.
    link: Option<PathBuf>,
    /// A "Stop" link follows while it is still being counted.
    stoppable: bool,
    /// Belongs in the Time card.
    time: bool,
}

impl InfoRow {
    fn plain(id: &'static str, label: impl std::fmt::Display, value: String) -> Self {
        Self {
            id,
            label: label.to_string(),
            value,
            link: None,
            stoppable: false,
            time: false,
        }
    }

    fn time(id: &'static str, label: impl std::fmt::Display, value: String) -> Self {
        Self {
            time: true,
            ..Self::plain(id, label, value)
        }
    }

    fn link(
        id: &'static str,
        label: impl std::fmt::Display,
        value: String,
        link: Option<PathBuf>,
    ) -> Self {
        Self {
            link,
            ..Self::plain(id, label, value)
        }
    }
}
