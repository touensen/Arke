// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Quick Look's video player (#37). A video Quick Look shows is played in a video host
//! (`video_host.rs`, through [`crate::shell::Shell::open_video`]); its frames come back as a ring
//! of shared textures GPUI draws as a surface, letterboxed in black.
//!
//! - It starts playing, with sound, when Quick Look shows the video; moving to another item or
//!   closing Quick Look closes it in the host. Nothing of this runs while no video is shown.
//! - Until the first frame arrives, and for good when the video can't be played here (no codec,
//!   another graphics adapter, the host crashed or stopped making progress), the stage shows what
//!   it showed before: the poster frame and the details. A failure adds a short note and Open.
//! - The UI thread never waits for the host: commands are queued, and reports arrive on a task
//!   that takes everything that came meanwhile at once. A new frame only stores which texture to
//!   draw and asks the window to present again (`Window::request_present`): the pane doesn't
//!   render for it. The pane renders when something it shows changes: the video opens, plays or
//!   pauses, or the time in the visible controls moves by [`POSITION_STEP`].
//! - The controls lie over the bottom of the picture on a soft scrim and hide [`HIDE_AFTER`]
//!   without activity while it plays (fading out, unless animations are off); the pointer moving
//!   over the picture, a key, pausing, or holding the seek bar brings them back. In fullscreen
//!   the pointer hides with them.
//! - Keys: K plays and pauses (Space keeps closing Quick Look), Left and Right seek by
//!   [`SEEK_STEP`] seconds, F (or a double click on the picture) switches fullscreen, Esc leaves
//!   fullscreen before it closes Quick Look.
//! - Fullscreen is the window's own (`Window::toggle_fullscreen`, which puts the window's
//!   placement back when it ends), with the picture over all of it. It ends with Quick Look, with
//!   the item, or with the video.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use arke_core::Entry;
use arke_core::filetype::{FileKind, known_kind};
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, DispatchPhase, Div, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, SharedString, Stateful, WeakEntity, Window, canvas, div,
    linear_color_stop, linear_gradient, point, prelude::*, px, size, svg,
};
use rust_i18n::t;

use super::Preview;
use super::pane::PreviewPane;
use super::quick_look::{floating, open_button};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::settings::SettingsStore;
use crate::theme;
use crate::video_host::{Command, PlayState, Report, VideoSession};

/// Left and Right seek by this many seconds.
pub(crate) const SEEK_STEP: f64 = 5.;
/// The controls hide after this long without activity while the video plays.
const HIDE_AFTER: Duration = Duration::from_secs(2);
/// A changed volume goes to the settings once it has stayed put for this long.
const SOUND_SAVE_AFTER: Duration = Duration::from_millis(300);
/// A playing video that makes no progress for this long (no frame, no position) is given up: its
/// host is ended and the poster frame comes back. Longer than any seek or buffering on local files.
const STALL: Duration = Duration::from_secs(5);
/// How often a playing video's progress is checked.
const WATCH_EVERY: Duration = Duration::from_secs(1);
/// While the controls show, the pane renders again when the position moved this far (the time and
/// the seek bar); frames alone never render it.
const POSITION_STEP: f64 = 0.25;

/// The id of the next ring of textures (a video that changes size gets a new ring).
static NEXT_RING: AtomicU64 = AtomicU64::new(1);

/// The video Quick Look plays (or tried to), with its session in the host.
pub(super) struct VideoView {
    pub(super) path: PathBuf,
    /// `None` once it failed (the host was told to close it).
    session: Option<VideoSession>,
    status: Status,
    /// Takes the session's reports to the UI thread; dropped with the view.
    _reports: Option<gpui::Task<()>>,
    /// Gives up on a video that stops making progress; dropped with the view.
    _watchdog: Option<gpui::Task<()>>,
    controls: Controls,
    seek: Rc<Track>,
    volume: Rc<Track>,
    /// The pointer is over the sound button: its volume slider shows.
    sound_hover: bool,
}

/// Whether the controls show, and what keeps them up.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags of one overlay: shown, fading, hovered, a hide pending"
)]
struct Controls {
    shown: bool,
    /// Hidden but still fading out (drawn inert).
    fading: bool,
    /// The last activity (executor time): pointer moves, keys, clicks.
    active_at: Instant,
    /// The pointer is over the controls themselves.
    hovered: bool,
    /// The task that hides them once they've been left alone long enough, and whether it still
    /// runs.
    hide: Option<gpui::Task<()>>,
    hide_pending: bool,
}

/// A thin bar the pointer drags: where it was drawn, whether it is held, and where the pointer
/// is over it (0 to 1).
#[derive(Default)]
struct Track {
    bounds: Cell<Bounds<Pixels>>,
    dragging: Cell<bool>,
    hover: Cell<Option<f32>>,
}

enum Status {
    /// Videos can't be played here at all: Quick Look shows what it showed before, with no note.
    Unavailable,
    /// The host is opening it; the poster frame shows meanwhile.
    Opening,
    Ready(Playback),
    /// It can't be played here: the poster frame and a note.
    Failed,
}

