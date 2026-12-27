// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! What other programs mark a file with in File Explorer (a sync client's check, the lock of a
//! program that encrypts files, #743) is asked of their components in separate processes, `arke.exe
//! --overlay-host`, one for each program that has any (`platform/src/windows/overlays.rs`).
//!
//! These components wait for services and servers, and have held up File Explorer and other file
//! managers for minutes. Here they only hold up their own marks:
//!
//! - One that hasn't answered within [`TIMEOUT`] has its process ended and is asked nothing for as
//!   long; each further time without an answer in between doubles that, so one that never answers
//!   is hardly asked any more, and one that was only slow comes back.
//! - One that ended its process twice is asked nothing more until Arke is started again.
//! - A process with nothing to do for [`IDLE`] ends; the next request starts another. A PC with no
//!   such component never starts one.
//! - The processes belong to the job object that ends them with Arke.
//! - No component is asked about an item that is online-only by the time it would be: some read
//!   the file, which downloads it (#2836).
//!
//! Transport is one JSON message per line over stdin/stdout (`host_pipe.rs`).

use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, ChildStdin};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use arke_platform::windows::overlays::{self, Component};
use gpui::RenderImage;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::host_pipe;
use crate::shell::{MarkSource, MarksAnswer};

/// Starts arke.exe as such a host only: no window, no tray, no settings.
pub(crate) const HOST_ARG: &str = "--overlay-host";
/// Longest an answer for the items on screen may take.
#[cfg(not(test))]
const TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(test)]
const TIMEOUT: Duration = Duration::from_secs(8);
/// The host exits after this long without a request.
#[cfg(not(test))]
const IDLE: Duration = Duration::from_secs(60);
#[cfg(test)]
const IDLE: Duration = Duration::from_millis(400);
/// How often a component may end its process before it is asked nothing more.
const CRASHES: u32 = 2;

/// The id first, as `host_pipe.rs` finds a message by it.
#[derive(Debug, Serialize, Deserialize)]
struct Request {
    id: u64,
    ask: Ask,
}

#[derive(Debug, Serialize, Deserialize)]
enum Ask {
    /// The first one: the component's classes, and how wide its marks are drawn.
    Load { classes: Vec<String>, px: u32 },
    /// Which mark each of these items has.
    Marks(Vec<(PathBuf, u32)>),
}

/// The answer to the request with this `id`.
#[derive(Debug, Serialize, Deserialize)]
struct Reply {
    id: u64,
    answer: Answer,
}

#[derive(Debug, Serialize, Deserialize)]
enum Answer {
    /// The marks' pictures by their class's place, compressed
    /// ([`arke_core::thumb_cache::encode`]), as hex.
    Loaded(Vec<(usize, String)>),
    /// The class of each item's mark, by its place.
    Marks(Vec<Option<usize>>),
}

// ───────────────────────── Host side ─────────────────────────

/// Entry point of `arke.exe --overlay-host`: answers until Arke closes its input or asks nothing
/// for [`IDLE`].
pub(crate) fn run() {
    let (tx, rx) = flume::unbounded::<Request>();
    let waker = overlays::Waker::here();
    let _ = std::thread::Builder::new()
        .name("overlay-host-in".into())
        .spawn(move || {
            host_pipe::each_incoming(std::io::stdin().lock(), |incoming| {
                let sent = match incoming {
                    host_pipe::Incoming::Message(request) => tx.send(request).is_ok(),
                    host_pipe::Incoming::Bytes { .. } => true,
                };
                waker.wake();
                sent
            });
            drop(tx);
            waker.wake();
        });
    let mut marks: Option<Marks> = None;
    let mut out = std::io::stdout().lock();
    loop {
        let request = match rx.try_recv() {
            Ok(request) => request,
            Err(flume::TryRecvError::Disconnected) => break,
            Err(flume::TryRecvError::Empty) => {
                if overlays::wait(IDLE) {
                    continue;
                }
                break;
            }
        };
        let answer = match request.ask {
            Ask::Load { classes, px } => {
                marks = Marks::load(&classes);
                Answer::Loaded(marks.as_ref().map_or_default(|marks| marks.pictures(px)))
            }
            Ask::Marks(items) => Answer::Marks(
                items
                    .iter()
                    .map(|(path, listed)| {
                        let attributes = overlays::attributes_now(path, *listed)?;
                        marks.as_ref()?.of(path, attributes)
                    })
                    .collect(),
            ),
        };
        let reply = Reply {
            id: request.id,
            answer,
        };
        let Ok(line) = serde_json::to_string(&reply) else {
            continue;
        };
        if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
            break;
        }
    }
}

