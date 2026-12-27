// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Videos playing in Quick Look (#37) are decoded in a separate process, never in Arke's: the
//! decoders the system picks may be anyone's, and one that crashes or hangs must cost only its
//! video.
//!
//! - Windows: `arke.exe --video-host` runs Media Foundation's media engine (`arke_platform`'s
//!   `windows/video.rs`), which decodes on the GPU and plays the sound; each new frame is copied
//!   into a ring of textures shared with Arke, which GPUI draws as a surface
//!   (`gpui::SharedTexture`). Decoders Windows picks (Store codec extensions, codec packs) never
//!   load into Arke.
//! - Linux: `arke-video-host`, a program of its own next to `arke` (`crates/video-host`), plays
//!   with GStreamer and its sound sink; each new frame is copied into a ring of NV12 pictures in
//!   shared memory (`arke_video::ring`), whose descriptor comes over the host's output, a socket,
//!   with the `opened` report. GPUI draws it as a surface too (`gpui::SharedFrames`,
//!   `platform/linux/video.rs`). Arke itself never links GStreamer, so it starts where it isn't
//!   installed: without the program, or when it can't start for want of GStreamer, Quick Look
//!   shows videos as it does without a player ([`available`]).
//!
//! The protocol is `arke_video::protocol`'s, the host's loop `arke_video::host`'s.
//!
//! - Each video plays in a host of its own, so two Quick Looks (two panes, two windows) play at
//!   once, and a decoder that crashes or hangs costs only its own video. A host is started when a
//!   video is shown (on the video's own thread, never the UI's); when the video closes cleanly, one
//!   host stays as a spare for the next video and exits after [`IDLE`] unused, any other ends. So
//!   the processes cost memory only while videos are open, and for a minute after.
//! - A host that crashes, or doesn't answer an open within [`OPEN_TIMEOUT`], ends that video with
//!   an error: Quick Look falls back to the video's poster frame, and Arke carries on. Quick Look
//!   also gives up on a video that stops making progress while it plays (see
//!   `explorer/preview/video.rs`), and [`VideoSession::abandon`] then ends its host instead of
//!   keeping it.
//! - Hosts end when Arke ends: on Windows they belong to a job object; on Linux a host whose input
//!   closes leaves even when its player is stuck.
//!
//! The handles in `opened` and `resized` are Arke's to close ([`VideoSession`] does it once the
//! video, or that ring, is done with), also for one that arrives after Arke moved on.

use std::io::Write;
#[cfg(not(target_os = "linux"))]
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, ChildStdin, Command as Process, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub(crate) use arke_video::protocol::{Command, PlayState, Report};
use arke_video::protocol::{decode, encode};
use parking_lot::Mutex;

/// Starts arke.exe as the video host only: no window, no tray, no settings (Windows; Linux's host
/// is a program of its own).
pub(crate) const HOST_ARG: &str = "--video-host";
/// The host exits after this long without a video (Linux's host keeps its own).
#[cfg(all(windows, not(test)))]
const IDLE: Duration = Duration::from_secs(60);
#[cfg(test)]
const IDLE: Duration = Duration::from_secs(5);
/// Longest an open may take before the host counts as stuck and is ended (the host itself gives
/// up loading after 10 s).
#[cfg(not(test))]
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(test)]
const OPEN_TIMEOUT: Duration = Duration::from_millis(1500);
/// After a host failed to start, how long before trying again.
const SPAWN_COOLDOWN: Duration = Duration::from_secs(60);
/// How long a closing video's host has to say it closed before it is ended instead of kept.
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// Linux's host program, next to Arke's.
#[cfg(target_os = "linux")]
const HOST_PROGRAM: &str = "arke-video-host";

// ───────────────────────── Host side ─────────────────────────

/// Media Foundation's player as the host's loop plays with it.
#[cfg(all(windows, not(test)))]
struct WindowsPlayer(crate::platform::sys::VideoPlayer);