struct Playback {
    texture: crate::platform::SharedTexture,
    /// The ring the picture moved to after a size change, drawn from its first frame on.
    next_ring: Option<crate::platform::SharedTexture>,
    /// A frame has arrived; until then the poster frame stays.
    shown: bool,
    position: f64,
    /// The position the pane last rendered with.
    drawn_position: f64,
    duration: Option<f64>,
    has_audio: bool,
    /// An audio file: no picture, no textures, no frames; the stage shows its icon and the bar
    /// always shows.
    audio_only: bool,
    state: PlayState,
    /// The last frame or move of the position (executor time).
    progress_at: Instant,
}

/// Fullscreen for the video Quick Look plays: asked for, carried out, and whether the window was
/// made fullscreen for it (a window already fullscreen stays so after).
#[derive(Default)]
pub(super) struct FullScreen {
    wanted: bool,
    active: bool,
    toggled_window: bool,
}

/// What the player shows, for tests.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VideoShown {
    Unavailable,
    Opening,
    /// Ready, before its first frame.
    Waiting,
    Playing,
    Paused,
    Ended,
    Failed,
}

/// The volume and mute of the video shown: what the last one was left at, kept in the settings
/// (#1482), so the next one starts with them in any window, also after a restart.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Sound {
    pub(super) volume: f64,
    pub(super) muted: bool,
}

impl Sound {
    /// What the settings hold.
    fn saved(cx: &mut App) -> Self {
        let settings = &SettingsStore::global(cx).read(cx).settings;
        Self {
            volume: f64::from(settings.video_volume.min(100)) / 100.,
            muted: settings.video_muted,
        }
    }
}

impl Default for Sound {
    fn default() -> Self {
        Self {
            volume: 1.,
            muted: false,
        }
    }
}

/// Whether Quick Look plays this item, if it has it on the disk: a video or audio file with
/// content (an online-only file isn't downloaded by looking at it).
fn plays(path: &Path, entry: &Entry) -> bool {
    // A `.ts` recording once its preview has read it (D703).
    matches!(known_kind(path, entry), FileKind::Video | FileKind::Audio)
        && !entry.is_dir_like()
        && !entry.is_cloud_placeholder()
        && entry.size > 0
}

/// `seconds` as the time Quick Look's details show lengths in.
fn clock(seconds: f64) -> String {
    arke_core::media_info::format_duration((seconds.max(0.) * 1000.) as u64)
}

/// A new ring of textures from a host's handles; its first frame is texture 0. On Linux the one
/// handle is the ring's shared memory, mapped here.
fn ring(handles: Vec<u64>, width: u32, height: u32) -> crate::platform::SharedTexture {
    let id = NEXT_RING.fetch_add(1, Ordering::Relaxed);
    let handles: Arc<[u64]> = Arc::from(handles);
    let current = Arc::new(AtomicUsize::new(0));
    #[cfg(target_os = "linux")]
    return crate::platform::SharedTexture::new(id, handles, current, width, height);
    #[cfg(not(target_os = "linux"))]
    crate::platform::SharedTexture {
        id,
        handles,
        current,
        width,
        height,
    }
}

/// The frame `texture` holds, as GPUI draws it, over the whole stage.
fn picture(texture: &crate::platform::SharedTexture) -> AnyElement {
    #[cfg(windows)]
    return gpui::surface(texture.clone())
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element();
    #[cfg(target_os = "linux")]
    if let Some(frames) = texture.frames() {
        return gpui::surface(frames)
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .into_any_element();
    }
    // Nothing to draw: the ring couldn't be mapped (Linux), or no system draws one (elsewhere).
    #[cfg(not(windows))]
    {
        let _ = texture;
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .into_any_element()
    }
}

impl PreviewPane {
    /// Called on every render: starts the video Quick Look shows, or closes the one it no longer
    /// shows, and makes the window's fullscreen follow the player's. Compares two paths when
    /// nothing changed.
    pub(in crate::explorer) fn sync_video(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self
            .preview
            .as_ref()
            .filter(|_| self.props.look_open)
            .filter(|p| plays(&p.path, &p.entry) && self.on_disk(&p.path).is_some())
            .map(|p| p.path.as_path());
        let current = self.previewer.video.as_ref().map(|v| v.path.as_path());
        if wanted != current {
            let wanted = wanted.map(Path::to_path_buf);
            // Closes the one before, in the host too; fullscreen ends with it.
            self.previewer.video = None;
            self.previewer.full.wanted = false;
            if let Some(path) = wanted {
                self.start_video(path, window, cx);
            }
        }
        self.sync_fullscreen(window);
    }

    /// The window goes fullscreen while the player is asked to be, and comes back (as it was)
    /// once it isn't, or once there's no video to show.
    fn sync_fullscreen(&mut self, window: &mut Window) {
        let ready = self.props.look_open && self.video_ready();
        let full = &mut self.previewer.full;
        if full.wanted && ready {
            if !full.active {
                full.active = true;
                full.toggled_window = !window.is_fullscreen();
                if full.toggled_window {
                    window.toggle_fullscreen();
                }
            }
        } else if full.active {
            // Toggled back even when the switch in isn't done yet: both run in order.
            if full.toggled_window {
                window.toggle_fullscreen();
            }
            *full = FullScreen::default();
        } else {
            full.wanted = false;
        }
    }

