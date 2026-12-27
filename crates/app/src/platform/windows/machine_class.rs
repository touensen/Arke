// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke's COM class for programs running as administrator (#451, #629): the machine-wide
//! registration (`arke_core::folder_handler::machine`) for every copy the installer didn't install
//! for all users, written with administrator approval.
//!
//! - Turning "Open folders in Arke" on asks once for approval (UAC) when the machine-wide class
//!   doesn't reach this Arke. Declined, the setting is on all the same; only programs running as
//!   administrator keep opening File Explorer, and Settings says so in the setting's row, with a
//!   "Fix" button that asks again ([`fix`]).
//! - Turning it off, or removing Arke, asks once to remove what Arke wrote for this exe. Declined,
//!   it stays: on its own it opens nothing, as only the folder verbs of an account with the setting
//!   on name the class, and [`run_job`] copes with it next time.
//! - An all-users install already has the installer's registration: nothing is asked or changed.
//! - Arke itself never runs as administrator. A separate, short run of the same exe does the
//!   writing ([`run_cli`]): `arke.exe --register-elevated "<exe>"` or `--unregister-elevated
//!   "<exe>"`. It accepts exactly one argument, which must name its own exe, writes or deletes
//!   only the keys of Arke's class, and exits.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arke_core::folder_handler::Registry;
use arke_core::folder_handler::machine::{self, Machine};
use gpui::{App, BorrowAppContext as _, Global};

/// `arke.exe --register-elevated "<exe>"`: registers the class machine-wide for `<exe>`.
pub(crate) const REGISTER_ARG: &str = "--register-elevated";
/// `arke.exe --unregister-elevated "<exe>"`: removes what Arke registered for `<exe>`.
pub(crate) const UNREGISTER_ARG: &str = "--unregister-elevated";

/// The elevated run's exit code when it refused its arguments.
const REFUSED: u8 = 2;
/// The elevated run's exit code when a registry call failed.
const FAILED: u8 = 1;

/// The machine-wide class as this Arke sees it, and changing it with approval. Tests use a fake.
pub(crate) trait MachineClass: Send + Sync {
    /// What is registered now. Reads only; no prompt.
    fn status(&self) -> Machine;
    /// Asks for administrator approval and registers (`true`) or unregisters this exe's class.
    /// Whether it was done; declined or failed (logged) is `false`. Blocking.
    fn change(&self, register: bool) -> bool;
}

/// The real thing: `HKEY_LOCAL_MACHINE`, changed by an elevated run of the exe.
pub(crate) struct SystemMachine {
    /// The exe; `None` for this one wherever it is now (`paths::own_exe`), so the resident Arke's
    /// worker follows it when it is renamed or moved while it runs (`exe_follow.rs`).
    exe: Option<PathBuf>,
}

impl SystemMachine {
    pub(crate) const fn new(exe: PathBuf) -> Self {
        Self { exe: Some(exe) }
    }

    /// For this exe, wherever it is now.
    pub(crate) const fn this_exe() -> Self {
        Self { exe: None }
    }

    fn exe(&self) -> PathBuf {
        self.exe
            .clone()
            .or_else(|| crate::paths::own_exe().ok())
            .unwrap_or_default()
    }
}

impl MachineClass for SystemMachine {
    fn status(&self) -> Machine {
        let exists = |path: &Path| path.exists();
        machine::read(&super::registry::MachineRegistry, &self.exe(), &exists)
    }

    fn change(&self, register: bool) -> bool {
        let flag = if register {
            REGISTER_ARG
        } else {
            UNREGISTER_ARG
        };
        let exe = self.exe();
        // A path can't hold a quote, so this one argument stays one.
        let args = format!("{flag} \"{}\"", exe.display());
        match super::run_elevated(&exe, &args) {
            Ok(0) => {
                log::info!("machine-wide COM class: {flag} done");
                true
            }
            Ok(code) => {
                log::warn!("machine-wide COM class: {flag} failed (exit code {code})");
                false
            }
            // e.g. the user declined the UAC prompt
            Err(err) => {
                log::info!("machine-wide COM class: {flag} not done: {err}");
                false
            }
        }
    }
}