#[cfg(all(windows, not(test)))]
impl arke_video::host::Player for WindowsPlayer {
    fn open(
        request: &arke_video::host::OpenRequest<'_>,
    ) -> Result<(Self, arke_video::host::Opened), arke_video::host::OpenError> {
        let request = crate::platform::sys::VideoOpenRequest {
            path: request.path,
            adapter_luid: request.adapter_luid,
            arke_pid: request.arke_pid,
            max_width: request.max_width,
            max_height: request.max_height,
        };
        let (player, opened) = crate::platform::sys::VideoPlayer::open(&request)
            .map_err(|e| arke_video::host::OpenError::CantPlay(e.to_string()))?;
        let opened = arke_video::host::Opened {
            width: opened.width,
            height: opened.height,
            duration: opened.duration,
            has_audio: opened.has_audio,
            handles: opened.handles,
            adapter_luid: opened.adapter_luid,
        };
        Ok((Self(player), opened))
    }
    fn play(&self) {
        self.0.play();
    }
    fn pause(&self) {
        self.0.pause();
    }
    fn seek(&self, seconds: f64) {
        self.0.seek(seconds);
    }
    fn set_volume(&self, level: f64) {
        self.0.set_volume(level);
    }
    fn set_muted(&self, muted: bool) {
        self.0.set_muted(muted);
    }
    fn playing(&self) -> bool {
        self.0.playing()
    }
    fn position(&self) -> f64 {
        self.0.position()
    }
    fn events(&mut self) -> Vec<arke_video::host::Event> {
        use crate::platform::sys::VideoEvent;
        use arke_video::host::Event;
        self.0
            .events()
            .into_iter()
            .map(|event| match event {
                VideoEvent::Playing => Event::Playing,
                VideoEvent::Paused => Event::Paused,
                VideoEvent::Ended => Event::Ended,
                VideoEvent::Resized {
                    width,
                    height,
                    handles,
                } => Event::Resized {
                    width,
                    height,
                    handles,
                },
                VideoEvent::Error(text) => Event::Error(text),
            })
            .collect()
    }
    fn tick(&mut self) -> Option<(usize, f64)> {
        self.0.tick()
    }
}

/// Entry point of `arke.exe --video-host`: plays what Arke asks until Arke closes its input, or
/// for [`IDLE`] nothing is open. Test builds play with a fake player; on Linux the host is
/// `arke-video-host`, and Arke itself plays nothing.
pub(crate) fn run() {
    crate::platform::sys::precise_video_timer();
    #[cfg(all(windows, not(test)))]
    arke_video::host::serve::<WindowsPlayer>(IDLE, arke_video::host::stdout());
    #[cfg(test)]
    arke_video::host::serve::<tests::FakePlayer>(IDLE, arke_video::host::stdout());
    #[cfg(all(not(windows), not(test)))]
    log::info!("{HOST_ARG}: videos play in their own program here");
}

// ───────────────────────── Arke side ─────────────────────────

/// A video opened in a host, as Quick Look holds it: commands go in, reports come out (only this
/// session's). Dropping it closes the video in the host and closes the handles it was given.
pub(crate) struct VideoSession {
    pub(crate) id: u64,
    commands: flume::Sender<Command>,
    pub(crate) reports: flume::Receiver<Report>,
    /// Closes a handle the host gave (a no-op for a fake host).
    release: fn(u64),
    /// The handles taken in with [`VideoSession::keep_handles`] and not released yet.
    handles: Mutex<Vec<u64>>,
    /// Set by [`VideoSession::abandon`]: the host is ended rather than kept as a spare.
    abandoned: Arc<AtomicBool>,
}

impl VideoSession {
    /// A session whose commands and reports are the given channel ends; `release` closes a
    /// handle. The real host's is made by [`open`]; tests make their own.
    pub(crate) fn new(
        id: u64,
        commands: flume::Sender<Command>,
        reports: flume::Receiver<Report>,
        release: fn(u64),
    ) -> Self {
        Self {
            id,
            commands,
            reports,
            release,
            handles: Mutex::default(),
            abandoned: Arc::default(),
        }
    }

    /// Sends a command (never waits; a host that's gone has nothing to do with it).
    pub(crate) fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// Takes handles (of an `opened` or `resized`) into the session's keeping, to be closed with
    /// it.
    pub(crate) fn keep_handles(&self, handles: &[u64]) {
        self.handles.lock().extend_from_slice(handles);
    }

    /// Closes handles kept before (a ring the video no longer draws into).
    pub(crate) fn release_handles(&self, handles: &[u64]) {
        let mut kept = self.handles.lock();
        kept.retain(|h| !handles.contains(h));
        drop(kept);
        for &handle in handles {
            (self.release)(handle);
        }
    }

    /// The video stopped making progress: its host is ended when the session closes, not kept.
    pub(crate) fn abandon(&self) {
        self.abandoned.store(true, Ordering::Relaxed);
    }

    /// Tests: the flag [`VideoSession::abandon`] sets, to be read after the session is gone.
    #[cfg(test)]
    pub(crate) fn abandoned_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.abandoned)
    }
}