#[cfg(not(test))]
struct Marks(overlays::Overlays);

#[cfg(not(test))]
impl Marks {
    fn load(classes: &[String]) -> Option<Self> {
        overlays::Overlays::load(classes).map(Self)
    }

    fn pictures(&self, px: u32) -> Vec<(usize, String)> {
        encoded(self.0.pictures(px))
    }

    fn of(&self, path: &std::path::Path, attributes: u32) -> Option<usize> {
        self.0.of(path, attributes)
    }
}

/// In tests the host is the test binary itself, with two marks: `locked*` has the first and
/// `synced*` the second, `hang*` never answers and `crash*` ends the process.
#[cfg(test)]
struct Marks;

#[cfg(test)]
impl Marks {
    #[expect(clippy::unnecessary_wraps, reason = "the real one may fail")]
    fn load(_: &[String]) -> Option<Self> {
        Some(Self)
    }

    #[expect(clippy::unused_self, reason = "stands in for the real one")]
    fn pictures(&self, px: u32) -> Vec<(usize, String)> {
        let picture = |shade| arke_core::thumbs::Thumbnail {
            width: px,
            height: px,
            rgba: vec![shade; (px * px * 4) as usize],
        };
        encoded(vec![(0, picture(100)), (1, picture(200))])
    }

    #[expect(clippy::unused_self, reason = "stands in for the real one")]
    fn of(&self, path: &std::path::Path, _: u32) -> Option<usize> {
        let name = path.file_name()?.to_string_lossy().into_owned();
        if name.starts_with("hang") {
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        if name.starts_with("crash") {
            std::process::exit(3);
        }
        ["locked", "synced"]
            .iter()
            .position(|start| name.starts_with(start))
    }
}

fn encoded(pictures: Vec<(usize, arke_core::thumbs::Thumbnail)>) -> Vec<(usize, String)> {
    pictures
        .into_iter()
        .filter_map(|(at, picture)| {
            let bytes = arke_core::thumb_cache::encode(&picture)?;
            Some((at, arke_core::format::hex(&bytes)))
        })
        .collect()
}

// ───────────────────────── Arke side ─────────────────────────

struct Host {
    child: Child,
    stdin: ChildStdin,
    replies: flume::Receiver<Reply>,
    /// How wide its pictures are.
    px: u32,
    pictures: Vec<(usize, Arc<RenderImage>)>,
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One program's component.
struct Program {
    name: String,
    component: Component,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    host: Option<Host>,
    next_id: u64,
    crashes: u32,
    /// How long it is left alone since it last didn't answer in time; zero once it answers.
    rest: Duration,
    /// When that is over.
    rests_until: Option<Instant>,
    /// Asked nothing more in this run.
    off: bool,
}

impl State {
    /// It didn't answer in time: how long it is left alone now.
    fn silent(&mut self) -> Duration {
        self.host = None;
        self.rest = self.rest.saturating_mul(2).max(TIMEOUT);
        self.rests_until = Instant::now().checked_add(self.rest);
        self.rest
    }

    /// How long it is still left alone, if it is.
    fn resting(&self) -> Option<Duration> {
        self.rests_until?.checked_duration_since(Instant::now())
    }