/// What the worker is asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Job {
    /// Find out what is there (startup with the setting on): never asks for approval.
    Check,
    /// The setting was turned on, or "Fix" pressed: register when it doesn't reach this Arke.
    Register,
    /// The setting was turned off: remove what Arke wrote for this exe.
    Unregister,
}

/// The job after the folder handler went from `last` (`None`: this is the run's first, at
/// startup) to `now`. Only a change made while Arke runs asks for approval; startup only looks.
pub(crate) const fn job_after(last: Option<bool>, now: bool) -> Option<Job> {
    match (last, now) {
        (None, true) => Some(Job::Check),
        (Some(false), true) => Some(Job::Register),
        (Some(true), false) => Some(Job::Unregister),
        _ => None,
    }
}

/// Does `job`, asking for approval only when it changes something. Returns whether programs
/// running as administrator still miss this Arke afterwards, and "Fix" would change that.
/// Blocking.
pub(crate) fn run_job(machine: &dyn MachineClass, job: Job) -> bool {
    let now = machine.status();
    let ask = match job {
        Job::Check => None,
        Job::Register => now.wants_register().then_some(true),
        Job::Unregister => now.wants_unregister().then_some(false),
    };
    let after = match ask {
        Some(register) if machine.change(register) => machine.status(),
        _ => now,
    };
    after.wants_register()
}

/// What Settings shows about it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Status {
    /// Programs running as administrator miss this Arke, and "Fix" would change that.
    pub(crate) missing: bool,
    /// A job runs (an approval prompt may be up).
    pub(crate) busy: bool,
}

impl Status {
    /// Whether the setting's row says that programs running as administrator still open File
    /// Explorer, with "Fix": only while the setting is on.
    pub(crate) const fn shows_line(self, setting_on: bool) -> bool {
        setting_on && self.missing
    }
}

/// The worker's state in the app: what Settings shows (following it, `redraw.rs`), and where
/// "Fix" sends its job.
pub(crate) struct State {
    status: Status,
    jobs: flume::Sender<Job>,
}

impl Global for State {}

/// Starts the worker that does the jobs (one at a time, on a thread of its own, since an
/// approval prompt waits for the user) and keeps [`status`] up to date. Returns where jobs go.
pub(crate) fn start(machine: Arc<dyn MachineClass>, cx: &mut App) -> flume::Sender<Job> {
    let (jobs, queue) = flume::unbounded::<Job>();
    let (status_tx, statuses) = flume::unbounded::<Status>();
    crate::platform::spawn_thread("machine-com-class", move || {
        let mut missing = false;
        while let Ok(job) = queue.recv() {
            let _ = status_tx.send(Status {
                missing,
                busy: true,
            });
            missing = run_job(&*machine, job);
            let _ = status_tx.send(Status {
                missing,
                busy: false,
            });
        }
    });
    cx.set_global(State {
        status: Status::default(),
        jobs: jobs.clone(),
    });
    cx.spawn(async move |cx| {
        while let Ok(status) = statuses.recv_async().await {
            cx.update(|cx| {
                if cx.try_global::<State>().is_some() {
                    cx.update_global::<State, _>(|state, _| state.status = status);
                }
            });
        }
    })
    .detach();
    jobs
}

/// What Settings shows (nothing while no worker runs: a portable copy, one not resident).
pub(crate) fn status(cx: &App) -> Status {
    cx.try_global::<State>()
        .map_or_default(|state| state.status)
}

/// "Fix": asks for approval and registers the class for this exe.
pub(crate) fn fix(cx: &mut App) {
    if let Some(state) = cx.try_global::<State>() {
        let _ = state.jobs.send(Job::Register);
    }
}

/// Tests: Settings shows `status`; the jobs "Fix" sends arrive on the receiver.
#[cfg(test)]
pub(crate) fn set_for_test(status: Status, cx: &mut App) -> flume::Receiver<Job> {
    let (jobs, queue) = flume::unbounded();
    cx.set_global(State { status, jobs });
    queue
}