impl Drop for VideoSession {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Close);
        for handle in self.handles.get_mut().drain(..) {
            (self.release)(handle);
        }
    }
}

/// The next session's id; 0 is never one.
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

/// A host process: its input, and its reports as the reader thread parses them.
struct Host {
    child: Child,
    stdin: ChildStdin,
    reports: flume::Receiver<Report>,
}

impl Host {
    /// Sends a command; false when the host is gone.
    fn write(&mut self, command: &Command) -> bool {
        encode(command).is_some_and(|line| {
            writeln!(self.stdin, "{line}")
                .and_then(|()| self.stdin.flush())
                .is_ok()
        })
    }

    /// Whether the process still runs.
    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Whether the process ended because the system couldn't start its program: on Linux the
    /// dynamic loader's 127 when a library it links (GStreamer's) is missing. Waits a little for
    /// a host whose output just ended to be gone.
    #[cfg(target_os = "linux")]
    fn failed_to_load(&mut self) -> bool {
        use std::os::unix::process::ExitStatusExt as _;

        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    return status.signal().is_none() && matches!(status.code(), Some(126 | 127));
                }
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => return false,
            }
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A host left by a video that closed cleanly, for the next one to start faster. It exits on its
/// own after [`IDLE`].
static SPARE: Mutex<Option<Host>> = Mutex::new(None);
/// Until when not to try starting a host again, after one failed to start.
static BLOCKED_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);
/// A host found that videos can't be played on this system (`unavailable`): Quick Look stops
/// asking.
static UNAVAILABLE: AtomicBool = AtomicBool::new(false);

/// Whether videos can be played here, as far as is known: the host program is installed next to
/// Arke's, and no host found what it plays with missing (GStreamer). Says so in the log once
/// when not. Reads no file after the first call.
#[cfg(target_os = "linux")]
pub(crate) fn available() -> bool {
    static INSTALLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let installed = *INSTALLED.get_or_init(|| {
        let program = host_program();
        let found = program.as_ref().is_some_and(|p| p.is_file());
        if !found {
            log::info!(
                "videos won't play in Quick Look: no video host ({})",
                program.map_or_else(|| HOST_PROGRAM.into(), |p| p.display().to_string())
            );
        }
        found
    });
    installed && !UNAVAILABLE.load(Ordering::Relaxed)
}

/// Linux's host program: `arke-video-host` next to the running program.
#[cfg(target_os = "linux")]
fn host_program() -> Option<std::path::PathBuf> {
    Some(std::env::current_exe().ok()?.with_file_name(HOST_PROGRAM))
}

/// Opens `path` in a video host, on a thread of its own: the caller gets the session at once and
/// hears from it through its reports. `adapter` is the LUID of the adapter Arke renders with (0:
/// unknown, and the video falls back; always 0 on Linux); `max` the largest frame worth making,
/// in device pixels.
pub(crate) fn open(path: &Path, adapter: u64, max: (u32, u32)) -> VideoSession {
    let id = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
    let (commands, from_session) = flume::unbounded();
    let (to_session, reports) = flume::unbounded();
    let open = Command::Open {
        session: id,
        path: path.to_path_buf(),
        adapter,
        pid: std::process::id(),
        max_width: max.0,
        max_height: max.1,
    };
    let session = VideoSession::new(
        id,
        commands,
        reports,
        crate::platform::sys::close_shared_handle,
    );
    let abandoned = Arc::clone(&session.abandoned);
    let shown = path.display().to_string();
    crate::platform::spawn_thread("video-session", move || {
        drive(&Drive {
            id,
            open,
            commands: from_session,
            reports: to_session,
            abandoned,
            adapter,
            shown,
        });
    });
    session
}

/// What a session's thread works with.
struct Drive {
    id: u64,
    open: Command,
    commands: flume::Receiver<Command>,
    reports: flume::Sender<Report>,
    abandoned: Arc<AtomicBool>,
    /// Arke's adapter, to say in the log whether the decoder got it.
    adapter: u64,
    /// The file, for the log.
    shown: String,
}

/// What a session's thread waits for.
enum Inbox {
    Command(Result<Command, flume::RecvError>),
    Report(Result<Report, flume::RecvError>),
}

/// Why no host took the open.
enum StartError {
    /// This time; the text is for the log.
    Failed(String),
    /// Ever: the host program can't run here.
    Unavailable(String),
}