    fn start_video(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let scale = self.props.screen.1;
        let device = |v: Pixels| (f32::from(v) * scale).ceil().max(1.) as u32;
        // Fullscreen is the screen's size: frames are made for the larger of the two.
        let screen = window
            .display(cx)
            .map_or_else(Default::default, |d| d.bounds().size);
        let max = (
            device(theme::ql_max_w().max(screen.width)),
            device(theme::ql_max_h().max(screen.height)),
        );
        let now = cx.background_executor().now();
        let view = |status, session, reports, watchdog| VideoView {
            path: path.clone(),
            session,
            status,
            _reports: reports,
            _watchdog: watchdog,
            controls: Controls {
                shown: true,
                fading: false,
                active_at: now,
                hovered: false,
                hide: None,
                hide_pending: false,
            },
            seek: Rc::default(),
            volume: Rc::default(),
            sound_hover: false,
        };
        let file = self.on_disk(&path).unwrap_or(&path);
        let Some(session) = self.services.shell.open_video(file, max) else {
            self.previewer.video = Some(view(Status::Unavailable, None, None, None));
            return;
        };
        // File Explorer's and Photos' way: it plays at once, with sound.
        if self.previewer.sound_save.is_none() {
            self.previewer.sound = Sound::saved(cx);
        }
        let sound = self.previewer.sound;
        if sound.volume < 1. {
            session.send(Command::Volume {
                level: sound.volume,
            });
        }
        if sound.muted {
            session.send(Command::Mute { muted: true });
        }
        session.send(Command::Play);
        let (id, reports) = (session.id, session.reports.clone());
        let reports = cx.spawn_in(window, async move |this, cx| {
            while let Ok(first) = reports.recv_async().await {
                let mut batch = vec![first];
                batch.extend(reports.try_iter());
                let taken = this.update_in(cx, |this, window, cx| {
                    if this.video_reports(id, batch, cx) {
                        window.request_present();
                    }
                });
                if taken.is_err() {
                    break;
                }
            }
        });
        let watchdog = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(WATCH_EVERY).await;
                let watching = this.update(cx, |this, cx| this.video_watch(id, cx));
                if !matches!(watching, Ok(true)) {
                    break;
                }
            }
        });
        self.previewer.video = Some(view(
            Status::Opening,
            Some(session),
            Some(reports),
            Some(watchdog),
        ));
        self.video_activity(cx);
    }

    /// Reports from session `id`, in order. Renders the pane only for what it shows; returns
    /// whether a new frame needs only a present.
    #[expect(
        clippy::too_many_lines,
        reason = "each report in one match, so the order they act in reads top to bottom"
    )]
    fn video_reports(&mut self, id: u64, reports: Vec<Report>, cx: &mut Context<Self>) -> bool {
        let now = cx.background_executor().now();
        let Some(view) = self
            .previewer
            .video
            .as_mut()
            .filter(|v| v.session.as_ref().is_some_and(|s| s.id == id))
        else {
            return false;
        };
        let visible = view.controls.shown;
        let (mut notify, mut present, mut failed, mut unavailable) = (false, false, false, false);
        for report in reports {
            match (report, &mut view.status) {
                (
                    Report::Opened {
                        width,
                        height,
                        duration,
                        has_audio,
                        handles,
                        ..
                    },
                    status @ Status::Opening,
                ) => {
                    if let Some(session) = &view.session {
                        session.keep_handles(&handles);
                    }
                    // The host's answer for a file with sound and no picture: no size.
                    let audio_only = width == 0 && height == 0 && has_audio;
                    *status = Status::Ready(Playback {
                        texture: ring(handles, width, height),
                        next_ring: None,
                        // No first frame to wait for.
                        shown: audio_only,
                        position: 0.,
                        drawn_position: 0.,
                        duration,
                        has_audio,
                        audio_only,
                        // Asked to play as it opened.
                        state: PlayState::Playing,
                        progress_at: now,
                    });
                    notify = true;
                }
                (Report::Opened { handles, .. }, _)
                | (
                    Report::Resized { handles, .. },
                    Status::Opening | Status::Unavailable | Status::Failed,
                ) => {
                    // Not expected; its handles are closed with the session all the same.
                    if let Some(session) = &view.session {
                        session.keep_handles(&handles);
                    }
                }
                (
                    Report::Resized {
                        width,
                        height,
                        handles,
                        ..
                    },
                    Status::Ready(play),
                ) => {
                    if let Some(session) = &view.session {
                        session.keep_handles(&handles);
                    }
                    // A size change before the last one was drawn: that ring is done with.
                    if let (Some(skipped), Some(session)) = (play.next_ring.take(), &view.session) {
                        session.release_handles(&skipped.handles);
                    }
                    play.next_ring = Some(ring(handles, width, height));
                }
                (
                    Report::Frame {
                        index, position, ..
                    },
                    Status::Ready(play),
                ) => {
                    if let Some(next) = play.next_ring.take() {
                        let old = std::mem::replace(&mut play.texture, next);
                        if let Some(session) = &view.session {
                            session.release_handles(&old.handles);
                        }
                        notify = true;
                    }
                    play.texture.current.store(index, Ordering::Release);
                    play.progress_at = now;
                    play.position = position;
                    if play.shown {
                        present = true;
                    } else {
                        play.shown = true;
                        notify = true;
                    }
                }
                (Report::Position { position, .. }, Status::Ready(play)) => {
                    if (position - play.position).abs() > 1e-3 {
                        play.progress_at = now;
                    }
                    play.position = position;
                }
                (Report::State { state, .. }, Status::Ready(play)) => {
                    if state == PlayState::Ended {
                        play.position = play.duration.unwrap_or(play.position);
                    }
                    if state == PlayState::Playing && play.state != PlayState::Playing {
                        play.progress_at = now;
                    }
                    notify |= play.state != state;
                    play.state = state;
                }
                // Already logged by the session's thread (`video_host.rs`).
                (Report::Error { .. }, _) => {
                    failed = true;
                    break;
                }
                // Nothing plays here (no GStreamer): shown as without a player, with no note.
                (Report::Unavailable { .. }, _) => {
                    unavailable = true;
                    break;
                }
                _ => {}
            }
        }
        if unavailable {
            view.status = Status::Unavailable;
            view.session = None;
            notify = true;
        }
        if let Status::Ready(play) = &mut view.status
            && visible
            && (play.position - play.drawn_position).abs() >= POSITION_STEP
        {
            notify = true;
        }
        if failed {
            view.status = Status::Failed;
            // Closes it in the host (if it still runs) and its textures here. The reports end
            // with it.
            view.session = None;
            notify = true;
        }
        let paused =
            matches!(&view.status, Status::Ready(play) if play.state != PlayState::Playing);
        if paused && !view.controls.shown {
            view.controls.shown = true;
            view.controls.fading = false;
            notify = true;
        }
        if notify {
            if let Status::Ready(play) = &mut view.status {
                play.drawn_position = play.position;
            }
            cx.notify();
        }
        present && !notify
    }

    /// The watchdog's check of session `id`: a playing video that made no progress for
    /// [`STALL`] is given up like a crash. Returns whether to keep watching.
    fn video_watch(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let now = cx.background_executor().now();
        let Some(view) = self
            .previewer
            .video
            .as_mut()
            .filter(|v| v.session.as_ref().is_some_and(|s| s.id == id))
        else {
            return false;
        };
        let Status::Ready(play) = &view.status else {
            return true;
        };
        if play.state != PlayState::Playing
            || now.saturating_duration_since(play.progress_at) < STALL
        {
            return true;
        }
        log::info!(
            "video {}: no progress for {} s while playing, ending its host",
            view.path.display(),
            STALL.as_secs()
        );
        if let Some(session) = view.session.take() {
            session.abandon();
        }
        view.status = Status::Failed;
        cx.notify();
        false
    }

    /// The ready video Quick Look plays, if any.
    fn video_ready(&self) -> bool {
        self.previewer
            .video
            .as_ref()
            .is_some_and(|v| matches!(v.status, Status::Ready(_)))
    }

    /// The video Quick Look plays, when it is ready.
    fn playing_video(&mut self) -> Option<(&VideoSession, &mut Playback)> {
        if !self.props.look_open {
            return None;
        }
        let view = self.previewer.video.as_mut()?;
        let Status::Ready(play) = &mut view.status else {
            return None;
        };
        Some((view.session.as_ref()?, play))
    }

    /// The pointer moved over the picture, a key or a click went to the player: the controls
    /// show, and hide again after [`HIDE_AFTER`] of quiet while it plays.
    fn video_activity(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let Some(view) = self.previewer.video.as_mut() else {
            return;
        };
        view.controls.active_at = now;
        if !view.controls.shown || view.controls.fading {
            view.controls.shown = true;
            view.controls.fading = false;
            cx.notify();
        }
        if !view.controls.hide_pending {
            view.controls.hide_pending = true;
            view.controls.hide = Some(cx.spawn(async move |this, cx| {
                let mut wait = HIDE_AFTER;
                loop {
                    cx.background_executor().timer(wait).await;
                    match this.update(cx, Self::video_maybe_hide) {
                        Ok(Some(left)) => wait = left,
                        _ => break,
                    }
                }
            }));
        }
    }

    /// The hide timer went off: hides the controls if they've been left alone long enough, else
    /// says how much longer to wait (`None`: done).
    fn video_maybe_hide(&mut self, cx: &mut Context<Self>) -> Option<Duration> {
        let now = cx.background_executor().now();
        let full = self.previewer.full.active;
        let view = self.previewer.video.as_mut()?;
        let playing = matches!(&view.status, Status::Ready(p) if p.state == PlayState::Playing);
        let held = view.controls.hovered
            || view.seek.dragging.get()
            || view.volume.dragging.get()
            || view.sound_hover;
        let quiet = now.saturating_duration_since(view.controls.active_at);
        // The bar of an audio file is all there is to see: it stays.
        if matches!(&view.status, Status::Ready(p) if p.audio_only) {
            view.controls.hide_pending = false;
            return None;
        }
        if !view.controls.shown {
            view.controls.hide_pending = false;
            return None;
        }
        if !playing || held || quiet < HIDE_AFTER {
            // Paused or held: look again later (activity restarts the count).
            return Some(
                HIDE_AFTER
                    .saturating_sub(quiet)
                    .max(Duration::from_millis(250)),
            );
        }
        view.controls.shown = false;
        view.controls.hide_pending = false;
        if full {
            cx.hide_cursor_until_mouse_moves();
        }
        if crate::motion::enabled() {
            view.controls.fading = true;
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(crate::motion::EXIT).await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(view) = this.previewer.video.as_mut()
                        && !view.controls.shown
                        && view.controls.fading
                    {
                        view.controls.fading = false;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
        None
    }

    /// K, the play button and a click on the picture: plays or pauses (from the start again
    /// after the end). Returns whether there was a video to do it to.
    pub(in crate::explorer) fn video_toggle_play(&mut self, cx: &mut Context<Self>) -> bool {
        let now = cx.background_executor().now();
        let Some((session, play)) = self.playing_video() else {
            return false;
        };
        if play.state == PlayState::Playing {
            session.send(Command::Pause);
            play.state = PlayState::Paused;
        } else {
            session.send(Command::Play);
            play.state = PlayState::Playing;
            play.progress_at = now;
        }
        self.video_activity(cx);
        cx.notify();
        true
    }

    /// Left and Right: back or forward by `seconds`. Returns whether there was a video to seek.
    pub(in crate::explorer) fn video_seek_by(
        &mut self,
        seconds: f64,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((_, play)) = self.playing_video() else {
            return false;
        };
        let to = play.position + seconds;
        self.video_seek_to(to, cx);
        self.video_activity(cx);
        true
    }

    /// Goes to `seconds` from the start, within the video.
    fn video_seek_to(&mut self, seconds: f64, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let Some((session, play)) = self.playing_video() else {
            return;
        };
        let to = match play.duration {
            Some(duration) => seconds.clamp(0., duration),
            None => seconds.max(0.),
        };
        session.send(Command::Seek { seconds: to });
        play.position = to;
        play.drawn_position = to;
        play.progress_at = now;
        if play.state == PlayState::Ended {
            play.state = PlayState::Paused;
        }
        cx.notify();
    }

    /// F, the fullscreen button and a double click on the picture: in or out of fullscreen.
    /// Returns whether there was a video to do it to.
    pub(in crate::explorer) fn video_toggle_fullscreen(&mut self, cx: &mut Context<Self>) -> bool {
        // No picture to enlarge in an audio file.
        if !self.props.look_open
            || !self.video_ready()
            || self
                .playing_video()
                .is_some_and(|(_, play)| play.audio_only)
        {
            return false;
        }
        let full = &mut self.previewer.full;
        full.wanted = !(full.wanted || full.active);
        self.video_activity(cx);
        cx.notify();
        true
    }

    /// Esc: out of fullscreen, if the player is in it. Returns whether it was.
    pub(in crate::explorer) fn video_leave_fullscreen(&mut self, cx: &mut Context<Self>) -> bool {
        let full = &mut self.previewer.full;
        if !(full.wanted || full.active) {
            return false;
        }
        full.wanted = false;
        cx.notify();
        true
    }

    /// Whether the player fills the window.
    pub(super) fn video_fullscreen(&self) -> bool {
        self.previewer.full.wanted && self.props.look_open && self.video_ready()
    }

    /// The volume slider: `level` 0 to 1; moving it up unmutes.
    fn video_set_volume(&mut self, level: f64, cx: &mut Context<Self>) {
        let level = level.clamp(0., 1.);
        let unmute = self.previewer.sound.muted && level > 0.;
        let Some((session, _)) = self.playing_video() else {
            return;
        };
        session.send(Command::Volume { level });
        if unmute {
            session.send(Command::Mute { muted: false });
        }
        self.previewer.sound.volume = level;
        if unmute {
            self.previewer.sound.muted = false;
        }
        self.save_sound(cx);
        cx.notify();
    }

    /// Keeps the sound in the settings, once it has stayed put for [`SOUND_SAVE_AFTER`]: every
    /// window takes in a settings change, too much for each step of the slider.
    fn save_sound(&mut self, cx: &mut Context<Self>) {
        self.previewer.sound_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SOUND_SAVE_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                this.previewer.sound_save = None;
                let sound = this.previewer.sound;
                SettingsStore::global(cx).update(cx, |store, cx| {
                    store.update(
                        |st| {
                            st.video_volume = (sound.volume * 100.).round() as u8;
                            st.video_muted = sound.muted;
                        },
                        cx,
                    );
                });
            });
        }));
    }

    fn video_toggle_mute(&mut self, cx: &mut Context<Self>) {
        let muted = !self.previewer.sound.muted;
        let Some((session, _)) = self.playing_video() else {
            return;
        };
        session.send(Command::Mute { muted });
        self.previewer.sound.muted = muted;
        self.save_sound(cx);
        cx.notify();
    }

    /// The ready video of `preview`, if Quick Look plays it.
    fn ready_video(&self, preview: &Preview) -> Option<(&VideoView, &Playback)> {
        let view = self
            .previewer
            .video
            .as_ref()
            .filter(|v| v.path == preview.path)?;
        match &view.status {
            Status::Ready(play) => Some((view, play)),
            _ => None,
        }
    }

    /// Whether Quick Look shows the player for `preview` (its keys in the bottom bar, its black
    /// stage, its time instead of the details' length).
    pub(super) fn video_keys_shown(&self, preview: &Preview) -> bool {
        self.ready_video(preview).is_some()
    }

    /// Whether the item Quick Look plays is an audio file (no picture, no fullscreen).
    pub(super) fn audio_shown(&self, preview: &Preview) -> bool {
        self.ready_video(preview)
            .is_some_and(|(_, play)| play.audio_only)
    }

    /// The stage while the video plays: its frame, letterboxed in black, and the controls over
    /// its bottom. `None` before the first frame and when it isn't played, so the poster frame
    /// shows.
    pub(super) fn video_player(
        &self,
        preview: &Preview,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (view, play) = self.ready_video(preview)?;
        if !play.shown {
            return None;
        }
        // An audio file has no picture: its kind's icon, large, in the middle of the stage.
        let picture = if play.audio_only {
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(super::pane::preview_icon(preview, theme::icon_hero()))
                .into_any_element()
        } else {
            picture(&play.texture)
        };
        let controls = (view.controls.shown || view.controls.fading)
            .then(|| self.video_controls(view, play, cx))
            .map(|bar| {
                if view.controls.shown {
                    bar.into_any_element()
                } else {
                    crate::motion::leave(bar, "ql-video-controls-leave", 0., 0.)
                }
            });
        Some(
            div()
                .id("ql-video")
                .debug_selector(|| "ql-video".into())
                .relative()
                .size_full()
                .overflow_hidden()
                .bg(theme::video_stage())
                .child(picture)
                .on_mouse_move(cx.listener(|this, _: &MouseMoveEvent, _, cx| {
                    this.video_activity(cx);
                }))
                // A click plays or pauses; a double click switches fullscreen (and puts the
                // first click's pause back).
                .on_click(cx.listener(|this, e: &ClickEvent, _, cx| {
                    this.video_toggle_play(cx);
                    if e.click_count() == 2 {
                        this.video_toggle_fullscreen(cx);
                    }
                }))
                .children(controls)
                .into_any_element(),
        )
    }

    /// The controls over the bottom of the picture: the seek bar, then play or pause, the time,
    /// the sound and fullscreen, light on a scrim that fades up into the picture.
    fn video_controls(
        &self,
        view: &VideoView,
        play: &Playback,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let playing = play.state == PlayState::Playing;
        let (icon, tip) = if playing {
            (Icon::Pause, t!("preview.video_pause"))
        } else {
            (Icon::PlayBadge, t!("preview.video_play"))
        };
        let duration = play.duration.filter(|d| *d > 0.);
        let this = cx.entity().downgrade();
        let seek_row = video_seek_row(view, play, this.clone());
        let time = match duration {
            Some(duration) => format!("{} / {}", clock(play.position), clock(duration)),
            None => clock(play.position),
        };
        let full = self.previewer.full.wanted;
        let (full_icon, full_tip) = if full {
            (Icon::FullscreenExit, t!("preview.video_exit_fullscreen"))
        } else {
            (Icon::Fullscreen, t!("preview.video_fullscreen"))
        };
        let buttons = div()
            .flex()
            .items_center()
            .gap(theme::s_4())
            .child(player_button(
                "ql-video-play",
                icon,
                format!("{tip} (K)"),
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.video_toggle_play(cx);
                }),
            ))
            .child(
                div()
                    .debug_selector(|| "ql-video-time".into())
                    .ml(theme::s_4())
                    .text_color(theme::video_ink_muted())
                    .child(time),
            )
            .child(div().flex_1())
            .children(play.has_audio.then(|| self.video_sound(view, this, cx)))
            .children((!play.audio_only).then(|| {
                player_button(
                    "ql-video-fullscreen",
                    full_icon,
                    format!("{full_tip} (F)"),
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.video_toggle_fullscreen(cx);
                    }),
                )
            }));
        div()
            .id("ql-video-controls")
            .debug_selector(|| "ql-video-controls".into())
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .occlude()
            .pt(theme::s_32())
            .px(theme::s_16())
            .pb(theme::s_8())
            .flex()
            .flex_col()
            .gap(theme::s_2())
            .bg(linear_gradient(
                180.,
                linear_color_stop(theme::video_scrim_clear(), 0.),
                linear_color_stop(theme::video_scrim(), 1.),
            ))
            .text_size(theme::fs_12())
            .text_color(theme::video_ink())
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if let Some(view) = this.previewer.video.as_mut() {
                    view.controls.hovered = *hovered;
                }
                this.video_activity(cx);
            }))
            // Clicks on the bar are its own: they don't play or pause the picture under it.
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(seek_row)
            .child(buttons)
    }

    /// The sound button (mute on click) and, while the pointer is on it, its volume slider.
    fn video_sound(
        &self,
        view: &VideoView,
        this: WeakEntity<Self>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sound = self.previewer.sound;
        let (icon, tip) = if sound.muted {
            (Icon::VolumeMuted, t!("preview.video_unmute"))
        } else {
            (Icon::Volume, t!("preview.video_mute"))
        };
        let level = if sound.muted { 0. } else { sound.volume as f32 };
        let slider = (view.sound_hover || view.volume.dragging.get()).then(|| {
            div()
                .debug_selector(|| "ql-video-volume".into())
                .w(theme::scaled_px(72.))
                .h(theme::scaled_px(16.))
                .mr(theme::s_4())
                .relative()
                .child(track(&view.volume, level, this, |this, fraction, cx| {
                    this.video_set_volume(f64::from(fraction), cx);
                }))
        });
        div()
            .id("ql-video-sound")
            .flex()
            .items_center()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if let Some(view) = this.previewer.video.as_mut()
                    && view.sound_hover != *hovered
                {
                    view.sound_hover = *hovered;
                    cx.notify();
                }
            }))
            .child(player_button(
                "ql-video-mute",
                icon,
                tip.into_owned(),
                cx.listener(|this, _: &ClickEvent, _, cx| this.video_toggle_mute(cx)),
            ))
            .children(slider)
            .into_any_element()
    }

    /// The note over the poster frame of a video that can't be played here, with Open.
    pub(super) fn video_note(
        &self,
        preview: &Preview,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let view = self
            .previewer
            .video
            .as_ref()
            .filter(|v| v.path == preview.path)?;
        if !matches!(view.status, Status::Failed) {
            return None;
        }
        Some(floating(
            div()
                .id("ql-video-note")
                .debug_selector(|| "ql-video-note".into())
                .child(
                    div()
                        .pl(theme::s_12())
                        .pr(theme::s_8())
                        .child(t!("preview.video_cant_play").into_owned()),
                )
                .child(open_button(
                    "ql-video-open",
                    false,
                    cx.listener(|this, _: &ClickEvent, _, cx| this.look_open(cx)),
                )),
            false,
        ))
    }

    /// Tests: what the player shows (`None`: no video).
    #[cfg(test)]
    pub(crate) fn video_shown_for_test(&self) -> Option<VideoShown> {
        let view = self.previewer.video.as_ref()?;
        Some(match &view.status {
            Status::Unavailable => VideoShown::Unavailable,
            Status::Opening => VideoShown::Opening,
            Status::Ready(play) if !play.shown => VideoShown::Waiting,
            Status::Ready(play) => match play.state {
                PlayState::Playing => VideoShown::Playing,
                PlayState::Paused => VideoShown::Paused,
                PlayState::Ended => VideoShown::Ended,
            },
            Status::Failed => VideoShown::Failed,
        })
    }

    /// Tests: the position the player shows, in seconds.
    #[cfg(test)]
    pub(crate) fn video_position_for_test(&self) -> Option<f64> {
        match &self.previewer.video.as_ref()?.status {
            Status::Ready(play) => Some(play.position),
            _ => None,
        }
    }

    /// Tests: which texture of the ring the next present draws.
    #[cfg(test)]
    pub(crate) fn video_frame_for_test(&self) -> Option<usize> {
        match &self.previewer.video.as_ref()?.status {
            Status::Ready(play) => Some(play.texture.current_index()),
            _ => None,
        }
    }

    /// Tests: whether the controls show (not fading out).
    #[cfg(test)]
    pub(crate) fn video_controls_shown_for_test(&self) -> bool {
        self.previewer
            .video
            .as_ref()
            .is_some_and(|v| v.controls.shown)
    }
}