/// Removing Arke: removes what Arke registered machine-wide for `exe` (one approval prompt when
/// there is something). Declined, it stays (see the module's notes). Blocking.
pub(crate) fn remove_for_uninstall(exe: &Path) {
    let _ = run_job(&SystemMachine::new(exe.to_path_buf()), Job::Unregister);
}

/// What the elevated run is to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Elevated {
    /// Register the class for this exe.
    Register(PathBuf),
    /// Remove what Arke registered for this exe.
    Unregister(PathBuf),
}

/// Why the elevated run refused its arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Refused {
    /// Not one of the two flags followed by exactly one path.
    #[error("expected --register-elevated or --unregister-elevated and one exe path")]
    Arguments,
    /// A portable copy leaves the registry alone (#345).
    #[error("a portable copy leaves the registry alone")]
    Portable,
    /// Not an absolute `.exe` path without a quote.
    #[error("not an absolute exe path")]
    NotAnExe,
    /// Not the exe running: the run only ever registers itself.
    #[error("not this exe")]
    NotThisExe,
}

/// Checks the elevated run's command line (`args` with the program first) against its own exe
/// `own`: one of the two flags, then exactly one absolute `.exe` path without a quote that names
/// `own` (letter case aside). Anything else is refused, so the run can't be made to register
/// another program machine-wide, or a copy that keeps the registry alone (`portable`).
pub(crate) fn parse(args: &[String], own: &Path, portable: bool) -> Result<Elevated, Refused> {
    let [_, flag, path] = args else {
        return Err(Refused::Arguments);
    };
    let register = match flag.as_str() {
        REGISTER_ARG => true,
        UNREGISTER_ARG => false,
        _ => return Err(Refused::Arguments),
    };
    if portable {
        return Err(Refused::Portable);
    }
    let path = Path::new(path);
    let is_exe = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    if !path.is_absolute() || !is_exe || path.to_string_lossy().contains('"') {
        return Err(Refused::NotAnExe);
    }
    if !path.as_os_str().eq_ignore_ascii_case(own.as_os_str()) {
        return Err(Refused::NotThisExe);
    }
    // The run's own path from here on, not the argument.
    let exe = own.to_path_buf();
    Ok(if register {
        Elevated::Register(exe)
    } else {
        Elevated::Unregister(exe)
    })
}

/// Does what `job` says in `reg` (the machine-wide registry in the elevated run). The exit code:
/// 0 done (or nothing to do, such as the installer's registration), [`FAILED`] when a registry
/// call failed.
fn perform(reg: &dyn Registry, job: &Elevated) -> u8 {
    let exists = |path: &Path| path.exists();
    let done = match job {
        Elevated::Register(exe) => machine::ensure(reg, exe, &exists).map(drop),
        Elevated::Unregister(exe) => machine::unregister(reg, exe, &exists).map(drop),
    };
    if done.is_ok() { 0 } else { FAILED }
}