/// A session's thread: gets a host, sends the open, then passes commands to the host and its
/// reports to Quick Look until the video closes, the host ends, or the open isn't answered.
fn drive(d: &Drive) {
    let fail = |text: &str| {
        log::info!("video {}: {text}", d.shown);
        let _ = d.reports.send(Report::Error {
            session: d.id,
            text: text.to_owned(),
        });
    };
    let unavailable = |text: String| {
        log::info!("videos won't play in Quick Look: {text}");
        UNAVAILABLE.store(true, Ordering::Relaxed);
        let _ = d.reports.send(Report::Unavailable {
            session: d.id,
            text,
        });
    };
    let mut host = match start(&d.open, true) {
        Ok(host) => host,
        Err(StartError::Failed(err)) => {
            fail(&err);
            return;
        }
        Err(StartError::Unavailable(err)) => {
            unavailable(err);
            return;
        }
    };
    let started = Instant::now();
    let mut answered = false;
    let mut restarted = false;
    loop {
        let wait = if answered {
            Duration::from_secs(3600)
        } else {
            OPEN_TIMEOUT.saturating_sub(started.elapsed())
        };
        let next = flume::Selector::new()
            .recv(&d.commands, Inbox::Command)
            .recv(&host.reports, Inbox::Report)
            .wait_timeout(wait);
        match next {
            Ok(Inbox::Command(Ok(Command::Close) | Err(_))) => {
                finish(host, d.id, d.abandoned.load(Ordering::Relaxed));
                return;
            }
            Ok(Inbox::Command(Ok(command))) => {
                if !host.write(&command) {
                    fail("the video host ended");
                    return;
                }
            }
            Ok(Inbox::Report(Ok(report))) => {
                // A spare host's last words about the video it had before.
                if report.session() != d.id {
                    continue;
                }
                answered |= log_answer(d, &report);
                if matches!(report, Report::Unavailable { .. }) {
                    UNAVAILABLE.store(true, Ordering::Relaxed);
                }
                // Quick Look moved on meanwhile: nobody takes the handles.
                if let Err(flume::SendError(report)) = d.reports.send(report) {
                    close_handles(report.handles());
                }
            }
            Ok(Inbox::Report(Err(_))) => {
                #[cfg(target_os = "linux")]
                if !answered && host.failed_to_load() {
                    unavailable(format!(
                        "{HOST_PROGRAM} can't start: a library it needs is missing (is \
                         GStreamer installed?)"
                    ));
                    return;
                }
                // A spare that exited (its idle exit) as it was handed the video: once more in a
                // new host.
                if !answered && !restarted {
                    restarted = true;
                    match start(&d.open, false) {
                        Ok(new) => {
                            host = new;
                            continue;
                        }
                        Err(StartError::Failed(err)) => {
                            fail(&err);
                            return;
                        }
                        Err(StartError::Unavailable(err)) => {
                            unavailable(err);
                            return;
                        }
                    }
                }
                fail("the video host ended");
                return;
            }
            Err(_) => {
                if !answered && started.elapsed() >= OPEN_TIMEOUT {
                    fail("the video host didn't answer");
                    end(host);
                    return;
                }
            }
        }
    }
}

/// Logs the host's answer to the open, once per session, so a report says what happened: the
/// size, the length, whether there's sound and whether the decoder got Arke's adapter, or why it
/// can't play. Returns whether `report` is that answer.
fn log_answer(d: &Drive, report: &Report) -> bool {
    match report {
        Report::Opened {
            width,
            height,
            duration,
            has_audio,
            adapter,
            ..
        } => {
            let length =
                duration.map_or_else(|| "length unknown".to_owned(), |s| format!("{s:.1} s"));
            let whose = if *adapter == d.adapter {
                "Arke's"
            } else {
                "not Arke's"
            };
            log::info!(
                "video {}: opened, {width} x {height}, {length}, sound: {has_audio}, adapter \
                 {adapter:#x} ({whose})",
                d.shown
            );
            true
        }
        Report::Error { text, .. } => {
            log::info!("video {}: {text}", d.shown);
            true
        }
        Report::Unavailable { text, .. } => {
            log::info!("videos won't play in Quick Look: {text}");
            true
        }
        _ => false,
    }
}