    fn answered(&mut self) {
        self.rest = Duration::ZERO;
        self.rests_until = None;
    }
}

/// The programs that mark files on this PC, found once.
static PROGRAMS: OnceLock<Vec<Program>> = OnceLock::new();

fn programs() -> &'static [Program] {
    PROGRAMS.get_or_init(|| {
        overlays::components()
            .into_iter()
            .map(Program::of)
            .inspect(|program| {
                log::info!(
                    "{} marks files: {} ({} kinds)",
                    program.name,
                    program.component.dll.display(),
                    program.component.classes.len()
                );
            })
            .collect()
    })
}

/// The programs on this PC with marks of their own. Background thread: reads the registry the
/// first time.
pub(crate) fn sources() -> Vec<MarkSource> {
    programs()
        .iter()
        .map(|program| MarkSource {
            name: program.name.clone().into(),
            versions: program.component.marks_versions(),
        })
        .collect()
}

/// The marks the program at `source` in [`sources`] has for `items` (with their attributes), each
/// about `px` pixels wide. Background thread.
pub(crate) fn marks(source: usize, items: &[(PathBuf, u32)], px: u32) -> MarksAnswer {
    programs()
        .get(source)
        .map_or(MarksAnswer::Off, |program| program.marks(items, px))
}

/// Why no answer came.
enum Failure {
    /// The component hung.
    Timeout,
    /// Its process ended.
    Ended,
    /// The process couldn't be started.
    Unavailable(std::io::Error),
}

impl Program {
    fn of(component: Component) -> Self {
        let dll = &component.dll;
        let name = arke_platform::windows::program_version::product(dll).unwrap_or_else(|| {
            dll.file_stem()
                .map_or_default(|name| name.to_string_lossy().into_owned())
        });
        Self {
            name,
            component,
            state: Mutex::default(),
        }
    }

    fn marks(&self, items: &[(PathBuf, u32)], px: u32) -> MarksAnswer {
        // One request at a time: the lock is held until the answer is in.
        let mut state = self.state.lock();
        let answer = loop {
            if state.off {
                break MarksAnswer::Off;
            }
            if let Some(left) = state.resting() {
                break MarksAnswer::Waiting(left);
            }
            match self.exchange(&mut state, items, px) {
                Ok(marks) => {
                    state.answered();
                    break MarksAnswer::Marks(marks);
                }
                Err(Failure::Ended) => {
                    state.host = None;
                    state.crashes += 1;
                    state.off = state.crashes >= CRASHES;
                    log::warn!(
                        "{}: ended the process that asks it for marks ({} of {CRASHES})",
                        self.name,
                        state.crashes
                    );
                }
                Err(Failure::Timeout) => {
                    let rest = state.silent();
                    log::warn!(
                        "{}: no marks for {} items within {} s; asked again after {} s",
                        self.name,
                        items.len(),
                        TIMEOUT.as_secs(),
                        rest.as_secs()
                    );
                    break MarksAnswer::Silent(rest);
                }
                Err(Failure::Unavailable(err)) => {
                    state.off = true;
                    log::warn!("{}: can't be asked for marks: {err}", self.name);
                }
            }
        };
        drop(state);
        answer
    }

    fn exchange(
        &self,
        state: &mut State,
        items: &[(PathBuf, u32)],
        px: u32,
    ) -> Result<Vec<Option<Arc<RenderImage>>>, Failure> {
        if state.host.as_ref().is_some_and(|host| host.px != px) {
            // On a display of another scale now: the pictures are made again.
            state.host = None;
        }
        state.next_id += 1;
        let id = state.next_id;
        let request = Request {
            id,
            ask: Ask::Marks(items.to_vec()),
        };
        // One that exited while idle fails the write: a new one is started once.
        let kept = state
            .host
            .as_mut()
            .is_some_and(|host| host.send(&request).is_ok() && host.is_running());
        if !kept {
            state.host = None;
            let mut host = self.start(px)?;
            host.send(&request).map_err(|_broken_pipe| Failure::Ended)?;
            state.host = Some(host);
        }
        let host = state.host.as_ref().ok_or(Failure::Ended)?;
        loop {
            let reply = host.reply()?;
            let Answer::Marks(marks) = reply.answer else {
                continue;
            };
            if reply.id == id {
                return Ok(marks
                    .into_iter()
                    .map(|mark| {
                        let mark = mark?;
                        host.pictures
                            .iter()
                            .find(|(at, _)| *at == mark)
                            .map(|(_, picture)| Arc::clone(picture))
                    })
                    .collect());
            }
        }
    }