/// The seek bar over the player's buttons, with the time under the pointer above it while the
/// pointer is on it or drags it.
fn video_seek_row(view: &VideoView, play: &Playback, this: WeakEntity<PreviewPane>) -> Div {
    let duration = play.duration.filter(|d| *d > 0.);
    let fraction = duration.map_or(0., |d| (play.position / d) as f32);
    let seek = track(&view.seek, fraction, this, |this, fraction, cx| {
        let duration = this
            .playing_video()
            .and_then(|(_, play)| play.duration)
            .unwrap_or(0.);
        this.video_seek_to(f64::from(fraction) * duration, cx);
    });
    let tip_at = (view.seek.dragging.get() || view.seek.hover.get().is_some())
        .then(|| view.seek.hover.get().unwrap_or(fraction))
        .zip(duration);
    div()
        .relative()
        .h(theme::scaled_px(16.))
        .w_full()
        .child(seek)
        .children(tip_at.map(|(at, duration)| {
            let width = view.seek.bounds.get().size.width;
            let label_w = theme::scaled_px(56.);
            let x = (width * at - label_w / 2.)
                .max(px(0.))
                .min((width - label_w).max(px(0.)));
            div()
                .absolute()
                .bottom(theme::scaled_px(20.))
                .left(x)
                .w(label_w)
                .py(theme::s_2())
                .flex()
                .justify_center()
                .rounded(theme::r_4())
                .bg(theme::video_tip())
                .text_color(theme::video_ink())
                .child(clock(f64::from(at) * duration))
        }))
}