/// A host with the open sent: the spare (if `spare` and there is one) or a new one; a spare that
/// can't take it is replaced by a new one.
fn start(open: &Command, spare: bool) -> Result<Host, StartError> {
    if spare {
        let kept = SPARE.lock().take();
        if let Some(mut host) = kept
            && host.alive()
            && host.write(open)
        {
            return Ok(host);
        }
    }
    if BLOCKED_UNTIL.lock().is_some_and(|t| Instant::now() < t) {
        return Err(StartError::Failed(
            "the video host can't start (tried recently)".into(),
        ));
    }
    let mut host = match spawn() {
        Ok(host) => host,
        // The program isn't there (Linux, removed since Arke started): it won't be.
        Err(err) if cfg!(target_os = "linux") && err.kind() == std::io::ErrorKind::NotFound => {
            return Err(StartError::Unavailable(format!(
                "the video host can't start: {err}"
            )));
        }
        Err(err) => {
            *BLOCKED_UNTIL.lock() = Some(Instant::now() + SPAWN_COOLDOWN);
            // Once per failure: the cooldown above keeps the next tries from reaching here.
            log::warn!(
                "video host can't start: {err} (code {})",
                crate::platform::os_code(&err)
            );
            return Err(StartError::Failed(format!(
                "the video host can't start: {err}"
            )));
        }
    };
    if host.write(open) {
        Ok(host)
    } else {
        Err(StartError::Failed(
            "the video host doesn't take requests".into(),
        ))
    }
}

/// The session's video is done: the host is asked to close it and kept as the spare if it does in
/// time (and there's no spare yet); otherwise, or when `abandoned`, it is ended.
fn finish(mut host: Host, id: u64, abandoned: bool) {
    if abandoned || !host.write(&Command::Close) {
        end(host);
        return;
    }
    let deadline = Instant::now() + CLOSE_WAIT;
    loop {
        match host
            .reports
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            Ok(Report::Closed { session }) if session == id => break,
            // Handles of a video already closed on this side.
            Ok(report) if report.session() == id => close_handles(report.handles()),
            Ok(_) => {}
            Err(_) => {
                end(host);
                return;
            }
        }
    }
    let mut spare = SPARE.lock();
    if spare.is_none() {
        *spare = Some(host);
    }
}

/// Ends a host, and closes the handles of anything it handed over that wasn't read yet.
fn end(host: Host) {
    let reports = host.reports.clone();
    drop(host);
    while let Ok(report) = reports.recv_timeout(Duration::from_millis(500)) {
        close_handles(report.handles());
    }
}

fn close_handles(handles: &[u64]) {
    for &handle in handles {
        crate::platform::sys::close_shared_handle(handle);
    }
}

/// The command that starts a host: this exe with [`HOST_ARG`] (Linux: the host program next to
/// it); in tests the test binary running only `tests::host_child`.
fn host_command() -> std::io::Result<Process> {
    if cfg!(test) {
        let mut command = Process::new(std::env::current_exe()?);
        command
            .args([
                "video_host::tests::host_child",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads",
                "1",
            ])
            .env("ARKE_VIDEO_HOST_CHILD", "1");
        return Ok(command);
    }
    #[cfg(target_os = "linux")]
    {
        let program = host_program()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, HOST_PROGRAM))?;
        Ok(Process::new(program))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut command = Process::new(crate::paths::own_exe()?);
        command.arg(HOST_ARG);
        Ok(command)
    }
}