/// `arke.exe --register-elevated "<exe>"` and `--unregister-elevated "<exe>"`, started elevated by
/// [`SystemMachine::change`]; `None` for any other command line. Exits 0 when done,
/// [`REFUSED`] for arguments [`parse`] refuses, [`FAILED`] when the registry refused. Writes no
/// log (it runs before Arke's log is opened); the Arke that started it logs the exit code.
pub(crate) fn run_cli(args: &[String]) -> Option<std::process::ExitCode> {
    let flag = args.get(1)?;
    if flag != REGISTER_ARG && flag != UNREGISTER_ARG {
        return None;
    }
    let code = match std::env::current_exe() {
        Ok(own) => match parse(args, &own, crate::paths::is_portable()) {
            Ok(job) => perform(&super::registry::MachineRegistry, &job),
            Err(_) => REFUSED,
        },
        Err(_) => REFUSED,
    };
    Some(std::process::ExitCode::from(code))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use arke_core::folder_handler::MemoryRegistry;
    use parking_lot::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    const EXE: &str = r"D:\APP\Tool\Arke\arke.exe";
    const SERVER: &str =
        r"Software\Classes\CLSID\{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}\LocalServer32";

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|&a| a.to_owned()).collect()
    }

    /// The elevated run takes one of its two flags and exactly one path, which must be its own
    /// exe; it never takes another program, a relative path or extra arguments.
    #[test]
    fn the_elevated_run_only_takes_its_own_exe() {
        let own = Path::new(EXE);
        let parse = |list: &[&str]| parse(&args(list), own, false);
        assert_eq!(
            parse(&["arke.exe", REGISTER_ARG, EXE]),
            Ok(Elevated::Register(own.to_path_buf()))
        );
        assert_eq!(
            parse(&["arke.exe", UNREGISTER_ARG, &EXE.to_lowercase()]),
            Ok(Elevated::Unregister(own.to_path_buf())),
            "letter case aside"
        );
        let other_program = r"C:\Windows\System32\cmd.exe";
        let round_about = r"D:\APP\Tool\Arke\..\Arke\arke.exe";
        let script = r"D:\APP\Tool\Arke\arke.bat";
        let injected = r#"D:\APP\Tool\Arke\arke.exe" --x ""#;
        for (list, why) in [
            (&["arke.exe", REGISTER_ARG][..], Refused::Arguments),
            (
                &["arke.exe", REGISTER_ARG, EXE, EXE][..],
                Refused::Arguments,
            ),
            (&["arke.exe", "--register", EXE][..], Refused::Arguments),
            (
                &["arke.exe", REGISTER_ARG, other_program][..],
                Refused::NotThisExe,
            ),
            (
                &["arke.exe", REGISTER_ARG, round_about][..],
                Refused::NotThisExe,
            ),
            (
                &["arke.exe", REGISTER_ARG, "arke.exe"][..],
                Refused::NotAnExe,
            ),
            (&["arke.exe", REGISTER_ARG, script][..], Refused::NotAnExe),
            (&["arke.exe", REGISTER_ARG, injected][..], Refused::NotAnExe),
            (&["arke.exe", REGISTER_ARG, ""][..], Refused::NotAnExe),
        ] {
            assert_eq!(parse(list), Err(why), "{list:?}");
        }
        assert_eq!(
            super::parse(&args(&["arke.exe", REGISTER_ARG, EXE]), own, true),
            Err(Refused::Portable)
        );
    }

    /// The elevated run writes the class for its exe and removes it again; the registry here is
    /// a fake standing in for the machine-wide one.
    #[test]
    fn the_elevated_run_registers_and_unregisters() {
        let reg = MemoryRegistry::default();
        let exe = PathBuf::from(EXE);
        assert_eq!(perform(&reg, &Elevated::Register(exe.clone())), 0);
        assert_eq!(reg.text(SERVER, "").unwrap(), format!("\"{EXE}\""));
        assert_eq!(perform(&reg, &Elevated::Unregister(exe)), 0);
        assert_eq!(reg.text(SERVER, ""), None);
    }

    #[test]
    fn only_changes_made_while_running_ask_for_approval() {
        assert_eq!(job_after(None, true), Some(Job::Check));
        assert_eq!(job_after(None, false), None);
        assert_eq!(job_after(Some(false), true), Some(Job::Register));
        assert_eq!(job_after(Some(true), false), Some(Job::Unregister));
        assert_eq!(job_after(Some(true), true), None);
        assert_eq!(job_after(Some(false), false), None);
    }

    /// A [`MachineClass`] over a [`MemoryRegistry`]; `approve` answers the approval prompt.
    pub(crate) struct FakeMachine {
        pub(crate) reg: MemoryRegistry,
        exe: PathBuf,
        pub(crate) approve: AtomicBool,
        /// Each prompt: `true` to register, `false` to unregister.
        pub(crate) asked: Mutex<Vec<bool>>,
    }

    impl FakeMachine {
        pub(crate) fn new(approve: bool) -> Self {
            Self {
                reg: MemoryRegistry::default(),
                exe: PathBuf::from(EXE),
                approve: AtomicBool::new(approve),
                asked: Mutex::new(Vec::new()),
            }
        }
    }

    impl MachineClass for FakeMachine {
        fn status(&self) -> Machine {
            machine::read(&self.reg, &self.exe, &|_: &Path| true)
        }

        fn change(&self, register: bool) -> bool {
            self.asked.lock().push(register);
            if !self.approve.load(Ordering::SeqCst) {
                return false;
            }
            let job = if register {
                Elevated::Register(self.exe.clone())
            } else {
                Elevated::Unregister(self.exe.clone())
            };
            perform(&self.reg, &job) == 0
        }
    }

    /// Turning on asks once; declined, programs running as administrator still miss Arke (the
    /// line shows), and approved, they don't. Turning off asks once to remove it. A check never
    /// asks, and nothing is asked when there is nothing to change.
    #[test]
    fn asks_only_when_something_changes() {
        let fake = FakeMachine::new(false);
        assert!(run_job(&fake, Job::Check), "nothing registered: missing");
        assert!(fake.asked.lock().is_empty(), "a check never asks");
        assert!(run_job(&fake, Job::Register), "declined: still missing");
        assert_eq!(*fake.asked.lock(), [true]);
        assert!(run_job(&fake, Job::Unregister), "still missing");
        assert_eq!(
            fake.asked.lock().len(),
            1,
            "nothing of Arke's to remove: not asked"
        );

        fake.approve.store(true, Ordering::SeqCst);
        assert!(!run_job(&fake, Job::Register), "approved: reached");
        assert!(!run_job(&fake, Job::Register), "already there");
        assert_eq!(*fake.asked.lock(), [true, true]);
        run_job(&fake, Job::Unregister);
        assert_eq!(*fake.asked.lock(), [true, true, false]);
        assert_eq!(fake.reg.text(SERVER, ""), None);
    }

    /// An all-users install's registration (the installer's) is never asked about: not when
    /// turning on, not when turning off.
    #[test]
    fn leaves_an_all_users_install_alone() {
        let fake = FakeMachine::new(true);
        let class = r"Software\Classes\CLSID\{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}";
        let app_id = r"Software\Classes\AppID\{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}";
        fake.reg
            .put(class, "AppID", arke_core::folder_handler::ARKE_CLSID);
        fake.reg.put(app_id, "RunAs", machine::RUN_AS);
        for exe in [EXE, r"C:\Program Files\Arke\arke.exe"] {
            fake.reg.put(SERVER, "", &format!("\"{exe}\""));
            assert!(!run_job(&fake, Job::Register), "{exe}");
            assert!(!run_job(&fake, Job::Unregister), "{exe}");
        }
        assert!(fake.asked.lock().is_empty());
    }

    #[test]
    fn the_line_shows_only_while_the_setting_is_on() {
        let missing = Status {
            missing: true,
            busy: false,
        };
        assert!(missing.shows_line(true));
        assert!(!missing.shows_line(false));
        assert!(!Status::default().shows_line(true));
    }

    /// The worker runs a job and Settings' status follows: busy while it runs, then whether
    /// programs running as administrator still miss Arke.
    #[gpui::test]
    fn the_status_follows_the_worker(cx: &mut gpui::TestAppContext) {
        // The worker is a real thread; its statuses wake the app from outside the test executor.
        cx.executor().allow_parking();
        let fake = Arc::new(FakeMachine::new(false));
        let jobs = cx.update(|cx| start(Arc::clone(&fake) as Arc<dyn MachineClass>, cx));
        assert_eq!(cx.update(|cx| status(cx)), Status::default());
        jobs.send(Job::Register).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while cx.update(|cx| status(cx))
            != (Status {
                missing: true,
                busy: false,
            })
        {
            cx.run_until_parked();
            assert!(std::time::Instant::now() < deadline, "timed out");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(*fake.asked.lock(), [true]);

        // "Fix" asks again; approved, the line goes.
        fake.approve.store(true, Ordering::SeqCst);
        cx.update(fix);
        while cx.update(|cx| status(cx)).missing {
            cx.run_until_parked();
            assert!(std::time::Instant::now() < deadline, "timed out");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(*fake.asked.lock(), [true, true]);
    }
}