    /// Starts a host with the component loaded.
    fn start(&self, px: u32) -> Result<Host, Failure> {
        let mut host = spawn(px).map_err(Failure::Unavailable)?;
        let load = Request {
            id: 0,
            ask: Ask::Load {
                classes: self.component.classes.clone(),
                px,
            },
        };
        host.send(&load).map_err(|_broken_pipe| Failure::Ended)?;
        loop {
            if let Answer::Loaded(pictures) = host.reply()?.answer {
                host.pictures = pictures
                    .into_iter()
                    .filter_map(|(at, picture)| {
                        let bytes = arke_core::format::from_hex(&picture)?;
                        let picture = arke_core::thumb_cache::decode(&bytes)?;
                        Some((at, crate::media::to_render_image(picture)?))
                    })
                    .collect();
                return Ok(host);
            }
        }
    }
}

impl Host {
    fn send(&mut self, request: &Request) -> std::io::Result<()> {
        let line = serde_json::to_string(request)?;
        writeln!(self.stdin, "{line}")?;
        self.stdin.flush()
    }

    /// Whether the process hasn't ended by itself, as it does when idle.
    fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn reply(&self) -> Result<Reply, Failure> {
        self.replies.recv_timeout(TIMEOUT).map_err(|err| match err {
            flume::RecvTimeoutError::Timeout => Failure::Timeout,
            flume::RecvTimeoutError::Disconnected => Failure::Ended,
        })
    }
}

fn spawn(px: u32) -> std::io::Result<Host> {
    /// What stands in for the host in tests.
    const STAND_IN: host_pipe::StandIn = host_pipe::StandIn {
        test: "platform::windows::overlay_host::tests::host_child",
        env: "ARKE_OVERLAY_HOST_CHILD",
    };
    let mut command = host_pipe::host_command(&[HOST_ARG], &STAND_IN)?;
    let mut child = crate::platform::sys::start_background_helper(&mut command)?;
    crate::platform::sys::end_with_arke(&child);
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        return Err(std::io::Error::other("no pipes to the overlay host"));
    };
    let replies = host_pipe::read_replies::<Reply, _>(stdout, "overlay-host-read")?;
    Ok(Host {
        child,
        stdin,
        replies,
        px,
        pictures: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The host process in tests: the test binary started by [`spawn`] runs only this.
    #[test]
    #[ignore = "started by the overlay host tests as their host process"]
    #[expect(
        clippy::print_stdout,
        reason = "ends the harness's line so replies start on their own"
    )]
    fn host_child() {
        if std::env::var_os("ARKE_OVERLAY_HOST_CHILD").is_some() {
            println!();
            run();
            std::process::exit(0);
        }
    }

    fn program() -> Program {
        Program::of(Component {
            dll: PathBuf::from(r"C:\Drive\ext.dll"),
            classes: vec!["{1}".into(), "{2}".into()],
        })
    }

    fn ask(program: &Program, names: &[&str]) -> MarksAnswer {
        let items: Vec<(PathBuf, u32)> = names
            .iter()
            .map(|name| (PathBuf::from(format!(r"C:\work\{name}")), 0))
            .collect();
        program.marks(&items, 16)
    }

    /// Which of `names` have a mark; `None`: no answer.
    fn marked(program: &Program, names: &[&str]) -> Option<Vec<bool>> {
        match ask(program, names) {
            MarksAnswer::Marks(marks) => Some(marks.iter().map(Option::is_some).collect()),
            _ => None,
        }
    }