fn spawn() -> std::io::Result<Host> {
    if std::env::var_os("ARKE_TEST_HOST_BLOCKED").is_some() {
        return Err(std::io::Error::other("blocked (test)"));
    }
    let mut command = host_command()?;
    command.stdin(Stdio::piped()).stderr(Stdio::null());
    // Linux: the host decodes into memory and shows nothing, so it gets no display. With one,
    // GStreamer's VA-API decoders open it (Wayland's EGL, X11's) instead of the GPU's render node,
    // and crashed on GNOME's Wayland with an NVIDIA card in the computer; without one they take
    // the render node directly.
    #[cfg(target_os = "linux")]
    command.env_remove("WAYLAND_DISPLAY").env_remove("DISPLAY");
    // Linux: when Arke's log takes debug lines, so does the host's (which decoder plays the
    // video...), read from its error output.
    #[cfg(target_os = "linux")]
    let log_host = !cfg!(test) && log::log_enabled!(log::Level::Debug);
    #[cfg(target_os = "linux")]
    if log_host {
        command
            .env("ARKE_VIDEO_HOST_LOG", "debug")
            .stderr(Stdio::piped());
    }
    // Linux: the host's output is a socket, so the descriptors of its frames can go with its
    // reports.
    #[cfg(target_os = "linux")]
    let ours = {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
        command.stdout(Stdio::from(std::os::fd::OwnedFd::from(theirs)));
        ours
    };
    #[cfg(not(target_os = "linux"))]
    command.stdout(Stdio::piped());
    // Normal priority, unlike the other helpers: it plays sound and keeps time.
    let spawned = crate::platform::sys::without_console(&mut command).spawn();
    // The host's end of the socket, which only the host may hold, or its end is never seen.
    drop(command);
    let mut child = spawned?;
    crate::platform::sys::end_with_arke(&child);
    #[cfg(target_os = "linux")]
    if let Some(stderr) = child.stderr.take() {
        let id = child.id();
        let _ = std::thread::Builder::new()
            .name("video-host-log".into())
            .spawn(move || {
                use std::io::BufRead as _;
                for line in std::io::BufReader::new(stderr).lines() {
                    let Ok(line) = line else { break };
                    log::debug!("{HOST_PROGRAM} {id}: {line}");
                }
            });
    }
    let Some(stdin) = child.stdin.take() else {
        let _ = child.kill();
        return Err(std::io::Error::other("no pipe to the video host"));
    };
    let (tx, reports) = flume::unbounded();
    #[cfg(target_os = "linux")]
    let read = move || read_reports(arke_video::wire::Receiver::new(ours.into()), &tx);
    #[cfg(not(target_os = "linux"))]
    let read = {
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            return Err(std::io::Error::other("no pipe from the video host"));
        };
        move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Some(report) = decode::<Report>(&line) {
                    pass_on(&tx, report);
                }
            }
        }
    };
    std::thread::Builder::new()
        .name("video-host-read".into())
        .spawn(read)?;
    Ok(Host {
        child,
        stdin,
        reports,
    })
}

/// Hands a report to the session's thread; if the host's owner is gone, nobody takes its handles.
fn pass_on(tx: &flume::Sender<Report>, report: Report) {
    if let Err(flume::SendError(report)) = tx.send(report) {
        close_handles(report.handles());
    }
}