/// A button of the player: a light icon in a square that gets a light wash under the pointer.
fn player_button(
    id: &'static str,
    icon: Icon,
    tip: String,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let tip = SharedString::from(tip);
    div()
        .id(id)
        .debug_selector(|| id.to_owned())
        .a11y_button(tip.clone())
        .size(theme::h_ctl())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(theme::r_8())
        .cursor_pointer()
        .hover(|s| s.bg(theme::video_wash()))
        .tooltip(crate::workspace::tooltip(tip))
        .on_click(move |e, window, cx| {
            on_click(e, window, cx);
            cx.stop_propagation();
        })
        .child(
            svg()
                .path(icon.path())
                .size(theme::icon())
                .text_color(theme::video_ink()),
        )
}

/// What dragging a [`track`] does with the position under the pointer (0 to 1).
type Slide = fn(&mut PreviewPane, f32, &mut Context<PreviewPane>);

/// A thin light bar at `fraction` (0 to 1): a translucent track, the part up to the position in
/// full ink. Under the pointer it thickens and shows a knob; pressing anywhere jumps there, and
/// dragging follows. Fills its parent; `state` keeps where it was drawn and the pointer's place.
fn track(
    state: &Rc<Track>,
    fraction: f32,
    this: WeakEntity<PreviewPane>,
    slide: Slide,
) -> impl IntoElement {
    let fraction = if fraction.is_finite() {
        fraction.clamp(0., 1.)
    } else {
        0.
    };
    let state = Rc::clone(state);
    canvas(
        |bounds, _, _| bounds,
        move |_, bounds: Bounds<Pixels>, window, _| {
            state.bounds.set(bounds);
            let active = state.dragging.get() || state.hover.get().is_some();
            let thick = theme::scaled_px(if active { 5. } else { 3. });
            let mid = bounds.origin.y + bounds.size.height / 2.;
            let line = Bounds::new(
                point(bounds.origin.x, mid - thick / 2.),
                size(bounds.size.width, thick),
            );
            window.paint_quad(gpui::fill(line, theme::video_track()).corner_radii(thick / 2.));
            let done = Bounds::new(line.origin, size(bounds.size.width * fraction, thick));
            window.paint_quad(gpui::fill(done, theme::video_ink()).corner_radii(thick / 2.));
            if active {
                let knob = theme::scaled_px(11.);
                let x = bounds.origin.x + bounds.size.width * fraction;
                let dot = Bounds::new(point(x - knob / 2., mid - knob / 2.), size(knob, knob));
                window.paint_quad(gpui::fill(dot, theme::video_ink()).corner_radii(knob / 2.));
            }
            let at = move |x: Pixels| {
                ((x - bounds.origin.x) / bounds.size.width.max(px(1.))).clamp(0., 1.)
            };
            // Hovering counts a little above and below the thin line.
            let reach = bounds.dilate(theme::scaled_px(4.));
            let (s, this_down) = (Rc::clone(&state), this.clone());
            window.on_mouse_event(move |e: &MouseDownEvent, phase, _, cx| {
                if phase != DispatchPhase::Bubble
                    || e.button != MouseButton::Left
                    || !reach.contains(&e.position)
                {
                    return;
                }
                cx.stop_propagation();
                s.dragging.set(true);
                let f = at(e.position.x);
                let _ = this_down.update(cx, |this, cx| {
                    slide(this, f, cx);
                    this.video_activity(cx);
                });
            });
            let (s, this_move) = (Rc::clone(&state), this.clone());
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let hover = reach.contains(&e.position).then(|| at(e.position.x));
                let dragging = s.dragging.get() && e.pressed_button == Some(MouseButton::Left);
                if s.dragging.get() && !dragging {
                    s.dragging.set(false);
                }
                let changed = s.hover.replace(hover) != hover || dragging;
                if dragging {
                    cx.stop_propagation();
                }
                if changed {
                    let _ = this_move.update(cx, |this, cx| {
                        if dragging {
                            slide(this, at(e.position.x), cx);
                        }
                        cx.notify();
                    });
                }
            });
            let (s, this_up) = (Rc::clone(&state), this.clone());
            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble && s.dragging.replace(false) {
                    cx.stop_propagation();
                    let _ = this_up.update(cx, |_, cx| cx.notify());
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
    .cursor_pointer()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Times read like the details' lengths.
    #[test]
    fn clock_reads_like_lengths() {
        assert_eq!(clock(0.), arke_core::media_info::format_duration(0));
        assert_eq!(clock(65.4), arke_core::media_info::format_duration(65_400));
        assert_eq!(clock(-1.), arke_core::media_info::format_duration(0));
    }

    /// Each ring gets an id of its own, and starts on its first texture.
    #[test]
    fn rings_are_told_apart() {
        let a = ring(vec![1, 2, 3], 64, 36);
        let b = ring(vec![1, 2, 3], 64, 36);
        assert_ne!(a.id, b.id);
        assert_eq!(a.current_index(), 0);
        assert_ne!(a, b);
    }
}