    #[test]
    fn a_program_answers_for_each_item() {
        let program = program();
        assert_eq!(program.name, "ext", "one without a description");
        let names = ["locked.txt", "plain.txt", "synced.txt"];
        assert_eq!(marked(&program, &names), Some(vec![true, false, true]));
        // It ends once idle, and the next question starts it again: that is no crash.
        std::thread::sleep(IDLE * 4);
        assert_eq!(marked(&program, &names), Some(vec![true, false, true]));
        assert_eq!(program.state.lock().crashes, 0);
        // On a display of another scale the pictures are made for it.
        let MarksAnswer::Marks(wide) =
            program.marks(&[(PathBuf::from(r"C:\work\locked.txt"), 0)], 32)
        else {
            panic!("no answer");
        };
        let wide = wide.into_iter().next().flatten().expect("a mark");
        assert_eq!(wide.size(0).width.0, 32);
    }

    /// #2836: a file that became online-only since it was listed isn't asked about; once it is
    /// back on this PC it is.
    #[test]
    fn a_file_online_only_by_now_is_not_asked_about() {
        use crate::shell::Shell as _;
        const OFFLINE: u32 = 0x1000;
        let dir = tempfile::tempdir().expect("a folder");
        let file = dir.path().join("locked.txt");
        std::fs::write(&file, "text").expect("a file");
        let program = program();
        let has_mark = |listed| {
            let MarksAnswer::Marks(marks) = program.marks(&[(file.clone(), listed)], 16) else {
                panic!("no answer");
            };
            marks[0].is_some()
        };
        assert!(has_mark(0));
        let shell = crate::platform::windows::WinShell;
        let paths = [file.clone()];
        shell.set_attributes(&paths, OFFLINE, 0).expect("offline");
        assert!(!has_mark(0));
        shell.set_attributes(&paths, 0, OFFLINE).expect("back");
        assert!(
            has_mark(OFFLINE),
            "it is here now, whatever the listing says"
        );
        // One that is gone goes by its listing.
        std::fs::remove_file(&file).expect("removed");
        assert!(has_mark(0));
        assert!(!has_mark(OFFLINE));
    }

    #[test]
    fn one_that_hangs_is_left_alone_and_then_asked_again() {
        let program = program();
        assert_eq!(marked(&program, &["locked.txt"]), Some(vec![true]));
        let silent = ask(&program, &["hang.txt"]);
        assert!(matches!(silent, MarksAnswer::Silent(rest) if rest == TIMEOUT));
        assert!(program.state.lock().host.is_none(), "its process was ended");
        let resting = ask(&program, &["locked.txt"]);
        assert!(matches!(resting, MarksAnswer::Waiting(left) if left <= TIMEOUT));
        // That time is over.
        program.state.lock().rests_until = None;
        assert_eq!(marked(&program, &["locked.txt"]), Some(vec![true]));
    }

    /// Without an answer in between it is left alone longer each time.
    #[test]
    fn one_that_never_answers_is_asked_ever_less() {
        let mut state = State::default();
        assert!(state.resting().is_none());
        assert_eq!(state.silent(), TIMEOUT);
        assert!(state.resting().is_some());
        assert_eq!(state.silent(), TIMEOUT * 2);
        assert_eq!(state.silent(), TIMEOUT * 4);
        state.answered();
        assert!(state.resting().is_none());
        assert_eq!(state.silent(), TIMEOUT);
    }

    #[test]
    fn one_that_crashes_is_tried_twice() {
        let program = program();
        assert_eq!(marked(&program, &["locked.txt"]), Some(vec![true]));
        assert_eq!(marked(&program, &["crash.txt"]), None);
        assert_eq!(program.state.lock().crashes, CRASHES);
        assert_eq!(marked(&program, &["locked.txt"]), None);
    }
}