/// Linux: reads the host's reports from its socket, with the descriptors that came with them in
/// place of the host's numbers for them.
#[cfg(target_os = "linux")]
fn read_reports(mut from: arke_video::wire::Receiver, tx: &flume::Sender<Report>) {
    use std::os::fd::IntoRawFd as _;

    while let Ok(Some(line)) = from.next_line() {
        let Some(mut report) = std::str::from_utf8(&line).ok().and_then(decode::<Report>) else {
            continue;
        };
        if let Some(handles) = report.handles_mut()
            && !handles.is_empty()
        {
            let fds = from.take_fds(handles.len());
            if fds.len() == handles.len() {
                *handles = fds
                    .into_iter()
                    .map(|fd| u64::try_from(fd.into_raw_fd()).unwrap_or(u64::MAX))
                    .collect();
            } else {
                // Dropping them closes them.
                drop(fds);
                report = Report::Error {
                    session: report.session(),
                    text: "the video host's frames didn't come with its report".into(),
                };
            }
        }
        pass_on(tx, report);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;
    use std::path::PathBuf;

    use arke_video::host::{Event, OpenError, OpenRequest, Opened, Player};

    use super::*;

    /// The host process in tests: the test binary started by [`host_command`] runs only this,
    /// with [`FakePlayer`] in place of the system's player.
    #[test]
    #[ignore = "started by the video host tests as their host process"]
    #[expect(
        clippy::print_stdout,
        reason = "ends the harness's line so reports start on their own"
    )]
    fn host_child() {
        if std::env::var_os("ARKE_VIDEO_HOST_CHILD").is_some() {
            println!();
            run();
            std::process::exit(0);
        }
    }

    /// A player that decodes nothing: a 64 × 36 clip of ten seconds with sound, a frame every
    /// 30 ms while playing. File names choose what happens: `crash*` ends the process as it opens,
    /// `hang*` never answers the open, `resize*` changes size after its third frame, `still*`
    /// never makes a frame (only positions), `broken*` can't be played, `nogst*` finds what it
    /// plays with missing. On Linux, `frames*` hands over a real ring of frames and writes them.
    pub(crate) struct FakePlayer {
        name: String,
        playing: Cell<bool>,
        position: Cell<f64>,
        last: Cell<Instant>,
        frames: usize,
        pending: Vec<Event>,
        #[cfg(target_os = "linux")]
        ring: Option<arke_video::ring::Writer>,
    }

    impl Player for FakePlayer {
        fn open(request: &OpenRequest<'_>) -> Result<(Self, Opened), OpenError> {
            let name = request
                .path
                .file_name()
                .map_or_default(|n| n.to_string_lossy().into_owned());
            if name.starts_with("crash") {
                std::process::exit(3);
            }
            if name.starts_with("hang") {
                loop {
                    std::thread::sleep(Duration::from_secs(60));
                }
            }
            if name.starts_with("broken") {
                return Err(OpenError::CantPlay("no codec (test)".into()));
            }
            if name.starts_with("nogst") {
                return Err(OpenError::Unavailable("no player (test)".into()));
            }
            #[cfg(target_os = "linux")]
            let ring = name
                .starts_with("frames")
                .then(|| arke_video::ring::Writer::new(64, 36))
                .transpose()
                .map_err(|e| OpenError::CantPlay(e.to_string()))?;
            #[cfg(target_os = "linux")]
            let handles = ring
                .iter()
                .map(|r| {
                    use std::os::fd::AsRawFd as _;
                    r.fd().as_raw_fd() as u64
                })
                .collect();
            #[cfg(not(target_os = "linux"))]
            let handles = Vec::new();
            let opened = Opened {
                width: 64,
                height: 36,
                duration: Some(10.),
                has_audio: true,
                handles,
                adapter_luid: request.adapter_luid,
            };
            let player = Self {
                name,
                playing: Cell::new(false),
                position: Cell::new(0.),
                last: Cell::new(Instant::now()),
                frames: 0,
                pending: Vec::new(),
                #[cfg(target_os = "linux")]
                ring,
            };
            Ok((player, opened))
        }
        fn play(&self) {
            self.playing.set(true);
            self.last.set(Instant::now());
        }
        fn pause(&self) {
            self.playing.set(false);
        }
        fn seek(&self, seconds: f64) {
            self.position.set(seconds);
        }
        fn set_volume(&self, _level: f64) {}
        fn set_muted(&self, _muted: bool) {}
        fn playing(&self) -> bool {
            self.playing.get()
        }
        fn position(&self) -> f64 {
            self.position.get()
        }
        fn events(&mut self) -> Vec<Event> {
            std::mem::take(&mut self.pending)
        }
        fn tick(&mut self) -> Option<(usize, f64)> {
            if !self.playing.get()
                || self.name.starts_with("still")
                || self.last.get().elapsed() < Duration::from_millis(30)
            {
                return None;
            }
            self.last.set(Instant::now());
            self.position.set(self.position.get() + 0.03);
            self.frames += 1;
            if self.frames == 3 && self.name.starts_with("resize") {
                self.pending.push(Event::Resized {
                    width: 128,
                    height: 72,
                    handles: Vec::new(),
                });
            }
            #[cfg(target_os = "linux")]
            if let Some(ring) = &mut self.ring {
                // Luma and chroma that tell the frames apart: the frame's number.
                let value = (self.frames % 200) as u8;
                return ring
                    .write(
                        self.position.get(),
                        arke_video::ring::Color::default(),
                        |p| {
                            p.y.fill(value);
                            p.cb_cr.fill(128);
                        },
                    )
                    .map(|slot| (slot, self.position.get()));
            }
            Some((self.frames % 3, self.position.get()))
        }
    }

    /// The tests start real host processes; one at a time keeps them quick.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn clip(name: &str) -> VideoSession {
        // Joined, so the fake player reads `name` as the file's name on every system.
        open(&clip_path(name), 0x1_0000_0042, (640, 360))
    }

    fn clip_path(name: &str) -> PathBuf {
        if cfg!(windows) {
            Path::new(r"C:\clips").join(name)
        } else {
            Path::new("/clips").join(name)
        }
    }

    /// Reports of `session` until `done` says so (or the deadline passes, failing the test).
    fn reports_until(session: &VideoSession, what: &str, mut done: impl FnMut(&Report) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let report = session
                .reports
                .recv_timeout(left)
                .unwrap_or_else(|e| panic!("no {what}: {e}"));
            if done(&report) {
                return;
            }
        }
    }

    /// Dropping a session closes the video and the handles it kept, once; released handles are
    /// closed at once and not again.
    #[test]
    fn dropping_a_session_closes_it() {
        static CLOSED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
        let (commands, from_session) = flume::unbounded();
        let (_to_session, reports) = flume::unbounded();
        let session = VideoSession::new(1, commands, reports, |h| CLOSED.lock().push(h));
        session.keep_handles(&[11, 12, 13]);
        session.release_handles(&[11, 12, 13]);
        session.keep_handles(&[21, 22, 23]);
        session.send(Command::Play);
        drop(session);
        assert_eq!(
            from_session.try_iter().collect::<Vec<_>>(),
            [Command::Play, Command::Close]
        );
        assert_eq!(*CLOSED.lock(), [11, 12, 13, 21, 22, 23]);
    }

    /// Two videos play at once, each in its own host: both get frames while the other plays.
    #[test]
    fn two_videos_play_at_once() {
        let _serial = SERIAL.lock();
        let a = clip("a.mp4");
        let b = clip("b.mp4");
        for session in [&a, &b] {
            reports_until(session, "opened", |r| matches!(r, Report::Opened { .. }));
            session.send(Command::Play);
        }
        for session in [&a, &b] {
            let mut frames = 0;
            reports_until(session, "frames", |r| {
                frames += usize::from(matches!(r, Report::Frame { .. }));
                frames >= 5
            });
        }
    }

    /// A host that crashes ends only its own video; one that hangs on the open is given up after
    /// the timeout. The next video plays.
    #[test]
    fn a_failing_host_costs_only_its_video() {
        let _serial = SERIAL.lock();
        let crashed = clip("crash.mp4");
        reports_until(&crashed, "an error", |r| matches!(r, Report::Error { .. }));
        let hung = clip("hang.mp4");
        let started = Instant::now();
        reports_until(&hung, "an error", |r| matches!(r, Report::Error { .. }));
        assert!(started.elapsed() >= OPEN_TIMEOUT);
        let fine = clip("fine.mp4");
        reports_until(&fine, "opened", |r| matches!(r, Report::Opened { .. }));
    }

    /// While playing, a picture that doesn't change still reports its position.
    #[test]
    fn a_still_picture_reports_progress() {
        let _serial = SERIAL.lock();
        let still = clip("still.mp4");
        reports_until(&still, "opened", |r| matches!(r, Report::Opened { .. }));
        still.send(Command::Play);
        reports_until(&still, "a position", |r| {
            matches!(r, Report::Position { .. })
        });
    }

    /// A picture that changes size mid-stream comes back as a new ring.
    #[test]
    fn a_new_picture_size_is_reported() {
        let _serial = SERIAL.lock();
        let video = clip("resize.mp4");
        reports_until(&video, "opened", |r| matches!(r, Report::Opened { .. }));
        video.send(Command::Play);
        reports_until(&video, "resized", |r| {
            matches!(
                r,
                Report::Resized {
                    width: 128,
                    height: 72,
                    ..
                }
            )
        });
    }

    /// A host that finds no player says so, and after that Quick Look stops asking for one.
    #[test]
    fn a_missing_player_stops_the_asking() {
        let _serial = SERIAL.lock();
        let video = clip("nogst.mp4");
        reports_until(&video, "unavailable", |r| {
            matches!(r, Report::Unavailable { .. })
        });
        assert!(UNAVAILABLE.swap(false, Ordering::Relaxed));
    }

    /// Linux: the ring's descriptor comes with the `opened` report, as a descriptor of Arke's
    /// own (not the host's number), and the frames the host writes into it read back here.
    #[cfg(target_os = "linux")]
    #[test]
    fn frames_come_through_shared_memory() {
        use std::os::fd::BorrowedFd;

        let _serial = SERIAL.lock();
        let video = clip("frames.mp4");
        let mut handle = None;
        reports_until(&video, "opened", |r| match r {
            Report::Opened { handles, .. } => {
                handle = handles.first().copied();
                true
            }
            _ => false,
        });
        let handle = handle.expect("a handle");
        video.keep_handles(&[handle]);
        // SAFETY: the session keeps the descriptor open until it is dropped, after this.
        let fd = unsafe { BorrowedFd::borrow_raw(handle as i32) };
        let ring = arke_video::ring::Reader::open(fd).unwrap();
        video.send(Command::Play);
        let mut seen = Vec::new();
        reports_until(&video, "frames", |r| {
            if let Report::Frame { index, .. } = r
                && let Some(value) = ring.read(*index, |f| f.y[0])
            {
                seen.push(value);
            }
            seen.len() >= 4
        });
        // Each frame's own picture: they count up (a slot the host wrote again since its report
        // shows a later frame, never an earlier one).
        assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
        assert!(seen[0] < seen[seen.len() - 1], "{seen:?}");
    }
}
